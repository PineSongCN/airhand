//! 虚拟显示器（Windows）：被控端的显示器关了电源也能远程控制；防窥模式。macOS 上补屏（合上盖子、
//! 没接显示器时，见 [`mac`]），防窥模式不用虚拟显示器（见 [`curtain`]），状态和 Windows 一样在这里管。
//!
//! # 显示器关了电源
//!
//! 很多显示器（尤其是 DP 接口的）关了电源，线上的热插拔信号也就断了，Windows 把它从桌面上移走。一个显示器都不剩时
//! 没有桌面可以采集，控制端看到的是"没有显示器"、"屏幕采集失败"。有会话、本机却没有显示器在桌面上时，这里启用一块
//! 虚拟显示器补上（"补屏"）；显示器回来了就停用它。会话开始时没有显示器的话，会话等它出来再开始
//! （见 `host::session`）。
//!
//! # 无线扩展屏
//!
//! 保留本机显示器和键鼠。申请的会话共用一块独立的虚拟显示器，只有这些会话自动切过去。最后一个使用者
//! 关闭或断开就回到正常的补屏策略（不为扩展屏等重连）。防窥优先，打开时取消所有扩展请求；
//! Windows 隐私屏保例外，不改显示拓扑，要求先断开扩展屏。
//!
//! # 防窥模式
//!
//! Windows 10 2004 起默认用隐私屏保（[`saver`]）：在原桌面上盖住每个显示器，不动显示设置。
//! 也可以选物理屏幕隔离（旧系统默认）：只留虚拟显示器，本机显示器没有信号，连 UAC、锁屏和指针也看不到。
//! 两者默认都挡住本机键鼠（[`block`]）。仅屏保可选 USB HID 优先，此时本机键鼠也能操作，单独报告 `ScreenOnly`。
//! macOS 上控制端看到、操作的还是本机的显示器，本机的显示器
//! 调黑、盖上采集时去掉的黑窗口，挡住本机的键盘鼠标（见 [`curtain`]）。
//!
//! * 整台被控端一份：哪个控制端打开的都一样，哪一个都能关；
//! * 手动模式在确认握手后接受控制端按设备发来的防窥请求；
//! * 被控端自动开启只在每一轮普通远程桌面的第一个会话确认握手时尝试。之后加入、断线重连的会话
//!   接着持有已经打开的防窥；本轮手动关过、打开失败，都不会擅自再开。自动开启不抢占扩展屏；
//! * 打开它的控制端都走了：接着开着，远程控制结束了才关掉（[`release_privacy`]，见 `host::ending`）——
//!   控制端断开了马上关（一个会话都不剩的话先锁屏），断线了等它重连一会儿（重连时在介绍里带着它，接着开着，
//!   本机屏幕不会在重连的间隙里露出来）。控制端断线之后本机有人按键、点鼠标（或者按了之后不久控制端
//!   断线了：手机上划掉了应用）就不等它重连，马上锁屏、关掉防窥（[`block`]、[`curtain`] 告诉 `host::ending`）。
//!   本机的人想结束还连着的控制端开的防窥：断开网络，过一会儿会话断了，再按一下键（锁着屏）；或者重启电脑；
//! * 关掉时停用虚拟显示器，按 Windows 记着的设置恢复本机的显示器（隔离布局不存进 Windows 的显示设置数据库，
//!   见 [`topology`]）。进程意外退出、断电重启之后，下次启动时恢复（[`recover`]）。macOS 上进程退出时系统自己
//!   恢复（gamma 表、窗口、事件监听都是这个进程的）；
//! * 被控端的 `config.toml` 里 `privacy_mode = false` 时不允许（[`PrivacyState::NotAllowed`]）。
//!
//! # 驱动
//!
//! 用的是 MttVDD（Virtual Display Driver），随安装包带着，为所有用户安装时问用户要不要装（见 [`device`]）。
//! 没装、或者 Airhand 不是为所有用户安装的（没有权限启用、停用设备）时不能补屏、扩展或隔离，仍可选隐私屏保。
//! macOS 用系统自带的（私有的）`CGVirtualDisplay`，不用装什么；macOS 的防窥
//! 要"辅助功能"权限（挡住本机的键盘鼠标），没有时是 [`PrivacyState::Unavailable`]。Linux 没有防窥（不发防窥的
//! 状态，控制端不显示这个开关）。
//!
//! 别的地方用的是 [`join`] 得到的 [`Lease`]：每个会话一个，会话结束时丢掉。

#[cfg(windows)]
mod block;
#[cfg(windows)]
mod controls;
#[cfg(windows)]
pub(crate) use block::blocking_input;
#[cfg(target_os = "macos")]
mod curtain;
#[cfg(windows)]
pub(crate) mod device;
#[cfg(windows)]
pub(crate) mod gpu;
mod layout;
#[cfg(target_os = "macos")]
mod mac;
pub(super) use layout::ExtensionLayout;
#[cfg(windows)]
mod manager;
#[cfg_attr(not(windows), allow(dead_code))]
mod plan;
#[cfg(windows)]
pub(crate) mod saver;
#[cfg(any(windows, target_os = "macos"))]
pub(crate) mod settings;
#[cfg(windows)]
mod topology;

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Condvar, LazyLock, Mutex};
use std::time::{Duration, Instant};

use airhand_proto::handshake::{ExtensionPosition, ExtensionResolution};
use airhand_proto::session::{ExtensionState, PrivacyState, VirtualDisplayAction};
use tokio::sync::watch;

use crate::config::PrivacyPolicy;
use crate::host::ending;
#[cfg(windows)]
use plan::Capture;

/// 这个平台有防窥模式（告诉控制端它的状态，控制端才显示这个开关）
const HAS_PRIVACY: bool = cfg!(any(windows, target_os = "macos"));

/// 打开防窥的控制端都走了之后，防窥最多再开这么久。平时不到这么久就关了（[`release_privacy`]），这是兜底：
/// 万一没人叫它，本机的显示器也不会一直黑着、键盘鼠标一直不能用
const PRIVACY_HOLD_MAX: Duration = Duration::from_secs(90);
/// 最后一个会话结束之后，补屏的虚拟显示器再留这么久（等断线重连）
#[cfg(any(windows, target_os = "macos"))]
const SESSION_LINGER: Duration = Duration::from_secs(30);
/// 会话开始时没有显示器：最多等虚拟显示器这么久
pub const APPEAR_WAIT: Duration = Duration::from_secs(15);
/// 一台被控端最多能同时有几块虚拟显示器：驱动 settings 里 `<count>` 的上限，也是控制端能手动多开的上限
pub const MAX_VIRTUAL: u8 = 4;
/// 会话启动时每 300ms、之后每 2s 列一次屏。一次空列表可能只是切换显示模式；
/// 会话不再报告时也不能一直拿旧的空列表重启设备。
#[cfg(windows)]
const EMPTY_SETTLE: Duration = Duration::from_secs(1);
#[cfg(windows)]
const REPORT_EXPIRY: Duration = Duration::from_secs(5);

/// 像素尺寸和刷新率。逐屏 DPI 由管理线程在模式切换后单独处理。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mode {
    pub width: u32,
    pub height: u32,
    pub hz: u32,
}

impl Default for Mode {
    fn default() -> Self {
        Self {
            width: 1920,
            height: 1080,
            hz: 60,
        }
    }
}

/// 防窥模式现在怎么样（整台被控端一份，发给每个控制端：`HostMsg::Privacy`）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Privacy {
    pub state: PrivacyState,
    pub detail: Option<String>,
    /// 这次防窥用的是不是「隐私屏保」（非 Windows 恒 false）：屏保盖着桌面期间管理线程
    /// 不跑 VDD 计划，控制端的加屏命令不会被兑现，控制端据此禁用加屏按钮
    pub saver: bool,
}

struct Hub {
    wants: Mutex<Wanted>,
    /// 叫醒管理线程（[`Wanted::poked`]）、等它退出
    wake: Condvar,
    privacy: watch::Sender<Privacy>,
    /// 改过显示设置、启用停用过虚拟显示器就加一：会话据此马上重新列出显示器
    displays: watch::Sender<u64>,
    /// 异步加 / 关虚拟显示器失败的原因：同步校验失败由会话直接回传，异步的走这里告诉控制端。
    /// 带发起会话的 id（能定位到具体那次加 / 关屏请求时），只转给那个会话；拓扑维护失败或
    /// 队列里没有对应请求时为 None，广播给所有可交互会话。
    /// 只留最近一条：两次失败挨得太近时前一条会被覆盖掉送不到（前端有本地超时兜底）
    failure: watch::Sender<Option<(Option<u64>, VirtualDisplayAction, String)>>,
}

/// 各会话枚举的是同一个桌面，只保留最近的报告。报告者退出、停止报告或看到本机屏就不再干预补屏。
#[cfg(windows)]
struct CaptureReport {
    session_id: u64,
    capture: Capture,
    since: Instant,
    last: Instant,
}

#[derive(Default)]
struct Wanted {
    #[cfg(windows)]
    controls: controls::Controls,
    /// 有哪些会话
    sessions: HashSet<u64>,
    #[cfg(windows)]
    report: Option<CaptureReport>,
    /// 要用扩展屏的会话。失败的只记着状态，不再占着屏
    extensions: HashMap<u64, Extension>,
    /// 控制端手动要的虚拟显示器（每个会话几块；会话结束就还回去）。与 extend 真叠加：独立桌面里也能有这几块
    extras: HashMap<u64, u8>,
    /// 还没得到结果的加屏请求（按发出顺序）：补屏失败时把最近一次还回去（见 [`Wanted::rollback_add`]），
    /// 接够块数就整队作废（见 [`Wanted::reconcile_pending`]）。
    /// 用队列而不是一个槽：控制端可能连着点两次，失败时两次都得还，不能只还一次。
    pending_add: VecDeque<u64>,
    /// 还没得到结果的关屏请求（按发出顺序）：关屏失败的通知只转给最近发起的那次会话
    /// （见 [`report_failure`]），接够块数就整队作废（见 [`Wanted::reconcile_pending`]）。
    #[cfg_attr(not(windows), allow(dead_code))]
    pending_remove: VecDeque<u64>,
    /// 第一个使用者决定布局，后来者只需尺寸相同。旧桌面开关不指定布局。
    extension_layout: Option<ExtensionLayout>,
    /// 只在建屏、转向、主动移动时排一次，不覆盖用户随后在系统设置中的微调。
    placement_pending: bool,
    /// 本机的连接策略，与当前是否正在防窥分开。
    policy: PrivacyPolicy,
    /// 打开了防窥的会话
    holders: HashSet<u64>,
    /// 打开防窥的会话都结束了：接着开着，直到 [`release_privacy`]（最多到这个时刻，见模块说明）
    linger: Option<Instant>,
    /// 最后一个会话结束的时刻
    idle_since: Option<Instant>,
    /// 被控端在运行、开着"不自动睡眠"（macOS）：没有会话也预备着虚拟显示器（见 `set_ready`）
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    ready: bool,
    /// 开盖时已确认只有内建屏和预备镜像：记录熄屏状态，供合盖通知取走一次（#102）。
    #[cfg(any(target_os = "macos", test))]
    standby_asleep: Option<bool>,
    /// 上次没能打开防窥的原因（再打开、关掉时清掉）
    failed: Option<String>,
    /// 防窥开着（已经隔离或盖住了，由管理线程设置）
    on: bool,
    /// 能用虚拟显示器（每个会话加入时重新看一次：可能刚装上驱动）
    usable: bool,
    /// Windows 设置里选了隐私屏保，下次打开防窥时生效。
    #[cfg(windows)]
    saver: bool,
    /// 仅屏保：被控端明确允许 USB HID 可用时放开本机键鼠。
    #[cfg(windows)]
    saver_usb: bool,
    /// 当前屏保实际放开了本机键鼠，不能对控制端报告已拦截。
    #[cfg(windows)]
    screen_only: bool,
    /// macOS：有"辅助功能"权限。
    #[cfg(not(windows))]
    curtain: bool,
    /// Windows：这次防窥用屏保（多会话、等待重连期间不换方式）。
    #[cfg(windows)]
    active_saver: bool,
    /// 有事了，管理线程马上看一眼
    poked: bool,
    /// 管理线程在运行
    running: bool,
    /// 进程要退出了：管理线程恢复原样之后结束
    stopping: bool,
}

#[derive(Debug, Clone, Copy)]
enum Extension {
    Starting(Instant),
    On,
    Failed,
}

impl Wanted {
    fn privacy(&self, now: Instant) -> bool {
        !self.holders.is_empty() || self.linger.is_some_and(|t| now < t)
    }

    #[cfg(any(windows, target_os = "macos"))]
    fn set_policy(&mut self, policy: PrivacyPolicy) {
        self.policy = policy;
        // 手动和自动之间切换不改变本次开关。禁止则马上撤销，包括等待重连的防窥。
        if policy == PrivacyPolicy::Disabled {
            self.holders.clear();
            self.linger = None;
            self.failed = None;
        }
    }

    /// `requested` 是控制端握手里带的设备偏好或重连状态，不是用户刚刚操作了开关。
    fn start_privacy(&mut self, id: u64, first: bool, requested: bool, now: Instant) {
        if first {
            self.failed = None;
        }
        let want = match self.policy {
            PrivacyPolicy::Disabled => false,
            PrivacyPolicy::Manual => requested,
            // 这一轮的实际状态优先于重连时可能过期的开关。
            PrivacyPolicy::Automatic => first || self.privacy(now),
        };
        if !want {
            return;
        }
        if self.extending() {
            self.failed = Some("a wireless display is in use; disconnect it first".into());
            return;
        }
        if !self.privacy_possible(now) {
            self.failed = Some("the selected privacy method is unavailable".into());
            return;
        }
        self.set_privacy(id, true, now);
    }

    fn set_privacy(&mut self, id: u64, on: bool, now: Instant) {
        if self.policy == PrivacyPolicy::Disabled
            || !self.sessions.contains(&id)
            || (on && !self.privacy_possible(now))
        {
            return;
        }
        #[cfg(windows)]
        if on {
            self.active_saver = self.use_saver(now);
            if self.active_saver && self.extending() {
                self.failed =
                    Some("disconnect the wireless display before using the privacy screen".into());
                return;
            }
        }
        self.failed = None;
        self.linger = None;
        if on {
            self.extensions.clear();
            self.holders.insert(id);
        } else {
            self.holders.clear();
        }
        tracing::info!(session_id = id, on, "privacy mode requested");
    }

    fn leave(&mut self, id: u64, now: Instant) {
        self.sessions.remove(&id);
        #[cfg(windows)]
        if self.controls.desktops.remove(&id) {
            displays_changed();
        }
        #[cfg(windows)]
        if self.report.as_ref().is_some_and(|r| r.session_id == id) {
            self.report = None;
        }
        self.extensions.remove(&id);
        if self.holders.remove(&id) && self.holders.is_empty() {
            // 等 host::ending 先锁屏，或者给断线的控制端重连的时间。
            self.linger = Some(now + PRIVACY_HOLD_MAX);
        }
        if self.sessions.is_empty() {
            self.idle_since = Some(now);
        }
    }

    fn set_usable(&mut self, usable: bool) {
        self.usable = usable;
        #[cfg(windows)]
        if !usable && !self.active_saver {
            // 隔离中途驱动被移除：不能让已经失效的请求一直占着防窥开关。屏保不依赖它。
            self.holders.clear();
            self.linger = None;
            self.on = false;
        }
    }

    fn extending(&self) -> bool {
        self.extensions
            .values()
            .any(|s| !matches!(s, Extension::Failed))
    }

    fn extension_shared(&self, id: u64) -> bool {
        self.extensions
            .iter()
            .any(|(&other, s)| other != id && !matches!(s, Extension::Failed))
    }

    /// 检查和变更在同一把锁里。不能挤掉刚加入的使用者，也不能用重复请求推迟建屏超时。
    fn adjust_extension(
        &mut self,
        id: u64,
        adjust: impl FnOnce(&mut ExtensionLayout),
        now: Instant,
    ) -> Option<ExtensionResolution> {
        let mut layout = self.extension_layout?;
        if !matches!(self.extensions.get(&id), Some(Extension::On))
            || self.extension_shared(id)
            || !self.usable
            || !self.running
            || self.stopping
            || self.privacy(now)
            || self.on
        {
            return None;
        }
        adjust(&mut layout);
        if self.extension_layout == Some(layout) {
            return None;
        }
        self.extension_layout = Some(layout);
        self.placement_pending = true;
        self.extensions.insert(id, Extension::Starting(now));
        Some(layout.size)
    }

    fn orient_extension(
        &mut self,
        id: u64,
        landscape: bool,
        now: Instant,
    ) -> Option<ExtensionResolution> {
        self.adjust_extension(
            id,
            |layout| {
                let size = &mut layout.size;
                if (size.width > size.height) != landscape {
                    std::mem::swap(&mut size.width, &mut size.height);
                }
            },
            now,
        )
    }

    fn position_extension(&mut self, id: u64, position: ExtensionPosition, now: Instant) -> bool {
        self.adjust_extension(id, |layout| layout.position = position, now)
            .is_some()
    }

    #[cfg(any(windows, target_os = "macos", test))]
    fn placed(&mut self, layout: ExtensionLayout) {
        if self.extension_layout == Some(layout) && self.placement_pending {
            self.placement_pending = false;
            displays_changed();
        }
    }

    fn set_extension(&mut self, id: u64, on: bool, layout: Option<ExtensionLayout>, now: Instant) {
        if !on {
            self.extensions.remove(&id);
            return;
        }
        if !self.sessions.contains(&id)
            || !self.usable
            || !self.running
            || self.privacy(now)
            || self.on
        {
            return;
        }
        // 重复的打开请求不能推迟超时
        if matches!(self.extensions.get(&id), None | Some(Extension::Failed)) {
            // 已经在用的屏不能改大小，否则会打断别的会话。旧控制端仍可加入任意尺寸。
            if !self.extending() {
                self.extension_layout = layout;
                self.placement_pending = layout.is_some();
                #[cfg(windows)]
                {
                    self.controls.extension_scale = 0;
                }
            } else if let Some(layout) = layout
                && self.extension_layout.map(|l| l.size) != Some(layout.size)
            {
                self.extensions.insert(id, Extension::Failed);
                return;
            }
            self.extensions.insert(id, Extension::Starting(now));
        }
    }

    /// 设备启用并不等于有第二块屏：采集列表里确认有独立的虚拟显示器才算成功。插拔时可能短暂消失。
    fn extension(&mut self, id: u64, ready: bool, now: Instant) -> ExtensionState {
        if !self.usable || !self.running {
            self.extensions.remove(&id);
            return ExtensionState::Unavailable;
        }
        if self.privacy(now) || self.on {
            return ExtensionState::Privacy;
        }
        let Some(state) = self.extensions.get_mut(&id) else {
            return ExtensionState::Off;
        };
        match *state {
            Extension::Failed => ExtensionState::Failed,
            _ if ready && !self.placement_pending => {
                *state = Extension::On;
                ExtensionState::On
            }
            Extension::Starting(start) if now.duration_since(start) >= APPEAR_WAIT => {
                tracing::warn!(session_id = id, "no independent virtual display appeared");
                *state = Extension::Failed;
                self.poke();
                ExtensionState::Failed
            }
            _ => {
                if matches!(state, Extension::On) {
                    *state = Extension::Starting(now);
                }
                ExtensionState::Starting
            }
        }
    }

    #[cfg(any(windows, target_os = "macos"))]
    fn sessions(&self, now: Instant) -> bool {
        !self.sessions.is_empty() || self.idle_since.is_some_and(|t| now < t + SESSION_LINGER)
    }

    /// 合盖、外接电源变化等都可能上报“盖子已合上”。不论亮灭都消费这一次开盖的记录；
    /// 等重连的 30 秒没有会话保持亮屏，不能用 `sessions(now)` 判断。
    #[cfg(any(target_os = "macos", test))]
    fn take_standby_wake(&mut self) -> bool {
        self.standby_asleep.take() == Some(true)
            && self.ready
            && !self.stopping
            && self.sessions.is_empty()
    }

    #[cfg(windows)]
    fn capture(&self, now: Instant) -> Capture {
        let Some(r) = &self.report else {
            return Capture::Other;
        };
        if self.stopping
            || !self.usable
            || self.privacy(now)
            || self.extending()
            || now.saturating_duration_since(r.last) >= REPORT_EXPIRY
            || (r.capture == Capture::Empty && r.last.duration_since(r.since) < EMPTY_SETTLE)
        {
            return Capture::Other;
        }
        r.capture
    }

    #[cfg(windows)]
    fn report_displays(&mut self, id: u64, capture: Capture, now: Instant) {
        let before = self.capture(now);
        if capture == Capture::Other || !self.usable || self.privacy(now) || self.extending() {
            self.report = None;
        } else if let Some(r) = &mut self.report
            && r.capture == capture
            && now.duration_since(r.last) < REPORT_EXPIRY
        {
            r.last = now;
            r.session_id = id;
        } else {
            self.report = Some(CaptureReport {
                session_id: id,
                capture,
                since: now,
                last: now,
            });
        }
        let after = self.capture(now);
        if before != after {
            tracing::info!(session_id = id, capture = ?after, "desktop capture availability changed");
            self.poke();
        }
    }

    #[cfg(windows)]
    fn use_saver(&self, now: Instant) -> bool {
        if self.on || self.privacy(now) {
            self.active_saver
        } else {
            self.saver
        }
    }

    #[cfg(windows)]
    fn wants_saver(&self, now: Instant) -> bool {
        !self.stopping && self.active_saver && self.privacy(now)
    }

    /// 屏保不需要 VDD；也不能因为屏保不可用就擅自改成隔离（反之亦然）。
    fn privacy_possible(&self, _now: Instant) -> bool {
        #[cfg(windows)]
        return self.running
            && if self.use_saver(_now) {
                saver::supported()
            } else {
                self.usable
            };
        #[cfg(not(windows))]
        {
            cfg!(target_os = "macos") && self.curtain
        }
    }

    fn poke(&mut self) {
        self.poked = true;
        HUB.wake.notify_all();
    }

    /// 一次加屏失败：把最近那次没着落的请求还回去，别让 `extras` 空涨到上限。
    /// 返回还掉的会话 id（队列空为 None）：失败通知只转给那个会话。
    ///
    /// 只回滚一次：manager 每 500ms 都会重试、每次都报失败，不能每次都减，
    /// 否则会把控制端后来成功加的也减掉。还最近一次而不是最早一次：正在重试的
    /// 就是最新那个请求。多个还没出结果的请求各占队列一项，各回滚一次；
    /// 控制端若继续自动补，会再走一次 add、重新入队。
    #[cfg_attr(not(windows), allow(dead_code))]
    fn rollback_add(&mut self) -> Option<u64> {
        let sid = self.pending_add.pop_back()?;
        if let Some(n) = self.extras.get_mut(&sid) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                self.extras.remove(&sid);
            }
        }
        Some(sid)
    }

    /// 桌面上的虚拟显示器已接够目标块数：还没着落的加 / 关屏请求其实都兑现了，整队作废。
    /// 不清的话，陈旧的请求会在之后一次毫不相干的失败时被退还——把已经接上的
    /// `extras` 误减掉，还会把失败通知转给早已不需要它的会话。
    #[cfg_attr(not(windows), allow(dead_code))]
    fn reconcile_pending(&mut self) {
        self.pending_add.clear();
        self.pending_remove.clear();
    }

    /// 这次关屏失败该转给哪个会话：最近发起的那次（队列空为 None，维持广播）
    #[cfg_attr(not(windows), allow(dead_code))]
    fn take_pending_remove(&mut self) -> Option<u64> {
        self.pending_remove.pop_back()
    }

    /// 这个会话取消了一次还没出结果的加屏（例如控制端又点了关闭）：
    /// 把它从待回滚队列里去掉，免得稍后补屏失败时又减掉一次 `extras`。
    #[cfg_attr(not(windows), allow(dead_code))]
    fn forget_pending_add(&mut self, sid: u64) {
        if let Some(i) = self.pending_add.iter().position(|&s| s == sid) {
            self.pending_add.remove(i);
        }
    }
}

static HUB: LazyLock<Hub> = LazyLock::new(|| Hub {
    wants: Mutex::new(Wanted {
        policy: crate::config::settings().privacy_policy,
        #[cfg(windows)]
        saver: crate::config::settings().privacy_saver,
        #[cfg(windows)]
        saver_usb: crate::config::settings().privacy_saver_usb,
        ..Default::default()
    }),
    wake: Condvar::new(),
    privacy: watch::Sender::new(Privacy {
        state: PrivacyState::Unavailable,
        detail: None,
        saver: false,
    }),
    displays: watch::Sender::new(0),
    failure: watch::Sender::new(None),
});

/// 虚拟显示器第一次出现在桌面上的顺序（控制端标签按这个顺序排在最后）。
/// MttVDD 改块数会停用/启用整组设备，名字会短暂消失；这里不删旧名字，新名字追加到末尾，
/// 保证新加的那块排在已有虚拟显示器后面。消失的名字会积累（Windows 重装驱动后可能改名），
/// 所以只保留最近 [`ORDER_KEEP`] 个不在桌面上的历史名字，更早的丢掉——它们已经没有排序意义。
#[cfg(windows)]
static VIRTUAL_ORDER: LazyLock<Mutex<Vec<String>>> = LazyLock::new(|| Mutex::new(Vec::new()));

/// 历史名字里最多留几个"已经不在桌面上"的：桌面上同时最多 [`MAX_VIRTUAL`] 块，
/// 给短暂消失的名字留出等量的余量就够排序用了
#[cfg(windows)]
const ORDER_KEEP: usize = MAX_VIRTUAL as usize * 2;

/// 把当前桌面上的虚拟显示器名字合进历史顺序：新名字追加，消失的名字留着（重配时会短暂消失，
/// 攒得太多就丢最早的），返回值只含现在还在的，按第一次出现的先后排。
#[cfg(windows)]
fn merge_virtual_order(order: &mut Vec<String>, current: &[String]) -> Vec<String> {
    for name in current {
        if !order.contains(name) {
            order.push(name.clone());
        }
    }
    let stale = order.iter().filter(|name| !current.contains(name)).count();
    if stale > ORDER_KEEP {
        // 丢最早的消失名字；还在桌面上的一个都不动
        let mut drop = stale - ORDER_KEEP;
        order.retain(|name| {
            if current.contains(name) {
                true
            } else if drop > 0 {
                drop -= 1;
                false
            } else {
                true
            }
        });
    }
    order
        .iter()
        .filter(|name| current.contains(*name))
        .cloned()
        .collect()
}

fn privacy_status(w: &Wanted, now: Instant) -> Privacy {
    let (state, detail) = if w.policy == PrivacyPolicy::Disabled {
        (PrivacyState::NotAllowed, None)
    } else if !w.privacy_possible(now) {
        (PrivacyState::Unavailable, w.failed.clone())
    } else if w.privacy(now) {
        let state = match w.on {
            false => PrivacyState::Starting,
            #[cfg(windows)]
            true if w.active_saver && w.screen_only => PrivacyState::ScreenOnly,
            true => PrivacyState::On,
        };
        (state, None)
    } else if let Some(d) = &w.failed {
        (PrivacyState::Failed, Some(d.clone()))
    } else {
        (PrivacyState::Off, None)
    };
    let saver = {
        #[cfg(windows)]
        {
            w.use_saver(now)
        }
        // 非 Windows（macOS 窗帘）没有屏保方式
        #[cfg(not(windows))]
        false
    };
    Privacy { state, detail, saver }
}

/// 按现在想要的、管理线程报告的，更新发给控制端的状态
fn publish(w: &Wanted) {
    let p = privacy_status(w, Instant::now());
    let changed = HUB.privacy.send_if_modified(|old| {
        let changed = *old != p;
        *old = p;
        changed
    });
    if changed {
        // 防窥也会改变扩展屏的可用性
        displays_changed();
    }
}

fn displays_changed() {
    HUB.displays.send_modify(|g| *g = g.wrapping_add(1));
}

/// 驱动、显示设置出错：只放弃扩展屏，不影响补屏和防窥
#[cfg(any(windows, target_os = "macos"))]
fn fail_extension() {
    let mut w = HUB.wants.lock().unwrap();
    for state in w.extensions.values_mut() {
        *state = Extension::Failed;
    }
    displays_changed();
}

/// 防窥没能打开（由管理线程调用）：不再要它，告诉控制端为什么
#[cfg(any(windows, target_os = "macos"))]
fn fail(detail: String) {
    let mut w = HUB.wants.lock().unwrap();
    failed(&mut w, detail);
}

#[cfg(any(windows, target_os = "macos"))]
fn failed(w: &mut Wanted, detail: String) {
    tracing::warn!("privacy mode failed: {detail}");
    w.holders.clear();
    w.linger = None;
    w.on = false;
    w.failed = Some(detail);
    publish(w);
}

/// 异步补屏 / 改块数失败：把原因告诉控制端（同步校验失败由 `host::session` 直接回传）。
///
/// `rollback` 只在“这次失败确实对应一次加屏请求”时为 true。自动补屏里的撤下旧显示器、
/// 接上虚拟显示器等维护动作也会失败，那些失败不该把控制端刚发的加屏请求还回去——
/// MSI 那台机器上就是这类连带失败把第一次点击的计数抹掉了。
///
/// 通知只转给发起那次请求的会话（加屏：被回滚的请求；关屏：[`Wanted::pending_remove`]
/// 里最近的一次）；定位不到具体请求（拓扑维护失败、队列已空）才广播给所有可交互会话。
#[cfg(windows)]
pub(super) fn report_failure(action: VirtualDisplayAction, detail: String, rollback: bool) {
    tracing::warn!("virtual display {action:?} failed: {detail}");
    // 调用方没持有 wants 锁（manager 在循环开头就释放了），这里可以安全加锁。
    // 失败的那次请求属于哪个会话：失败通知只转给它，别打扰其它会话
    let mut sid = None;
    let mut w = HUB.wants.lock().unwrap();
    if rollback && action == VirtualDisplayAction::Add {
        let before = w.extras.values().copied().fold(0u8, |n, x| n.saturating_add(x));
        sid = w.rollback_add();
        let after = w.extras.values().copied().fold(0u8, |n, x| n.saturating_add(x));
        if before != after {
            tracing::warn!(
                before,
                after,
                "rolled back a failed virtual display request"
            );
            publish(&w);
            w.poke();
        }
    } else if action == VirtualDisplayAction::Remove {
        sid = w.take_pending_remove();
    }
    // send_modify 每次都通知（send 遇到相同值会静默）；重复失败也要让控制端知道
    let _ = HUB.failure.send_modify(|v| *v = Some((sid, action, detail)));
}

/// 一个会话对虚拟显示器的需要（见模块说明）。丢掉时离开
pub struct Lease {
    session_id: u64,
}

pub fn available() -> bool {
    #[cfg(windows)]
    return device::usable();
    #[cfg(target_os = "macos")]
    return mac::usable();
    #[cfg(not(any(windows, target_os = "macos")))]
    false
}

/// 这台被控端最多能同时有几块**用户新增**的虚拟显示器（见 [`ControllerMsg::AddVirtualDisplay`]）：
/// 0 = 不能加。只有 Windows 装了驱动支持多块，macOS 的补屏是系统自带的一块。
pub fn max_virtual_displays() -> u8 {
    #[cfg(windows)]
    {
        if device::usable() {
            MAX_VIRTUAL
        } else {
            0
        }
    }
    #[cfg(not(windows))]
    {
        0
    }
}

/// 桌面上现在的虚拟显示器，按桌面位置从左到右排。
#[cfg(windows)]
fn current_virtual_names() -> Vec<String> {
    topology::virtual_names_in_order()
}
#[cfg(not(windows))]
fn current_virtual_names() -> Vec<String> {
    Vec::new()
}

/// 桌面上的虚拟显示器，按第一次出现的顺序排（控制端标签把新加的放在已有显示器后面）。
/// 只给显示列表排序用，不改变 Windows 里的实际桌面位置。
pub fn ordered_virtual_names() -> Vec<String> {
    #[cfg(windows)]
    {
        // CCD 查询慢：先在锁外拿到当前名字，别拿着 VIRTUAL_ORDER 的锁去查
        let current = current_virtual_names();
        let mut order = VIRTUAL_ORDER.lock().unwrap();
        merge_virtual_order(&mut order, &current)
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

/// 会话开始：有会话就要有显示器可看（补屏）
pub fn join(session_id: u64) -> Lease {
    let usable = available();
    #[cfg(target_os = "macos")]
    let privacy = curtain::usable();
    let mut w = HUB.wants.lock().unwrap();
    w.sessions.insert(session_id);
    w.idle_since = None;
    w.set_usable(usable);
    #[cfg(target_os = "macos")]
    {
        w.curtain = privacy;
    }
    #[cfg(windows)]
    if (usable || saver::supported()) && !w.running {
        w.stopping = false;
        w.running = manager::spawn();
    }
    // 补屏、防窥都在 mac 的管理线程上
    #[cfg(target_os = "macos")]
    if (usable || privacy) && !w.running {
        w.running = true;
        w.stopping = false;
        mac::spawn();
    }
    publish(&w);
    w.poke();
    Lease { session_id }
}

impl Lease {
    /// Windows 在确认握手之前不要先唤醒可能要隔离或遮住的显示器。
    pub(super) fn defer_wake(&self, requested: bool) -> bool {
        match HUB.wants.lock().unwrap().policy {
            PrivacyPolicy::Disabled => false,
            PrivacyPolicy::Manual => requested,
            PrivacyPolicy::Automatic => true,
        }
    }

    /// 登记确认和应用默认值在同一把锁内：同时连上的第二个桌面一定能看到第一个的决定。
    pub(super) fn confirm_desktop(&self, presence: &ending::Slot, requested: bool) {
        let mut w = HUB.wants.lock().unwrap();
        let first = presence.confirmed(self.session_id, true);
        #[cfg(windows)]
        {
            w.controls.desktops.insert(self.session_id);
            if first {
                w.controls.desktop = Default::default();
            }
            displays_changed();
        }
        if HAS_PRIVACY {
            w.start_privacy(self.session_id, first, requested, Instant::now());
            publish(&w);
            w.poke();
        }
    }

    /// 转为仅观看时只撤销本会话的请求，不取消其他控制端的防窥。
    pub(super) fn release_control(&self) {
        let mut w = HUB.wants.lock().unwrap();
        w.holders.remove(&self.session_id);
        w.extensions.remove(&self.session_id);
        #[cfg(windows)]
        w.controls.desktops.remove(&self.session_id);
        publish(&w);
        w.poke();
        displays_changed();
    }

    /// 控制端手动打开 / 关闭防窥模式。
    pub fn set_privacy(&self, on: bool) {
        let mut w = HUB.wants.lock().unwrap();
        w.set_privacy(self.session_id, on, Instant::now());
        publish(&w);
        w.poke();
    }

    /// 为这个会话申请 / 释放无线扩展屏。管理线程改显示设置，会话独立地确认自己能采集到它
    pub(super) fn set_extension(&self, on: bool, layout: Option<ExtensionLayout>) {
        let mut w = HUB.wants.lock().unwrap();
        w.set_extension(self.session_id, on, layout, Instant::now());
        w.poke();
        // 共用已有屏、尺寸冲突或防窥时可能没有系统显示事件。
        displays_changed();
    }

    pub fn extension_details(&self) -> (bool, Option<ExtensionPosition>) {
        let w = HUB.wants.lock().unwrap();
        if !matches!(
            w.extensions.get(&self.session_id),
            Some(Extension::On | Extension::Starting(_))
        ) {
            return (false, None);
        }
        (
            w.extension_shared(self.session_id),
            w.extension_layout.map(|layout| layout.position),
        )
    }

    pub fn position_extension(&self, position: ExtensionPosition) {
        let mut w = HUB.wants.lock().unwrap();
        if w.position_extension(self.session_id, position, Instant::now()) {
            w.poke();
            displays_changed();
        }
    }

    pub fn orient_extension(&self, landscape: bool) -> Option<ExtensionResolution> {
        let mut w = HUB.wants.lock().unwrap();
        let size = w.orient_extension(self.session_id, landscape, Instant::now())?;
        w.poke();
        displays_changed();
        Some(size)
    }

    pub fn extension(&self, ready: bool) -> Option<ExtensionState> {
        cfg!(any(windows, target_os = "macos")).then(|| {
            HUB.wants
                .lock()
                .unwrap()
                .extension(self.session_id, ready, Instant::now())
        })
    }

    /// 防窥模式的状态；这个平台没有防窥模式时为 `None`（不告诉控制端，它就不显示这个开关）
    pub fn privacy(&self) -> Option<Privacy> {
        HAS_PRIVACY.then(|| HUB.privacy.borrow().clone())
    }

    /// 防窥模式的状态变了
    pub fn privacy_changes(&self) -> watch::Receiver<Privacy> {
        HUB.privacy.subscribe()
    }

    /// 改过显示设置了（会话马上重新列出显示器）
    pub fn display_changes(&self) -> watch::Receiver<u64> {
        HUB.displays.subscribe()
    }

    /// 异步加 / 关虚拟显示器失败的原因变了（失败时给控制端发 `VirtualDisplayFailed`）。
    /// 值里的会话 id：能定位到具体那次加屏请求时带上，只转给那个会话；None 为广播
    pub fn failures(&self) -> watch::Receiver<Option<(Option<u64>, VirtualDisplayAction, String)>> {
        HUB.failure.subscribe()
    }

    /// 控制端点“新增虚拟显示器”（或者没有可采集的显示器时自动补）：驱动只在启用时读设置文件，
    /// 管理线程会先停再启用，按新的块数重来（见 [`super::plan::Step::Reconfigure`]）。到上限就不加。
    /// 加不了时返回原因（让控制端告诉用户，而不是点了没反应）
    pub fn add_virtual_display(&self) -> Result<(), String> {
        // 驱动能力判定要读注册表、查 CM 设备节点（device::usable），插拔 churn 期间可能阻塞数秒：
        // 放在 wants 锁里做，线程就会持锁卡死，manager 的 condvar 重拿锁跟着冻住，防窥/加屏全部停摆
        // （2026-12-23 排查）。能力结论在锁外算好，锁内只做纯字段变更。
        let max = max_virtual_displays();
        let unavailable = if max == 0 {
            #[cfg(windows)]
            let detail = if !device::usable() {
                tracing::warn!(
                    session_id = self.session_id,
                    "can't add a virtual display: the driver isn't usable by this process"
                );
                "the virtual display driver isn't installed or can't be used by this process"
            } else {
                "virtual displays aren't available"
            };
            #[cfg(not(windows))]
            let detail = "this platform can't add virtual displays";
            Some(detail)
        } else {
            None
        };
        let mut w = HUB.wants.lock().unwrap();
        if !w.sessions.contains(&self.session_id) {
            return Err("the session has ended".into());
        }
        if let Some(detail) = unavailable {
            return Err(detail.into());
        }
        // 在一个 block 里改完 extras 并取出新计数，结束对 w.extras 的可变借用，
        // 后面才能记 pending_add（它也在 w 上）。
        let count = {
            let n = w.extras.entry(self.session_id).or_default();
            if *n >= MAX_VIRTUAL {
                // 到上限却还收到请求：多半是控制端看到的虚拟屏一直是 0（驱动没真正加出来）在反复自动补。
                tracing::warn!(
                    session_id = self.session_id,
                    extras = *n,
                    max = MAX_VIRTUAL,
                    "can't add a virtual display: at the limit",
                );
                return Err("the maximum number of virtual displays has been reached".into());
            }
            *n += 1;
            *n
        };
        // 记下这次请求：补屏失败时（report_failure）把它还回去，避免失败累积到上限
        w.pending_add.push_back(self.session_id);
        tracing::info!(
            session_id = self.session_id,
            count,
            "the controller added a virtual display"
        );
        publish(&w);
        w.poke();
        Ok(())
    }

    /// 控制端关掉一块虚拟显示器：这个会话加的先还回去（管理线程按新的块数重来）。
    /// `index` 是控制端看到的显示器序号：不是虚拟显示器、或者这块不是这个会话加的就没得关
    pub fn remove_virtual_display(&self, index: u8) -> Result<(), String> {
        let mut w = HUB.wants.lock().unwrap();
        if !w.sessions.contains(&self.session_id) {
            return Err("the session has ended".into());
        }
        // 每个会话只记加了几块，不记具体是哪几块（名字会重排）：关一块就还回去一块。
        // 界面只在虚拟显示器的标签上画关闭按钮，所以这里不再按 index 核对是不是虚拟的
        let _ = index;
        let count = match w.extras.get_mut(&self.session_id) {
            Some(n) if *n > 0 => {
                *n -= 1;
                *n
            }
            _ => return Err("that virtual display wasn't added by this session".into()),
        };
        // 这次加屏如果还没出结果，用户已经改主意关掉了：失败时不能再把它当加屏请求回滚
        w.forget_pending_add(self.session_id);
        // 记下这次关屏：管理线程停启失败时，通知只转给发起的会话（见 `report_failure`）
        w.pending_remove.push_back(self.session_id);
        tracing::info!(
            session_id = self.session_id,
            index,
            count,
            "the controller removed a virtual display"
        );
        publish(&w);
        w.poke();
        Ok(())
    }

    /// 能补一块虚拟显示器（会话开始时没有显示器的话值得等它，见 [`APPEAR_WAIT`]）
    pub fn can_fill_in(&self) -> bool {
        HUB.wants.lock().unwrap().usable
    }

    /// 只报告实际枚举结果；驱动设置、启用和停用始终由管理线程串行处理。
    pub(super) fn report_displays(
        &self,
        _displays: Option<&[airhand_proto::session::DisplayInfo]>,
        _fill_in: Option<&str>,
    ) {
        #[cfg(windows)]
        {
            let capture = match _displays {
                Some([]) => Capture::Empty,
                Some([d]) if Some(d.name.as_str()) == _fill_in => Capture::VirtualOnly,
                _ => Capture::Other,
            };
            HUB.wants
                .lock()
                .unwrap()
                .report_displays(self.session_id, capture, Instant::now());
        }
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let mut w = HUB.wants.lock().unwrap();
        let extended = w.extensions.contains_key(&self.session_id);
        w.leave(self.session_id, Instant::now());
        // 这个会话加的多屏还回去（管理线程按新的块数重来），待回滚队列里也去掉它
        w.extras.remove(&self.session_id);
        w.pending_add.retain(|&s| s != self.session_id);
        w.pending_remove.retain(|&s| s != self.session_id);
        if extended && w.extending() {
            displays_changed();
        }
        publish(&w);
        w.poke();
    }
}

/// 远程控制结束了（或者打开防窥的控制端走了、不会回来了，见 `host::ending`）：打开防窥的会话都不在的话，
/// 防窥马上关掉。还有会话开着它（例如断线的控制端带着它重连上了）时什么也不做
pub fn release_privacy() {
    let mut w = HUB.wants.lock().unwrap();
    #[cfg(windows)]
    if w.controls.desktops.is_empty() {
        w.controls.desktop = Default::default();
    }
    if !w.holders.is_empty() || w.linger.is_none() {
        return;
    }
    w.linger = None;
    tracing::info!("privacy mode ends with the remote control");
    publish(&w);
    w.poke();
}

/// 被控端在运行、开着"不自动睡眠"（macOS，见 `power`）：没有会话时也预备着镜像的虚拟显示器，合上盖子之后
/// 连上来也有画面（虚拟显示器得在合盖之前就建好，见 [`mac`]）。笔记本才需要，台式机什么也不做
#[cfg(target_os = "macos")]
pub fn set_ready(on: bool) {
    let mut w = HUB.wants.lock().unwrap();
    if w.ready == on {
        return;
    }
    w.ready = on;
    if !on {
        w.standby_asleep = None;
    }
    if on && !w.running && crate::host::macos::lid_state().is_some() && mac::usable() {
        w.running = true;
        w.stopping = false;
        mac::spawn();
    }
    w.poke();
}

/// 本进程补屏的虚拟显示器的像素大小（macOS，见 [`mac`]）；`id` 不是它时为 `None`
#[cfg(target_os = "macos")]
pub fn pixels(id: u32) -> Option<(u32, u32)> {
    mac::pixels(id)
}

/// 补屏的虚拟显示器的模式变过就加一（macOS，见 [`mac`]）：在这之前打开的、采集它的流要重新打开
#[cfg(target_os = "macos")]
pub fn mode_generation() -> u64 {
    mac::mode_generation()
}

/// macOS：被控端起来看、换补屏的虚拟显示器的模式的子进程（本进程做不了，见 [`mac`]）。不是它的命令行时为 `None`，
/// 否则是退出码
#[cfg(target_os = "macos")]
pub fn cli() -> Option<i32> {
    mac::cli()
}

/// 防窥模式盖在本机显示器上的黑窗口（macOS，窗口编号，见 [`curtain`]）：采集时去掉它们
#[cfg(target_os = "macos")]
pub fn cover_windows() -> Vec<u32> {
    curtain::cover_windows()
}

/// 黑窗口变了就加一（macOS）：在这之前打开的采集要重新打开
#[cfg(target_os = "macos")]
pub fn cover_generation() -> u64 {
    curtain::cover_generation()
}

/// 和 `DisplayInfo::name` 一样的名字。不根据序号猜哪一块是我们的：用户可能同时插拔、重排其它屏。
#[derive(Default)]
pub struct VirtualScreen {
    pub fill_in: Option<String>,
    pub extension: Option<String>,
}

/// 要查显示设置，放在不挡异步任务的线程上调用。防窥的屏既不是补屏，也不是扩展屏。
pub fn virtual_screen() -> VirtualScreen {
    #[cfg(any(windows, target_os = "macos"))]
    let extending = {
        let w = HUB.wants.lock().unwrap();
        if w.privacy(Instant::now()) || w.on {
            return VirtualScreen::default();
        }
        w.extending()
    };
    #[cfg(windows)]
    if extending {
        VirtualScreen {
            fill_in: None,
            extension: topology::extended_name(),
        }
    } else {
        VirtualScreen {
            fill_in: topology::virtual_name(),
            extension: None,
        }
    }
    #[cfg(target_os = "macos")]
    {
        VirtualScreen {
            fill_in: None,
            extension: mac::current()
                .filter(|_| extending)
                .map(|id| format!("Display {id}")),
        }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    VirtualScreen::default()
}

/// 进程启动时（还没有会话）、卸载时：上次意外退出没恢复的恢复掉（见模块说明）
pub fn recover() {
    #[cfg(windows)]
    if device::usable() {
        manager::recover();
    }
}

/// 进程退出：恢复原样（停用虚拟显示器、放回本机的显示器、放开键盘鼠标；macOS 撤掉补屏的虚拟显示器），最多等几秒
pub fn shutdown() {
    let mut w = HUB.wants.lock().unwrap();
    if !w.running {
        return;
    }
    w.stopping = true;
    w.poke();
    let _ = HUB
        .wake
        .wait_timeout_while(w, Duration::from_secs(5), |w| w.running)
        .unwrap();
}

/// 测试用：现在有哪些会话、各自打开了防窥没有
#[cfg(test)]
fn sessions() -> std::collections::HashMap<u64, bool> {
    let w = HUB.wants.lock().unwrap();
    w.sessions
        .iter()
        .map(|s| (*s, w.holders.contains(s)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wakes_only_a_sleeping_standby_mirror_once_per_close() {
        let mut w = Wanted {
            ready: true,
            ..Default::default()
        };
        assert!(!w.take_standby_wake(), "没有预备镜像");
        w.standby_asleep = Some(false);
        assert!(!w.take_standby_wake(), "亮着合盖");
        assert_eq!(w.standby_asleep, None);
        w.standby_asleep = Some(true);
        assert!(w.take_standby_wake());
        assert!(!w.take_standby_wake(), "重复通知、管理线程兜底不能再叫一次");

        w.sessions.insert(1);
        w.standby_asleep = Some(true);
        assert!(!w.take_standby_wake(), "会话自己负责唤醒");
        w.leave(1, Instant::now());
        assert!(!w.take_standby_wake(), "断开后不能重用上次合盖的状态");
        w.standby_asleep = Some(true);
        assert!(w.take_standby_wake(), "重新开盖又熄屏，正在等重连");
        w.ready = false;
        w.standby_asleep = Some(true);
        assert!(!w.take_standby_wake());
        w.ready = true;
        w.stopping = true;
        w.standby_asleep = Some(true);
        assert!(!w.take_standby_wake());
    }

    /// 只模拟管理线程的状态，测试不能真的关屏、挡住键盘鼠标。
    #[cfg(any(windows, target_os = "macos"))]
    fn desktop(policy: PrivacyPolicy) -> Wanted {
        Wanted {
            running: true,
            usable: true,
            #[cfg(target_os = "macos")]
            curtain: true,
            sessions: HashSet::from([1, 2, 3, 4]),
            policy,
            ..Default::default()
        }
    }

    #[cfg(windows)]
    #[test]
    fn fill_recovery_requires_repeated_fresh_reports_from_live_sessions() {
        let mut w = desktop(PrivacyPolicy::Manual);
        let t = Instant::now();
        w.report_displays(1, Capture::Empty, t);
        // 一次空列表再等多久也不算；另一个会话看到画面时撤回。
        assert_eq!(w.capture(t + EMPTY_SETTLE), Capture::Other);
        w.report_displays(1, Capture::Empty, t + EMPTY_SETTLE);
        assert!(w.poked);
        assert_eq!(w.capture(t + EMPTY_SETTLE), Capture::Empty);
        w.stopping = true;
        assert_eq!(w.capture(t + EMPTY_SETTLE), Capture::Other);
        w.stopping = false;
        w.holders.insert(2);
        assert_eq!(w.capture(t + EMPTY_SETTLE), Capture::Other);
        w.holders.clear();
        w.report_displays(2, Capture::Other, t + EMPTY_SETTLE);
        assert_eq!(w.capture(t + EMPTY_SETTLE), Capture::Other);
        let t = t + EMPTY_SETTLE;
        w.report_displays(1, Capture::Empty, t);
        w.report_displays(1, Capture::Empty, t + EMPTY_SETTLE);
        let t = t + EMPTY_SETTLE + REPORT_EXPIRY;
        assert_eq!(w.capture(t), Capture::Other);
        w.report_displays(1, Capture::Empty, t);
        assert_eq!(w.capture(t), Capture::Other);
        w.report_displays(1, Capture::Empty, t + EMPTY_SETTLE);
        let t = t + EMPTY_SETTLE;
        for id in 1..=4 {
            w.leave(id, t);
        }
        assert_eq!(w.capture(t), Capture::Other);
        assert!(w.sessions(t));
        assert!(!w.sessions(t + SESSION_LINGER));
    }

    #[cfg(windows)]
    #[test]
    fn failed_add_refunds_the_latest_request_until_reconciled() {
        let mut w = Wanted::default();
        // 会话 1、2 各要了一块，都还没出结果
        w.pending_add.push_back(1);
        w.pending_add.push_back(2);
        w.extras.insert(1, 1);
        w.extras.insert(2, 1);
        // 失败退还最近一次（正在重试的就是它），不是最早一次
        assert_eq!(w.rollback_add(), Some(2));
        assert_eq!(w.extras.get(&2), None);
        assert_eq!(w.extras.get(&1), Some(&1));
        // 驱动一直失败：第二次退还另一次，不能碰已经接上的
        assert_eq!(w.rollback_add(), Some(1));
        assert_eq!(w.extras.get(&1), None);
        assert_eq!(w.rollback_add(), None, "队列空了就不再退");

        // 接够块数后整队作废：之后一次不相干的失败不能减掉已接上的 extras
        let mut w = Wanted::default();
        w.pending_add.push_back(1);
        w.extras.insert(1, 2);
        w.reconcile_pending();
        assert!(w.pending_add.is_empty());
        assert_eq!(w.rollback_add(), None);
        assert_eq!(w.extras.get(&1), Some(&2));

        // 关屏失败的通知定向到最近发起的那次请求，接够块数后两个队列一起作废
        let mut w = Wanted::default();
        w.pending_remove.push_back(1);
        w.pending_remove.push_back(2);
        w.pending_remove.push_back(3);
        assert_eq!(w.take_pending_remove(), Some(3));
        assert_eq!(w.take_pending_remove(), Some(2));
        w.pending_remove.push_back(4);
        w.pending_add.push_back(5);
        w.reconcile_pending();
        assert!(w.pending_remove.is_empty());
        assert!(w.pending_add.is_empty());
        assert_eq!(w.take_pending_remove(), None);
    }

    /// 历史顺序里消失的名字攒太多就丢最早的，还在桌面上的一个都不动
    #[cfg(windows)]
    #[test]
    fn stale_names_in_the_virtual_order_are_dropped_oldest_first() {
        let cur = |names: &[&str]| names.iter().map(|s| s.to_string()).collect::<Vec<_>>();

        // 桌面上 2 块，历史里堆了 ORDER_KEEP + 3 个消失的名字：丢最早的 3 个
        let mut order = (0..ORDER_KEEP + 3).map(|i| format!("gone{i}")).collect::<Vec<_>>();
        order.push("on".into());
        order.push("mid".into());
        let kept = merge_virtual_order(&mut order, &cur(&["on", "mid"]));
        assert_eq!(kept, vec!["on".to_string(), "mid".to_string()]);
        // 消失的名字最多留 ORDER_KEEP 个，还是按第一次出现的顺序
        let stale: Vec<String> = order
            .iter()
            .filter(|n| n.starts_with("gone"))
            .cloned()
            .collect();
        assert_eq!(stale.len(), ORDER_KEEP);
        assert_eq!(stale.first().unwrap(), "gone3");
        assert_eq!(order.last().unwrap(), "mid", "还在桌面上的名字永远保留");

        // 新出现的名字追加到末尾，不影响排序
        let kept = merge_virtual_order(&mut order, &cur(&["on", "mid", "new"]));
        assert_eq!(kept, vec!["on".to_string(), "mid".to_string(), "new".to_string()]);
        assert_eq!(order.last().unwrap(), "new");
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn manual_policy_accepts_an_initial_request_without_displacing_an_extension() {
        let now = Instant::now();
        let mut w = desktop(PrivacyPolicy::Manual);
        w.start_privacy(1, true, true, now);
        assert_eq!(privacy_status(&w, now).state, PrivacyState::Starting);
        w.set_privacy(1, false, now);
        w.set_extension(1, true, None, now);
        w.start_privacy(2, false, true, now);
        assert_eq!(privacy_status(&w, now).state, PrivacyState::Failed);
        assert_eq!(w.extension(1, true, now), ExtensionState::On);
        assert!(!w.privacy(now));
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn automatic_privacy_is_shared_and_respects_a_manual_stop() {
        let now = Instant::now();
        let mut w = desktop(PrivacyPolicy::Automatic);
        w.start_privacy(1, true, false, now);
        assert_eq!(privacy_status(&w, now).state, PrivacyState::Starting);
        w.on = true;
        w.start_privacy(2, false, false, now);
        w.leave(1, now);
        assert_eq!(w.holders, HashSet::from([2]));
        assert_eq!(privacy_status(&w, now).state, PrivacyState::On);
        w.leave(2, now);
        assert!(w.linger.is_some());
        // 断线回来，哪怕控制端没来得及收到 on，也不能露出本机画面。
        w.start_privacy(3, false, false, now);
        assert!(w.linger.is_none());
        assert_eq!(w.holders, HashSet::from([3]));
        w.set_privacy(3, false, now);
        w.on = false;
        w.leave(3, now);
        w.start_privacy(4, false, true, now); // 过期的重连状态
        assert_eq!(privacy_status(&w, now).state, PrivacyState::Off);
        w.leave(4, now);
        w.sessions.insert(5);
        w.start_privacy(5, true, false, now);
        assert_eq!(w.holders, HashSet::from([5]));
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn privacy_policy_changes_do_not_start_privacy_or_bypass_a_denial() {
        let now = Instant::now();
        let mut w = desktop(PrivacyPolicy::Manual);
        w.start_privacy(1, true, false, now);
        w.set_policy(PrivacyPolicy::Automatic);
        w.start_privacy(2, false, false, now);
        assert!(!w.privacy(now));
        w.set_privacy(1, true, now);
        w.set_policy(PrivacyPolicy::Manual);
        assert!(w.privacy(now));
        w.leave(1, now);
        w.start_privacy(3, false, true, now); // 手动模式仍按握手重连
        assert_eq!(w.holders, HashSet::from([3]));
        w.set_policy(PrivacyPolicy::Disabled);
        assert!(!w.privacy(now));
        w.start_privacy(4, true, true, now);
        w.set_privacy(4, true, now);
        assert!(!w.privacy(now));
        assert_eq!(privacy_status(&w, now).state, PrivacyState::NotAllowed);
        w.set_policy(PrivacyPolicy::Manual);
        assert_eq!(privacy_status(&w, now).state, PrivacyState::Off);
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn automatic_privacy_never_takes_an_extension_or_retries_behind_the_user() {
        let now = Instant::now();
        let mut w = desktop(PrivacyPolicy::Automatic);
        w.set_extension(1, true, None, now);
        w.start_privacy(2, true, false, now);
        assert_eq!(privacy_status(&w, now).state, PrivacyState::Failed);
        assert_eq!(w.extension(1, true, now), ExtensionState::On);
        w.leave(1, now);
        w.start_privacy(3, false, false, now);
        assert!(!w.privacy(now));
        w.set_privacy(3, true, now);
        assert_eq!(privacy_status(&w, now).state, PrivacyState::Starting);
    }

    #[test]
    fn unavailable_privacy_only_warns_after_an_attempt() {
        let now = Instant::now();
        let mut w = Wanted {
            sessions: HashSet::from([1]),
            policy: PrivacyPolicy::Automatic,
            ..Default::default()
        };
        assert!(privacy_status(&w, now).detail.is_none());
        w.start_privacy(1, true, false, now);
        let status = privacy_status(&w, now);
        assert_eq!(status.state, PrivacyState::Unavailable);
        assert!(status.detail.is_some());
        assert!(!w.privacy(now));
    }

    #[cfg(windows)]
    #[test]
    fn privacy_reports_actual_input_protection_not_the_preference() {
        if !saver::supported() {
            return;
        }
        let now = Instant::now();
        let mut w = desktop(PrivacyPolicy::Manual);
        w.saver = true;
        w.saver_usb = true;
        w.set_usable(false);
        w.set_privacy(1, true, now);
        assert!(w.wants_saver(now));
        assert_eq!(privacy_status(&w, now).state, PrivacyState::Starting);
        w.on = true;
        assert_eq!(privacy_status(&w, now).state, PrivacyState::On);
        w.screen_only = true;
        assert_eq!(privacy_status(&w, now).state, PrivacyState::ScreenOnly);
        w.on = false; // 安全桌面
        assert_eq!(privacy_status(&w, now).state, PrivacyState::Starting);
        w.screen_only = false; // 设备已断开，回到普通桌面后继续拦截
        w.on = true;
        assert_eq!(privacy_status(&w, now).state, PrivacyState::On);
        w.set_privacy(1, false, now);
        assert_eq!(privacy_status(&w, now).state, PrivacyState::Off);
    }

    /// 报给控制端的 saver 标志就是「加屏按钮禁不禁用」的依据：隔离模式 false、屏保 true
    #[cfg(windows)]
    #[test]
    fn privacy_reports_the_method_so_the_controller_can_guard_add_display() {
        let now = Instant::now();
        let mut w = desktop(PrivacyPolicy::Manual);
        w.set_privacy(1, true, now);
        w.on = true;
        assert_eq!(privacy_status(&w, now).state, PrivacyState::On);
        assert!(!privacy_status(&w, now).saver, "隔离模式：加屏照常可用");
        w.set_privacy(1, false, now);

        let mut w = desktop(PrivacyPolicy::Manual);
        w.saver = true;
        w.set_privacy(1, true, now);
        w.on = true;
        assert_eq!(privacy_status(&w, now).state, PrivacyState::On);
        assert!(privacy_status(&w, now).saver, "屏保防窥期间：控制端禁用加屏");
        w.set_privacy(1, false, now);
        assert!(privacy_status(&w, now).saver, "关掉后报配置所选方式");
    }

    #[cfg(windows)]
    #[test]
    fn saver_needs_no_driver_and_stays_selected_across_reconnect() {
        let now = Instant::now();
        let mut w = Wanted {
            running: true,
            saver: true,
            sessions: HashSet::from([1, 2]),
            ..Default::default()
        };
        assert_eq!(w.privacy_possible(now), saver::supported());
        assert_eq!(w.extension(2, false, now), ExtensionState::Unavailable);
        w.active_saver = w.use_saver(now);
        w.holders.insert(1);
        w.set_usable(false);
        w.saver = false; // 只影响下一次，不在防窥中途改拓扑
        assert!(w.wants_saver(now) && w.use_saver(now));
        w.holders.clear();
        w.linger = Some(now + PRIVACY_HOLD_MAX);
        assert!(w.wants_saver(now) && w.use_saver(now));
        w.holders.insert(2);
        w.linger = None;
        assert!(w.wants_saver(now) && w.use_saver(now));
        w.stopping = true;
        assert!(!w.wants_saver(now));
        w.stopping = false;
        w.holders.clear();
        assert!(!w.use_saver(now) && !w.privacy_possible(now));
        w.usable = true;
        assert!(w.privacy_possible(now));
        w.active_saver = w.use_saver(now);
        w.holders.insert(1);
        w.on = true;
        w.set_usable(false);
        assert!(!w.privacy(now) && !w.on);
    }

    #[test]
    fn extension_is_per_session_and_times_out_without_a_second_display() {
        let mut w = Wanted {
            running: true,
            usable: true,
            sessions: HashSet::from([1, 2]),
            ..Wanted::default()
        };
        let now = Instant::now();
        w.set_extension(3, true, None, now);
        assert!(!w.extending(), "not a live session");
        w.set_extension(1, true, None, now);
        assert_eq!(w.extension(1, false, now), ExtensionState::Starting);
        assert_eq!(w.extension(2, true, now), ExtensionState::Off);
        assert_eq!(w.extension(1, true, now), ExtensionState::On);
        w.set_extension(2, true, None, now);
        assert_eq!(w.extension(2, true, now), ExtensionState::On);
        w.set_extension(1, false, None, now);
        assert!(w.extending(), "second session is still using it");
        assert_eq!(w.extension(1, true, now), ExtensionState::Off);
        assert_eq!(w.extension(2, false, now), ExtensionState::Starting);
        w.set_extension(2, true, None, now + APPEAR_WAIT);
        assert_eq!(
            w.extension(2, false, now + APPEAR_WAIT),
            ExtensionState::Failed
        );
        assert!(!w.extending());
        assert_eq!(
            w.extension(2, true, now + APPEAR_WAIT),
            ExtensionState::Failed
        );
        w.set_extension(2, true, None, now + APPEAR_WAIT);
        assert_eq!(w.extension(2, true, now + APPEAR_WAIT), ExtensionState::On);
    }

    fn layout(width: u32, height: u32, position: ExtensionPosition) -> ExtensionLayout {
        ExtensionLayout {
            size: ExtensionResolution { width, height },
            position,
        }
    }

    #[test]
    fn shared_extension_keeps_its_layout_until_released() {
        let mut w = Wanted {
            running: true,
            usable: true,
            sessions: HashSet::from([1, 2]),
            ..Wanted::default()
        };
        let now = Instant::now();
        let portrait = layout(1080, 1920, ExtensionPosition::Left);
        let wide = layout(2560, 1440, ExtensionPosition::Right);
        w.set_extension(1, true, Some(portrait), now);
        w.placed(portrait);
        w.set_extension(2, true, Some(wide), now);
        assert_eq!(w.extension_layout, Some(portrait));
        assert_eq!(w.extension(2, true, now), ExtensionState::Failed);
        w.set_extension(
            2,
            true,
            Some(layout(1080, 1920, ExtensionPosition::Below)),
            now,
        );
        assert_eq!(w.extension(2, true, now), ExtensionState::On);
        assert!(!w.position_extension(2, ExtensionPosition::Above, now));
        assert_eq!(w.extension_layout, Some(portrait));
        w.set_extension(1, false, None, now);
        w.set_extension(2, false, None, now);
        w.set_extension(1, true, Some(wide), now);
        assert_eq!(w.extension_layout, Some(wide));
    }

    #[test]
    fn position_waits_for_the_manager_and_works_on_a_square_display() {
        let mut w = Wanted {
            running: true,
            usable: true,
            sessions: HashSet::from([1]),
            ..Wanted::default()
        };
        let now = Instant::now();
        let square = layout(900, 900, ExtensionPosition::Right);
        w.set_extension(1, true, Some(square), now);
        assert_eq!(w.extension(1, true, now), ExtensionState::Starting);
        assert!(!w.position_extension(1, ExtensionPosition::Above, now));
        w.placed(square);
        assert_eq!(w.extension(1, true, now), ExtensionState::On);
        assert!(!w.position_extension(2, ExtensionPosition::Above, now));
        assert!(!w.position_extension(1, ExtensionPosition::Right, now));
        assert_eq!(w.orient_extension(1, true, now), None);
        assert!(w.position_extension(1, ExtensionPosition::Above, now));
        w.placed(square);
        assert_eq!(w.extension(1, true, now), ExtensionState::Starting);
        w.placed(layout(900, 900, ExtensionPosition::Above));
        assert_eq!(w.extension(1, true, now), ExtensionState::On);
        w.on = true;
        assert!(!w.position_extension(1, ExtensionPosition::Below, now));
    }

    #[test]
    fn orientation_only_swaps_an_exclusive_ready_extension() {
        let mut w = Wanted {
            running: true,
            usable: true,
            sessions: HashSet::from([1, 2]),
            ..Wanted::default()
        };
        let now = Instant::now();
        let portrait = layout(1080, 2400, ExtensionPosition::Above);
        let landscape = layout(2400, 1080, ExtensionPosition::Above);
        w.set_extension(1, true, Some(portrait), now);
        assert_eq!(w.orient_extension(1, true, now), None);
        w.placed(portrait);
        assert_eq!(w.extension(1, true, now), ExtensionState::On);
        assert_eq!(w.orient_extension(2, true, now), None);
        assert_eq!(w.orient_extension(1, false, now), None);
        w.set_extension(2, true, Some(portrait), now);
        assert_eq!(w.orient_extension(1, true, now), None);
        assert_eq!(w.extension_layout, Some(portrait));
        w.leave(2, now);
        assert_eq!(w.orient_extension(1, true, now), Some(landscape.size));
        assert_eq!(w.extension(1, false, now), ExtensionState::Starting);
        assert_eq!(w.orient_extension(1, false, now), None);
        w.placed(landscape);
        assert_eq!(w.extension(1, true, now), ExtensionState::On);
        assert_eq!(w.orient_extension(1, false, now), Some(portrait.size));
        w.placed(portrait);
        assert_eq!(w.extension(1, true, now), ExtensionState::On);
        w.on = true;
        assert_eq!(w.orient_extension(1, true, now), None);
    }

    #[test]
    fn extension_cannot_override_privacy_or_use_a_missing_driver() {
        let now = Instant::now();
        let mut w = Wanted {
            running: true,
            sessions: HashSet::from([1]),
            ..Wanted::default()
        };
        w.set_extension(1, true, None, now);
        assert_eq!(w.extension(1, true, now), ExtensionState::Unavailable);
        w.usable = true;
        w.holders.insert(2);
        w.set_extension(1, true, None, now);
        assert_eq!(w.extension(1, true, now), ExtensionState::Privacy);
        w.holders.clear();
        w.linger = Some(now + PRIVACY_HOLD_MAX);
        w.set_extension(1, true, None, now);
        assert!(!w.extending());
        assert_eq!(
            w.extension(1, true, now + PRIVACY_HOLD_MAX),
            ExtensionState::Off
        );
    }

    /// 开不了防窥（Windows 没装驱动、没有权限，macOS 没有"辅助功能"权限）：开关防窥什么也不做，会话进出照常记着
    #[test]
    fn without_the_driver_nothing_happens() {
        let a = join(9001);
        let b = join(9002);
        if HUB.wants.lock().unwrap().privacy_possible(Instant::now()) {
            // 这台电脑装了驱动、测试又有管理员权限（macOS：终端有辅助功能权限）：不在这里黑屏、挡住键盘鼠标
            return;
        }
        a.set_privacy(true);
        assert_eq!(sessions().get(&9001), Some(&false));
        assert_eq!(
            a.privacy().map(|p| p.state),
            HAS_PRIVACY.then_some(PrivacyState::Unavailable)
        );
        drop(a);
        assert!(!sessions().contains_key(&9001));
        assert!(sessions().contains_key(&9002));
        drop(b);
    }
}
