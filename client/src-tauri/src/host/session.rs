//! 被控端的单个远控会话：桌面版的 [`Platform`]。协议层的事（Pong、失联检测、踢人时发 Bye、
//! 画质设置的校验）在 [`airhand_link::host::serve`]，这里只管采集、编码、注入输入、剪贴板、声音、
//! 控制端的麦克风（见 [`super::mic`]），以及定时检查权限和显示器有没有变化。
//!
//! 控制端可以同时看好几个显示器（见 `airhand_proto::session` 的"多屏"）：每一路画面一条编码管线（[`Pipeline`]），
//! 各自的在途控制和码率（[`Flows`]）；采集按显示器和别的会话共用（见 [`capture`]），光标整个会话一份
//! （[`SharedCursor`]）。鼠标的绝对坐标按它说的那一路画面的显示器换算。
//!
//! 会话期间不熄屏、不睡眠（[`power`]）；本机的显示器关了电源时补一块虚拟显示器、防窥模式都在
//! [`virtual_display`]：它改了显示设置就告诉会话，会话马上重新列出显示器（画面跟着换到虚拟显示器上、换回来）。
//! 会话怎么结束的（正常结束还是出了错）交给 [`ending`]：远程控制结束了就锁屏、退出防窥模式。
//!
//! 控制端的手柄插成本机的虚拟 Xbox 360 手柄（[`gamepad`]）：手柄的输入不经过注入线程，直接交给它；
//! 手柄属于控制端，会话断掉时等它重连，正常结束时马上拔掉。
//!
//! macOS：会话期间按"远程控制时暂停隔空投送"暂停 AWDL（见 `crate::awdl`）；走 Wi-Fi、AWDL 又开着的话告诉控制端
//! （`Notice::Awdl`），它提示插网线或者打开这一项。

use std::sync::{Arc, Mutex};
use std::time::Duration;

use airhand_link::host::{
    Acks, Either, Flows, Incoming, MicSink, Outbox, Platform, Request, Senders, Start,
    resolve_view, serve,
};
use airhand_proto::MAX_STREAMS;
use airhand_proto::files::{FileError, FilePanelEvent, FilePanelRequest};
use airhand_proto::handshake::{ExtensionPosition, ExtensionResolution, SessionMode};
use airhand_proto::session::{
    ByeReason, CameraState, DisplayInfo, ExtensionState, HostHello, HostMsg, InputEvent, MicState,
    Notice, PrivacyState, QualitySettings, StreamView, VirtualDisplayAction, stricter_short,
};
use anyhow::Result;
use bytes::Bytes;
use tokio::sync::{mpsc, watch};
use tokio::time::{Interval, MissedTickBehavior};
use tracing::{info, warn};

use super::annotation::Annotations;
use super::audio::{self, AudioSubscription};
use super::camera;
use super::capture;
use super::cursor::SharedCursor;
use super::ending;
use super::gamepad::{self, Gamepads};
use super::gate::DesktopGate;
use super::input::InjectorThread;
use super::mic::{self, MicInput, MicLease, MicSession};
use super::pipeline::{self, Pipeline};
use super::power::{self, Awake};
#[cfg(windows)]
use super::unlock::{self, UnlockState};
use super::virtual_display::{self, Lease, Privacy, VirtualScreen};
#[cfg(target_os = "linux")]
use super::wayland;
use crate::clipboard::{self, ClipSync};
use crate::config;
use airhand_link::controller::Clip;

/// 画面的发送队列：在途帧控制之下最多一两帧，多了宁可让编码器等着
const VIDEO_QUEUE: usize = 2;

/// 告诉控制端的平台（控制端据此选快捷键、提示的说法）
#[cfg(windows)]
pub(super) const PLATFORM: airhand_proto::session::Platform =
    airhand_proto::session::Platform::Windows;
#[cfg(target_os = "macos")]
pub(super) const PLATFORM: airhand_proto::session::Platform = airhand_proto::session::Platform::Mac;
#[cfg(not(any(windows, target_os = "macos")))]
pub(super) const PLATFORM: airhand_proto::session::Platform =
    airhand_proto::session::Platform::Linux;
/// 检查系统权限是否有变化的间隔
const PERMISSION_CHECK: Duration = Duration::from_secs(2);
/// 检查显示器有没有变化（插拔、旋转、改分辨率 / 缩放 / 排列）的间隔
const DISPLAY_CHECK: Duration = Duration::from_secs(2);
/// 没有虚拟麦克风（或者打不开）时隔多久再找一次，例如对方刚装好 usbip-win2
const MIC_CHECK: Duration = Duration::from_secs(5);
/// macOS：会话开始时列不出显示器（睡着了）的话，叫醒它之后最多等这么久
const WAKE_WAIT: Duration = Duration::from_secs(3);
/// macOS：多久看一次是不是走 Wi-Fi、AWDL 开着（第一次在会话开始这么久之后：打开了暂停的话，先等它暂停上）
const AWDL_CHECK: Duration = Duration::from_secs(5);
/// 接不了手柄（缺驱动、没有权限）时隔多久再看一次，例如对方刚装好 usbip-win2
const GAMEPAD_CHECK: Duration = Duration::from_secs(5);
/// Windows：多久看一次锁屏状态（见 [`unlock`]）
#[cfg(windows)]
const LOCK_CHECK: Duration = unlock::POLL;

/// 显示器列表变了之后，每一路画面看的显示器在新列表里的序号：按名字找（插拔别的显示器时序号可能变），
/// 找不到（被拔掉了）的那一路不要了；一路都不剩就改看主显示器（新列表的第一个，见 [`resolve_view`]）。
///
/// `fill_in`：补屏的虚拟显示器（见 [`virtual_display::virtual_screen`]）。本机的显示器回到桌面上了，它马上就要停用：
/// 看着它的那一路也不要了，一路都不剩时改看本机的显示器（主显示器排在前面）。不然先跟着它，它停用时再换一次，
/// 控制端的画面多跳一下
fn follow_view(
    old: &[DisplayInfo],
    view: &[StreamView],
    new: &[DisplayInfo],
    fill_in: Option<&str>,
) -> Vec<StreamView> {
    let leaving = fill_in.filter(|v| new.iter().any(|d| d.name != *v));
    let followed: Vec<StreamView> = view
        .iter()
        .filter_map(|v| {
            let name = &old.get(v.display as usize)?.name;
            if leaving == Some(name.as_str()) {
                return None;
            }
            let display = new.iter().position(|n| &n.name == name)? as u8;
            Some(StreamView { display, ..*v })
        })
        .collect();
    if followed.is_empty()
        && let Some(v) = leaving
        && let Some(i) = new.iter().position(|d| d.name != v)
    {
        return vec![StreamView::display(i as u8)];
    }
    resolve_view(&followed, new.len(), MAX_STREAMS)
}

/// 只有能采集到、与主屏分开的那块虚拟屏才可选，不能按“最后一个显示器”猜。
fn extension_index(
    displays: &[DisplayInfo],
    screen: &VirtualScreen,
    size: Option<ExtensionResolution>,
) -> Option<u8> {
    let name = screen.extension.as_deref()?;
    let main = displays.iter().find(|d| d.primary)?;
    displays
        .iter()
        .position(|d| {
            !d.primary
                && d.name == name
                && (d.x, d.y) != (main.x, main.y)
                && size.is_none_or(|s| (d.width, d.height) == (s.width, s.height))
        })
        .map(|i| i as u8)
}

/// 扩展期间临时接管本会话的视图。关闭时按显示器名字恢复，不用可能已分给别的屏的旧序号。
#[derive(Default)]
struct ExtendedView {
    before: Option<(Vec<DisplayInfo>, Vec<StreamView>)>,
}

impl ExtendedView {
    fn select(
        &mut self,
        old: &[DisplayInfo],
        view: &[StreamView],
        new: &[DisplayInfo],
        fill_in: Option<&str>,
        extension: Option<u8>,
    ) -> Vec<StreamView> {
        if let Some(index) = extension {
            self.before
                .get_or_insert_with(|| (old.to_vec(), view.to_vec()));
            return vec![StreamView::display(index)];
        }
        if let Some((saved, streams)) = self.before.take() {
            return follow_view(&saved, &streams, new, fill_in);
        }
        follow_view(old, view, new, fill_in)
    }
}

/// 等到声音采集的状态有变化；没有订阅声音时一直等下去
async fn audio_failure(sound: &mut Option<AudioSubscription>) -> Option<String> {
    match sound {
        Some(s) => s.failure_changed().await,
        None => std::future::pending().await,
    }
}

/// 等下一次看 AWDL 的时候；这个平台不看（不是 macOS）时一直等下去
async fn awdl_due(tick: &mut Option<Interval>) {
    match tick {
        Some(t) => {
            t.tick().await;
        }
        None => std::future::pending().await,
    }
}

/// 等到麦克风（播放线程）的状态有变化；没有在用麦克风时一直等下去
async fn mic_changed(mic: &mut Option<MicLease>) -> mic::Status {
    match mic {
        Some(m) => m.changed().await,
        None => std::future::pending().await,
    }
}

/// `(缺少屏幕录制, 缺少辅助功能)` → 提示（两项都为 false 表示已经全部授予）
fn permission_notice((screen, input): (bool, bool)) -> Notice {
    Notice::MissingPermissions { screen, input }
}

/// 发一条提示
fn notice(n: Notice) -> HostMsg {
    HostMsg::Notice(Some(n))
}

/// 列不出显示器时注入输入用的
pub(super) fn fallback_display() -> DisplayInfo {
    DisplayInfo {
        index: 0,
        name: String::new(),
        x: 0,
        y: 0,
        width: 1,
        height: 1,
        primary: true,
        virtual_display: false,
    }
}

fn ticker(period: Duration) -> Interval {
    let mut t = tokio::time::interval(period);
    t.set_missed_tick_behavior(MissedTickBehavior::Skip);
    t
}

/// 会话开头等待时和之后的定时检查共用。只给普通桌面报告本次实际列出的结果，不用缓存的旧列表。
async fn list_displays(fill_in: Option<&Lease>) -> (Vec<DisplayInfo>, VirtualScreen) {
    let (listed, screen) = tokio::task::spawn_blocking(|| {
        let listed = capture::try_displays();
        // 一个输出也没有时无需再查 CCD 来匹配虚拟屏，尤其是 CCD 本身可能正在出错。
        let screen = if listed.as_ref().is_none_or(Vec::is_empty) {
            VirtualScreen::default()
        } else {
            virtual_display::virtual_screen()
        };
        (listed, screen)
    })
    .await
    .unwrap_or_default();
    if let Some(lease) = fill_in {
        lease.report_displays(listed.as_deref(), screen.fill_in.as_deref());
    }
    (listed.unwrap_or_default(), screen)
}

/// 等显示器出来（虚拟显示器补上、睡着的显示器亮起来），最多 `wait`：列出的显示器，等不到就是空的
async fn wait_for_displays(wait: Duration, screens: &Lease) -> Vec<DisplayInfo> {
    let deadline = tokio::time::Instant::now() + wait;
    while tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(300)).await;
        let (now, _) = list_displays(Some(screens)).await;
        if !now.is_empty() {
            return now;
        }
    }
    Vec::new()
}

/// 文件面板的可浏览根（见 [`super::file_panel::roots`]）。逐个盘符探测（最多 26 次
/// `fs::metadata`），碰上网络盘可能慢：不占着会话线程。运行时在收尾时给 [`FileError::Closed`]
/// （会话马上就要结束了）
async fn panel_provider() -> Result<Arc<dyn airhand_link::files::Provider>, FileError> {
    let roots = tokio::task::spawn_blocking(super::file_panel::roots)
        .await
        .map_err(|_| FileError::Closed)?;
    Ok(Arc::new(airhand_link::files::LocalFs::panel(roots)))
}

pub async fn run(inc: Incoming, gate: Arc<DesktopGate>) -> Result<()> {
    let session_id = inc.session_id;
    let ip = inc.peer.ip;
    let presence = ending::Slot::default();
    let slot = presence.clone();
    // 端到端握手：没配对过、又没有配对码的控制端，在这里就被拒绝了（见 gate）。
    // 握手通过就开始采集（不等控制端的确认，省一个往返），确认了才在托盘里显示它（见 Platform::confirmed）。
    // 终端会话（见 super::terminal）不采集、不编码：另一个平台部分
    let result = serve(
        inc,
        &*gate,
        VIDEO_QUEUE,
        audio::QUEUE,
        |admitted, action| {
            gate.admitted(session_id, ip, admitted);
            super::device_action::run(action)
        },
        |admitted, senders| {
            let identity = (gate.clone(), ip, admitted.clone());
            if admitted.mode == SessionMode::Terminal {
                return Either::Right(super::terminal::TerminalSession::new(
                    session_id,
                    senders.out,
                    identity,
                ));
            }
            #[cfg(windows)]
            if admitted.mode == SessionMode::Application {
                return Either::Left(Either::Right(super::application::Application::new(
                    session_id, senders, slot, identity,
                )));
            }
            let mut desktop = Desktop::new(session_id, senders, slot, admitted.key, admitted.mode);
            desktop.identity = Some(identity);
            #[cfg(windows)]
            let desktop = Either::Left(desktop);
            Either::Left(desktop)
        },
    )
    .await;
    // 控制端断开了、本机断开了它（`Ok`）：远程控制马上算结束；失联、连接出错：等它重连（见 ending）。
    // 任务在这之前被中止了的（与服务器的连接断了）也算出错
    presence.end(result.is_ok());
    // 手柄也一样：正常结束的马上拔掉，断掉的等它重连（见 gamepad）；Windows 的虚拟麦克风也是（见 mic）
    gamepad::ended(session_id, result.is_ok());
    mic::ended(session_id, result.is_ok());
    result
}

/// 桌面版一个会话里的东西
struct Desktop {
    session_id: u64,
    /// 仅观看不接入本机输入设备和剪贴板；airhand-link 同时过滤请求和文件通道。
    view_only: bool,
    controller: gamepad::Controller,
    gate: Option<Arc<DesktopGate>>,
    /// 握手指定的独立扩展屏：没有这块屏时不采集，不能切到普通桌面。
    extension: Option<ExtensionResolution>,
    /// 认证完成后暂存，控制端确认了握手（[`Platform::confirmed`]）才发布为活动控制端。
    identity: Option<(
        Arc<DesktopGate>,
        std::net::IpAddr,
        airhand_link::host::Admitted,
    )>,
    out: Outbox,
    /// 每一路画面的发送队列（第 `i` 项是第 `i` 路）
    video: Vec<mpsc::Sender<Bytes>>,
    audio: mpsc::Sender<Bytes>,
    displays: Vec<DisplayInfo>,
    /// 每一路画面看哪个显示器（`displays` 里的序号）、按显示的大小要的短边上限：[`resolve_view`] 过的，
    /// 有显示器时至少一路
    view: Vec<StreamView>,
    settings: QualitySettings,
    /// 每一路画面的在途控制和码率（会话一开始就建好：确认在读任务里就交给它们）
    flows: Arc<Flows>,
    /// 光标：整个会话一份，换显示器（重建管线）时接着用；几路画面谁报的算数见 [`SharedCursor`]
    cursor: Arc<Mutex<SharedCursor>>,
    /// 每一路画面的编码管线（第 `i` 项是第 `i` 路，一共 [`MAX_STREAMS`] 项）
    pipelines: Vec<Option<Pipeline>>,
    /// 注入输入的线程：注入可能很慢（X11 上输入文字），会话的任务不等它
    injector: Option<InjectorThread>,
    annotations: Annotations,
    /// Wayland：握手确认之后才向本机用户请求授权，等待时照常处理 Ping 和断开。
    #[cfg(target_os = "linux")]
    sharing: Option<wayland::Sharing>,
    sound: Option<AudioSubscription>,
    host_mute: Option<audio::mute::Lease>,
    /// 从同意控制时起同步，不把等待授权时复制的东西发出去。纯 Wayland 没有 X11 剪贴板。
    clip: Option<ClipSync>,
    clip_tick: Interval,
    /// 剪贴板里的文件（见 `airhand_link::files`）。
    files: Option<airhand_link::files::Files>,
    /// 允许文件传输的开关：本机用户关掉了就撤下开着的面板（见 `super::file_panel`）
    file_panel_allowed: watch::Receiver<bool>,
    /// 服务模式里托盘连着 / 断开了：托盘断了文件操作没人做，开着的面板也要撤下
    file_tray: watch::Receiver<bool>,
    permission_tick: Interval,
    display_tick: Interval,
    /// 缺少的系统权限（macOS），见 [`super::missing_permissions`]
    missing: (bool, bool),
    mic: Mic,
    camera: Option<camera::Camera>,
    /// 虚拟显示器：补屏、防窥（见 [`virtual_display`]）
    screens: Lease,
    /// 防窥模式的状态变了、改过显示设置
    privacy_changes: watch::Receiver<Privacy>,
    display_changes: watch::Receiver<u64>,
    /// 异步补屏失败的原因（管理线程报上来的，同步校验失败在请求处理处直接回）
    virtual_failures: watch::Receiver<Option<(Option<u64>, VirtualDisplayAction, String)>>,
    /// 告诉过控制端的防窥状态（一样的不再发）
    privacy_sent: Option<Privacy>,
    extension_sent: Option<(
        ExtensionState,
        Option<bool>,
        bool,
        Option<ExtensionPosition>,
    )>,
    #[cfg(windows)]
    virtual_sent: Option<airhand_proto::session::VirtualDisplayStatus>,
    extended_view: ExtendedView,
    /// 控制端在握手里带的重连状态。它和本机的自动防窥策略都要等到确认握手才执行。
    privacy_at_start: bool,
    /// Windows：确认握手后才能确定本轮是否已手动关闭防窥。
    wake_deferred: bool,
    /// 会话期间不熄屏、不睡眠
    _awake: Option<Awake>,
    /// macOS：远程控制期间暂停 AWDL（见 `crate::awdl`），控制端确认了握手才拿
    #[cfg(target_os = "macos")]
    _wifi: Option<crate::awdl::Session>,
    /// macOS：定时看看是不是走 Wi-Fi、AWDL 开着；别的平台没有
    awdl_tick: Option<Interval>,
    /// 告诉过控制端走 Wi-Fi、AWDL 开着（[`Notice::Awdl`]）
    awdl_told: bool,
    /// 控制端确认了握手就算一次远程控制，结束后锁屏、退出防窥（见 [`ending`]）
    presence: ending::Slot,
    /// 控制端的手柄（见 [`gamepad`]）
    gamepads: Gamepads,
    /// 这台电脑能不能接手柄变了
    gamepad_changes: watch::Receiver<gamepad::Status>,
    /// 告诉过控制端的（一样的不再发）
    gamepad_sent: Option<gamepad::Status>,
    /// 接不了手柄（缺驱动、没有权限）时定时再看看
    gamepad_tick: Interval,
    /// Windows：锁屏状态和远程解锁（见 [`unlock`]）
    #[cfg(windows)]
    unlock: UnlockState,
    /// Windows：定时看锁屏状态（见 [`unlock`]）
    #[cfg(windows)]
    lock_tick: Interval,
}

/// 控制端的麦克风（见 [`super::mic`]）
struct Mic {
    /// 控制端麦克风的声音从读任务交到这里（打开了才交给播放线程）
    input: Arc<MicInput>,
    /// 控制端想开着麦克风：开不了（别的会话占着、没有设备）的话，等能开了自动打开
    wanted: bool,
    /// 控制端打开了麦克风、而且轮到了这个会话
    lease: Option<MicLease>,
    /// 告诉过控制端的状态（一样的不再发）
    sent: Option<mic::Status>,
    /// 用麦克风的会话变了（别的会话放开了）
    owner: watch::Receiver<Option<u64>>,
    /// 没有设备、打不开时定时再看看
    tick: Interval,
    /// 丢掉时（会话结束）这个会话不再占着虚拟麦克风：都不占着了就收起来（见 [`MicSession`]）
    _session: MicSession,
}

impl Mic {
    /// 没在用、现在也用不了：要等别的会话放开、设备出现
    fn waiting(&self) -> bool {
        mic::supported() && self.lease.is_none()
    }

    /// 现在用不了是因为设备（缺驱动、打不开）：定时再找
    fn missing(&self) -> bool {
        self.waiting() && matches!(self.sent, Some((MicState::NoDriver | MicState::Failed, _)))
    }
}

/// 会话开始之后定时要做的事
enum Tick {
    Clipboard,
    /// 声音采集打不开（`Some`）/ 恢复了
    Audio(Option<String>),
    HostMute(bool),
    Permissions,
    Displays,
    #[cfg(target_os = "linux")]
    Wayland(wayland::Event),
    /// 麦克风的播放线程的状态变了（打开了设备、打不开、设备没了……）
    Mic(mic::Status),
    Camera(CameraState),
    /// 别的会话放开了麦克风，或者该再找一次设备了
    MicCheck,
    /// 防窥模式的状态变了
    Privacy,
    /// 异步补屏失败了：把具体原因告诉控制端
    VirtualDisplayFailed,
    /// 该看看是不是走 Wi-Fi、AWDL 开着了（macOS）
    Awdl,
    /// 这台电脑能不能接手柄变了（插不上、又插上了）
    Gamepad,
    /// 该再看一下能不能接手柄了（装好驱动了没有）
    GamepadCheck,
    /// "允许文件传输"变了（本机用户在托盘里关掉的：撤下开着的面板）
    FilePanel,
    /// Windows：锁屏状态变了（见 [`unlock`]）
    #[cfg(windows)]
    Lock,
}

impl Desktop {
    fn new(
        session_id: u64,
        senders: Senders,
        presence: ending::Slot,
        controller: gamepad::Controller,
        mode: SessionMode,
    ) -> Self {
        let screens = virtual_display::join(session_id);
        Self {
            session_id,
            view_only: mode == SessionMode::ViewOnly,
            controller,
            gate: None,
            extension: match mode {
                SessionMode::Extension(size) => Some(size),
                _ => None,
            },
            identity: None,
            gamepads: Gamepads::new(controller, session_id, senders.out.clone()),
            gamepad_changes: gamepad::status_changes(),
            gamepad_sent: None,
            gamepad_tick: ticker(GAMEPAD_CHECK),
            out: senders.out,
            video: senders.video,
            audio: senders.audio,
            displays: Vec::new(),
            view: Vec::new(),
            settings: QualitySettings::default(),
            flows: Arc::default(),
            cursor: Arc::default(),
            pipelines: (0..MAX_STREAMS).map(|_| None).collect(),
            injector: None,
            annotations: Annotations::default(),
            #[cfg(target_os = "linux")]
            sharing: None,
            sound: None,
            host_mute: None,
            clip: None,
            clip_tick: ticker(clipboard::POLL),
            files: senders.files,
            file_panel_allowed: super::file_panel::changes(),
            file_tray: super::file_panel::tray_changes(),
            permission_tick: ticker(PERMISSION_CHECK),
            display_tick: ticker(DISPLAY_CHECK),
            missing: (false, false),
            camera: None,
            mic: Mic {
                input: Arc::default(),
                wanted: false,
                lease: None,
                sent: None,
                owner: mic::owner_changed(),
                tick: ticker(MIC_CHECK),
                _session: MicSession::new(session_id),
            },
            privacy_changes: screens.privacy_changes(),
            display_changes: screens.display_changes(),
            virtual_failures: screens.failures(),
            screens,
            privacy_sent: None,
            extension_sent: None,
            #[cfg(windows)]
            virtual_sent: None,
            extended_view: ExtendedView::default(),
            privacy_at_start: false,
            wake_deferred: false,
            _awake: None,
            #[cfg(target_os = "macos")]
            _wifi: None,
            awdl_tick: cfg!(target_os = "macos").then(|| {
                let mut t =
                    tokio::time::interval_at(tokio::time::Instant::now() + AWDL_CHECK, AWDL_CHECK);
                t.set_missed_tick_behavior(MissedTickBehavior::Skip);
                t
            }),
            awdl_told: false,
            presence,
            #[cfg(windows)]
            unlock: UnlockState::new(),
            #[cfg(windows)]
            lock_tick: ticker(LOCK_CHECK),
        }
    }

    /// 告诉控制端现在的锁屏状态（见 [`unlock`]）。只发一次（会话开始），之后由 `Tick::Lock` 接着报。
    /// 解不解锁、按什么顺序、用什么凭据都由控制端决定（它按设备存着自己的设置），被控端不自动起解锁
    #[cfg(windows)]
    fn send_lock(&mut self) -> Result<()> {
        let locked = crate::host::desktop::lock_screen();
        self.unlock.sent = Some(locked);
        // method 留给旧控制端（它们按被控端报的方式试）：新版被控端不猜，发 None
        self.out.send(&HostMsg::Lock { locked, method: None })?;
        Ok(())
    }

    /// 告诉控制端防窥模式现在怎么样（和上次说的一样就不说了；这个平台没有防窥模式就不说）
    fn send_privacy(&mut self) -> Result<()> {
        let Some(p) = self.screens.privacy() else {
            return Ok(());
        };
        if self.privacy_sent.as_ref() == Some(&p) {
            return Ok(());
        }
        self.out.send(&HostMsg::Privacy {
            state: p.state,
            detail: p.detail.clone(),
            saver: Some(p.saver),
        })?;
        self.privacy_sent = Some(p);
        Ok(())
    }

    fn send_display_status(&mut self, state: Option<ExtensionState>) -> Result<()> {
        #[cfg(windows)]
        if self.identity.is_none() && !self.view_only {
            let status = self.screens.virtual_display(self.extension.is_some());
            if status != self.virtual_sent {
                self.out.send(&HostMsg::VirtualDisplay(status))?;
                self.virtual_sent = status;
            }
        }
        if !self.view_only
            && let Some(state) = state
        {
            let landscape = self
                .extension
                .filter(|s| s.width != s.height)
                .map(|s| s.width > s.height);
            let (shared, position) = self
                .extension
                .map(|_| self.screens.extension_details())
                .unwrap_or_default();
            let status = (state, landscape, shared, position);
            if self.extension_sent != Some(status) {
                self.out.send(&HostMsg::Extension {
                    state,
                    landscape,
                    shared,
                    position,
                })?;
                self.extension_sent = Some(status);
            }
        }
        Ok(())
    }

    async fn refresh_displays(&mut self) -> Result<()> {
        if self.extension.is_some() && self.identity.is_some() {
            // 还在等握手确认，尚未申请扩展屏。
            return Ok(());
        }
        let (mut now, screen) =
            list_displays(self.extension.is_none().then_some(&self.screens)).await;
        // 切换显示模式的瞬间可能列不出来，不用空列表代替上一份，也不能用旧列表确认新屏就绪。
        let index = extension_index(&now, &screen, self.extension);
        if now.is_empty() {
            now.clone_from(&self.displays);
        }
        let state = self.screens.extension(index.is_some());
        // 第二个控制端加入已有的扩展屏、或者其中一个退出时，设备列表并不会变
        let extension = index.filter(|_| state == Some(ExtensionState::On));
        if self.extension.is_some() {
            // 启动、热插拔、被防窥打断或创建失败时停掉管线，绝不改看主屏。
            let next: Vec<_> = extension.into_iter().map(StreamView::display).collect();
            if now != self.displays || next != self.view {
                self.displays = now;
                self.apply_view(next).await;
                self.out.send(&self.displays_msg())?;
            }
            return self.send_display_status(state);
        }
        let switching = extension.is_some() != self.extended_view.before.is_some()
            || extension.is_some_and(|i| i != self.current());
        let changed = now != self.displays || switching;
        if changed {
            let next = self.extended_view.select(
                &self.displays,
                &self.view,
                &now,
                screen.fill_in.as_deref(),
                extension,
            );
            info!(session_id = self.session_id, ?now, view = ?next, ?state, "displays changed");
            self.displays = now;
            self.apply_view(next).await;
            self.out.send(&self.displays_msg())?;
        }
        self.sync_annotations(changed)?;
        self.send_display_status(state)
    }

    /// 告诉控制端能不能接手柄（和上次说的一样就不说了）
    fn send_gamepad(&mut self, status: gamepad::Status) -> Result<()> {
        if self.gamepad_sent.as_ref() == Some(&status) {
            return Ok(());
        }
        let (state, detail) = status.clone();
        info!(session_id = self.session_id, ?state, ?detail, "gamepads");
        self.out.send(&HostMsg::Gamepad { state, detail })?;
        self.gamepad_sent = Some(status);
        Ok(())
    }

    /// 告诉控制端麦克风现在怎么样（和上次说的一样就不说了）
    fn send_mic(&mut self, status: mic::Status) -> Result<()> {
        if self.mic.sent.as_ref() == Some(&status) {
            return Ok(());
        }
        let (state, detail) = status.clone();
        self.out.send(&HostMsg::Mic { state, detail })?;
        self.mic.sent = Some(status);
        Ok(())
    }

    /// 控制端要开着麦克风：轮到这个会话了就打开，不然告诉它为什么开不了
    fn open_mic(&mut self) -> Result<()> {
        let status = match mic::open(self.session_id, &self.mic.input) {
            Ok(lease) => {
                let s = lease.status();
                self.mic.lease = Some(lease);
                s
            }
            Err(state) => (state, None),
        };
        self.send_mic(status)
    }

    /// 第 `stream` 路画面的画质：画质设置，短边上限和这一路按显示的大小要的取较严的
    fn stream_settings(&self, stream: usize) -> QualitySettings {
        let mut s = self.settings;
        // 扩展或仅观看时操作者在电脑前，要看到电脑上真实的鼠标位置。
        s.draw_cursor |=
            self.view_only || self.extension.is_some() || self.extended_view.before.is_some();
        if let Some(v) = self.view.get(stream) {
            s.max_short = stricter_short(s.max_short, v.max_short);
        }
        s
    }

    /// 第 0 路画面是哪个显示器
    fn current(&self) -> u8 {
        self.view.first().map_or(0, |v| v.display)
    }

    /// 每一路画面是哪个显示器（`HostMsg::Displays::shown`）
    fn shown(&self) -> Vec<u8> {
        self.view.iter().map(|v| v.display).collect()
    }

    fn displays_msg(&self) -> HostMsg {
        HostMsg::Displays {
            displays: self.displays.clone(),
            current: self.current(),
            shown: self.shown(),
        }
    }

    /// 改看 `view`（[`resolve_view`] 过的）：换了显示器的那几路停掉现在的编码管线、重新开始（新管线从关键帧开始，
    /// 旧的编码帧不能夹在中间），只是大小变了的更新画质，不再看的停掉。返回看的显示器变没变
    async fn apply_view(&mut self, view: Vec<StreamView>) -> bool {
        let diag_t0 = std::time::Instant::now(); // DIAG
        let old = std::mem::replace(&mut self.view, view);
        let moved = old.len() != self.view.len()
            || old
                .iter()
                .zip(&self.view)
                .any(|(a, b)| a.display != b.display);
        if moved {
            if let Some(injector) = &mut self.injector {
                // 按着的鼠标键、按键不要带到另一个显示器上
                injector.release_all();
            }
            let diag_stop = std::time::Instant::now(); // DIAG
            for (stream, (was, now)) in old.iter().zip(&self.view).enumerate() {
                if was.display != now.display
                    && let Some(p) = self.pipelines[stream].take()
                {
                    p.stop().await;
                }
            }
            info!( // DIAG
                took_ms = diag_stop.elapsed().as_millis() as u64,
                "DIAG apply_view: stop old pipelines"
            );
            info!(session_id = self.session_id, view = ?self.view, "showing displays");
        }
        self.sync_video().await;
        info!( // DIAG
            total_ms = diag_t0.elapsed().as_millis() as u64,
            "DIAG apply_view: total"
        );
        moved
    }

    /// 选屏和视频订阅分开：暂停期间仍跟踪显示器和尺寸变化，但不启动采集。
    /// 握手、更新画质、切屏和恢复共用这里，恢复时每一路都按最新设置从关键帧开始。
    async fn sync_video(&mut self) {
        let active = if self.settings.video_paused {
            0
        } else {
            self.view.len()
        };
        self.cursor.lock().unwrap().set_streams(active);
        for slot in &mut self.pipelines[active..] {
            Pipeline::suspend(slot).await;
        }
        for stream in 0..active {
            let settings = self.stream_settings(stream);
            if let Some(p) = &self.pipelines[stream] {
                p.update_settings(settings);
            } else {
                self.pipelines[stream] = Some(Pipeline::start(pipeline::Config {
                    stream: stream as u8,
                    display: self.source(self.view[stream].display),
                    settings,
                    video: self.video[stream].clone(),
                    out: self.out.clone(),
                    flow: self
                        .flows
                        .get(stream as u8)
                        .expect("one per stream")
                        .clone(),
                    cursor: self.cursor.clone(),
                }));
            }
        }
    }

    fn source(&self, index: u8) -> capture::Source {
        #[cfg(target_os = "linux")]
        if let Some(sharing) = &self.sharing {
            return capture::Source::Wayland(
                sharing.session.clone().expect("shared screen"),
                index,
            );
        }
        capture::Source::Display(index)
    }

    fn enable_input(&mut self, injector: InjectorThread) {
        self.injector = Some(injector);
        #[cfg(target_os = "linux")]
        if std::env::var_os("DISPLAY").is_none_or(|v| v.is_empty()) {
            return;
        }
        self.clip = Some(ClipSync::new());
    }

    fn missing_permissions(&self) -> (bool, bool) {
        let (screen, input) = super::missing_permissions();
        (screen, input && !self.view_only)
    }

    #[cfg(target_os = "linux")]
    async fn shared(&mut self, session: wayland::Share) -> Result<()> {
        let input_missing =
            !self.view_only && session.devices() != (wayland::KEYBOARD | wayland::POINTER);
        self.displays = session.displays();
        self.presence
            .confirmed(self.session_id, !self.view_only && self.extension.is_none());
        if !self.view_only && session.devices() != 0 {
            self.enable_input(InjectorThread::wayland(session.clone()));
            self.gamepads.confirmed();
        }
        let sharing = self.sharing.as_mut().expect("Wayland session");
        sharing.session = Some(session);
        let view = resolve_view(&sharing.view, self.displays.len(), MAX_STREAMS);
        let audio = sharing.audio;
        self.apply_view(view).await;
        self.out.send(&self.displays_msg())?;
        self.out
            .send(&notice(permission_notice((false, input_missing))))?;
        if audio {
            self.subscribe_audio()?;
        }
        self.offer_camera()?;
        self.offer_host_mute()?;
        Ok(())
    }

    /// 每一路画面对应的显示器（鼠标坐标按它换算）；列不出显示器时是一个占位的
    fn stream_displays(&self) -> Vec<DisplayInfo> {
        let ds: Vec<DisplayInfo> = self
            .view
            .iter()
            .filter_map(|v| self.displays.get(v.display as usize).cloned())
            .collect();
        if ds.is_empty() {
            vec![fallback_display()]
        } else {
            ds
        }
    }

    fn subscribe_audio(&mut self) -> Result<()> {
        let s = audio::subscribe(self.audio.clone());
        // 别的会话已经在采集、并且正打不开：马上告诉这个控制端
        if let Some(detail) = s.failure() {
            self.out.send(&notice(Notice::AudioFailed { detail }))?;
        }
        self.sound = Some(s);
        Ok(())
    }

    fn offer_host_mute(&self) -> Result<()> {
        // 仅观看、Wayland 只有屏幕授权时都不能改变本机输出。
        if self.injector.is_some() && audio::mute::supported() {
            self.out.send(&HostMsg::HostMute {
                on: false,
                failed: false,
            })?;
        }
        Ok(())
    }

    fn offer_camera(&self) -> Result<()> {
        if camera::SUPPORTED && self.extension.is_none() && self.injector.is_some() {
            self.out.send(&HostMsg::Camera {
                generation: 0,
                state: CameraState::Available,
            })?;
        }
        Ok(())
    }

    /// 只有普通桌面允许标注。锁屏、防窥和仅观看期间不能把笔迹盖到本机屏幕上。
    fn sync_annotations(&mut self, reset: bool) -> Result<()> {
        let allowed = self.identity.is_none()
            && !self.view_only
            && self.injector.is_some()
            && self.extension.is_none()
            && self.extended_view.before.is_none()
            && !self.view.is_empty()
            && !self.screens.privacy().is_some_and(|p| {
                matches!(
                    p.state,
                    PrivacyState::Starting | PrivacyState::On | PrivacyState::ScreenOnly
                )
            });
        #[cfg(windows)]
        let allowed = allowed && super::desktop::user_desktop();
        #[cfg(target_os = "macos")]
        let allowed = allowed && !self.missing.0 && super::macos::screen_locked() != Some(true);
        #[cfg(target_os = "linux")]
        let allowed = allowed && self.sharing.is_none();
        if let Some(msg) = self.annotations.update(allowed, reset) {
            self.out.send(&msg)?;
        }
        Ok(())
    }

    async fn offer_control(&mut self) -> Result<()> {
        self.offer_host_mute()?;
        self.offer_camera()?;
        let status = mic::probe(self.session_id).await;
        self.send_mic(status)?;
        if self.extension.is_none() {
            self.send_display_status(self.screens.extension(false))?;
        }
        let status = tokio::task::spawn_blocking(gamepad::probe)
            .await
            .unwrap_or_else(|_| gamepad::status());
        self.send_gamepad(status)
    }

    async fn change_mode(&mut self, on: bool) -> Result<()> {
        self.view_only = on;
        if let Some((_, _, a)) = &mut self.identity {
            // 本机可能在握手确认前收回权限。
            a.mode = if on {
                SessionMode::ViewOnly
            } else {
                SessionMode::Desktop
            };
        }
        if let Some(gate) = &self.gate {
            gate.mode_changed(self.session_id, on);
        }
        if on {
            // 丢掉注入线程会取消未执行的操作，松开已按下的键。
            self.injector = None;
            self.sync_annotations(false)?;
            self.clip = None;
            self.host_mute = None;
            self.mic.wanted = false;
            self.camera = None;
            self.mic.lease = None;
            self.mic.sent = None;
            self.gamepads = Gamepads::new(self.controller, self.session_id, self.out.clone());
            gamepad::ended(self.session_id, true);
            self.gamepad_sent = None;
            self.privacy_at_start = false;
            self.privacy_sent = None;
            self.extension_sent = None;
            #[cfg(windows)]
            {
                self.virtual_sent = None;
            }
            self.screens.release_control();
        }
        #[cfg(target_os = "linux")]
        if let Some(sharing) = &mut self.sharing {
            if let Some(session) = sharing.session.clone() {
                if !on && session.devices() == 0 {
                    // ScreenCast 授权不包含控制权。重新请求 RemoteDesktop，不能借用仅观看的授权。
                    let mut next = wayland::Sharing::new(self.view.clone(), self.sound.is_some());
                    self.apply_view(Vec::new()).await;
                    self.sound = None;
                    next.confirmed(false, Some(self.controller));
                    self.sharing = Some(next);
                    return self.offer_control().await;
                }
                if !on {
                    self.enable_input(InjectorThread::wayland(session));
                }
            } else {
                if self.identity.is_none() {
                    sharing.confirmed(on, Some(self.controller));
                }
                if !on {
                    return self.offer_control().await;
                }
                return Ok(());
            }
        }
        if self.identity.is_none() {
            if on {
                self.presence.confirmed(self.session_id, false);
            } else {
                if self.injector.is_none() {
                    self.enable_input(InjectorThread::new());
                }
                #[cfg(windows)]
                if let Some(injector) = &mut self.injector {
                    injector.prepare();
                }
                self.screens.confirm_desktop(&self.presence, false);
                self.privacy_changes.mark_changed();
                self.gamepads.confirmed();
            }
        }
        self.sync_video().await;
        if !on {
            self.offer_control().await?;
        }
        Ok(())
    }
}

impl Platform for Desktop {
    type Event = Tick;

    /// 画面确认直接交给那一路画面的在途控制（读任务里调用，不等这里换显示器、重建管线）
    fn acks(&self) -> Arc<dyn Acks> {
        self.flows.clone()
    }

    /// 控制端麦克风的声音（读任务里调用）：打开了麦克风才交给播放线程
    fn mic(&self) -> Option<Arc<dyn MicSink>> {
        if mic::supported() {
            Some(self.mic.input.clone())
        } else {
            None
        }
    }

    async fn start(&mut self, start: Start) -> Result<()> {
        // 不熄屏。屏幕已经熄了的话叫醒它（不然没有新画面）。Windows 要防窥的先不叫：隔离会撤屏，屏保盖好后自己叫；
        // macOS 的防窥采集的还是本机的显示器（调黑了，见 virtual_display），睡着的采集不了，照样叫
        self._awake = Some(power::keep_awake());
        self.privacy_at_start = start.privacy;
        self.wake_deferred = cfg!(windows)
            && !self.view_only
            && self.extension.is_none()
            && self.screens.defer_wake(start.privacy);
        if !self.wake_deferred {
            power::wake_display();
        }
        let (mut displays, codecs, encoder_notice) = tokio::task::spawn_blocking(|| {
            (
                capture::displays(),
                super::encoder::available_codecs(),
                super::encoder::environment_notice(),
            )
        })
        .await
        .unwrap_or_default();
        if displays.is_empty() && self.extension.is_none() && self.screens.can_fill_in() {
            // 本机的显示器关了电源（或者没接）：虚拟显示器马上补上，等它出来再开始，不先告诉控制端"没有显示器"
            info!(
                session_id = self.session_id,
                "no displays, waiting for the virtual display"
            );
            displays = wait_for_displays(virtual_display::APPEAR_WAIT, &self.screens).await;
            if displays.is_empty() {
                warn!(
                    session_id = self.session_id,
                    "no display appeared before the initial wait timed out"
                );
            }
        } else if displays.is_empty() && cfg!(target_os = "macos") {
            // macOS：睡着的显示器可能列不出来（锁屏之后常见），上面刚叫醒它：等它亮起来，同样不先说"没有显示器"
            info!(
                session_id = self.session_id,
                "no displays, waiting for the display to wake up"
            );
            displays = wait_for_displays(WAKE_WAIT, &self.screens).await;
        }
        self.displays = displays;
        let view = if self.extension.is_some() {
            Vec::new()
        } else {
            resolve_view(&start.view, self.displays.len(), MAX_STREAMS)
        };
        let (hostname, os) = crate::sysinfo::host_identity();
        info!(
            session_id = self.session_id,
            displays = self.displays.len(),
            ?view,
            "desktop session starting"
        );
        self.out.send(&HostMsg::Hello(HostHello {
            hostname,
            os,
            version: config::VERSION.to_string(),
            displays: self.displays.clone(),
            current_display: view.first().map_or(0, |v| v.display),
            codecs,
            platform: PLATFORM,
            // 桌面被控端只有鼠标键盘：不接收触摸，也没有手机那样的系统操作（快捷键由控制端发按键）
            touch: false,
            actions: Vec::new(),
            shown: view.iter().map(|v| v.display).collect(),
            // 每个显示器一路：采集、编码各是各的（硬件编码器同时开不了那么多时自己退回软件编码）
            streams: MAX_STREAMS,
            max_virtual_displays: virtual_display::max_virtual_displays(),
        }))?;
        // 门户的屏幕列表要等本机用户选好才有，先发 Hello，不让授权对话框阻塞握手。
        #[cfg(target_os = "linux")]
        let waiting = wayland::active();
        #[cfg(not(target_os = "linux"))]
        let waiting = false;
        #[cfg(target_os = "linux")]
        if waiting {
            self.sharing = Some(wayland::Sharing::new(start.view, start.audio));
        }
        if !waiting && !self.view_only {
            self.enable_input(InjectorThread::new());
        }
        if self.displays.is_empty() && !waiting {
            self.out.send(&notice(Notice::NoDisplays))?;
        }
        // Windows 被标记成了 Windows To Go：只能软件编码，告诉控制端为什么、怎么办
        if let Some(n) = encoder_notice {
            self.out.send(&notice(n))?;
        }
        // 缺少系统权限（macOS）：告诉控制端为什么没有画面 / 不能操作；之后权限有变化时再发
        self.missing = self.missing_permissions();
        if self.missing != (false, false) {
            self.out.send(&notice(permission_notice(self.missing)))?;
        }
        // 开始时的画质和看哪几个显示器在握手里：编码器一开始就按它建，不用先建一个默认的、等设置到了再重建
        self.settings = start.settings;
        self.apply_view(view).await;
        if start.audio && !waiting {
            self.subscribe_audio()?;
        }
        // Windows：开始就告诉控制端锁屏状态（锁着的话控制端马上显示"解锁"；之后状态变了 poll 再报）
        #[cfg(windows)]
        self.send_lock()?;
        if self.view_only {
            return Ok(());
        }
        self.offer_control().await
    }

    /// 控制端确认了握手：是真的在连（重放的握手消息走不到这里），这时才在托盘里显示它、
    /// 应用本机的防窥策略和控制端的重连状态（见 [`virtual_display`]）
    fn confirmed(&mut self) {
        let position = self
            .identity
            .as_ref()
            .and_then(|(_, _, a)| a.extension_position)
            .unwrap_or_default();
        #[cfg(target_os = "linux")]
        let controller = self.identity.as_ref().map(|(_, _, a)| a.key);
        if let Some((gate, ip, admitted)) = self.identity.take() {
            gate.admitted(self.session_id, ip, &admitted);
            self.gate = Some(gate);
        }
        #[cfg(target_os = "linux")]
        if let Some(sharing) = &mut self.sharing {
            // 还没同意共享不算远程控制：取消授权不能导致锁屏。
            sharing.confirmed(self.view_only, controller);
            return;
        }
        if self.view_only || self.extension.is_some() {
            self.presence.confirmed(self.session_id, false);
        } else {
            self.screens
                .confirm_desktop(&self.presence, self.privacy_at_start);
            // 本轮手动关过防窥，或者握手期间改为禁止：像普通连接一样唤醒。
            // 尝试防窥但失败时不主动点亮本机屏幕。
            if self.wake_deferred
                && self.screens.privacy().is_some_and(|p| {
                    matches!(p.state, PrivacyState::Off | PrivacyState::NotAllowed)
                })
            {
                power::wake_display();
            }
            // 这时才发初始状态，不先发一个 off 把控制端的重连开关清掉。
            self.privacy_changes.mark_changed();
        }
        #[cfg(windows)]
        if let Some(injector) = &mut self.injector {
            injector.prepare();
        }
        // 这个控制端的手柄（断线重连的：还插着的那几个）从现在起归这个会话
        if !self.view_only {
            self.gamepads.confirmed();
        }
        // 小键盘注入的是物理扫描码：NumLock 关着时，Windows 会把数字键当成 Home / 方向键。
        // macOS 控制端没有 NumLock 键（小键盘的 Clear 发过来的是 NumLock），会话确认后
        // 这里把被控端的 NumLock 打开；已经开着就不动，免得反过来关掉。
        #[cfg(windows)]
        if !self.view_only && !super::input::numlock_on() && self.injector.is_some() {
            info!(
                session_id = self.session_id,
                "turning NumLock on for keypad input"
            );
            let displays = self.stream_displays();
            if let Some(injector) = &mut self.injector {
                injector.handle(
                    vec![
                        InputEvent::Key {
                            code: "NumLock".into(),
                            down: true,
                            caps_lock: None,
                        },
                        InputEvent::Key {
                            code: "NumLock".into(),
                            down: false,
                            caps_lock: None,
                        },
                    ],
                    &displays,
                );
            }
        }
        if let Some(size) = self.extension {
            self.screens.set_extension(
                true,
                Some(virtual_display::ExtensionLayout { size, position }),
            );
        }
        #[cfg(target_os = "macos")]
        {
            self._wifi = Some(crate::awdl::session());
        }
    }

    async fn request(&mut self, req: Request) -> Result<()> {
        #[cfg(target_os = "linux")]
        if !matches!(req, Request::ViewOnly(_))
            && let Some(sharing) = &mut self.sharing
            && sharing.session.is_none()
        {
            // 只记住观看偏好。授权前收到的输入不能在同意之后补放，也不读写剪贴板。
            match req {
                Request::Settings(s) => self.settings = s,
                Request::View(view) => sharing.view = view,
                Request::Audio(audio) => sharing.audio = audio,
                Request::ClipboardFiles(offer) => offer.ready(),
                _ => {}
            }
            return Ok(());
        }
        match req {
            Request::ViewOnly(on) => self.change_mode(on).await?,
            Request::Annotate { generation, action } => {
                self.sync_annotations(false)?;
                self.annotations
                    .apply(generation, action, &self.displays, &self.view);
            }
            Request::View(_) | Request::Privacy(_) | Request::Extend(_)
                if self.extension.is_some() => {}
            Request::Input(_) if self.extension.is_some() && self.view.is_empty() => {}
            // 只有 ScreenCast 的会话只能看，手柄和麦克风也不能用来操作本机。
            Request::Input(_) | Request::Mic(_) if self.injector.is_none() => {}
            // 解锁要注入按键：注入线程没起来（线程起不来、仅观看的会话到不了这里）就什么也不做
            #[cfg(windows)]
            Request::Unlock(_) if self.injector.is_none() => {}
            // 非 Windows 平台没有解锁实现（unlock 模块仅 Windows），什么都不做
            #[cfg(not(windows))]
            Request::Unlock(_) => {}
            Request::Camera(_) | Request::CameraFrame { .. }
                if self.injector.is_none() || self.view_only || self.extension.is_some() => {}
            Request::Camera(0) => self.camera = None,
            Request::Camera(generation) => {
                if self.camera.is_none() {
                    match camera::Camera::webcam(generation) {
                        Ok(device) => self.camera = Some(device),
                        Err(state) => self.out.send(&HostMsg::Camera { generation, state })?,
                    }
                }
            }
            Request::CameraFrame { generation, jpeg } => {
                if let Some(device) = &self.camera
                    && generation == device.generation
                {
                    device.push(jpeg);
                }
            }
            // 晚到太久的输入已经换成了"释放所有按键"。交给注入线程就返回：在这里等它注入完的话，
            // 这期间 Pong、画面的确认、本机用户的断开都处理不了（见 input::thread）
            Request::Input(mut events) => {
                // 手柄不经过注入线程（那里可能正慢慢地输入一长段文字），直接交给虚拟手柄；"释放所有按键"两边都要
                if gamepad::involves_gamepads(&events) {
                    self.gamepads.handle(&events);
                    events.retain(|e| {
                        !matches!(
                            e,
                            InputEvent::Gamepad { .. } | InputEvent::GamepadRemoved { .. }
                        )
                    });
                }
                if !events.is_empty() {
                    let displays = self.stream_displays();
                    if let Some(injector) = &mut self.injector {
                        injector.handle(events, &displays);
                    }
                }
            }
            Request::Settings(s) => {
                self.settings = s;
                self.sync_video().await;
            }
            // 控制端要的：那一路；被控端自己要的（直连断了）：每一路
            Request::Keyframe(Some((stream, after))) => {
                if let Some(Some(p)) = self.pipelines.get(stream as usize) {
                    p.request_keyframe(Some(after));
                }
            }
            Request::Keyframe(None) => {
                for p in self.pipelines.iter().flatten() {
                    p.request_keyframe(None);
                }
            }
            // 扩展期间固定看新屏，晚到的普通选屏请求不能把画面切回主屏
            Request::View(_) if self.extended_view.before.is_some() => {}
            Request::View(view) => {
                let view = resolve_view(&view, self.displays.len(), MAX_STREAMS);
                if view != self.view && self.apply_view(view).await {
                    self.out.send(&self.displays_msg())?;
                    self.sync_annotations(true)?;
                }
            }
            Request::Clipboard(text) => {
                if let Some(clip) = &self.clip {
                    clip.apply(text);
                }
            }
            // 控制端复制了文件：放进本机剪贴板，粘贴时才取（见 crate::clipfiles）
            Request::ClipboardFiles(offer) => match &self.clip {
                Some(clip) => clip.apply_files(offer),
                None => offer.ready(),
            },
            Request::Audio(enabled) => {
                if !enabled {
                    self.sound = None;
                } else if self.sound.is_none() {
                    self.subscribe_audio()?;
                }
            }
            Request::HostMute(on) => {
                if self.view_only || self.injector.is_none() || !audio::mute::supported() {
                    return Ok(());
                }
                if !on {
                    self.host_mute = None;
                    self.offer_host_mute()?;
                } else if self.host_mute.is_none() {
                    match audio::mute::Lease::acquire() {
                        Ok(lease) => self.host_mute = Some(lease),
                        Err(e) => {
                            warn!("can't start muting the audio output: {e:#}");
                            self.out.send(&HostMsg::HostMute {
                                on: false,
                                failed: true,
                            })?;
                        }
                    }
                }
            }
            Request::Privacy(on) => {
                // 请求都在控制端的确认之后，只是可能比 `confirmed` 先处理：打开防窥的会话一定要算数，
                // 它结束了才会退出防窥（见 ending）
                self.presence.confirmed(self.session_id, true);
                self.privacy_at_start = false; // 手动操作比握手里的状态新
                self.screens.set_privacy(on);
            }
            Request::Extend(on) => {
                if self.extension_sent.is_some() {
                    self.screens.set_extension(on, None);
                    self.refresh_displays().await?;
                }
            }
            Request::OrientExtension(landscape) => {
                if self.extension.is_some()
                    && let Some(size) = self.screens.orient_extension(landscape)
                {
                    self.extension = Some(size);
                    self.send_display_status(Some(ExtensionState::Starting))?;
                    // 即便显示器编号不变也要停掉旧采集、释放输入。等新尺寸枚举到后再开。
                    self.apply_view(Vec::new()).await;
                    self.refresh_displays().await?;
                }
            }
            Request::PositionExtension(position) => {
                if self.extension.is_some() && !self.view_only && self.identity.is_none() {
                    self.screens.position_extension(position);
                }
            }
            Request::VirtualDisplay(_settings) => {
                #[cfg(windows)]
                if self.virtual_sent.is_some() && self.identity.is_none() && !self.view_only {
                    self.screens
                        .configure_virtual_display(self.extension.is_some(), _settings);
                }
            }
            // 显式布局（`ControllerMsg::VirtualLayout` n(24)）：本机还没有声明式引擎，收到就忽略
            Request::VirtualLayout(_) => {}
            Request::AddVirtualDisplay => {
                // 控制端在 tab 上点“+”时才会发这个（无屏时由被控端自动补屏，不再靠控制端发命令）：
                // 同步加不上就把原因回给发起的会话，别让它白等超时
                if let Err(detail) = self.screens.add_virtual_display() {
                    self.out.send(&notice(Notice::VirtualDisplayFailed {
                        detail,
                        action: VirtualDisplayAction::Add,
                    }))?;
                }
            }
            Request::RemoveVirtualDisplay(index) => {
                if let Err(detail) = self.screens.remove_virtual_display(index) {
                    self.out.send(&notice(Notice::VirtualDisplayFailed {
                        detail,
                        action: VirtualDisplayAction::Remove,
                    }))?;
                }
            }
            // 终端会话的请求由会话自己处理（见 airhand_link::host::terminal），到不了这里
            Request::Terminal(_) | Request::Application(_) | Request::ResizeApplication { .. } => {}
            // 文件面板（见 airhand_proto::files 的"文件面板"）：被控端建可浏览的根、回答开没开
            Request::FilePanel(panel) => match panel {
                FilePanelRequest::Open => {
                    // 本机用户关掉了，或者被控端是 SYSTEM 的服务（见 file_panel::offered）
                    if !super::file_panel::offered() {
                        // 被控端是 SYSTEM 的被控端、文件传输开着但托盘没连着：可能只是还没起来
                        // （登录项被挡、托盘退出了）。在控制台会话里以登录用户的身份拉起它、
                        // 等它连上（见 winsvc::launch）；还是连不上（没有人登录等）照旧拒绝
                        #[cfg(windows)]
                        if super::file_panel::allowed() && super::file_panel::agent_mode() {
                            crate::winsvc::launch::ensure_tray(crate::winsvc::panel::connected)
                                .await;
                        }
                        if !super::file_panel::offered() {
                            self.out.send(&HostMsg::FilePanel(Some(FilePanelEvent::Refused {
                                error: FileError::Denied,
                            })))?;
                            return Ok(());
                        }
                    }
                    // SYSTEM 服务里的被控端没有登录用户的目录可浏览：交给托盘以登录用户的
                    // 身份做（见 winsvc::panel）。offered() 已核对过托盘连着；中途断了一样不提
                    #[cfg(windows)]
                    let provider: Arc<dyn airhand_link::files::Provider> =
                        if super::file_panel::agent_mode() {
                            match crate::winsvc::panel::provider().await {
                                Some(p) => p,
                                None => {
                                    self.out.send(&HostMsg::FilePanel(Some(
                                        FilePanelEvent::Refused {
                                            error: FileError::Denied,
                                        },
                                    )))?;
                                    return Ok(());
                                }
                            }
                        } else {
                            match panel_provider().await {
                                Ok(p) => p,
                                Err(e) => {
                                    self.out.send(&HostMsg::FilePanel(Some(
                                        FilePanelEvent::Refused { error: e },
                                    )))?;
                                    return Ok(());
                                }
                            }
                        };
                    // 进程内的被控端就是登录用户，直接读本地目录（非 Windows 平台没有服务模式）
                    #[cfg(not(windows))]
                    let provider = match panel_provider().await {
                        Ok(p) => p,
                        Err(e) => {
                            self.out
                                .send(&HostMsg::FilePanel(Some(FilePanelEvent::Refused {
                                    error: e,
                                })))?;
                            return Ok(());
                        }
                    };
                    let opened = self
                        .files
                        .as_ref()
                        .and_then(|f| f.open_panel(provider))
                        .is_some();
                    self.out.send(&HostMsg::FilePanel(Some(if opened {
                        FilePanelEvent::Opened
                    } else {
                        // 文件通道不可用，或者会话马上就要结束了
                        FilePanelEvent::Refused {
                            error: FileError::Closed,
                        }
                    })))?;
                }
                FilePanelRequest::Close => {
                    if let Some(f) = &self.files {
                        f.close_panel();
                    }
                }
            },
            // 控制端请被控端解锁锁屏（见 super::unlock）：凭据和顺序随请求来（控制端自己存的），
            // 锁屏状态由 poll 定时报，这里只管"解"。仅观看的会话到不了这里（airhand-link 不放行 Request::Unlock）
            // 非 Windows 平台没有解锁实现（unlock 模块仅 Windows），走前面 Request::Unlock(_) 的 no-op 分支
            #[cfg(windows)]
            Request::Unlock(req) => {
                let displays = self.stream_displays();
                self.unlock.request(&self.out, &displays, req);
            }
            Request::Mic(enabled) => {
                self.mic.wanted = enabled;
                if enabled && self.mic.lease.is_none() {
                    self.open_mic()?;
                } else if !enabled {
                    // 放开设备，别的会话就能用了
                    self.mic.lease = None;
                    let status = mic::probe(self.session_id).await;
                    self.send_mic(status)?;
                }
            }
        }
        Ok(())
    }

    async fn next_event(&mut self) -> Tick {
        let sharing = async {
            #[cfg(target_os = "linux")]
            if let Some(sharing) = &mut self.sharing {
                return Tick::Wayland(sharing.next().await);
            }
            std::future::pending().await
        };
        // Windows：定时看锁屏状态（见 super::unlock）。别的平台没有这一项，永远不醒
        let lock = async {
            #[cfg(windows)]
            {
                self.lock_tick.tick().await;
                Tick::Lock
            }
            #[cfg(not(windows))]
            std::future::pending().await
        };
        tokio::select! {
            event = sharing => event,
            _ = self.clip_tick.tick(), if self.clip.is_some() => Tick::Clipboard,
            // 声音采集打不开 / 恢复了（只在控制端开着声音时）
            failure = audio_failure(&mut self.sound) => Tick::Audio(failure),
            muted = audio::mute::Lease::changed(&mut self.host_mute) => Tick::HostMute(muted),
            _ = self.permission_tick.tick() => Tick::Permissions,
            _ = self.display_tick.tick() => Tick::Displays,
            status = mic_changed(&mut self.mic.lease) => Tick::Mic(status),
            state = camera::changed(&mut self.camera) => Tick::Camera(state),
            // 只关心别的会话放开了麦克风：自己打开、放开的时候不在等
            _ = self.mic.owner.changed(), if !self.view_only && self.mic.waiting() => Tick::MicCheck,
            // 本机用户关掉 / 打开了"允许文件传输"；服务模式里托盘中途断了连接
            _ = self.file_panel_allowed.changed(), if self.files.is_some() => Tick::FilePanel,
            _ = self.file_tray.changed(), if self.files.is_some() => Tick::FilePanel,
            _ = self.mic.tick.tick(), if self.mic.missing() => Tick::MicCheck,
            _ = self.privacy_changes.changed(), if self.identity.is_none() && !self.view_only && self.extension.is_none() => Tick::Privacy,
            // 异步补屏失败：把被控端的具体原因回给控制端，别让它只等超时。
            // 只看不给操作的会话（view_only）不加屏也不需要知道补屏失败
            _ = self.virtual_failures.changed(), if !self.view_only => Tick::VirtualDisplayFailed,
            // 虚拟显示器改了显示设置：马上重新列出显示器，不等定时检查
            _ = self.display_changes.changed() => Tick::Displays,
            () = awdl_due(&mut self.awdl_tick) => Tick::Awdl,
            Ok(()) = self.gamepad_changes.changed(), if !self.view_only => Tick::Gamepad,
            _ = self.gamepad_tick.tick(), if self.gamepad_sent.as_ref().is_some_and(gamepad::missing) => {
                Tick::GamepadCheck
            }
            // 锁屏状态（见 super::unlock）。仅观看的会话也报（控制端要显示"被控端锁屏了"），
            // 但注入了解不了锁：请求在 request() 里被拦下
            event = lock => event,
        }
    }

    async fn event(&mut self, tick: Tick) -> Result<Option<ByeReason>> {
        let session_id = self.session_id;
        match tick {
            #[cfg(target_os = "linux")]
            Tick::Wayland(event) => match event {
                wayland::Event::Waiting => {
                    self.out
                        .send(&notice(permission_notice((true, !self.view_only))))?;
                }
                wayland::Event::Started(session) => self.shared(session).await?,
                wayland::Event::Layout(desktop) => {
                    // 输出拔插时同一个序号可能已是另一个 wl_output，必须连采集源一起换。
                    let view = follow_view(&self.displays, &self.view, &desktop.displays, None);
                    self.apply_view(Vec::new()).await;
                    self.displays = desktop.displays.clone();
                    self.sharing.as_mut().unwrap().session = Some(wayland::Share::Wlr(desktop));
                    self.apply_view(view).await;
                    self.out.send(&self.displays_msg())?;
                }
                // 取消或撤销授权算本机断开；即使控制端不回应，也要停止整个会话。
                wayland::Event::Closed => return Ok(Some(ByeReason::Kicked)),
                wayland::Event::Failed => {
                    self._awake = None;
                    self.out.send(&notice(permission_notice((false, false))))?;
                    self.out.send(&notice(Notice::Wayland))?;
                }
            },
            Tick::Clipboard => match self.clip.as_mut().and_then(ClipSync::poll) {
                // 走大块通道：1 MiB 的剪贴板不挡控制消息。网络慢、前面排满了就丢掉这一次
                Some(Clip::Text(text)) => {
                    if let Some(f) = &self.files {
                        f.withdraw();
                    }
                    if let Err(e) = self.out.send(&HostMsg::Clipboard { text }) {
                        warn!(session_id, "dropped a clipboard update: {e:#}");
                    }
                }
                Some(Clip::Image { png, .. }) => {
                    if let Some(f) = &self.files {
                        f.offer_image(png);
                    }
                }
                // 本机复制了文件：只发清单，控制端粘贴时才来取。
                Some(Clip::Files(paths)) => {
                    if let Some(f) = self.files.clone()
                        && let Some(provider) = super::clip_provider(paths).await
                    {
                        f.offer(provider);
                    }
                }
                None => {}
            },
            Tick::Audio(failure) => {
                self.out.send(&notice(match failure {
                    Some(detail) => Notice::AudioFailed { detail },
                    None => Notice::AudioRecovered,
                }))?;
            }
            Tick::HostMute(muted) => {
                self.out.send(&HostMsg::HostMute {
                    on: true,
                    failed: !muted,
                })?;
            }
            // 本机用户在托盘里关掉了"允许文件传输"，或者服务模式里托盘断了连接：
            // 在途的上传停下（权限撤了 / 没人做文件操作了就不能再写盘），开着的面板
            // 马上撤下（之后的上传也会被拒绝），并告诉控制端把面板界面关掉
            Tick::FilePanel => {
                if !super::file_panel::offered() && let Some(f) = &self.files {
                    f.cancel_uploads();
                    if f.panel_open() {
                        info!(session_id, "file transfer is no longer offered: closing the file panel");
                        f.close_panel();
                        self.out
                            .send(&HostMsg::FilePanel(Some(FilePanelEvent::Closed)))?;
                    }
                }
            }
            // 例如本机用户在会话中途打开了"辅助功能"：更新（两项都授予时撤下）控制端的提示
            Tick::Permissions => {
                let now = self.missing_permissions();
                if now != self.missing {
                    info!(
                        session_id,
                        screen = !now.0,
                        input = !now.1,
                        "permissions changed"
                    );
                    self.missing = now;
                    self.out.send(&notice(permission_notice(now)))?;
                }
            }
            // 显示器变了：鼠标坐标是按这里的列表换算的，旧列表会让点击落到别的位置
            // （例如把显示器转成竖屏后宽高对调）。更新列表并告诉控制端；采集线程自己会重新打开。
            // 正在看的显示器换了序号就跟着它走，被拔掉了就改看主显示器
            Tick::Displays => {
                #[cfg(target_os = "linux")]
                if let Some(sharing) = &self.sharing {
                    if let Some(wayland::Share::Portal(s)) = &sharing.session {
                        // 只有门户没给逻辑尺寸的屏幕需要用实际帧大小更新；屏幕列表在授权期间固定。
                        let now = s.displays();
                        if now != self.displays {
                            self.displays = now;
                            self.out.send(&self.displays_msg())?;
                        }
                    }
                    return Ok(None);
                }
                self.refresh_displays().await?;
            }
            Tick::Mic(status) => self.send_mic(status)?,
            Tick::Camera(state) => {
                if let Some(camera) = &self.camera {
                    self.out.send(&HostMsg::Camera {
                        generation: camera.generation,
                        state,
                    })?;
                }
                if !matches!(state, CameraState::Ready | CameraState::Streaming) {
                    self.camera = None;
                }
            }
            Tick::Privacy => {
                self.send_privacy()?;
                self.sync_annotations(false)?;
            }
            Tick::VirtualDisplayFailed => {
                // 失败可能属于别的会话的加屏请求：只转给发起的那个会话；
                // 拓扑维护失败没有具体请求（sid 为 None），广播
                if let Some((sid, action, detail)) = self.virtual_failures.borrow_and_update().clone()
                    && sid.is_none_or(|s| s == self.session_id)
                {
                    self.out
                        .send(&notice(Notice::VirtualDisplayFailed { detail, action }))?;
                }
            }
            Tick::Gamepad => {
                let status = self.gamepad_changes.borrow_and_update().clone();
                self.send_gamepad(status)?;
            }
            // 装好了驱动的话，状态随之变成能接（Tick::Gamepad 再告诉控制端）
            Tick::GamepadCheck => {
                let _ = tokio::task::spawn_blocking(gamepad::probe).await;
            }
            // 锁屏状态变了告诉控制端；解不解锁由控制端决定（见 super::unlock）
            #[cfg(windows)]
            Tick::Lock => {
                self.unlock.poll(&self.out);
            }
            // 插上 / 拔掉网线、暂停 / 恢复了 AWDL：提示控制端，或者撤下提示
            Tick::Awdl => {
                let active = tokio::task::spawn_blocking(super::awdl_hint)
                    .await
                    .unwrap_or(false);
                if active != self.awdl_told {
                    info!(session_id, active, "Wi-Fi shared with AWDL");
                    self.awdl_told = active;
                    self.out.send(&notice(Notice::Awdl { active }))?;
                }
            }
            // 能用了的话：控制端一直想开着就打开，不然告诉它现在能开了
            Tick::MicCheck => {
                if self.mic.wanted {
                    self.open_mic()?;
                } else {
                    let status = mic::probe(self.session_id).await;
                    self.send_mic(status)?;
                }
            }
        }
        Ok(None)
    }

    /// 在看的任何一路画面很久没有确认了
    fn video_stalled(&self) -> bool {
        self.pipelines
            .iter()
            .enumerate()
            .filter(|(_, p)| p.is_some())
            .any(|(stream, _)| {
                self.flows
                    .get(stream as u8)
                    .is_some_and(|f| f.ack_stalled())
            })
    }

    async fn stop(mut self) {
        self.annotations = Annotations::default();
        self.camera = None;
        if let Some(injector) = &mut self.injector {
            injector.cancel();
        }
        // 解锁线程停下来，不再往下注入（见 super::unlock）
        #[cfg(windows)]
        self.unlock.cancel();
        #[cfg(target_os = "linux")]
        {
            self.sharing = None;
        }
        // 先停掉还拿着画面 / 声音发送端的东西，写任务才能把排着队的（例如 Bye）发完
        for p in self.pipelines.iter_mut().filter_map(Option::take) {
            p.stop().await;
        }
        self.sound = None;
        self.mic.lease = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(index: u8, name: &str, x: i32, w: u32, h: u32) -> DisplayInfo {
        DisplayInfo {
            index,
            name: name.into(),
            x,
            y: 0,
            width: w,
            height: h,
            primary: index == 0,
            virtual_display: false,
        }
    }

    fn view(displays: &[u8]) -> Vec<StreamView> {
        displays.iter().copied().map(StreamView::display).collect()
    }

    #[test]
    fn extension_follows_its_own_display_and_restores_the_previous_streams() {
        let mut mode = ExtendedView::default();
        let mut screens = vec![d(0, "Main", 0, 1920, 1080), d(1, "Other", 1920, 1600, 900)];
        let mut original = view(&[1, 0]);
        original[0].max_short = 720;
        let vd = VirtualScreen {
            extension: Some("Airhand".into()),
            ..Default::default()
        };
        assert_eq!(extension_index(&screens, &vd, None), None);
        let mirrored = [screens[0].clone(), d(1, "Airhand", 0, 1920, 1080)];
        assert_eq!(extension_index(&mirrored, &vd, None), None);
        assert_eq!(
            extension_index(&[d(0, "Airhand", 0, 1920, 1080)], &vd, None),
            None
        );
        let old = screens.clone();
        screens.push(d(2, "Airhand", 3520, 1920, 1080));
        let selected = mode.select(
            &old,
            &original,
            &screens,
            None,
            extension_index(&screens, &vd, None),
        );
        assert_eq!(selected, view(&[2]));
        // 新屏换到了左边，原有的副屏成了 2。不能用刚看到的临时视图覆盖之前保存的视图
        let moved = vec![
            old[0].clone(),
            d(1, "Airhand", -1920, 1920, 1080),
            d(2, "Other", 1920, 1600, 900),
        ];
        let selected = mode.select(
            &screens,
            &selected,
            &moved,
            None,
            extension_index(&moved, &vd, None),
        );
        assert_eq!(selected, view(&[1]));
        original[0].display = 2;
        assert_eq!(mode.select(&moved, &selected, &moved, None, None), original);
        assert!(mode.before.is_none());
    }

    #[test]
    fn dedicated_extension_waits_for_the_requested_mode() {
        let screen = VirtualScreen {
            extension: Some("VD".into()),
            ..Default::default()
        };
        let size = Some(ExtensionResolution {
            width: 1080,
            height: 2400,
        });
        let mut screens = vec![d(0, "Main", 0, 1080, 2400), d(1, "VD", 1080, 1920, 1080)];
        assert_eq!(extension_index(&screens, &screen, size), None);
        screens[1] = d(1, "VD", 1080, 1080, 2400);
        assert_eq!(extension_index(&screens, &screen, size), Some(1));
        screens.pop();
        assert_eq!(extension_index(&screens, &screen, size), None);
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn waiting_for_wayland_only_keeps_viewing_preferences() {
        let (out, mut control, _bulk) = airhand_link::host::queue::channel();
        let senders = Senders {
            out,
            video: vec![],
            audio: mpsc::channel(1).0,
            files: None,
        };
        let mut desktop = Desktop::new(
            42,
            senders,
            ending::Slot::default(),
            [0; 32],
            SessionMode::Desktop,
        );
        desktop.sharing = Some(wayland::Sharing::new(Vec::new(), false));
        for request in [
            Request::View(view(&[1])),
            Request::Audio(true),
            Request::Mic(true),
            Request::Camera(1),
            Request::Input(vec![InputEvent::ReleaseAll]),
        ] {
            desktop.request(request).await.unwrap();
        }
        desktop.event(Tick::Displays).await.unwrap();
        let portal = desktop.sharing.as_ref().unwrap();
        assert_eq!(portal.view, view(&[1]));
        assert!(portal.audio);
        assert!(desktop.view.is_empty() && desktop.displays.is_empty());
        assert!(desktop.sound.is_none() && !desktop.mic.wanted);
        assert!(desktop.camera.is_none());
        assert!(desktop.injector.is_none() && desktop.clip.is_none());
        assert!(control.try_recv().is_none());
        let closed = Tick::Wayland(wayland::Event::Closed);
        assert_eq!(
            desktop.event(closed).await.unwrap(),
            Some(ByeReason::Kicked)
        );
    }

    #[test]
    fn follows_the_displays_being_shown() {
        let old = [
            d(0, "DISPLAY1", 0, 1920, 1080),
            d(1, "DISPLAY2", 1920, 1920, 1080),
        ];
        // 转成竖屏：序号不变
        let rotated = [
            d(0, "DISPLAY1", 0, 1920, 1080),
            d(1, "DISPLAY2", 1920, 1080, 1920),
        ];
        assert_eq!(follow_view(&old, &view(&[1]), &rotated, None), view(&[1]));
        // 在左边插了一个显示器，正在看的那个排到了后面；两个都在看时两路各跟各的
        let plugged = [
            d(0, "DISPLAY1", 0, 1920, 1080),
            d(1, "DISPLAY3", 1920, 1280, 1024),
            d(2, "DISPLAY2", 3200, 1920, 1080),
        ];
        assert_eq!(follow_view(&old, &view(&[1]), &plugged, None), view(&[2]));
        assert_eq!(
            follow_view(&old, &view(&[0, 1]), &plugged, None),
            view(&[0, 2])
        );
        // 每一路的大小跟着它走
        let sized = [
            StreamView::display(0),
            StreamView {
                display: 1,
                max_short: 720,
            },
        ];
        assert_eq!(
            follow_view(&old, &sized, &plugged, None),
            [
                StreamView::display(0),
                StreamView {
                    display: 2,
                    max_short: 720
                }
            ]
        );
        // 正在看的被拔掉了：只看它的时候改看主显示器，还看着别的显示器就不要这一路了
        assert_eq!(follow_view(&old, &view(&[1]), &old[..1], None), view(&[0]));
        assert_eq!(
            follow_view(&old, &view(&[1, 0]), &old[..1], None),
            view(&[0])
        );
        // 序号本来就不对
        assert_eq!(follow_view(&old, &view(&[7]), &old, None), view(&[0]));
    }

    /// 补屏的时候本机的显示器回到了桌面上：不再跟着马上就要停用的虚拟显示器，改看本机的（不管谁排在前面）；
    /// 只剩虚拟显示器的时候照常跟着它
    #[test]
    fn leaves_the_fill_in_display_when_a_monitor_is_back() {
        let filling = [d(0, "DISPLAY19", 0, 3840, 2160)];
        let back = [
            d(0, "DISPLAY1", 0, 3840, 2160),
            d(1, "DISPLAY19", 3840, 1920, 1080),
        ];
        assert_eq!(
            follow_view(&filling, &view(&[0]), &back, Some("DISPLAY19")),
            view(&[0])
        );
        let back_behind = [
            d(0, "DISPLAY19", 0, 1920, 1080),
            d(1, "DISPLAY1", 1920, 3840, 2160),
        ];
        assert_eq!(
            follow_view(&filling, &view(&[0]), &back_behind, Some("DISPLAY19")),
            view(&[1])
        );
        // 不知道哪个是补屏的：和以前一样跟着名字走
        assert_eq!(follow_view(&filling, &view(&[0]), &back, None), view(&[1]));
        // 分辨率变了，还是只有它
        let resized = [d(0, "DISPLAY19", 0, 1920, 1080)];
        assert_eq!(
            follow_view(&filling, &view(&[0]), &resized, Some("DISPLAY19")),
            view(&[0])
        );
    }
}
