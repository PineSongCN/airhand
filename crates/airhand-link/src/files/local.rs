//! 本机磁盘上的文件（桌面版剪贴板里复制的文件）：[`Provider`] 的实现。
//!
//! 公告的是用户选中的那几个路径（最上层那一项本身是链接时跟随它：用户要的是内容）。之后的每一段都在它下面，
//! 而且**不跟随链接**：路径中间的一段是链接（符号链接、Windows 的目录联接）就当作没有，列目录时链接列成链接
//! （带着它指向的路径）。打开文件时最后一段也不能是链接（Unix 上用 `O_NOFOLLOW` 打开，查和打开之间被换成链接也打不开）。
//! 名字不是 UTF-8 的（Unix 上才可能有）列不出来：协议里的名字是字符串。

use std::fs::{File, Metadata};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::UNIX_EPOCH;

use airhand_proto::files::{FileEntry, FileError, FileKind, MAX_DEPTH, valid_name};

use super::{CreatedUpload, Provider, matches_offered_root};

/// 协议里的名字要原样对应本机的一个普通路径段。Windows 上冒号还能指定盘符或 NTFS 数据流。
fn valid_local_name(name: &str) -> bool {
    valid_name(name)
        && (!cfg!(windows) || !name.contains(':'))
        && Path::new(name)
            .components()
            .eq([Component::Normal(name.as_ref())])
}

/// 本机磁盘上的一组文件（见模块说明）
pub struct LocalFs {
    /// 公告里的每一项：真实的路径、公告时的名称和类型等信息
    roots: Vec<(PathBuf, FileEntry)>,
}

impl LocalFs {
    /// 用户选中的这些路径（剪贴板里的）。不存在的、名字不是 UTF-8 的、重名的不要
    pub fn new(paths: &[PathBuf]) -> Self {
        let mut roots: Vec<(PathBuf, FileEntry)> = Vec::new();
        for p in paths {
            // 用户选中的是链接：跟随它（见模块说明）
            let Ok(real) = std::fs::canonicalize(p) else {
                continue;
            };
            let Ok(meta) = std::fs::metadata(&real) else {
                continue;
            };
            let Some(name) = p
                .file_name()
                .or_else(|| real.file_name())
                .and_then(|n| n.to_str())
                .map(str::to_string)
            else {
                continue;
            };
            if !valid_local_name(&name) || roots.iter().any(|(_, e)| e.name() == name) {
                continue;
            }
            let kind = if meta.is_dir() {
                FileKind::Dir
            } else {
                FileKind::File
            };
            let entry = FileEntry {
                path: vec![name],
                kind,
                size: if kind == FileKind::File {
                    meta.len()
                } else {
                    0
                },
                mtime: mtime(&meta),
                target: None,
            };
            roots.push((real, entry));
        }
        Self { roots }
    }

    /// 文件面板的根（平台给的 (路径, 公告里的名称)，如盘符、用户目录）：名称按协议的规矩查（Windows 盘符的
    /// 冒号可以）；路径在、是目录、名称不重复的才要。最上层是链接时跟随它（和 [`LocalFs::new`] 一样：用户要的是内容）
    pub fn panel(roots: Vec<(PathBuf, String)>) -> Self {
        let mut out: Vec<(PathBuf, FileEntry)> = Vec::new();
        for (path, name) in roots {
            if !valid_name(&name) || out.iter().any(|(_, e)| e.name() == name) {
                continue;
            }
            let Ok(real) = std::fs::canonicalize(&path) else {
                continue;
            };
            let Ok(meta) = std::fs::metadata(&real) else {
                continue;
            };
            if !meta.is_dir() {
                continue;
            }
            out.push((
                real,
                FileEntry {
                    path: vec![name],
                    kind: FileKind::Dir,
                    size: 0,
                    mtime: mtime(&meta),
                    target: None,
                },
            ));
        }
        Self { roots: out }
    }

    /// 一个都没有（剪贴板里的路径都不在了）
    pub fn is_empty(&self) -> bool {
        self.roots.is_empty()
    }

    /// 公告里的那几项的真实路径（平台判断剪贴板里的是不是自己放的，见各平台的剪贴板）
    pub fn paths(&self) -> impl Iterator<Item = &Path> {
        self.roots.iter().map(|(p, _)| p.as_path())
    }

    /// `path` 在本机的哪里：第一段是公告里的一项（面板的根名可以是盘符这种带冒号的：只用来对根，不拼进路径），
    /// 之后的每一段都不能是链接（最后一段由调用的一方检查）
    fn resolve(&self, path: &[String], kind: FileKind) -> Result<PathBuf, FileError> {
        let root = self.offered_root(path, kind)?;
        self.join_checked(root, &path[1..])
    }

    /// 公告里的一项（面板的根）的真实路径：`path` 合不合规矩、第一段对不对得上公告都在里面查。
    /// 删、改不看类型，走的是 [`LocalFs::resolve_item`] 里另一套对根的法子
    fn offered_root(&self, path: &[String], kind: FileKind) -> Result<&Path, FileError> {
        self.check(path)?;
        self.roots
            .iter()
            .find(|(_, item)| matches_offered_root(item, path, kind))
            .map(|(root, _)| root.as_path())
            .ok_or(FileError::NotFound)
    }

    /// 把几段接到根下面，还没有的那几段建出来（只给上传用，见 [`LocalFs::create`]）：
    /// 已经有的每一段都还得是真的目录、不是链接——链接指到哪儿都不算。
    /// 回建好的路径，和**这次新建的那几段**（后面哪一步没成，调用的一方照倒序收回去）。
    /// 自己中途失败时先就地收回已建的那几段再报错：建到一半停下，被控端也不该多出几层空目录
    fn make_dirs(
        &self,
        root: &Path,
        rest: &[String],
    ) -> Result<(PathBuf, Vec<PathBuf>), FileError> {
        let mut full = root.to_path_buf();
        let mut made: Vec<PathBuf> = Vec::new();
        let outcome = Self::build_dirs(&mut full, &mut made, rest);
        if outcome.is_err() {
            undo_dirs(&made);
        }
        outcome?;
        Ok((full, made))
    }

    /// [`LocalFs::make_dirs`] 走的那几段：往 `full` 上接着推、建出来的记进 `made`
    fn build_dirs(
        full: &mut PathBuf,
        made: &mut Vec<PathBuf>,
        rest: &[String],
    ) -> Result<(), FileError> {
        for part in rest {
            full.push(part);
            match std::fs::symlink_metadata(&*full) {
                Ok(m) if m.file_type().is_symlink() || !m.is_dir() => {
                    return Err(FileError::NotFound);
                }
                // 还没有：建出来。撞上别人在同一当口建了一个不算错，回头确认它是真目录就接着走
                // （和 [`LocalFs::join_checked`] 对中间几段的口径一致）
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    match std::fs::create_dir(&*full) {
                        Ok(()) => made.push(full.clone()),
                        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                            if !is_real_dir(&*full) {
                                return Err(FileError::NotFound);
                            }
                        }
                        Err(e) => return Err(io_error(e)),
                    }
                }
                Err(e) => return Err(io_error(e)),
                Ok(_) => {}
            }
        }
        Ok(())
    }

    /// 在 `dir` 里给上传开一个临时文件：[`LocalFs::create`] 把目录建好之后的那几步。
    /// 目录合不合规矩在这儿再查一遍（建目录和开文件之间别人可能动了它）
    fn open_upload(dir: &Path, name: &str, overwrite: bool) -> Result<CreatedUpload, FileError> {
        let meta = std::fs::symlink_metadata(dir).map_err(io_error)?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(FileError::NotFound);
        }
        let target = dir.join(name);
        // 重名的：链接和目录不覆盖（覆盖链接等于写它指的地方），普通文件看 `overwrite`
        match std::fs::symlink_metadata(&target) {
            Ok(m) if m.file_type().is_symlink() || !m.is_file() => {
                return Err(FileError::Invalid);
            }
            Ok(_) if !overwrite => return Err(FileError::AlreadyExists),
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(io_error(e)),
            _ => {}
        }
        // 内容先写在同目录的临时文件里，收尾时才改成正式的名字：取消、失败清掉临时文件就行，
        // 目标位置不留半成品；重名要覆盖的原文件在这之前也一直好好的。进程被杀时临时文件会
        // 留在目录里（下次传同名文件不冲突：编号各不相同）
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let temp = dir.join(format!(
            ".airhand-upload-{}-{}.tmp",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.custom_flags(libc::O_NOFOLLOW);
        }
        let file = o.open(&temp).map_err(io_error)?;
        if !file.metadata().map_err(io_error)?.is_file() {
            return Err(FileError::Invalid);
        }
        let finish: Box<dyn FnOnce(bool) -> Result<(), FileError> + Send> =
            Box::new(move |done: bool| {
                if !done {
                    let _ = std::fs::remove_file(&temp);
                    return Ok(());
                }
                // 不覆盖的：收尾时目标位置又有了重名的（传的过程当中对方建的）就不改了，
                // 临时文件也清掉，报错让调用的一方告诉控制端
                if !overwrite && std::fs::symlink_metadata(&target).is_ok() {
                    let _ = std::fs::remove_file(&temp);
                    return Err(FileError::AlreadyExists);
                }
                match std::fs::rename(&temp, &target) {
                    Ok(()) => Ok(()),
                    Err(e) => {
                        let _ = std::fs::remove_file(&temp);
                        Err(io_error(e))
                    }
                }
            });
        Ok(CreatedUpload {
            writer: Box::new(file),
            finish,
        })
    }

    /// 删掉、改名的一项在本机的哪里：最上层那一项文件、目录都行（删、改不看类型）；
    /// 之后的每一段和 [`LocalFs::resolve`] 一样不能是链接
    fn resolve_item(&self, path: &[String]) -> Result<PathBuf, FileError> {
        let rest = self.check(path)?;
        let (root, _) = self
            .roots
            .iter()
            .find(|(_, item)| {
                let [name] = item.path.as_slice() else {
                    return false;
                };
                *name == path[0] && (path.len() == 1 || item.kind == FileKind::Dir)
            })
            .ok_or(FileError::NotFound)?;
        self.join_checked(root, rest)
    }

    /// 路径合不合规矩（最后一段由调用的一方检查），回公告里那一项之后的几段
    fn check<'a>(&self, path: &'a [String]) -> Result<&'a [String], FileError> {
        if path.is_empty()
            || path.len() > MAX_DEPTH
            || !path[1..].iter().all(|p| valid_local_name(p))
        {
            return Err(FileError::Invalid);
        }
        Ok(&path[1..])
    }

    /// 把几段接到根下面：中间的一段必须是真的目录，不是链接
    fn join_checked(&self, root: &Path, rest: &[String]) -> Result<PathBuf, FileError> {
        let mut full = root.to_path_buf();
        for (i, part) in rest.iter().enumerate() {
            full.push(part);
            if i + 1 < rest.len() {
                let meta = std::fs::symlink_metadata(&full).map_err(io_error)?;
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    return Err(FileError::NotFound);
                }
            }
        }
        Ok(full)
    }
}

impl Provider for LocalFs {
    fn items(&self) -> Vec<FileEntry> {
        self.roots.iter().map(|(_, e)| e.clone()).collect()
    }

    fn read_dir(&self, path: &[String]) -> Result<Vec<FileEntry>, FileError> {
        // 最上层那一项本身可以是链接（跟随过了，resolve 给的是它的真实路径）；下面的不行
        let dir = self.resolve(path, FileKind::Dir)?;
        let meta = std::fs::symlink_metadata(&dir).map_err(io_error)?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(FileError::NotFound);
        }
        let mut out = Vec::new();
        for e in std::fs::read_dir(&dir).map_err(io_error)? {
            let Ok(e) = e else { continue };
            let Some(name) = e.file_name().to_str().map(str::to_string) else {
                continue;
            };
            if !valid_local_name(&name) {
                continue;
            }
            let Ok(meta) = std::fs::symlink_metadata(e.path()) else {
                continue;
            };
            out.push(entry(name, &meta, &e.path()));
        }
        out.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(out)
    }

    fn open(
        &self,
        path: &[String],
        offset: u64,
    ) -> Result<(Box<dyn Read + Send>, FileEntry), FileError> {
        let full = self.resolve(path, FileKind::File)?;
        let meta = std::fs::symlink_metadata(&full).map_err(io_error)?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(FileError::Invalid);
        }
        let mut file = open_no_follow(&full).map_err(io_error)?;
        let meta = file.metadata().map_err(io_error)?;
        if !meta.is_file() {
            return Err(FileError::Invalid);
        }
        let name = path.last().cloned().unwrap_or_default();
        let e = FileEntry {
            path: vec![name],
            kind: FileKind::File,
            size: meta.len(),
            mtime: mtime(&meta),
            target: None,
        };
        file.seek(SeekFrom::Start(offset)).map_err(io_error)?;
        Ok((Box::new(file), e))
    }

    fn create(
        &self,
        path: &[String],
        name: &str,
        overwrite: bool,
    ) -> Result<CreatedUpload, FileError> {
        // 上传的目标目录和文件名（文件面板，见 upload）：目录的第一段是公告里的一项，
        // 名字这里也查一遍（调用的一方查过了，多一道防线——`..`、分隔符之类的进不来）
        if !valid_local_name(name) {
            return Err(FileError::Invalid);
        }
        // 目录还没有就建出来：控制端传文件夹时，里面的子目录是跟着文件一起建的
        // （[`LocalFs::make_dirs`] 自己中途失败会就地收回，不用这儿管）
        let root = self.offered_root(path, FileKind::Dir)?;
        let (dir, made) = self.make_dirs(root, &path[1..])?;
        // 目录建好之后哪一步没成（重名、目录被人换掉、开临时文件失败），就把这次新建的
        // 几段按倒序收回去：传一个文件不该在被控端多出几层空目录
        match Self::open_upload(&dir, name, overwrite) {
            Ok(created) => Ok(created),
            Err(e) => {
                undo_dirs(&made);
                Err(e)
            }
        }
    }

    fn remove(&self, path: &[String]) -> Result<(), FileError> {
        // 删掉、改名的是面板里的一项（被控端的文件面板）：文件、链接删它自己，
        // 目录连里面一起删（用户在控制端确认过删除）
        let full = self.resolve_item(path)?;
        let meta = std::fs::symlink_metadata(&full).map_err(io_error)?;
        let r = if meta.is_dir() && !meta.file_type().is_symlink() {
            std::fs::remove_dir_all(&full)
        } else {
            std::fs::remove_file(&full)
        };
        r.map_err(io_error)
    }

    fn rename(&self, path: &[String], name: &str) -> Result<(), FileError> {
        if !valid_local_name(name) {
            return Err(FileError::Invalid);
        }
        let full = self.resolve_item(path)?;
        let dir = full.parent().ok_or(FileError::Invalid)?;
        let target = dir.join(name);
        if target == full {
            return Ok(());
        }
        // 重名的一律不覆盖（和上传的 overwrite 不同：改名是界面里当场做的，界面先问过用户）
        if std::fs::symlink_metadata(&target).is_ok() {
            return Err(FileError::AlreadyExists);
        }
        std::fs::rename(&full, &target).map_err(io_error)
    }
}

/// 打开文件读：最后一段是链接就打不开（Unix；查过之后被换成链接也一样）
fn open_no_follow(path: &Path) -> std::io::Result<File> {
    let mut o = std::fs::OpenOptions::new();
    o.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.custom_flags(libc::O_NOFOLLOW);
    }
    // Windows 上不用 FILE_FLAG_OPEN_REPARSE_POINT：它也让 OneDrive 的占位文件、重复数据删除过的文件不经过处理，
    // 读出来的不是内容。所以最后一段在查和打开之间被换成链接时挡不住（要本机有程序在传的时候改这个文件夹）
    let file = o.open(path)?;
    // 查和打开之间换成了目录、管道之类的
    if !file.metadata()?.file_type().is_file() {
        return Err(std::io::Error::other("not a regular file"));
    }
    Ok(file)
}

/// 目录里的一项（`meta` 是不跟随链接的样子）
fn entry(name: String, meta: &Metadata, full: &Path) -> FileEntry {
    let ft = meta.file_type();
    let (kind, size, target) = if ft.is_symlink() {
        let target = std::fs::read_link(full)
            .ok()
            .and_then(|t| t.to_str().map(|s| s.replace('\\', "/")));
        (FileKind::Link, 0, target)
    } else if ft.is_dir() {
        (FileKind::Dir, 0, None)
    } else {
        (FileKind::File, meta.len(), None)
    };
    FileEntry {
        path: vec![name],
        kind,
        size,
        mtime: mtime(meta),
        target,
    }
}

fn mtime(meta: &Metadata) -> Option<u64> {
    let t = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    u64::try_from(t.as_millis()).ok()
}

/// 是真的目录、不是链接（`make_dirs` 撞上别人在同一当口建的那一段用）
fn is_real_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .map(|m| !m.file_type().is_symlink() && m.is_dir())
        .unwrap_or(false)
}

/// 把这次新建的几段按**倒序**收回去：传一个文件不该在被控端多出几层空目录。`remove_dir`
/// 只收得了空目录，里面有了东西自己会失败，不会误删别人刚放进去的
fn undo_dirs(made: &[PathBuf]) {
    for p in made.iter().rev() {
        let _ = std::fs::remove_dir(p);
    }
}

fn io_error(e: std::io::Error) -> FileError {
    match e.kind() {
        std::io::ErrorKind::NotFound => FileError::NotFound,
        std::io::ErrorKind::PermissionDenied => FileError::Denied,
        _ => FileError::Io,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &[&str]) -> Vec<String> {
        s.iter().map(|s| s.to_string()).collect()
    }

    /// 临时目录（测试结束时删掉）
    struct Temp(PathBuf);

    impl Temp {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "airhand-files-{name}-{}-{}",
                std::process::id(),
                rand::random::<u32>()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn lists_and_opens_under_the_offered_items_only() {
        let t = Temp::new("local");
        let dir = t.0.join("photos");
        std::fs::create_dir_all(dir.join("2024")).unwrap();
        std::fs::write(dir.join("a.txt"), b"hello").unwrap();
        std::fs::write(dir.join("2024").join("b.bin"), vec![7u8; 1000]).unwrap();
        std::fs::write(t.0.join("secret.txt"), b"no").unwrap();
        std::fs::write(t.0.join("single.txt"), b"one").unwrap();
        let fs = LocalFs::new(&[dir.clone(), t.0.join("single.txt"), t.0.join("missing")]);
        let items = fs.items();
        assert_eq!(items.len(), 2);
        assert_eq!((items[0].name(), items[0].kind), ("photos", FileKind::Dir));
        assert_eq!(
            (items[1].name(), items[1].kind, items[1].size),
            ("single.txt", FileKind::File, 3)
        );
        let list = fs.read_dir(&p(&["photos"])).unwrap();
        let names: Vec<_> = list.iter().map(|e| (e.name(), e.kind)).collect();
        assert_eq!(names, [("2024", FileKind::Dir), ("a.txt", FileKind::File)]);
        let (mut r, e) = fs.open(&p(&["photos", "2024", "b.bin"]), 990).unwrap();
        assert_eq!(e.size, 1000);
        let mut rest = Vec::new();
        r.read_to_end(&mut rest).unwrap();
        assert_eq!(rest, [7u8; 10]);
        // 公告外面的东西、不合规矩的路径
        assert_eq!(
            fs.open(&p(&["secret.txt"]), 0).err(),
            Some(FileError::NotFound)
        );
        assert_eq!(
            fs.open(&p(&["photos", "..", "secret.txt"]), 0).err(),
            Some(FileError::Invalid)
        );
        assert_eq!(
            fs.read_dir(&p(&["photos", "a.txt"])).err(),
            Some(FileError::NotFound)
        );
        assert_eq!(
            fs.open(&p(&["photos", "2024"]), 0).err(),
            Some(FileError::Invalid)
        );
    }

    /// 上传建文件：内容先进临时文件，收尾后才落到目标位置；取消、失败清掉临时文件，
    /// 重名要覆盖的原文件在收尾之前一直好好的
    #[test]
    fn upload_create_commits_and_rolls_back() {
        let t = Temp::new("upload");
        let dir = t.0.join("d");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("orig.txt"), b"original").unwrap();
        let fs = LocalFs::panel(vec![(dir.clone(), "d".to_string())]);
        let path = p(&["d"]);
        let temps = |dir: &Path| -> Vec<String> {
            std::fs::read_dir(dir)
                .unwrap()
                .filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.starts_with(".airhand-upload-"))
                .collect()
        };

        // 传完：收尾之后内容才出现在目标位置，临时文件没了
        let mut c = fs.create(&path, "new.txt", true).unwrap();
        c.writer.write_all(b"hello").unwrap();
        drop(c.writer);
        assert!(!dir.join("new.txt").exists());
        assert_eq!(temps(&dir).len(), 1);
        (c.finish)(true).unwrap();
        assert_eq!(std::fs::read(dir.join("new.txt")).unwrap(), b"hello");
        assert!(temps(&dir).is_empty());

        // 取消、失败：半成品清掉，目标位置不留东西
        let mut c = fs.create(&path, "gone.txt", false).unwrap();
        c.writer.write_all(b"partial").unwrap();
        drop(c.writer);
        (c.finish)(false).unwrap();
        assert!(!dir.join("gone.txt").exists());
        assert!(temps(&dir).is_empty());

        // 覆盖：收尾之前原文件好好的；回滚了原文件还在
        let mut c = fs.create(&path, "orig.txt", true).unwrap();
        c.writer.write_all(b"replaced").unwrap();
        drop(c.writer);
        assert_eq!(std::fs::read(dir.join("orig.txt")).unwrap(), b"original");
        (c.finish)(false).unwrap();
        assert_eq!(std::fs::read(dir.join("orig.txt")).unwrap(), b"original");
        assert!(temps(&dir).is_empty());

        // 再覆盖一次、收尾成功：原文件被替换
        let mut c = fs.create(&path, "orig.txt", true).unwrap();
        c.writer.write_all(b"replaced").unwrap();
        drop(c.writer);
        (c.finish)(true).unwrap();
        assert_eq!(std::fs::read(dir.join("orig.txt")).unwrap(), b"replaced");

        // 不覆盖：建的时候就有重名的，马上报错
        assert_eq!(
            fs.create(&path, "orig.txt", false).err(),
            Some(FileError::AlreadyExists)
        );

        // 不覆盖：传的过程当中目标位置有了重名的，收尾时报错；临时文件清掉，新出现的文件不动
        let mut c = fs.create(&path, "race.txt", false).unwrap();
        c.writer.write_all(b"mine").unwrap();
        drop(c.writer);
        std::fs::write(dir.join("race.txt"), b"theirs").unwrap();
        assert_eq!((c.finish)(true).err(), Some(FileError::AlreadyExists));
        assert_eq!(std::fs::read(dir.join("race.txt")).unwrap(), b"theirs");
        assert!(temps(&dir).is_empty());
    }

    /// 上传的目标目录还没有：还没有的那几段建出来（控制端传文件夹时，子目录是跟着文件一起建的）。
    /// 已经有的每一段都还得是真的目录、不是文件、不是链接
    #[test]
    fn create_makes_the_missing_directories() {
        let t = Temp::new("updir");
        let dir = t.0.join("d");
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        let fs = LocalFs::panel(vec![(dir.clone(), "d".to_string())]);

        // 还没有的两层：建出来，文件落在最里面
        let mut c = fs.create(&p(&["d", "2024", "05"]), "a.txt", false).unwrap();
        c.writer.write_all(b"hello").unwrap();
        drop(c.writer);
        (c.finish)(true).unwrap();
        assert_eq!(std::fs::read(dir.join("2024").join("05").join("a.txt")).unwrap(), b"hello");

        // 再传一个进刚建好的目录：照旧
        let mut c = fs.create(&p(&["d", "2024", "05"]), "b.txt", false).unwrap();
        c.writer.write_all(b"world").unwrap();
        drop(c.writer);
        (c.finish)(true).unwrap();
        assert_eq!(std::fs::read(dir.join("2024").join("05").join("b.txt")).unwrap(), b"world");

        // 目录本来就在：不动它
        let mut c = fs.create(&p(&["d", "sub"]), "c.txt", false).unwrap();
        c.writer.write_all(b"c").unwrap();
        drop(c.writer);
        (c.finish)(true).unwrap();
        assert_eq!(std::fs::read(dir.join("sub").join("c.txt")).unwrap(), b"c");

        // 中间的一段是个文件：不是目录，拒绝，也不去改它
        std::fs::write(dir.join("notadir"), b"x").unwrap();
        assert_eq!(
            fs.create(&p(&["d", "notadir", "in"]), "d.txt", false).err(),
            Some(FileError::NotFound)
        );

        // `..` 之类的在建目录之前就拦下了（check）
        assert_eq!(
            fs.create(&p(&["d", "..", "out"]), "e.txt", false).err(),
            Some(FileError::Invalid)
        );
        assert!(!t.0.join("out").exists());

        // 公告外面的一项
        assert_eq!(
            fs.create(&p(&["secret"]), "f.txt", false).err(),
            Some(FileError::NotFound)
        );
    }

    /// 建到一半失败：这次已经建出来的那几段要收回去，别在被控端留下空目录。
    /// 失败用超长名字制造——`valid_local_name` 放行到 `MAX_NAME`（1024），可文件系统单个
    /// 名字段放不下这么多（Unix 超 `NAME_MAX`，Windows 超成分量上限），前一段建好之后
    /// 走下一段就报错。收不回的话这层空目录就留在那儿了
    #[test]
    fn create_undoes_dirs_made_before_a_later_segment_fails() {
        let t = Temp::new("upundo");
        let dir = t.0.join("d");
        std::fs::create_dir(&dir).unwrap();
        let fs = LocalFs::panel(vec![(dir.clone(), "d".to_string())]);
        let long = "a".repeat(1000);

        let err = fs.create(&p(&["d", "made-by-us", &long]), "x.txt", false).err();
        assert!(err.is_some(), "超长的那一段该报错");
        assert!(!dir.join("made-by-us").exists(), "建出来的那层该收回去");
    }

    /// 中间的一段是链接：不跟随，链接指到哪儿都不算数
    #[cfg(unix)]
    #[test]
    fn create_does_not_follow_a_linked_directory() {
        let t = Temp::new("uplink");
        let dir = t.0.join("d");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(t.0.join("key"), b"secret").unwrap();
        std::os::unix::fs::symlink(t.0.join("key"), dir.join("fake")).unwrap();
        let fs = LocalFs::panel(vec![(dir.clone(), "d".to_string())]);
        assert_eq!(
            fs.create(&p(&["d", "fake", "in"]), "a.txt", false).err(),
            Some(FileError::NotFound)
        );
    }

    /// 面板里的一项删掉、改名（被控端的文件面板）：目录连里面一起删；重名的不改；
    /// 公告外面的、不合规矩的名字都不行
    #[test]
    fn remove_and_rename_panel_items() {
        let t = Temp::new("edit");
        let dir = t.0.join("d");
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("a.txt"), b"a").unwrap();
        std::fs::write(dir.join("sub").join("b.txt"), b"b").unwrap();
        std::fs::write(t.0.join("secret.txt"), b"no").unwrap();
        let fs = LocalFs::panel(vec![(dir.clone(), "d".to_string())]);

        // 改名：同一个目录里
        fs.rename(&p(&["d", "a.txt"]), "c.txt").unwrap();
        assert!(!dir.join("a.txt").exists());
        assert_eq!(std::fs::read(dir.join("c.txt")).unwrap(), b"a");
        // 重名的不改（同一个目录里已经有叫 sub 的目录）
        assert_eq!(
            fs.rename(&p(&["d", "c.txt"]), "sub").err(),
            Some(FileError::AlreadyExists)
        );
        // 名字不合规矩的
        assert_eq!(
            fs.rename(&p(&["d", "c.txt"]), "x/y").err(),
            Some(FileError::Invalid)
        );
        // 公告外面的
        assert_eq!(
            fs.remove(&p(&["secret.txt"])).err(),
            Some(FileError::NotFound)
        );
        // 删目录：连里面一起
        fs.remove(&p(&["d", "sub"])).unwrap();
        assert!(!dir.join("sub").exists());
        // 删文件
        fs.remove(&p(&["d", "c.txt"])).unwrap();
        assert!(!dir.join("c.txt").exists());
        // 删过一次的再来一遍：没有了
        assert_eq!(
            fs.remove(&p(&["d", "c.txt"])).err(),
            Some(FileError::NotFound)
        );
    }

    #[test]
    fn a_file_offer_never_grants_access_to_children() {
        let t = Temp::new("file-root");
        let root = t.0.join("item");
        std::fs::write(&root, b"one").unwrap();
        let fs = LocalFs::new(std::slice::from_ref(&root));
        assert!(fs.open(&p(&["item"]), 0).is_ok());

        // 即使同名文件后来被换成了目录，权限仍由原来的文件公告决定。
        std::fs::remove_file(&root).unwrap();
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("child"), b"two").unwrap();
        assert_eq!(fs.read_dir(&p(&["item"])), Err(FileError::NotFound));
        assert_eq!(
            fs.open(&p(&["item", "child"]), 0).err(),
            Some(FileError::NotFound)
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_paths_and_streams_are_not_child_names() {
        let t = Temp::new("components");
        let dir = t.0.join("folder");
        std::fs::create_dir(&dir).unwrap();
        let fs = LocalFs::new(&[dir]);
        for name in ["Q:", "q:relative", "draft:stream"] {
            assert!(!valid_local_name(name), "{name:?}");
            let path = p(&["folder", name]);
            assert_eq!(fs.read_dir(&path), Err(FileError::Invalid), "{name:?}");
            assert_eq!(
                fs.open(&path, 0).err(),
                Some(FileError::Invalid),
                "{name:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_colon_in_a_unix_filename_is_preserved() {
        let t = Temp::new("colon");
        let dir = t.0.join("folder");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("draft:1"), b"one").unwrap();
        let fs = LocalFs::new(&[dir]);
        let entries = fs.read_dir(&p(&["folder"])).unwrap();
        assert_eq!(entries[0].name(), "draft:1");
        assert!(fs.open(&p(&["folder", "draft:1"]), 0).is_ok());
    }

    /// 文件夹里的链接不跟随：列成链接（带着指向的路径），打不开、也不能从它下面走
    #[cfg(unix)]
    #[test]
    fn links_inside_are_not_followed() {
        let t = Temp::new("links");
        let dir = t.0.join("proj");
        std::fs::create_dir_all(dir.join("lib")).unwrap();
        std::fs::write(dir.join("lib").join("x"), b"x").unwrap();
        std::fs::write(t.0.join("key"), b"secret").unwrap();
        std::os::unix::fs::symlink("lib", dir.join("lib64")).unwrap();
        std::os::unix::fs::symlink(t.0.join("key"), dir.join("key")).unwrap();
        // 用户选中的是一个链接：跟随它
        std::os::unix::fs::symlink(&dir, t.0.join("shortcut")).unwrap();
        let fs = LocalFs::new(&[t.0.join("shortcut")]);
        assert_eq!(fs.items()[0].kind, FileKind::Dir);
        let list = fs.read_dir(&p(&["shortcut"])).unwrap();
        let find = |n: &str| list.iter().find(|e| e.name() == n).unwrap().clone();
        assert_eq!(
            (find("lib64").kind, find("lib64").target.as_deref()),
            (FileKind::Link, Some("lib"))
        );
        assert_eq!(find("key").kind, FileKind::Link);
        assert_eq!(
            fs.open(&p(&["shortcut", "key"]), 0).err(),
            Some(FileError::Invalid)
        );
        assert_eq!(
            fs.open(&p(&["shortcut", "lib64", "x"]), 0).err(),
            Some(FileError::NotFound)
        );
        assert_eq!(
            fs.read_dir(&p(&["shortcut", "lib64"])).err(),
            Some(FileError::NotFound)
        );
        assert!(fs.open(&p(&["shortcut", "lib", "x"]), 0).is_ok());
    }
}
