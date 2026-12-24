//! 设置页「缓存」：查看和清除本机日志文件（见 client/src/components/CachePage.tsx）。
//!
//! 安全边界：前端只传目录标识（`user`/`system`）和文件名，路径一律由这里用 [`crate::logging::dirs`]
//! 解析出来；文件名必须过 [`crate::logging::is_log_file`] 白名单（`airhand-<角色>[.1|.2].log`），
//! 目录里的其他文件碰都不碰。
//!
//! 删除用 `std::fs::remove_file`：Rust 打开的文件带 share-delete，正在写的日志也能删掉。
//! 删掉只是解除目录项，正在写日志的进程手里还攥着句柄，会继续写那个已删除的文件，
//! 直到轮转或重启才落回新路径——这是 Windows/Unix 的固有行为，前端有提示。

use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::Serialize;

/// 「查看尾部」最多回传多少字节（再大的日志截前面，按行对齐）
const TAIL_BYTES: u64 = 64 * 1024;

/// 一个日志文件（前端原样显示；modified_ms 是 Unix 毫秒，和 local_browse 的口径一致）
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CacheFile {
    pub name: String,
    pub bytes: u64,
    pub modified_ms: i64,
}

/// 一个日志目录：标识、路径、里面的日志文件、总大小
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CacheDir {
    pub id: &'static str,
    pub path: String,
    pub files: Vec<CacheFile>,
    pub bytes: u64,
}

/// 清除结果：删掉的文件名、失败的文件名（失败项带原因，前端原样显示）
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CacheClearReport {
    pub deleted: Vec<String>,
    pub failed: Vec<String>,
}

/// 标识对应的根目录。只认 [`crate::logging::dirs`] 给的，别的标识（含前端伪造的）一律拒。
fn root(id: &str) -> Result<PathBuf, String> {
    crate::logging::dirs()
        .into_iter()
        .find(|(d, _)| *d == id)
        .map(|(_, p)| p)
        .ok_or_else(|| format!("unknown cache dir: {id}"))
}

/// 拼出「根目录 + 白名单文件名」的完整路径。名字不过白名单直接拒，
/// 所以这里拼出来的必然在根目录内，不存在穿越。
fn resolve(id: &str, name: &str) -> Result<PathBuf, String> {
    if !crate::logging::is_log_file(name) {
        return Err(format!("not a log file: {name}"));
    }
    Ok(root(id)?.join(name))
}

/// 列一个目录里的日志文件：按名字排，跳过读不出来的项（没权限、列的当口被删了）；
/// 整个目录读不了当空目录算（有的机器上 system 目录本来就不存在，不算错误）。
fn scan_dir(id: &'static str, dir: &Path) -> CacheDir {
    let mut files: Vec<CacheFile> = Vec::new();
    let mut bytes = 0u64;
    if let Ok(rd) = fs::read_dir(dir) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if !crate::logging::is_log_file(&name) {
                continue;
            }
            let Ok(meta) = e.metadata() else { continue };
            if !meta.is_file() {
                continue;
            }
            let modified_ms = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            let size = meta.len();
            bytes += size;
            files.push(CacheFile {
                name,
                bytes: size,
                modified_ms,
            });
        }
    }
    files.sort_by(|a, b| a.name.cmp(&b.name));
    CacheDir {
        id,
        path: dir.to_string_lossy().into_owned(),
        bytes,
        files,
    }
}

/// 文件尾部：最多 `max_bytes`，从中间截的话对齐到下一行开头（免得半行看着像乱码）。
/// 读不出来当空串算——查看尾部失败不该挡着列表显示。
fn tail_file(path: &Path, max_bytes: u64) -> String {
    let Ok(mut f) = fs::File::open(path) else {
        return String::new();
    };
    let Ok(size) = f.metadata().map(|m| m.len()) else {
        return String::new();
    };
    let start = size.saturating_sub(max_bytes);
    if f.seek(SeekFrom::Start(start)).is_err() {
        return String::new();
    }
    let mut buf = Vec::new();
    if f.read_to_end(&mut buf).is_err() {
        return String::new();
    }
    // 从中间开始读的话，丢掉第一段不完整行
    if start > 0
        && let Some(pos) = buf.iter().position(|b| *b == b'\n')
    {
        buf.drain(..=pos);
    }
    String::from_utf8_lossy(&buf).into_owned()
}

/// 删掉一个目录里的全部日志文件。单个失败不影响其他，失败的带原因回给前端。
fn clear_dir(dir: &Path) -> CacheClearReport {
    let mut report = CacheClearReport {
        deleted: Vec::new(),
        failed: Vec::new(),
    };
    let Ok(rd) = fs::read_dir(dir) else {
        return report;
    };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if !crate::logging::is_log_file(&name) {
            continue;
        }
        match fs::remove_file(e.path()) {
            Ok(()) => report.deleted.push(name),
            Err(err) => report.failed.push(format!("{name}: {err}")),
        }
    }
    report
}

#[tauri::command]
pub(crate) fn cache_logs_list() -> Vec<CacheDir> {
    crate::logging::dirs()
        .into_iter()
        .map(|(id, dir)| scan_dir(id, &dir))
        .collect()
}

#[tauri::command]
pub(crate) fn cache_log_tail(dir: String, name: String) -> Result<String, String> {
    let path = resolve(&dir, &name)?;
    if !path.is_file() {
        return Err(format!("no such file: {name}"));
    }
    Ok(tail_file(&path, TAIL_BYTES))
}

#[tauri::command]
pub(crate) fn cache_logs_clear(dir: String) -> Result<CacheClearReport, String> {
    let root = root(&dir)?;
    if !root.is_dir() {
        // 目录本来就不存在（比如还没起过服务）：没东西可删，不算错
        return Ok(CacheClearReport {
            deleted: Vec::new(),
            failed: Vec::new(),
        });
    }
    Ok(clear_dir(&root))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 尾部截断：超过 max_bytes 时从行中间截起，对齐到下一行开头
    #[test]
    fn tail_cuts_at_line_boundary() {
        let dir = std::env::temp_dir().join(format!("airhand-cache-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("airhand-app.log");
        fs::write(&path, b"line-one\nline-two\nline-three\n").unwrap();
        // 共 29 字节，max=14 → 从第 15 字节（"wo\n…"）截起，对齐到下一行开头
        assert_eq!(tail_file(&path, 14), "line-three\n");
        // 文件比 max 小：全给
        assert_eq!(tail_file(&path, 1024), "line-one\nline-two\nline-three\n");
        fs::remove_dir_all(&dir).ok();
    }

    /// 扫描只认白名单文件名，普通文件、子目录都跳过，大小求和、按名字排
    #[test]
    fn scan_filters_and_sums() {
        let dir = std::env::temp_dir().join(format!("airhand-cache-scan-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::write(dir.join("airhand-app.log"), b"12345").unwrap();
        fs::write(dir.join("airhand-agent.1.log"), b"1234567").unwrap();
        fs::write(dir.join("not-a-log.txt"), b"xxxxxxxxxx").unwrap();
        fs::create_dir(dir.join("sub").join("airhand-cli.log")).ok();
        let scanned = scan_dir("user", &dir);
        let names: Vec<&str> = scanned.files.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["airhand-agent.1.log", "airhand-app.log"]);
        assert_eq!(scanned.bytes, 12);
        // 目录读不了当空目录：传个不存在的路径也不炸
        let missing = scan_dir("user", &dir.join("nope"));
        assert!(missing.files.is_empty() && missing.bytes == 0);
        fs::remove_dir_all(&dir).ok();
    }

    /// resolve：坏标识、非白名单名、带路径的都拒；好名字落在根目录内
    #[test]
    fn resolve_rejects_bad_input() {
        assert!(resolve("nope", "airhand-app.log").is_err());
        assert!(resolve("user", "evil.log").is_err());
        assert!(resolve("user", "..\\airhand-app.log").is_err());
        assert!(resolve("user", "sub/airhand-app.log").is_err());
        let p = resolve("user", "airhand-app.log").unwrap();
        assert!(p.starts_with(root("user").unwrap()));
        assert!(p.file_name().unwrap() == "airhand-app.log");
    }

    /// 清除只删白名单文件，其他文件原样留着
    #[test]
    fn clear_only_removes_log_files() {
        let dir = std::env::temp_dir().join(format!("airhand-cache-clear-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("airhand-app.log"), b"x").unwrap();
        fs::write(dir.join("airhand-app.1.log"), b"x").unwrap();
        fs::write(dir.join("other.txt"), b"x").unwrap();
        let report = clear_dir(&dir);
        assert_eq!(report.deleted.len(), 2);
        assert!(report.failed.is_empty());
        assert!(!dir.join("airhand-app.log").exists());
        assert!(!dir.join("airhand-app.1.log").exists());
        assert!(dir.join("other.txt").exists());
        fs::remove_dir_all(&dir).ok();
    }
}