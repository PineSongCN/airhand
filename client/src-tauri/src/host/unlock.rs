//! Windows：检测锁屏（登录界面），远程控制时替控制端解锁。
//!
//! 锁屏、登录界面在安全桌面 `Winlogon` 上（见 [`super::desktop`]），只有 SYSTEM 打得开它：Windows 安装版的
//! 被控端以 SYSTEM 身份运行（见 `crate::winsvc`），能检测、也能注入凭据解锁；直接运行的调试构建打不开安全桌面，
//! 检测不到锁屏，这个模块什么都不做。
//!
//! 会话期间定时看是不是在安全界面上（输入桌面 `Winlogon`），变了告诉控制端
//! （[`airhand_proto::session::HostMsg::Lock`]）。解不解锁、按什么顺序试、凭据本身都由控制端定：
//! 控制端按设备保存着（控制台"我的设备"，只存在控制端那台电脑上），随解锁请求一起发来
//! （[`Request::Unlock`]，端到端加密的会话里传输，见 `airhand_link::host`），被控端只用、不存。
//!
//! * 先按一个中性键越过锁屏刚亮起时的"时间 / 日期"界面，露出凭据输入框；
//! * 密码按字符注入（`KEYEVENTF_UNICODE`，不受键盘布局影响）；PIN 按小键盘数字键注入（很多机器的 PIN 框
//!   只认小键盘），NumLock 关着的话先打开；
//! * 按回车提交，之后轮询输入桌面是不是离开了 `Winlogon`：离开了算成功；超时还在锁屏就是凭据不对，
//!   换下一种凭据再试（顺序由控制端定）；
//! * 全部失败：告诉控制端（[`airhand_proto::session::HostMsg::UnlockResult`]），要不要再试由控制端决定
//!   ——连着输错会触发账户锁定策略，把本机用户也锁在外面，被控端不自己重试。
//!
//! Ctrl+Alt+Del 界面、BitLocker / BIOS 锁不适用（没有凭据输入框可注入）。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use airhand_link::host::{Outbox, UnlockRequest};
use airhand_proto::session::{DisplayInfo, HostMsg, InputEvent, UnlockMethod};
use tracing::{debug, info, warn};

use super::desktop;
use super::input::Injector;

/// 定时看锁屏状态的间隔
pub(super) const POLL: Duration = Duration::from_millis(750);
/// 每种凭据注入后等它生效、屏幕解锁的时长
const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(8);
/// 轮询解锁结果的间隔
const POLL_STEP: Duration = Duration::from_millis(200);
/// 按中性键之后等锁屏露出凭据输入框的时间
const WAKE_DELAY: Duration = Duration::from_millis(600);

/// 这次解锁用的凭据（控制端随请求发来的，只用、不存）
struct UnlockCreds {
    password: Option<String>,
    pin: Option<String>,
}

/// 一个会话的锁屏状态和解锁进度（见模块说明）
#[derive(Debug)]
pub(super) struct UnlockState {
    /// 告诉过控制端的锁屏状态（一样的不再发）。会话开始时发初始状态的地方也要写它（见 `super::session` 的 `send_lock`）
    pub(super) sent: Option<bool>,
    /// 正在试的凭据（在解锁线程上；结果回来前再请求就不重复起线程）
    attempting: Option<UnlockMethod>,
    /// 解锁线程发回来的结果（成功与否、用的哪种凭据）
    rx: Option<mpsc::Receiver<(bool, UnlockMethod)>>,
    /// 会话结束了：解锁线程停下来，不再注入
    cancel: Arc<AtomicBool>,
}

impl UnlockState {
    pub(super) fn new() -> Self {
        Self {
            sent: None,
            attempting: None,
            rx: None,
            cancel: Arc::new(AtomicBool::new(false)),
        }
    }

    /// 会话结束了：解锁线程看到 [`Self::cancel`] 就停（不再往下注入）
    pub(super) fn cancel(&self) {
        self.cancel.store(true, Ordering::Release);
    }

    /// 锁屏状态定时检查（会话的 `Tick::Lock`）：状态变了告诉控制端，解锁线程的结果有就处理掉。
    /// 解不解锁由控制端决定（它有自己的设置和凭据），被控端不自动起解锁
    pub(super) fn poll(&mut self, out: &Outbox) {
        let attempted = self.attempting;
        if let Some((ok, _)) = self.take_result() {
            let method = attempted.unwrap_or(UnlockMethod::Password);
            info!(ok, ?method, "remote unlock finished");
            if let Err(e) = out.send(&HostMsg::UnlockResult { ok, method }) {
                warn!("can't tell the controller the unlock result: {e:#}");
            }
        }
        let locked = desktop::lock_screen();
        if self.sent == Some(locked) {
            return;
        }
        self.sent = Some(locked);
        info!(locked, "the lock state changed");
        // 被控端不猜方式（method 留给旧控制端）：顺序由控制端按它保存的设置定
        if let Err(e) = out.send(&HostMsg::Lock { locked, method: None }) {
            warn!("can't tell the controller the lock state: {e:#}");
        }
    }

    /// 控制端请求解锁（会话的 `Request::Unlock`）：凭据和顺序随消息来（控制端自己存的，端到端加密的
    /// 会话里传来）。没锁屏、正在解锁、没有能用的凭据时不起线程，直接回结果（控制端的"解锁"按钮不能白着等）
    pub(super) fn request(
        &mut self,
        out: &Outbox,
        displays: &[DisplayInfo],
        req: UnlockRequest,
    ) {
        if !desktop::lock_screen() {
            let _ = out.send(&HostMsg::UnlockResult {
                ok: true,
                method: UnlockMethod::Password,
            });
            return;
        }
        if self.attempting.is_some() {
            return; // 正在解锁：等这次的结果
        }
        let has_pw = req.password.as_deref().is_some_and(|p| !p.is_empty());
        let has_pin = req.pin.as_deref().is_some_and(|p| !p.is_empty());
        let order = unlock_order(&req, has_pw, has_pin);
        let password = req.password.filter(|p| !p.is_empty());
        let pin = req.pin.filter(|p| !p.is_empty());
        if order.is_empty() {
            // 控制端没发来能用的凭据：解不了，告诉控制端别白着等
            let _ = out.send(&HostMsg::UnlockResult {
                ok: false,
                method: UnlockMethod::Password,
            });
            return;
        }
        self.start(out, displays, order, UnlockCreds { password, pin });
    }

    /// 起解锁线程（见 [`run`]）。显示器信息只是为了满足注入器的接口（键盘事件用不到坐标）
    fn start(
        &mut self,
        out: &Outbox,
        displays: &[DisplayInfo],
        order: Vec<UnlockMethod>,
        creds: UnlockCreds,
    ) {
        let display = displays.first().cloned().unwrap_or_else(fallback_display);
        let (tx, rx) = mpsc::channel();
        let cancel = self.cancel.clone();
        cancel.store(false, Ordering::Release);
        let first = order.first().copied().unwrap_or(UnlockMethod::Password);
        self.attempting = Some(first);
        let spawned = std::thread::Builder::new()
            .name("airhand-unlock".into())
            .spawn(move || {
                let (ok, used) = run(order, creds, display, &cancel);
                let _ = tx.send((ok, used));
            });
        match spawned {
            Ok(_) => self.rx = Some(rx),
            Err(e) => {
                warn!("can't start the unlock thread: {e}");
                self.attempting = None;
                let _ = out.send(&HostMsg::UnlockResult { ok: false, method: first });
            }
        }
    }

    /// 解锁线程发回的结果（没有就 `None`）
    fn take_result(&mut self) -> Option<(bool, UnlockMethod)> {
        let result = self.rx.as_ref()?.try_recv().ok();
        if result.is_some() {
            self.rx = None;
            self.attempting = None;
        }
        result
    }
}

/// 试凭据的先后：控制端发来的 `order`（只留对应的凭据随消息来了的）；没发就用 `method` 指定的那种；
/// 都没有（或者对应的凭据都没来）是空：解不了
fn unlock_order(req: &UnlockRequest, has_pw: bool, has_pin: bool) -> Vec<UnlockMethod> {
    let usable = |m: UnlockMethod| match m {
        UnlockMethod::Password => has_pw,
        UnlockMethod::Pin => has_pin,
        _ => false,
    };
    let mut order: Vec<UnlockMethod> = req
        .order
        .iter()
        .flatten()
        .copied()
        .filter(|m| m.is_known() && usable(*m))
        .take(2)
        .collect();
    if order.is_empty() {
        if let Some(m) = req.method.filter(|m| m.is_known() && usable(*m)) {
            order.push(m);
        }
    }
    order
}

/// 没有显示器信息时的占位（键盘注入用不到坐标，只满足注入器的接口）
fn fallback_display() -> DisplayInfo {
    DisplayInfo {
        index: 0,
        name: String::new(),
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
        primary: true,
        virtual_display: false,
    }
}

/// 解锁线程的主体：一种一种凭据地试（见模块说明），返回 `(成功与否, 用的哪种凭据)`
fn run(
    order: Vec<UnlockMethod>,
    creds: UnlockCreds,
    display: DisplayInfo,
    cancel: &AtomicBool,
) -> (bool, UnlockMethod) {
    // SendInput 只对调用线程所在的桌面有效：切到输入桌面再注入（锁屏时是 Winlogon，见 super::desktop）
    desktop::follow();
    let mut injector = Injector::new();
    // 唤醒锁屏刚亮起时的"时间 / 日期"界面，露出凭据输入框
    tap(&mut injector, &display, "ControlLeft");
    std::thread::sleep(WAKE_DELAY);
    let first = order.first().copied().unwrap_or(UnlockMethod::Password);
    for method in order {
        if cancel.load(Ordering::Acquire) {
            return (false, method);
        }
        if !desktop::lock_screen() {
            // 本机用户已经解开了
            return (true, method);
        }
        let typed = match method {
            UnlockMethod::Password => match creds.password.as_deref() {
                Some(p) => {
                    injector.handle(&[InputEvent::Text { text: p.to_string() }], &display);
                    true
                }
                None => false,
            },
            UnlockMethod::Pin => match creds.pin.as_deref().filter(|p| !p.is_empty()) {
                Some(pin) => {
                    // 小键盘数字键注入的是物理扫描码：NumLock 关着时 Windows 把数字当成 Home / 方向键
                    if !super::input::numlock_on() {
                        turn_numlock_on(&mut injector, &display);
                    }
                    for c in pin.chars().filter_map(digit_code) {
                        key(&mut injector, &display, c, true);
                        key(&mut injector, &display, c, false);
                    }
                    true
                }
                None => false,
            },
            UnlockMethod::Unknown(_) => false,
        };
        if !typed {
            continue; // 这种凭据没随请求来：换下一种
        }
        // 回车提交
        key(&mut injector, &display, "Enter", true);
        key(&mut injector, &display, "Enter", false);
        debug!(?method, "unlock credentials injected, waiting for the screen");
        let deadline = Instant::now() + ATTEMPT_TIMEOUT;
        loop {
            if cancel.load(Ordering::Acquire) {
                return (false, method);
            }
            if !desktop::lock_screen() {
                return (true, method);
            }
            if Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(POLL_STEP);
        }
        warn!(?method, "unlock credentials did not work");
    }
    injector.release_all();
    (false, first)
}

/// 按一下就松开（中性键，用来唤醒锁屏界面）
fn tap(injector: &mut Injector, display: &DisplayInfo, code: &str) {
    key(injector, display, code, true);
    key(injector, display, code, false);
}

fn key(injector: &mut Injector, display: &DisplayInfo, code: &str, down: bool) {
    injector.handle(
        &[InputEvent::Key {
            code: code.to_string(),
            down,
            caps_lock: None,
        }],
        display,
    );
}

/// PIN 里的一位数字对应的小键盘键（`KeyboardEvent.code`，见 `input::keymap`）
fn digit_code(c: char) -> Option<&'static str> {
    match c {
        '0' => Some("Numpad0"),
        '1' => Some("Numpad1"),
        '2' => Some("Numpad2"),
        '3' => Some("Numpad3"),
        '4' => Some("Numpad4"),
        '5' => Some("Numpad5"),
        '6' => Some("Numpad6"),
        '7' => Some("Numpad7"),
        '8' => Some("Numpad8"),
        '9' => Some("Numpad9"),
        _ => None,
    }
}

/// NumLock 没打开：按一次打开它（已经开着就不动，免得反过来关掉；见 `super::session` 的 `confirmed`）
fn turn_numlock_on(injector: &mut Injector, display: &DisplayInfo) {
    tap(injector, display, "NumLock");
}