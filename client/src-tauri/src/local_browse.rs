//! 文件面板的"本机文件"一栏（控制端，见 client/src/components/FilePanel.tsx）：浏览本机目录。
//! 这一栏里选中的文件由控制端发给被控端（发送走会话的上传链路，见 airhand-link）；被控端
//! 那边下载的内容也写到这里正在浏览的目录（见 panel_download）。只读目录、只建文件夹、
//! 改名、删除，不碰文件内容。出错回英文原话（界面原样显示，和 panel_download 一致）。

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