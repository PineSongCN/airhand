//! 控制端接管本机键盘：低级键盘钩子（`WH_KEYBOARD_LL`）。
//!
//! 为什么需要它：浏览器只在**网页全屏**时才让 `navigator.keyboard.lock()` 把 Win、Alt+Tab 这些系统快捷键
//! 交给网页（见 `client/src/lib/actions.ts`）。窗口模式下它们在本机就被系统处理了，根本到不了网页，
//! 所以不点全屏就发不出去。桌面版在系统这一层拦：远程画面有焦点时（界面调用 [`set`] 打开开关），
//! 钩子把按键吞掉、交给界面，界面再走和网页按键一样的转发路径（`client/src/lib/input.ts`），
//! 本机完全收不到，Win+R、Win+I 不会在本机触发。
//!
//! 几条规定：
//!
//! * 开关关着时一个键都不碰；拦不住 Ctrl+Alt+Del、Win+L（系统的安全注意序列，不经过钩子），
//!   界面的"发送快捷键"菜单照样能用；
//! * 钩子的回调必须很快返回（系统对这类回调有超时限制，超时会直接把钩子摘掉），回调里只看一个原子开关、
//!   把按键投进通道，序列化和发给界面在另一个线程里做；
//! * 前台不是本程序（控制台窗口和它的弹出窗口）时，钩子立刻把开关关上，并把这一下按键放过去：
//!   界面还没收到通知（窗口已经切走）时按键也不会丢；
//! * 长按 Esc 两秒放开本机键盘：万一界面出了问题，不会把用户锁在自己的电脑外；
//! * 开关跟着"哪个画面拿着"走：界面里的每个画面（主窗口的、弹出窗口的）有自己的名字，
//!   晚到的"关上"不会把别的画面刚拿到的开关关掉。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::{AppHandle, Emitter};
use tracing::{info, warn};
use windows::Win32::Foundation::{HINSTANCE, LPARAM, LRESULT, WAIT_TIMEOUT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetForegroundWindow, GetWindowThreadProcessId, HC_ACTION,
    KBDLLHOOKSTRUCT, LLKHF_EXTENDED, LLKHF_INJECTED, MSG, MsgWaitForMultipleObjects, PM_REMOVE,
    PeekMessageW, QS_ALLINPUT, SetWindowsHookExW, WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP,
    WM_SYSKEYDOWN, WM_SYSKEYUP,
};

/// 长按 Esc 这么久就放开本机键盘（见模块说明）
const ESC_HOLD: Duration = Duration::from_secs(2);

/// 钩子的消息循环多久醒一次：看一下窗口是不是还在前台（按键时也会看，这是兜底）
const POLL: Duration = Duration::from_millis(500);

/// 钩子里投递、另一个线程发送：够按一阵子的自动重复，满了就丢（不能阻塞钩子）
const QUEUE: usize = 512;

/// 拿着开关的画面（界面给的名字，见 `client/src/lib/api.ts` 的 `KeyGrab`）
static OWNER: Mutex<Option<String>> = Mutex::new(None);

/// 正在接管本机键盘
static ENABLED: AtomicBool = AtomicBool::new(false);

/// 钩子已经装上（装不上时界面退回"发送快捷键"菜单）
static HOOKED: AtomicBool = AtomicBool::new(false);

/// Esc 按下的时刻（长按放开本机键盘）
static ESC_SINCE: Mutex<Option<Instant>> = Mutex::new(None);

/// 钩子吞掉过按下的键（扫描码 + 是否 E0 扩展），还没松开。
///
/// 松开时只吞自己吞过按下的：接管之前就按着的键（按着 Shift 把指针移进画面、按着 Win 点进来），
/// 钩子没吞它的按下，松开再吞的话本机会以为它一直按着（Ctrl、Alt 卡住，点什么都带修饰键）
static SWALLOWED: Mutex<Vec<(u16, bool)>> = Mutex::new(Vec::new());

static APP: OnceLock<AppHandle> = OnceLock::new();
static TX: OnceLock<SyncSender<Message>> = OnceLock::new();

/// 发给界面的一个按键
#[derive(Clone, Serialize)]
struct KeyEvent {
    /// 拿着开关的那个画面：同一个网页里的好几个画面（主窗口、弹出窗口）只处理自己的
    owner: String,
    code: &'static str,
    down: bool,
}

/// 开关变了（窗口切到后台、长按 Esc、被别的画面拿走）
#[derive(Clone, Serialize)]
struct Changed {
    enabled: bool,
    owner: Option<String>,
}

enum Message {
    Key(KeyEvent),
}

/// 只装一次：程序启动时调用（控制台还没打开也装着，开关关着就什么也不做）
pub fn init(app: AppHandle) {
    if APP.set(app).is_err() {
        return;
    }
    let (tx, rx) = mpsc::sync_channel(QUEUE);
    if TX.set(tx).is_err() {
        return;
    }
    let Some(app) = APP.get().cloned() else {
        return;
    };
    // 送事件的线程：钩子回调里不序列化、不发 IPC
    let _ = std::thread::Builder::new()
        .name("airhand-keygrab-events".into())
        .spawn(move || forward(rx, app));
    if let Err(e) = std::thread::Builder::new()
        .name("airhand-keygrab".into())
        .spawn(run)
    {
        warn!("can't start the keyboard grab: {e}");
    }
}

/// 界面开关本机键盘的接管：`owner` 是画面自己的名字。打开时从别的画面手里拿过来；
/// 关上时只有还拿着开关的那一个才关得掉（晚到的"离开"不会关掉别人刚拿到的开关）
pub fn set(owner: &str, on: bool) -> Result<(), String> {
    if on {
        if !HOOKED.load(Ordering::Acquire) {
            return Err("the keyboard hook is not installed".into());
        }
        *lock(&OWNER) = Some(owner.to_owned());
        *lock(&ESC_SINCE) = None;
        // 接管之前就按着的键：它们的松开还给本机（见 SWALLOWED）
        lock(&SWALLOWED).clear();
        ENABLED.store(true, Ordering::Release);
        emit_changed(true, Some(owner.to_owned()));
        return Ok(());
    }
    let mut current = lock(&OWNER);
    if current.as_deref() != Some(owner) {
        return Ok(());
    }
    current.take();
    drop(current);
    ENABLED.store(false, Ordering::Release);
    *lock(&ESC_SINCE) = None;
    lock(&SWALLOWED).clear();
    emit_changed(false, None);
    Ok(())
}

/// 关上开关，并把按键还给本机（前台换了、长按 Esc、程序退出）
fn release(reason: &str) {
    let owner = lock(&OWNER).take();
    let was = ENABLED.swap(false, Ordering::AcqRel);
    *lock(&ESC_SINCE) = None;
    lock(&SWALLOWED).clear();
    if was || owner.is_some() {
        emit_changed(false, owner);
        info!("the local keyboard works again ({reason})");
    }
}

fn emit_changed(enabled: bool, owner: Option<String>) {
    if let Some(app) = APP.get() {
        let _ = app.emit("keygrab-changed", Changed { enabled, owner });
    }
}

fn lock<T>(m: &'static Mutex<T>) -> MutexGuard<'static, T> {
    // 别的线程 panic 留下的锁也接着用：钩子里不能因为这个 panic
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// 事件的发送线程
fn forward(rx: Receiver<Message>, app: AppHandle) {
    for Message::Key(ev) in rx {
        let _ = app.emit("keygrab-key", ev);
    }
}

/// 装钩子的线程：钩子的回调在它的消息循环里执行
fn run() {
    let module = unsafe { GetModuleHandleW(None) }
        .ok()
        .map(|m| HINSTANCE(m.0));
    let _hook = match unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard), module, 0) } {
        Ok(h) => h,
        Err(e) => {
            warn!("can't grab the local keyboard: {e}");
            return;
        }
    };
    HOOKED.store(true, Ordering::Release);
    info!("the local keyboard can be grabbed for the remote session");
    loop {
        let r = unsafe {
            MsgWaitForMultipleObjects(None, false, POLL.as_millis() as u32, QS_ALLINPUT)
        };
        if r != WAIT_TIMEOUT {
            let mut msg = MSG::default();
            while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                unsafe { DispatchMessageW(&msg) };
            }
        }
        // 窗口切到后台了：界面可能还没来得及通知（见模块说明）
        if ENABLED.load(Ordering::Acquire) && !foreground_is_ours() {
            release("the window is in the background");
        }
    }
}

/// 前台窗口是不是本程序的（控制台和它的弹出窗口都是）
fn foreground_is_ours() -> bool {
    let fg = unsafe { GetForegroundWindow() };
    if fg.is_invalid() {
        return false;
    }
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(fg, Some(&mut pid)) };
    pid != 0 && pid == unsafe { GetCurrentProcessId() }
}

/// 钩子拿到的按键是哪个 `code`（见 `host::input::keymap`）
fn dom_code(k: &KBDLLHOOKSTRUCT) -> Option<&'static str> {
    // Pause 没有可靠的扫描码（E1 前缀），按虚拟键码认
    if k.vkCode == 0x13 {
        return Some("Pause");
    }
    crate::host::code_for(k.scanCode as u16, k.flags.contains(LLKHF_EXTENDED))
}

unsafe extern "system" fn keyboard(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && ENABLED.load(Ordering::Acquire) {
        let k = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        let msg = wparam.0 as u32;
        let down = matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN);
        let up = matches!(msg, WM_KEYUP | WM_SYSKEYUP);
        // 别的程序注入的（屏幕键盘、远程工具）不算本机的人按的
        if (down || up) && !k.flags.contains(LLKHF_INJECTED) {
            // 前台不是我们了：这一下放过去，开关也关上
            if !foreground_is_ours() {
                release("the window is in the background");
                return unsafe { CallNextHookEx(None, code, wparam, lparam) };
            }
            if let Some(name) = dom_code(k) {
                let key = (k.scanCode as u16, k.flags.contains(LLKHF_EXTENDED));
                // 松开时只吞自己按下的：接管之前就按着的键，本机要收到这一下松开（见 SWALLOWED）
                if !down {
                    let ours = {
                        let mut held = lock(&SWALLOWED);
                        match held.iter().position(|x| *x == key) {
                            Some(i) => {
                                held.remove(i);
                                true
                            }
                            None => false,
                        }
                    };
                    if name == "Escape" {
                        *lock(&ESC_SINCE) = None;
                    }
                    if !ours {
                        return unsafe { CallNextHookEx(None, code, wparam, lparam) };
                    }
                }
                // 长按 Esc：放开本机键盘（界面那边也有按 Esc 解除指针锁定的用法，所以等 2 秒）
                if name == "Escape" && down {
                    let held = {
                        let mut since = lock(&ESC_SINCE);
                        since.get_or_insert_with(Instant::now).elapsed()
                    };
                    if held >= ESC_HOLD {
                        release("Esc is held");
                        return unsafe { CallNextHookEx(None, code, wparam, lparam) };
                    }
                }
                if down {
                    let mut swallowed = lock(&SWALLOWED);
                    if !swallowed.contains(&key) {
                        swallowed.push(key);
                    }
                }
                if let Some(owner) = lock(&OWNER).clone() {
                    if let Some(tx) = TX.get() {
                        // 满了就丢：宁可少一个自动重复，也不能卡住钩子
                        let _ = tx.try_send(Message::Key(KeyEvent {
                            owner,
                            code: name,
                            down,
                        }));
                    }
                    return LRESULT(1);
                }
            }
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}
