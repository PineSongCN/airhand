//! 文件面板的下载写盘（控制端的文件面板，见 client/src/components/FilePanel.tsx）：
//! 前端从被控端一块一块取文件内容（`remoteRead`，见 files.ts），在内存里拼完整了才交到这里写。
//! Tauri 的一条 IPC 命令只带得动一种载荷（要么原始字节、要么 JSON，见 Tauri 的
//! process-ipc-message-fn.js），所以信封里连目标路径一起带：
//!
//! ```text
//! [u32 LE 路径长度][路径 UTF-8][u8 标志][文件内容]
//! ```
//!
//! 标志的最低位是"覆盖"：为 0 而那里已经有文件时回 `exists`，前端问用户跳过还是覆盖。
//! 单个文件最多 1 GiB（和 files.ts 内存拼合的上限一致），超出的前端不会发过来。
//! 出错回英文原话（和 [`airhand_link::Problem`] 的 detail 一样，界面原样显示）。

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use tauri::ipc::{InvokeBody, Request};

/// 单个文件最多这么多字节（files.ts 的 MAX_IN_MEMORY）
const MAX_BYTES: usize = 1 << 30;
/// 路径最长这么多字节（Windows 上限 32767，留一倍余量）
const MAX_PATH: usize = 4096;
/// 信封里标志的最低位：覆盖
const FLAG_OVERWRITE: u8 = 1;

/// 拆信封：目标路径、要不要覆盖、内容
fn parse(envelope: &[u8]) -> Result<(PathBuf, bool, &[u8]), String> {
    let Some(len) = envelope.first_chunk::<4>() else {
        return Err("the payload is too short".into());
    };
    let len = u32::from_le_bytes(*len) as usize;
    if len == 0 || len > MAX_PATH || envelope.len() < 5 + len {
        return Err("the payload is too short".into());
    }
    let path = PathBuf::from(
        std::str::from_utf8(&envelope[4..4 + len])
            .map_err(|_| "the path is not valid text")?,
    );
    if !path.is_absolute() {
        return Err("the destination must be an absolute path".into());
    }
    let overwrite = envelope[4 + len] & FLAG_OVERWRITE != 0;
    let data = &envelope[5 + len..];
    if data.len() > MAX_BYTES {
        return Err("that file is too large".into());
    }
    Ok((path, overwrite, data))
}

fn save(path: &Path, data: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("can't create the folder: {e}"))?;
    }
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)
        .map_err(|e| format!("can't write that file: {e}"))?;
    file.write_all(data)
        .map_err(|e| format!("can't write that file: {e}"))?;
    Ok(())
}

/// 写一个下载的文件（目标路径是用户在系统对话框里选的，只有控制台窗口调它）
#[tauri::command]
pub(crate) async fn panel_download_save(window: tauri::WebviewWindow, request: Request<'_>) -> Result<(), String> {
    if window.label() != crate::CONSOLE {
        return Err("this window cannot save files".into());
    }
    let InvokeBody::Raw(envelope) = request.body() else {
        return Err("the payload is not a file".into());
    };
    let (path, overwrite, data) = parse(envelope)?;
    // 不覆盖时重名就停下（前端问用户）；符号链接也算重名
    if !overwrite && fs::symlink_metadata(&path).is_ok() {
        return Err("exists".into());
    }
    let data = data.to_vec();
    tauri::async_runtime::spawn_blocking(move || save(&path, &data))
        .await
        .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn envelope(path: &Path, overwrite: bool, data: &[u8]) -> Vec<u8> {
        let bytes = path.to_str().unwrap().as_bytes();
        let mut out = Vec::with_capacity(5 + bytes.len() + data.len());
        out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(bytes);
        out.push(if overwrite { FLAG_OVERWRITE } else { 0 });
        out.extend_from_slice(data);
        out
    }

    fn temp(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("airhand-panel-download-{}-{}", name, rand::random::<u64>()))
    }

    #[test]
    fn envelope_round_trip() {
        let dir = temp("dir");
        let path = dir.join("sub").join("文件.txt");
        let env = envelope(&path, false, b"hello");
        let (parsed, overwrite, data) = parse(&env).unwrap();
        assert_eq!(parsed, path);
        assert!(!overwrite);
        assert_eq!(data, b"hello");
        save(&parsed, data).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"hello");
        assert!(parsed.is_absolute());
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn overwrite_flag() {
        let dir = temp("overwrite");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.txt");
        fs::write(&path, b"old").unwrap();
        // 不覆盖：重名停下
        let (parsed, overwrite, _) = parse(&envelope(&path, false, b"new")).unwrap();
        assert!(!overwrite);
        assert!(!overwrite && fs::symlink_metadata(&parsed).is_ok());
        // 覆盖：换掉
        let env = envelope(&path, true, b"new");
        let (parsed, overwrite, data) = parse(&env).unwrap();
        assert!(overwrite);
        save(&parsed, data).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn malformed_envelopes_are_rejected() {
        assert!(parse(&[]).is_err());
        assert!(parse(&[1, 0, 0, 0]).is_err()); // 声明了路径但没有内容
        // 路径不是合法的 UTF-8
        let mut env = vec![2, 0, 0, 0, 0xff, 0xfe, 0];
        env.extend_from_slice(b"x");
        assert!(parse(&env).is_err());
        // 相对路径
        let env = envelope(Path::new("relative.txt"), false, b"x");
        assert!(parse(&env).is_err());
    }

    #[test]
    fn boundary_envelopes() {
        // 路径长度声明超过上限
        let mut env = Vec::new();
        env.extend_from_slice(&((MAX_PATH as u32) + 1).to_le_bytes());
        assert!(parse(&env).is_err());
        // 内容可以为空（0 字节的文件）
        let dir = temp("empty");
        let path = dir.join("e.txt");
        let env = envelope(&path, false, b"");
        let (parsed, _, data) = parse(&env).unwrap();
        assert!(data.is_empty());
        save(&parsed, data).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().len(), 0);
        fs::remove_dir_all(&dir).ok();
    }
}