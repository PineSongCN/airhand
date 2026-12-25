//! 文件面板的"本机文件"一栏（控制端，见 client/src/components/FilePanel.tsx）：浏览本机目录。
//! 这一栏里选中的文件由控制端发给被控端（发送走会话的上传链路，见 airhand-link）；传一整个
//! 文件夹时先把那棵树平铺出来（[`local_walk`]）；被控端那边下载的内容也写到这里正在浏览的
//! 目录（见 panel_download）。只读目录、只建文件夹、改名、删除，不碰文件内容。
//! 出错回英文原话（界面原样显示，和 panel_download 一致）。

use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::Serialize;

/// 目录里的一项（前端原样显示；mtime 是 Unix 毫秒，和远端列表的 FileEntry 一致）
#[derive(Debug, Serialize)]
pub(crate) struct LocalEntry {
    pub name: String,
    /// "dir" | "file" | "link"（链接显示但不发送，和远端列表的口径一致）
    pub kind: &'static str,
    pub size: Option<u64>,
    pub mtime: Option<i64>,
    /// 绝对路径（继续浏览、发送、下载落点都用它）
    pub path: String,
}

fn build(dir: &Path, name: String) -> Option<LocalEntry> {
    let meta = fs::symlink_metadata(dir).ok()?;
    let kind = if meta.is_symlink() {
        "link"
    } else if meta.is_dir() {
        "dir"
    } else {
        "file"
    };
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64);
    Some(LocalEntry {
        name,
        kind,
        size: (kind == "file").then(|| meta.len()),
        mtime,
        path: dir.to_string_lossy().into_owned(),
    })
}

/// "此电脑"：快捷访问目录 + 盘符（和被控端文件面板的根同一套，见 host::file_panel::roots）
fn this_pc() -> Vec<LocalEntry> {
    crate::host::file_panel::roots()
        .into_iter()
        .filter_map(|(dir, name)| build(&dir, name))
        .collect()
}

/// 列一个目录：文件夹在前、文件在后，组内按名字（不分大小写）排。
/// 读不出来的项（没权限、列的当口被删了）直接跳过；整个目录读不了才算失败。
fn list(dir: &Path) -> Result<Vec<LocalEntry>, String> {
    let rd = fs::read_dir(dir).map_err(|e| format!("can't read that folder: {e}"))?;
    let mut out: Vec<LocalEntry> = Vec::new();
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if let Some(en) = build(&e.path(), name) {
            out.push(en);
        }
    }
    out.sort_by(|a, b| {
        (a.kind != "dir")
            .cmp(&(b.kind != "dir"))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Ok(out)
}

/// 一棵本机目录树里的一项（[`local_walk`] 的回答）：只列文件，链接和别的东西都不算
/// （和 [`LocalEntry`] 的口径一致——链接显示但不发送）
#[derive(Debug, Serialize)]
pub(crate) struct WalkEntry {
    pub name: String,
    pub size: u64,
    /// 绝对路径（上传时交给被控端服务去读，见 airhand-link）
    pub path: String,
    /// 相对走的那棵根的子目录几段（根下面直接的文件是空的）。被控端按这几段把目录建出来，
    /// 所以里面不能有 `..`、分隔符这些（走树时按协议的 `valid_name` 拦过了）
    pub rel: Vec<String>,
}

/// 一棵树最多走这么多项。传是一个一个传的，再多也传不完；junction 指回上层之类的圈
/// 也靠它和 [`MAX_WALK_DEPTH`] 封顶
const MAX_WALK_ITEMS: usize = 20_000;
/// 走多深就封顶：和协议里一条路径最多几段（`MAX_DEPTH`）同一个数，被控端展开子目录时比的也是它，
/// 两边对齐，免得控制端报"太深"而被控端只是悄悄不往下走。
/// ⚠️ 两边的**起算点**不一样：这儿数的是走的那棵根**以下**的段数，被控端 `check` 拒的是
/// `path.len() > MAX_DEPTH`，那个长度**含公告根名**。上传拼的是 `[...远程目的地, ...rel]`，
/// 目的地本身在子目录里时它自己就占几段，所以被控端那边可用的深度要少几段。差得极少
/// （要六十多层深才碰得到），碰上了也是被控端看得见地拒、不会写错地方，不为它给
/// [`local_walk`] 加一个"目的地还要占几段"的参数
const MAX_WALK_DEPTH: usize = airhand_proto::files::MAX_DEPTH;

/// 走一棵目录树，把里面的文件平铺出来（传文件夹用）：先浅后深，同一个目录里按文件系统给的顺序
/// （界面自己会排，见 lib/file-sort.ts）。
/// 链接不跟随、元数据读不出来的项直接跳过；目录接着往下走。
/// 树太大、太深，或者哪个目录读不了、里头哪一项枚举不出来，都算失败（回英文原话）——
/// 宁可停下来报错，也不要悄悄少传一部分。
/// 名字这里只挡协议本身表达不了的（空、`.`、`..`、分隔符、NUL、超 `MAX_NAME`）：Windows 的非法字符
/// （`:` `*` `?` 等）在 macOS/Linux 上是合法文件名、Unix 被控端也收得下，交给被控端逐个拒——
/// 拒了是看得见错误，比控制端悄悄少传一个强（[`valid_name`] 那套严规矩留给本机的建、改名、删除）
fn walk(root: &Path) -> Result<Vec<WalkEntry>, String> {
    let mut out: Vec<WalkEntry> = Vec::new();
    let mut queue: VecDeque<(PathBuf, Vec<String>)> =
        VecDeque::from([(root.to_path_buf(), Vec::new())]);
    while let Some((dir, rel)) = queue.pop_front() {
        let rd = fs::read_dir(&dir).map_err(|e| format!("can't read that folder: {e}"))?;
        for e in rd {
            // 枚举当中读不出来的一项也算失败，不 flatten 掉：悄悄跳过就是"少传了还报传完了"，
            // 和这个函数"宁可停下来报错"的口径正对着干
            let e = e.map_err(|err| format!("can't read that folder: {err}"))?;
            let name = e.file_name().to_string_lossy().into_owned();
            if !airhand_proto::files::valid_name(&name) {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(e.path()) else {
                continue;
            };
            // 链接不算（和列表一个口径：显示但不发送），目录接着往下走，别的非普通文件也不算
            if meta.is_symlink() {
                continue;
            }
            if meta.is_dir() {
                if rel.len() >= MAX_WALK_DEPTH {
                    return Err("that folder is too deep".into());
                }
                let mut sub = rel.clone();
                sub.push(name);
                queue.push_back((e.path(), sub));
                continue;
            }
            if !meta.is_file() {
                continue;
            }
            if out.len() >= MAX_WALK_ITEMS {
                return Err("that folder has too many files".into());
            }
            out.push(WalkEntry {
                name,
                size: meta.len(),
                path: e.path().to_string_lossy().into_owned(),
                rel: rel.clone(),
            });
        }
    }
    Ok(out)
}

/// 文件夹名能不能用（Windows 的非法字符；系统会悄悄去掉结尾的空格和点，这里直接拒掉）
fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|'])
        && name.trim_end() == name
        && !name.ends_with('.')
}

/// 浏览本机目录（文件面板的"本机文件"栏）：`path` 为 None 列"此电脑"
#[tauri::command]
pub(crate) async fn local_list(window: tauri::WebviewWindow, path: Option<String>) -> Result<Vec<LocalEntry>, String> {
    if window.label() != crate::CONSOLE {
        return Err("this window cannot browse files".into());
    }
    match path {
        None => Ok(this_pc()),
        Some(p) => {
            let p = PathBuf::from(p);
            if !p.is_absolute() {
                return Err("the path must be absolute".into());
            }
            tauri::async_runtime::spawn_blocking(move || list(&p))
                .await
                .map_err(|e| e.to_string())?
        }
    }
}

/// 走一棵本机目录树（文件面板"本机文件"栏每行的传输图标，传文件夹用）：回里面所有文件的
/// 绝对路径、大小和相对子目录。`path` 是走的那棵根
#[tauri::command]
pub(crate) async fn local_walk(
    window: tauri::WebviewWindow,
    path: String,
) -> Result<Vec<WalkEntry>, String> {
    if window.label() != crate::CONSOLE {
        return Err("this window cannot browse files".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        let p = PathBuf::from(path);
        if !p.is_absolute() {
            return Err("the path must be absolute".into());
        }
        walk(&p)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// 在本机目录里新建文件夹（文件面板的"新建文件夹"按钮）；回新文件夹的完整路径
#[tauri::command]
pub(crate) async fn local_mkdir(window: tauri::WebviewWindow, parent: String, name: String) -> Result<String, String> {
    if window.label() != crate::CONSOLE {
        return Err("this window cannot browse files".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        let parent = PathBuf::from(parent);
        if !parent.is_absolute() {
            return Err("the path must be absolute".into());
        }
        if !valid_name(&name) {
            return Err("that folder name is not allowed".into());
        }
        let target = parent.join(&name);
        fs::create_dir(&target).map_err(|e| format!("can't create that folder: {e}"))?;
        Ok(target.to_string_lossy().into_owned())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// 给本机的一项改名（文件面板"本机文件"栏的悬浮"重命名"）：同一个目录里，新名字
#[tauri::command]
pub(crate) async fn local_rename(window: tauri::WebviewWindow, parent: String, name: String, new_name: String) -> Result<(), String> {
    if window.label() != crate::CONSOLE {
        return Err("this window cannot browse files".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        let parent = PathBuf::from(parent);
        if !parent.is_absolute() {
            return Err("the path must be absolute".into());
        }
        // 源名字也核对：`..` 之类的能借 join 溜出 parent，指到目录外的一项
        if !valid_name(&name) || !valid_name(&new_name) {
            return Err("that name is not allowed".into());
        }
        let from = parent.join(&name);
        let to = parent.join(&new_name);
        if fs::symlink_metadata(&to).is_ok() {
            return Err("something with that name is already there".into());
        }
        fs::rename(&from, &to).map_err(|e| format!("can't rename that item: {e}"))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// 删掉本机的一项（文件面板"本机文件"栏的悬浮"删除"）：目录连里面一起删
#[tauri::command]
pub(crate) async fn local_remove(window: tauri::WebviewWindow, parent: String, name: String) -> Result<(), String> {
    if window.label() != crate::CONSOLE {
        return Err("this window cannot browse files".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        let parent = PathBuf::from(parent);
        if !parent.is_absolute() {
            return Err("the path must be absolute".into());
        }
        // 名字不合规矩就拒掉：`..` 之类的能借 join 溜出 parent，删到目录外去
        if !valid_name(&name) {
            return Err("that name is not allowed".into());
        }
        let target = parent.join(&name);
        let meta = fs::symlink_metadata(&target).map_err(|e| format!("can't delete that item: {e}"))?;
        if meta.is_dir() && !meta.is_symlink() {
            fs::remove_dir_all(&target).map_err(|e| format!("can't delete that folder: {e}"))
        } else {
            fs::remove_file(&target).map_err(|e| format!("can't delete that item: {e}"))
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("airhand-local-browse-{}-{}", name, rand::random::<u64>()))
    }

    #[test]
    fn list_sorts_dirs_first_then_names() {
        let dir = temp("list");
        fs::create_dir_all(dir.join("b_dir")).unwrap();
        fs::create_dir_all(dir.join("a_dir")).unwrap();
        fs::write(dir.join("Zed.txt"), b"x").unwrap();
        fs::write(dir.join("alpha.txt"), b"xx").unwrap();
        let out = list(&dir).unwrap();
        let names: Vec<_> = out.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["a_dir", "b_dir", "alpha.txt", "Zed.txt"]);
        assert_eq!(out[2].kind, "file");
        assert_eq!(out[2].size, Some(2));
        assert!(out[2].mtime.is_some());
        assert_eq!(out[0].path, dir.join("a_dir").to_string_lossy());
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn missing_dir_is_an_error() {
        let err = list(&temp("nope")).unwrap_err();
        assert!(err.starts_with("can't read that folder"));
    }

    /// 传文件夹：一棵树平铺成文件列表，带上相对子目录；链接不算（界面自己会排，这里排好序再比）
    #[test]
    fn walk_flattens_a_tree_with_relative_dirs() {
        let dir = temp("walk");
        fs::create_dir_all(dir.join("b").join("c")).unwrap();
        fs::create_dir_all(dir.join("a")).unwrap();
        fs::write(dir.join("top.txt"), b"12").unwrap();
        fs::write(dir.join("a").join("one.txt"), b"123").unwrap();
        fs::write(dir.join("b").join("two.txt"), b"12345").unwrap();
        fs::write(dir.join("b").join("c").join("three.bin"), b"123456789").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.join("a"), dir.join("link")).unwrap();

        let out = walk(&dir).unwrap();
        let mut got: Vec<(String, String, u64, String)> = out
            .iter()
            .map(|e| (e.rel.join("/"), e.name.clone(), e.size, e.path.clone()))
            .collect();
        got.sort();
        let want = [
            ("", "top.txt", 2u64, dir.join("top.txt")),
            ("a", "one.txt", 3, dir.join("a").join("one.txt")),
            ("b", "two.txt", 5, dir.join("b").join("two.txt")),
            ("b/c", "three.bin", 9, dir.join("b").join("c").join("three.bin")),
        ];
        assert_eq!(
            got,
            want.iter()
                .map(|(rel, name, size, path)| (
                    rel.to_string(),
                    name.to_string(),
                    *size,
                    path.to_string_lossy().into_owned()
                ))
                .collect::<Vec<_>>()
        );
        fs::remove_dir_all(&dir).ok();
    }

    /// Windows 的非法字符（`:` `*` `?` `<` `|` `"`）在 macOS/Linux 上是合法文件名，传文件夹时
    /// 不该被控制端悄悄漏掉——漏了界面还报"传完了"。协议真收不下的那几种（空、`.`、`..`、分隔符）
    /// 文件系统里本来也长不出来，所以这里只核放宽之后该收下的都收下了
    #[cfg(unix)]
    #[test]
    fn walk_keeps_names_the_protocol_accepts() {
        let dir = temp("walk-names");
        fs::create_dir_all(dir.join("d")).unwrap();
        for n in ["a\"b.txt", "a*b.txt", "a:b.txt", "a<b.txt", "a?b.txt", "a|b.txt"] {
            fs::write(dir.join(n), b"1").unwrap();
        }
        fs::write(dir.join("d").join("c:d.txt"), b"12").unwrap();

        let out = walk(&dir).unwrap();
        let mut names: Vec<&str> = out.iter().map(|e| e.name.as_str()).collect();
        names.sort();
        assert_eq!(
            names,
            ["a\"b.txt", "a*b.txt", "a:b.txt", "a<b.txt", "a?b.txt", "a|b.txt", "c:d.txt"]
        );
        let sub = out.iter().find(|e| e.name == "c:d.txt").unwrap();
        assert_eq!(sub.rel, ["d"]);
        fs::remove_dir_all(&dir).ok();
    }

    /// 树太深就不走了（封顶是为了 junction 指回上层之类的圈，和没完没了的树）
    #[test]
    fn walk_refuses_a_tree_that_is_too_deep() {
        let dir = temp("deep");
        let mut deep = dir.clone();
        for i in 0..=MAX_WALK_DEPTH {
            deep = deep.join(format!("d{i}"));
        }
        fs::create_dir_all(&deep).unwrap();
        fs::write(deep.join("x.txt"), b"1").unwrap();
        assert_eq!(walk(&dir).unwrap_err(), "that folder is too deep");
        fs::remove_dir_all(&dir).ok();
    }

    /// 根读不了：和列表一个口径（回英文原话，界面原样显示）
    #[test]
    fn walk_on_a_missing_dir_is_an_error() {
        let err = walk(&temp("nope")).unwrap_err();
        assert!(err.starts_with("can't read that folder"));
    }

    #[test]
    fn folder_names_are_checked() {
        assert!(valid_name("新文件夹"));
        assert!(valid_name("a b"));
        assert!(!valid_name(""));
        assert!(!valid_name("."));
        assert!(!valid_name(".."));
        assert!(!valid_name("a/b"));
        assert!(!valid_name("a\\b"));
        assert!(!valid_name("a:b"));
        assert!(!valid_name("a*"));
        assert!(!valid_name("a "));
        assert!(!valid_name("a."));
    }
}