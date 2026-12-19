//! 文件面板（被控端的文件传输，协议见 `airhand_proto::files` 的"文件面板"）。这里只管：
//!
//! * 授权开关：config.toml 的 `file_transfer`（默认开着，托盘菜单里切换，[`save_allowed`]）。
//!   [`DesktopGate`](crate::host::gate::DesktopGate) 据此决定让不让开面板；本机用户关掉时，
//!   开着的面板在会话里马上撤下（`session::Desktop` 盯着 [`changes`]）；
//! * 可浏览的根（[`roots`]）：快捷访问（用户目录）+ Windows 的全部盘符。

use std::path::PathBuf;
use std::sync::LazyLock;

use tokio::sync::watch;
use tracing::info;

use crate::config;
use crate::status::StatusHub;

/// 允许文件传输：启动时按 config.toml 的 `file_transfer`，托盘菜单里切换的马上生效（[`set_allowed`]）
static ALLOWED: LazyLock<watch::Sender<bool>> =
    LazyLock::new(|| watch::Sender::new(config::settings().file_transfer));

/// 授权开关的变化（`session::Desktop` 盯着它：关掉时撤下开着的面板）
pub fn changes() -> watch::Receiver<bool> {
    ALLOWED.subscribe()
}

/// 现在允不允许文件传输（[`crate::host::gate::DesktopGate`] 据此决定开不开文件面板）
pub fn allowed() -> bool {
    *ALLOWED.borrow()
}

/// 被控端是不是 Windows 安装版里 SYSTEM 的服务（托盘在登录用户的会话里，见 [`crate::winsvc`]）
#[cfg(windows)]
pub fn agent_mode() -> bool {
    crate::winsvc::is_agent()
}

#[cfg(not(windows))]
pub fn agent_mode() -> bool {
    false
}

/// 现在提不提供文件面板：开关开着，且不是 SYSTEM 的服务。服务里被控端是 SYSTEM，浏览、上传会以
/// SYSTEM 的权限碰到登录的用户读不了的文件（交给登录用户的进程做以后再说，见 [`crate::winsvc::clip`]）
pub fn offered() -> bool {
    allowed() && !agent_mode()
}

/// 允许 / 不允许文件传输（保存进 config.toml 的是调用的一方，见 [`save_allowed`]）
pub fn set_allowed(on: bool) {
    ALLOWED.send_replace(on);
}

/// 托盘菜单里切换"允许文件传输"：写进 config.toml，马上生效，托盘里跟着变。
/// 写不进去就不改（不然重新启动之后又变回去，和菜单里看到的不一样）。要写文件：不在主线程、异步任务里调用
pub(crate) fn save_allowed(hub: &StatusHub, on: bool) {
    match config::save_file_transfer(on) {
        Ok(()) => {
            set_allowed(on);
            info!(on, "file transfer: changed");
        }
        Err(e) => tracing::warn!("can't change whether file transfer is allowed: {e:#}"),
    }
    let on = allowed();
    hub.send_modify(|s| s.host.file_transfer = Some(on));
}

/// 文件面板可浏览的根：快捷访问（用户目录，各平台同名）+ Windows 的全部盘符。
/// 不在的、不是目录的、重名的由 [`LocalFs::panel`](airhand_link::files::LocalFs::panel) 筛掉
pub fn roots() -> Vec<(PathBuf, String)> {
    let mut roots: Vec<(PathBuf, String)> = Vec::new();
    if let Some(home) = dirs::home_dir() {
        roots.push((home, "~".to_string()));
    }
    for (name, dir) in [
        ("Desktop", dirs::desktop_dir()),
        ("Documents", dirs::document_dir()),
        ("Downloads", dirs::download_dir()),
        ("Pictures", dirs::picture_dir()),
    ] {
        if let Some(dir) = dir {
            roots.push((dir, name.to_string()));
        }
    }
    #[cfg(windows)]
    for letter in b'A'..=b'Z' {
        let letter = letter as char;
        let path = PathBuf::from(format!("{letter}:\\"));
        // 没有软驱、空光驱这类打不开的盘：列不出来就不列
        if std::fs::metadata(&path).is_ok() {
            roots.push((path, format!("{letter}:")));
        }
    }
    roots
}