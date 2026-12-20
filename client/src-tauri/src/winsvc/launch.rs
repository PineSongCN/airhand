//! 被控端（SYSTEM）发现托盘没连着：在控制台会话里以登录用户的身份把它拉起来。
//! 托盘和登录时自动启动的入口是同一个程序（`airhand.exe --background`，见 [`super::set_run_key`]）：
//! 单实例互斥防重复（见 `crate::single_instance`），起来后自己的重连循环会连上文件面板和剪贴板
//! 两条管道（见 [`super::panel`]、[`super::clip`]），被控端不用等它。
//!
//! 没有人登录（停在登录界面）时拿不到用户令牌，起不了托盘，文件传输照旧拒绝（由调用的一方拒绝）。

use std::sync::Mutex;
use std::time::{Duration, Instant};

use tracing::{info, warn};

/// 两次拉起之间至少隔这么久：托盘起来要几秒，这段时间里重复的请求等它连上就行
const SPAWN_GAP: Duration = Duration::from_secs(10);
/// 拉起后等托盘连上最多这么久（托盘起来后一秒内就会连，剩下的是进程启动的时间）
const WAIT: Duration = Duration::from_secs(10);
/// 等的时候多久看一次
const POLL: Duration = Duration::from_millis(250);

/// 最近一次拉起请求：什么时候拉的、拉成功了没有（失败的话 [`ensure_tray`] 不再白等）
static LAST_SPAWN: Mutex<Option<(Instant, bool)>> = Mutex::new(None);

/// 拉起请求的结果
enum Spawn {
    /// 这一次拉起了
    Now,
    /// 前不久刚拉过（见 [`SPAWN_GAP`]），不再拉
    Recent,
    /// 没有人登录，起不了
    NoUser,
    /// 拉起失败（原因已经警告过）
    Failed,
}

/// 在控制台会话里以登录用户的身份拉起托盘。快（进程建好就返回）：托盘起来后自己连管道。
/// 限流：刚拉过就不再拉
fn spawn_tray() -> Spawn {
    let token = match crate::host::user_process::user_token() {
        Ok(t) => t,
        Err(e) => {
            info!("nobody is logged in, can't start the tray: {e}");
            return Spawn::NoUser;
        }
    };
    let attempt = Instant::now();
    {
        let mut last = LAST_SPAWN.lock().unwrap();
        if last.is_some_and(|(t, _)| t.elapsed() < SPAWN_GAP) {
            return Spawn::Recent;
        }
        // 先记"拉了、还没成"：拉起失败后限流窗口内谁也别再白等（见 [`ensure_tray`]）
        *last = Some((attempt, false));
    }
    match crate::host::user_process::launch(&token, crate::BACKGROUND_ARG) {
        Ok(_child) => {
            info!("started the tray in the console session");
            if let Some(slot) = LAST_SPAWN.lock().unwrap().as_mut() {
                slot.1 = true;
            }
            Spawn::Now
        }
        Err(e) => {
            warn!("can't start the tray: {e:#}");
            Spawn::Failed
        }
    }
}

/// 拉起托盘、不等它连上（给同步的入口用，见 [`super::clip::place`]）：限流、快
pub fn launch_tray() {
    spawn_tray();
}

/// 托盘没连着（文件面板、剪贴板文件的请求刚到）：拉起它，再等它连上。
/// 返回托盘在时限内连上没有；没有人登录时不等（起不了）
pub async fn ensure_tray(connected: impl Fn() -> bool) -> bool {
    if connected() {
        return true;
    }
    match spawn_tray() {
        Spawn::NoUser | Spawn::Failed => return false,
        Spawn::Now => {}
        Spawn::Recent => {
            // 限流窗口内刚拉过：那次拉成了就等它连上；那次失败了就没人会来，别白等
            if !LAST_SPAWN.lock().unwrap().is_some_and(|(_, ok)| ok) {
                return false;
            }
        }
    }
    let deadline = Instant::now() + WAIT;
    loop {
        tokio::time::sleep(POLL).await;
        if connected() {
            return true;
        }
        if Instant::now() >= deadline {
            info!("the tray didn't connect in time");
            return false;
        }
    }
}
