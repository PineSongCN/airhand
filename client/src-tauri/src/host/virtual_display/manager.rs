//! 管理虚拟显示器的线程（Windows）：每一轮看一眼现在的样子，按 [`Plan`] 走一步（见 `super::plan`）。
//!
//! 有会话的时候第一个会话加入时启动，进程退出时（[`super::shutdown`]）恢复原样再结束。改显示设置、启用停用设备
//! 都要几百毫秒到几秒，放在自己的线程上，不挡会话的任务；改完了告诉会话（`Hub::displays`），
//! 会话马上重新列出显示器，不等定时检查。

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use airhand_proto::session::{
    VirtualDisplayAction, VirtualDisplaySettings as Settings, VirtualDisplayState as State,
    VirtualDisplayStatus as Status,
};
use tracing::{debug, error, info, warn};

use super::block::Blocker;
use super::plan::{Capture, Facts, Plan, Step, Wants, desired};
use super::{
    ExtensionLayout, ExtensionResolution, HUB, Mode, device, displays_changed as bump, fail, gpu,
    saver, topology,
};
use crate::host::{capture, desktop, dpi_aware};

/// 有事的时候多久看一次（启用之后等它出来、改完设置之后看结果）
const BUSY: Duration = Duration::from_millis(500);
/// 有会话的时候多久看一次（发现显示器关了电源）
const WATCH: Duration = Duration::from_secs(1);
/// 没事的时候多久看一次（有会话加入、开关防窥都会马上叫醒它）
const IDLE: Duration = Duration::from_secs(30);
/// 启用之后这么久虚拟显示器还没出来，防窥就算失败
const APPEAR: Duration = Duration::from_secs(15);
/// 查不到显示设置时，先这么多次每 [`BUSY`] 再看一次，之后每 5 秒
const LOOK_TRIES: u32 = 10;
/// 连着这么多轮都要"只留虚拟显示器"（改不成，或者改完了又被放回去），防窥就算失败
const MAX_FAILURES: u32 = 4;

// ── 诊断（2026-12-23 加、定位 manager 卡死用；2026-12-24 拍板保留 phase/watchdog 这套
// 事件级诊断提交，只去掉每轮循环的 tick 日志——它是唯一持续写入的开销，心跳已覆盖）──
// PHASE 记录走到哪个检查点，PHASE_SEQ 每进一个检查点 +1。独立 watchdog 每 2s 看一次：
// SEQ 超过 6s 没变 ⇒ manager 卡在上次报的检查点里。phase 12 是 wait() 的 condvar 睡眠
// （合法时长可到 IDLE=30s），不判卡死。
static PHASE: AtomicUsize = AtomicUsize::new(0);
static PHASE_SEQ: AtomicU64 = AtomicU64::new(0);

const PHASE_NAMES: [&str; 16] = [
    "0-tick-entry",
    "1-after-wants-snapshot",
    "2-after-desktop-follow",
    "3-after-device-enabled",
    "4-after-topology-facts",
    "5-after-step",
    "6-enable-after-write_settings",
    "7-enable-after-set_enabled",
    "8-enable-after-bump",
    "9-tail-after-wants-lock",
    "10-tail-after-publish",
    "11-wait-entry",
    "12-wait-inside-condvar",
    "13-wait-returned",
    "14-post-loop-before-drop-blocker",
    "15-post-loop-after-drop-blocker",
];

fn set_phase(p: usize) {
    PHASE.store(p, Ordering::Relaxed);
    PHASE_SEQ.fetch_add(1, Ordering::Relaxed);
}

fn spawn_watchdog() {
    if let Err(e) = std::thread::Builder::new()
        .name("airhand-vdd-watchdog".into())
        .spawn(|| {
            let mut last_seq = u64::MAX;
            let mut stuck = 0u32;
            let mut polls = 0u32;
            let mut held = 0u32;
            loop {
                std::thread::sleep(Duration::from_secs(2));
                polls += 1;
                let seq = PHASE_SEQ.load(Ordering::Relaxed);
                let phase = PHASE.load(Ordering::Relaxed);
                // wants 锁探针：合法持锁都是微秒级，连续 3 个 poll（6s+）拿不到 ⇒ 有人持锁卡死
                if HUB.wants.try_lock().is_ok() {
                    held = 0;
                } else {
                    held += 1;
                    if held == 3 || held.is_multiple_of(15) {
                        error!(
                            phase,
                            name = PHASE_NAMES.get(phase).copied().unwrap_or("?"),
                            held_s = held * 2,
                            "DIAG: wants mutex held by someone"
                        );
                    }
                }
                // 每 10s 无条件心跳：证明 watchdog 活着，并给出它眼中的 phase/seq
                if polls.is_multiple_of(5) {
                    debug!(
                        phase,
                        name = PHASE_NAMES.get(phase).copied().unwrap_or("?"),
                        seq,
                        "DIAG watchdog heartbeat"
                    );
                }
                if seq == last_seq && phase != 12 {
                    stuck += 1;
                    if stuck == 3 || stuck.is_multiple_of(15) {
                        error!(
                            phase,
                            name = PHASE_NAMES.get(phase).copied().unwrap_or("?"),
                            stuck_s = stuck * 2,
                            "DIAG: manager thread appears stuck"
                        );
                    }
                } else {
                    last_seq = seq;
                    stuck = 0;
                }
            }
        })
    {
        warn!("DIAG: can't start watchdog: {e}");
    }
}

pub(super) fn spawn() -> bool {
    if let Err(e) = std::thread::Builder::new()
        .name("airhand-virtual-display".into())
        .spawn(run)
    {
        warn!("can't start the virtual display manager: {e}");
        return false;
    }
    true
}

/// 失败诊断快照多久才重新采集一次。`topology::describe()` 要查整个显示配置，失败时每 [`BUSY`]
/// 一轮就调用会放大卡顿；只在首次和相隔这么久之后才重新采集，中间复用上一次的结果。
const DIAG_STALE: Duration = Duration::from_secs(5);

/// 记录一次失败：日志里写**完整错误链**（含 Windows 本地化的错误说明）和当时的拓扑快照，
/// 事后从文件能直接定位；发给控制端的 detail 仍用不含本机语言的错误码（见 `capture::wire_detail`）。
///
/// 失败往往连续几轮都出现，这里记一条 `warn`，级别够高、会落盘、不会刷屏。
/// `rollback` 只在失败确实对应控制端那次“加屏”时为 true：自动补屏里的撤旧屏、接上新屏
/// 也会失败，那些失败不能把刚发出来的加屏请求还回去（MSI 那台机器第一次点击就是这样丢的）。
fn report_change_failure(
    e: &anyhow::Error,
    facts: &Facts,
    step: Step,
    action: VirtualDisplayAction,
    rollback: bool,
    diag: &mut Diagnostics,
) {
    let detail = capture::wire_detail(e);
    let topology_state = diag.snapshot();
    warn!(
        "virtual display {action:?} failed ({step:?}): {e:#} | {topology_state} | {facts:?}",
    );
    super::report_failure(action, detail, rollback);
}

/// 失败诊断快照的采集器：把重量级的 [`topology::describe`] 缓存起来，只有首次或结果过期
/// （超过 [`DIAG_STALE`]）时才重新查，避免 manager 每 500ms 重试时反复执行。
struct Diagnostics {
    last: Option<(Instant, String)>,
}

impl Diagnostics {
    fn new() -> Self {
        Self { last: None }
    }

    /// 拓扑状态的文本快照；缓存未过期就复用，不重复查。
    fn snapshot(&mut self) -> String {
        let now = Instant::now();
        let fresh = self
            .last
            .as_ref()
            .is_some_and(|(at, _)| now.duration_since(*at) < DIAG_STALE);
        if !fresh {
            let t = topology::describe();
            self.last = Some((now, t.clone()));
            return t;
        }
        self.last.as_ref().unwrap().1.clone()
    }
}

/// 确认是加屏失败：通知控制端，并回滚一次还没出结果的加屏请求。
fn report_add_failure(e: &anyhow::Error, facts: &Facts, step: Step, diag: &mut Diagnostics) {
    report_change_failure(e, facts, step, VirtualDisplayAction::Add, true, diag);
}

/// 改块数是减少（控制端点了关闭）：只通知控制端，不动加屏的待处理计数。
fn report_remove_failure(e: &anyhow::Error, facts: &Facts, step: Step, diag: &mut Diagnostics) {
    report_change_failure(e, facts, step, VirtualDisplayAction::Remove, false, diag);
}

/// 自动补屏里的拓扑维护失败（撤下拔掉的显示器、把虚拟屏接到桌面）：
/// 让用户知道补屏没完成，但不回滚手动加屏请求——这不是加屏命令本身失败。
fn report_topology_failure(e: &anyhow::Error, facts: &Facts, step: Step, diag: &mut Diagnostics) {
    report_change_failure(e, facts, step, VirtualDisplayAction::Add, false, diag);
}

/// “缺屏”：非防窥、有显示需求（[`desired`] > 0）、桌面上却一块虚拟屏都没有——
/// 设备没启用、Windows 没认出来、或者认出来了还没接上桌面。查不到拓扑（`f` 为 None）
/// 不算缺屏：计时保不保持由 [`AbsentWatch::update`] 决定。
fn is_absent(wants: &Wants, f: Option<&Facts>) -> bool {
    !wants.privacy
        && f.is_some_and(|f| {
            desired(*wants, f) > 0
                && (!f.enabled || f.virtual_connected == 0 || f.virtual_active == 0)
        })
}

/// 虚拟显示器接够目标块数了：还没着落的加 / 关屏请求都兑现了，可以清队（见
/// `Wanted::reconcile_pending`）。`latest_extras` 必须是**锁内现读的最新值**：
/// 一轮中途新排的加屏请求会让回合开头的快照低估 desired，按旧值清队会把它误清掉。
fn count_reached(wants: &Wants, latest_extras: u8, f: &Facts) -> bool {
    f.virtual_connected >= desired(Wants { extras: latest_extras, ..*wants }, f)
}

/// “缺屏” episode 的计时与上报标记。episode = 非防窥、有显示需求、桌面上却没有虚拟屏。
/// 两条容易做错的规则：
/// - 只有**正面证据**才结束 episode（屏接上了 / 需求没了 / 进防窥）。拓扑瞬时查不到
///   （facts 未知，比如拔 HDMI 时的 ERROR_GEN_FAILURE）不算：保持计时才是“还卡着”，
///   清掉等于把瞬时状态当成“屏回来了”，正常运行中的短暂抖动就会让超时白等。
/// - 新的加屏请求来了是新一轮：reported 标记重置，还在卡住也要再报（上一轮退还弹掉过
///   一条，队列又有货就是新 episode 的信号）。
struct AbsentWatch {
    since: Option<Instant>,
    reported: bool,
}

impl AbsentWatch {
    fn new() -> Self {
        Self {
            since: None,
            reported: false,
        }
    }

    /// 每轮更新，返回这一轮是否该报缺屏超时。`facts_known`：本轮拓扑查没查得到，
    /// false 时计时与 reported 都保持（瞬时状态不是正面证据）；`absent`：现在是否缺屏
    /// （见 [`is_absent`]）；`new_request`：有没有还没着落的加屏请求（新一轮信号，
    /// 重置 reported）。
    fn update(&mut self, facts_known: bool, absent: bool, new_request: bool, now: Instant) -> bool {
        if facts_known {
            if absent {
                self.since.get_or_insert(now);
            } else {
                // episode 结束（屏接上了 / 需求没了 / 进防窥）：下次卡住是新一轮，可以再报
                self.since = None;
                self.reported = false;
            }
        }
        if new_request {
            self.reported = false;
        }
        absent
            && !self.reported
            && self.since.is_some_and(|at| now.duration_since(at) > APPEAR)
    }

    /// 这个 episode 已经报过了：启用失败（写设置 / 启用设备 / 改加屏块数）与缺屏超时
    /// 共用这一个标记，一轮 episode 只报一遍。
    fn mark_reported(&mut self) {
        self.reported = true;
    }
}

fn run() {
    info!("virtual display manager started");
    spawn_watchdog(); // DIAG
    let mut plan = Plan::new(device::was_isolated());
    let mut blocker: Option<Blocker> = None;
    // 上次启用成功的时刻，只给防窥等待的失败判定用（见 Step::Wait）：不要拿它给加屏失败计时——
    // 重试退避每隔几秒就把它重新 arm，陈旧值还会跨 episode 留着
    let mut enabled_at: Option<Instant> = None;
    // “缺屏”episode 的计时与上报标记（见 [`AbsentWatch`]）：只有正面证据结束 episode，
    // 拓扑瞬时查不到时计时保持
    let mut absent_watch = AbsentWatch::new();
    // 最近一次已通知的关屏失败的目标块数：驱动一直失败时退避重试每轮都撞同一处，
    // 同一块数只通知一遍；改块数成功或 step 换了就清掉（见 Step::Reconfigure）
    let mut remove_reported: Option<u8> = None;
    let mut failures = 0u32;
    // 连着几次查不到显示设置了
    let mut look_failures = 0u32;
    // 最近看到的本机主显示器的分辨率：虚拟显示器用一样的
    let mut mode = Mode::default();
    let mut primary_scale = None;
    // 这次启用之后已经把虚拟显示器换成了 `mode`
    let mut mode_set = false;
    // 驱动只在启用时读配置。快速换分辨率重连时，上一块虚拟屏可能还没撤掉。
    let mut configured: Option<Mode> = None;
    // 失败诊断快照（节流 + 缓存，避免每 500ms 重试时反复执行重量级查询）
    let mut diag = Diagnostics::new();
    loop {
        set_phase(0); // DIAG
        let now = Instant::now();
        let (wants, stopping, layout, placement_pending, screen, usable, live, settings, applied) = {
            let w = HUB.wants.lock().unwrap();
            let wants = Wants {
                privacy: w.privacy(now) && !w.active_saver,
                extend: w.extending(),
                sessions: w.sessions(now),
                // 控制端在 tab 上手动加的多块（每个会话的块数加起来，封顶 MAX_VIRTUAL）
                extras: w
                    .extras
                    .values()
                    .fold(0u8, |a, b| a.saturating_add(*b))
                    .min(super::MAX_VIRTUAL),
                capture: w.capture(now),
            };
            let settings = w.controls.settings(wants.extend);
            let applied = w.controls.result.is_some_and(|(ext, result)| {
                ext == wants.extend
                    && result.settings == settings
                    && result.state != State::Applying
            });
            (
                wants,
                w.stopping,
                w.extension_layout,
                w.placement_pending,
                w.wants_saver(now),
                w.usable,
                !w.sessions.is_empty(),
                settings,
                applied,
            )
        };
        set_phase(1); // DIAG
        // 要退出了：什么都不要了，恢复原样
        let mut wants = if stopping { Wants::default() } else { wants };
        if !wants.privacy || !usable {
            blocker = None;
        }
        // 上一次隔离还没恢复完时先恢复。屏保自带消息循环，期间既不要求驱动也不执行任何 VDD 操作。
        if screen && (!usable || !plan.isolated) {
            let result = dpi_aware(saver::run);
            let mut w = HUB.wants.lock().unwrap();
            w.on = false;
            w.screen_only = false;
            if let Err(e) = result
                && w.wants_saver(Instant::now())
            {
                super::failed(&mut w, capture::wire_detail(&e));
            } else {
                super::publish(&w);
            }
            continue;
        }
        if !usable {
            if stopping {
                break;
            }
            wait(IDLE);
            continue;
        }
        if wants.privacy && blocker.is_none() {
            match Blocker::start() {
                Ok(b) => blocker = Some(b),
                Err(e) => {
                    fail(capture::wire_detail(&e));
                    continue;
                }
            }
        }
        if blocker.as_ref().is_some_and(|b| !b.running()) {
            fail("the local input hooks stopped".into());
            continue;
        }
        desktop::follow();
        set_phase(2); // DIAG
        // Code 22 是设备状态，不依赖 CCD。无屏时即使 QueryDisplayConfig 一直失败也可以重新启用。
        let state = device::enabled();
        let enabled = state.as_ref().ok().copied();
        set_phase(3); // DIAG
        // 断线重连只保留已有的补屏。恢复过程中最后一个会话走了就不用再启用。
        if !live && enabled == Some(false) {
            wants.sessions = false;
        }
        let facts = match state.and_then(topology::facts) {
            Ok(f) => {
                look_failures = 0;
                Some(f)
            }
            Err(e) => {
                look_failures += 1;
                if look_failures == 1 || look_failures.is_multiple_of(LOOK_TRIES) {
                    warn!(?enabled, capture = ?wants.capture, "can't look at the displays: {e:#}");
                }
                // 设备没了（例如刚在卸载时删掉了）：不再管了，下一个会话加入时重新看能不能用
                if enabled.is_none() && !device::usable() {
                    let mut w = HUB.wants.lock().unwrap();
                    w.set_usable(false);
                    super::publish(&w);
                    continue;
                }
                None
            }
        };
        set_phase(4); // DIAG
        // 查询显示设置、探测 GPU 都可能耗时。不能凭过期的无屏报告去改设备。
        if wants.capture == Capture::Empty && !still_empty() {
            continue;
        }
        let mut step = if let Some(f) = &facts {
            plan.step(wants, f, now)
        } else if let Some(step) = enabled.and_then(|on| plan.without_topology(wants, on, now)) {
            step
        } else {
            if stopping {
                break;
            }
            // 插拔时常常查不到（拔掉 HDMI 时见过 ERROR_GEN_FAILURE）。先很快再看，一直查不到就慢下来。
            wait(if look_failures < LOOK_TRIES {
                BUSY
            } else {
                Duration::from_secs(5)
            });
            continue;
        };
        set_phase(5); // DIAG
        let physical = facts.as_ref().is_some_and(|f| f.physical_active);
        if physical
            && !plan.isolated
            && !(wants.privacy && enabled == Some(true) && configured.is_some())
            && let Some((m, scale)) = topology::primary_mode()
        {
            mode = m;
            primary_scale = scale;
        }
        // 只有独立扩展屏通过握手指定宽高。普通桌面的选择不会开启防窥或改变本机分辨率。
        let size = layout.map(|l| l.size);
        let target = if wants.extend && physical {
            size.map_or_else(Mode::default, |s| Mode {
                width: s.width,
                height: s.height,
                hz: 60,
            })
        } else if settings.width != 0 {
            Mode {
                width: settings.width,
                height: settings.height,
                hz: 60,
            }
        } else {
            mode
        };
        let reload = wants.extend
            && size.is_some()
            && physical
            && enabled == Some(true)
            && !plan.isolated
            && configured != Some(target);
        if reload {
            // 只对已经独立的扩展屏原地切换，失败时仍可按新尺寸重建设备。
            if step == Step::Idle
                && facts.as_ref().is_some_and(|f| f.extended)
                && configured
                    .is_some_and(|old| old.width == target.height && old.height == target.width)
                && topology::apply_mode(target).is_ok()
            {
                configured = Some(target);
                mode_set = false;
                bump();
                continue;
            }
            step = plan.disable(now);
        }
        if step == Step::Idle
            && live
            && mode_set
            && applied
            && let Some(actual) = facts.as_ref().and_then(|f| f.virtual_mode)
            && HUB.wants.lock().unwrap().controls.observe(actual)
        {
            bump();
        }
        if step == Step::Idle
            && live
            && (!mode_set || !applied)
            && let Some(f) = &facts
            && f.virtual_active > 0
            && (!physical || f.extended)
        {
            let changed = topology::apply_mode(target);
            let unregistered = settings.width != 0
                && !configured.is_some_and(|base| {
                    device::modes(base, Some(mode))
                        .any(|size| size == (target.width, target.height))
                });
            // 驱动只在启用时读模式表。无屏补屏可为新尺寸重建一次；隔离时
            // 绝不能这样做（Windows 会恢复物理屏）。新模式留给下一次启用。
            if changed.is_err()
                && unregistered
                && plan.can_resize_fill(wants, f)
                && topology::current_mode().is_ok()
                && may_rebuild(settings)
            {
                step = plan.disable(now);
            } else {
                let state = if let Err(e) = changed {
                    info!("can't change virtual display resolution: {e:#}");
                    if unregistered && plan.isolated {
                        State::Deferred
                    } else {
                        State::Failed
                    }
                } else {
                    State::Ready
                };
                let result = scale_and_read(settings, primary_scale, state);
                let mut w = HUB.wants.lock().unwrap();
                if settings == w.controls.settings(wants.extend) && wants.extend == w.extending() {
                    w.controls.result = Some((wants.extend, result));
                    mode_set = true;
                    bump();
                }
            }
        }
        // “缺屏”episode 计时（见 [`AbsentWatch`]）：非防窥、有显示需求、桌面上却一块虚拟屏
        // 都没有。超过 APPEAR 还没报过就明确回传失败，控制端不至于只等 20 秒本地超时。
        // 拓扑瞬时查不到时计时保持——不能把查不到当成“屏回来了”
        let absent = is_absent(&wants, facts.as_ref());
        let new_request = !HUB.wants.lock().unwrap().pending_add.is_empty();
        if absent_watch.update(facts.is_some(), absent, new_request, now) {
            report_add_failure(
                &anyhow::anyhow!("the virtual display didn't appear after enabling"),
                facts.as_ref().unwrap(),
                step,
                &mut diag,
            );
            absent_watch.mark_reported();
        }
        // 虚拟显示器已接够目标块数、且这一轮管理线程无事要做（Idle）：还没着落的加 / 关屏
        // 请求都兑现了，把队列清掉，免得之后一次毫不相干的失败退还已经接上的计数
        // （见 `Wanted::reconcile_pending`）。停用、改块数、接桌面等动作途中块数还不稳，
        // 别清，否则会误清别的会话在途的请求。desired 要在锁内用最新的 extras 重算：
        // 这一轮中途新加的屏请求已经排进队了，按旧值清会把它误清掉
        if let Some(f) = facts.as_ref()
            && step == Step::Idle
            && f.enabled
        {
            let mut w = HUB.wants.lock().unwrap();
            if !(w.pending_add.is_empty() && w.pending_remove.is_empty()) {
                let extras = w
                    .extras
                    .values()
                    .fold(0u8, |a, b| a.saturating_add(*b))
                    .min(super::MAX_VIRTUAL);
                if count_reached(&wants, extras, f) {
                    w.reconcile_pending();
                }
            }
        }
        if step == Step::Idle
            && wants.extend
            && physical
            && placement_pending
            && let Some(layout) = layout
        {
            match topology::position_extension(layout) {
                Ok(()) => HUB.wants.lock().unwrap().placed(layout),
                Err(e) => warn!("can't position the extended display: {e:#}"),
            }
        }
        let mut busy = true;
        match step {
            Step::Idle => {
                busy = false;
                failures = 0;
                // 无事可做：清掉启用时刻，别让陈旧值留着误触发防窥等待的失败判定
                enabled_at = None;
            }
            Step::Wait => {
                // 不是这里启用的（进程启动之前就启用着）：从现在算起
                let since = *enabled_at.get_or_insert(now);
                if wants.privacy && now.duration_since(since) > APPEAR {
                    // 看得出是没出来，还是出来了没认出来（#50）
                    info!("displays: {}", topology::describe());
                    fail("the virtual display didn't show up".into());
                }
            }
            Step::Enable => {
                let gpu = gpu::render_gpu().unwrap_or_else(|e| {
                    warn!(
                        "can't select the virtual display GPU ({e:#}), using the driver's default"
                    );
                    gpu::DEFAULT.to_owned()
                });
                if wants.capture == Capture::Empty && !still_empty() {
                    continue;
                }
                // 查不到拓扑时按"没有本机屏"算块数（补屏 / 手动加的多块都要够）
                let empty_facts = Facts::default();
                let f = facts.as_ref().unwrap_or(&empty_facts);
                // 一次启用就要够块数：补屏 / 扩展 / 手动加的多块都按 `desired` 写进设置（驱动只在启用时读）
                let count = desired(wants, f).max(1);
                info!(?target, count, gpu, capture = ?wants.capture, ?facts, "enabling the virtual display");
                // 写设置失败就别启用：驱动读的还是旧块数，启用了也是白启。写失败也记退避
                // （fill_attempted 在分支外）：下一次 Enable 等 3 秒，不是每轮 BUSY 重试
                let write = device::write_settings(target, &gpu, Some(mode), count);
                set_phase(6); // DIAG
                if !wants.privacy && !wants.extend {
                    plan.fill_attempted(Instant::now());
                }
                if let Err(e) = write {
                    // 与缺屏超时共用 episode 标记：同轮几步接连失败只报第一处，
                    // 否则之后的广播（队列已空、sid=None）会覆盖给发起会话的定向通知
                    if !absent_watch.reported {
                        report_add_failure(&e, f, step, &mut diag);
                        absent_watch.mark_reported();
                    }
                } else if let Err(e) = device::set_enabled(true) {
                    if !absent_watch.reported {
                        report_add_failure(&e, f, step, &mut diag);
                        absent_watch.mark_reported();
                    }
                    if wants.privacy {
                        fail(crate::host::capture::wire_detail(&e));
                    } else if wants.extend {
                        super::fail_extension();
                    }
                } else {
                    plan.enable_succeeded();
                    enabled_at = Some(Instant::now());
                    configured = Some(target);
                    mode_set = false;
                    bump();
                }
                set_phase(7); // DIAG
            }
            Step::Disable => {
                if wants.extend && !reload {
                    // 本机屏已不在桌面，交回补屏逻辑，避免扩展反复启用设备
                    super::fail_extension();
                }
                info!(capture = ?wants.capture, ?facts, "disabling the virtual display");
                match device::set_enabled(false) {
                    Ok(()) => {
                        enabled_at = None;
                        mode_set = false;
                        configured = None;
                        HUB.wants.lock().unwrap().controls.result = None;
                        bump();
                    }
                    Err(e) => {
                        warn!("{e:#}, trying again in a moment");
                        plan.disable_failed(Instant::now());
                    }
                }
            }
            // 启用或停用刚失败过：等着再试（退出时也等停用）
            Step::Backoff => {}
            Step::Extend => {
                // Windows 可能记着“复制”或“断开此显示器”，不能只看驱动是否已启用
                match topology::extend(layout.unwrap_or(ExtensionLayout {
                    size: ExtensionResolution {
                        width: target.width,
                        height: target.height,
                    },
                    position: Default::default(),
                })) {
                    Ok(()) => {
                        mode_set = false;
                        bump();
                    }
                    Err(e) => warn!("can't extend the desktop: {e:#}"),
                }
            }
            Step::Isolate => {
                info!("privacy mode: only the virtual display stays on the desktop");
                // 先记下来：改到一半进程没了，下次启动按它恢复
                device::set_isolated(true);
                // 连着好几次都没改成（报错，或者改完了 Windows 又把本机的显示器放回了桌面）：算失败
                failures += 1;
                let r = topology::isolate();
                if r.is_ok() {
                    plan.isolated = true;
                    mode_set = false;
                    bump();
                }
                if let Err(e) = &r {
                    warn!("{e:#}");
                }
                // 改成了的这一次先不算：下一轮看它留没留住
                let give_up = match &r {
                    Err(_) => failures >= MAX_FAILURES,
                    Ok(()) => failures > MAX_FAILURES,
                };
                if give_up {
                    info!("displays: {}", topology::describe());
                    fail(match r {
                        Err(e) => crate::host::capture::wire_detail(&e),
                        Ok(()) => "Windows keeps putting the local displays back".into(),
                    });
                }
            }
            Step::Attach | Step::Prune => {
                // 不记进注册表（不是防窥）：进程意外退出之后停用虚拟显示器就够了，Windows 记着的设置没动过
                let result = if step == Step::Attach {
                    info!("attaching the virtual display to the empty desktop");
                    topology::attach()
                } else {
                    info!(
                        "the local display was unplugged but is still on the desktop, leaving only the virtual display"
                    );
                    topology::isolate()
                };
                match result {
                    Ok(()) => {
                        mode_set = false;
                        bump();
                    }
                    Err(e) => {
                        if let Some(f) = facts.as_ref() {
                            report_topology_failure(&e, f, step, &mut diag);
                        } else {
                            warn!("{e:#}");
                        }
                    }
                }
            }
            Step::Restore => {
                info!("restoring the local displays");
                if let Err(e) = topology::restore() {
                    // 没关系：停用虚拟显示器的时候 Windows 已经把本机的显示器放回去了
                    info!("{e:#}");
                }
                plan.isolated = false;
                device::set_isolated(false);
                bump();
            }
            Step::Reconfigure(count) => {
                // 驱动只在启用时读设置文件：先停用、按新的块数写，再启用。
                // 增加块数才是加屏失败（要回滚）；减少块数是关屏失败，不能动加屏计数。
                // Step::Reconfigure 只在查到拓扑时出现（without_topology 不返回它）
                let Some(f) = facts.as_ref() else {
                    warn!("reconfigure without topology facts, skipping");
                    continue;
                };
                let adding = count > f.virtual_connected;
                let mut report = |e: &anyhow::Error| {
                    if adding {
                        // 与缺屏超时 / 启用失败共用 episode 标记：一轮里几步接连失败也只报一遍
                        if !absent_watch.reported {
                            report_add_failure(e, f, step, &mut diag);
                            absent_watch.mark_reported();
                        }
                    } else if remove_reported != Some(count) {
                        // 关屏失败：通知定向到最近发起那次请求的会话（见 `report_failure`），
                        // 且同一目标块数只报一遍——驱动一直失败时退避重试，不能每轮广播
                        report_remove_failure(e, f, step, &mut diag);
                        remove_reported = Some(count);
                    }
                };
                info!(count, "changing the number of virtual displays");
                let gpu = gpu::render_gpu().unwrap_or_else(|e| {
                    warn!(
                        "can't select the virtual display GPU ({e:#}), using the driver's default"
                    );
                    gpu::DEFAULT.to_owned()
                });
                let mut ok = true;
                if let Err(e) = device::set_enabled(false) {
                    report(&e);
                    ok = false;
                } else {
                    plan.enable_succeeded();
                    // 已经停用了：清掉启用时刻，陈旧值会误触发防窥等待的失败判定
                    enabled_at = None;
                }
                if ok && let Err(e) = device::write_settings(target, &gpu, Some(mode), count) {
                    report(&e);
                    ok = false;
                }
                if ok {
                    match device::set_enabled(true) {
                        Ok(()) => {
                            plan.enable_succeeded();
                            enabled_at = Some(Instant::now());
                            configured = Some(target);
                            mode_set = false;
                            bump();
                        }
                        Err(e) => {
                            report(&e);
                            ok = false;
                        }
                    }
                }
                if !ok {
                    plan.reconfigure_failed(Instant::now());
                    if wants.privacy {
                        fail(crate::host::capture::wire_detail(
                            &anyhow::anyhow!("reconfigure failed"),
                        ));
                    } else if wants.extend {
                        super::fail_extension();
                    }
                } else {
                    // 这次改块数完成了：清掉关屏的去重标记，下次再关同一块数失败可以再通知
                    remove_reported = None;
                }
            }
            Step::Activate => {
                info!("the virtual display is connected but not on the desktop, attaching it");
                // 桌面上已经有显示器（本机屏、或第一块虚拟屏）时不能 isolate：那会把它们撤下来，
                // 等于悄悄开了防窥。只把新认出来的虚拟屏扩展进去。桌面上一条活动路径都没有
                // （纯虚拟多屏的第一块、补屏）才走 attach()：有活动路径时它是空操作。
                let r = if facts
                    .as_ref()
                    .is_some_and(|f| f.physical_active || f.virtual_active > 0)
                {
                    topology::attach_virtual()
                } else {
                    topology::attach()
                };
                match r {
                    Ok(()) => {
                        mode_set = false;
                        bump();
                    }
                    Err(e) => {
                        if let Some(f) = facts.as_ref() {
                            report_topology_failure(&e, f, step, &mut diag);
                        } else {
                            warn!("can't attach the virtual displays: {e:#}");
                        }
                    }
                }
            }
        }
        // 关屏失败的通知去重只在改块数序列（含退避）里有效：step 换了（改成了、或换去
        // 做别的动作），下次再关同一块数要能再通知
        if !matches!(step, Step::Reconfigure(_) | Step::Backoff) {
            remove_reported = None;
        }
        // 只留着虚拟显示器、本机的显示器都撤下了，才算开着
        {
            let mut w = HUB.wants.lock().unwrap();
            set_phase(9); // DIAG
            if enabled == Some(false) && w.controls.result.take().is_some() {
                mode_set = false;
                bump();
            }
            let on = plan.isolated && step == Step::Idle && w.privacy(now) && !w.active_saver;
            if w.on != on {
                w.on = on;
                if on {
                    info!("privacy mode is on");
                }
            }
            super::publish(&w);
            set_phase(10); // DIAG
            if stopping && step == Step::Idle {
                break;
            }
        }
        let period = if busy {
            BUSY
        } else if wants.privacy || wants.sessions || enabled == Some(true) {
            WATCH
        } else {
            IDLE
        };
        wait(period);
    }
    set_phase(14); // DIAG
    drop(blocker);
    set_phase(15); // DIAG
    let mut w = HUB.wants.lock().unwrap();
    w.running = false;
    w.on = false;
    w.set_usable(device::usable());
    super::publish(&w);
    HUB.wake.notify_all();
    info!("virtual display manager stopped");
}

fn may_rebuild(settings: Settings) -> bool {
    let w = HUB.wants.lock().unwrap();
    !w.stopping
        && !w.privacy(Instant::now())
        && !w.extending()
        && w.controls.desktops.len() == 1
        && w.controls.desktop == settings
}

/// 即使 Windows 不支持逐屏 DPI 也不能让防窥失败。实际百分比与请求分开报告，
/// 主屏倍率超过该分辨率允许的最大值时跟随到最近一档，手选超范围则提示。
fn scale_and_read(settings: Settings, primary: Option<u16>, mut state: State) -> Status {
    let scale = match settings.scale {
        0 => primary,
        1 => None,
        percent => Some(percent),
    };
    if let Err(e) = topology::apply_scale(scale, settings.scale == 0) {
        info!("can't change virtual display scale: {e:#}");
        if state == State::Ready {
            state = State::ScaleFailed;
        }
    }
    let (width, height, actual) = topology::current_mode().unwrap_or_default();
    if width == 0 {
        state = State::Failed;
    } else if state == State::Ready && settings.scale > 1 && actual != scale {
        state = State::ScaleFailed;
    }
    Status {
        settings,
        state,
        width,
        height,
        scale: actual.unwrap_or_default(),
    }
}

fn still_empty() -> bool {
    HUB.wants.lock().unwrap().capture(Instant::now()) == Capture::Empty
}

/// 等 `period`，有人叫醒（会话加入、离开，开关防窥，要退出了）就提前回来
pub(super) fn wait(period: Duration) {
    set_phase(11); // DIAG
    let mut w = HUB.wants.lock().unwrap();
    set_phase(12); // DIAG
    if w.stopping {
        // 要退出了：只差恢复原样那几步，不等太久（出了错也不空转）
        drop(w);
        set_phase(13); // DIAG
        std::thread::sleep(Duration::from_millis(200));
        return;
    }
    if !w.poked {
        w = HUB
            .wake
            .wait_timeout_while(w, period, |w| !w.poked && !w.stopping)
            .unwrap()
            .0;
    }
    set_phase(13); // DIAG
    w.poked = false;
}

/// 进程启动时、卸载时：上次没恢复的恢复掉（停用虚拟显示器；撤下过本机的显示器的话按 Windows 记着的设置恢复）
pub(super) fn recover() {
    desktop::follow();
    match device::enabled() {
        Ok(true) => {
            info!("the virtual display was left enabled, disabling it");
            if let Err(e) = device::set_enabled(false) {
                warn!("{e:#}");
            }
        }
        Ok(false) => {}
        Err(e) => warn!("{e:#}"),
    }
    if device::was_isolated() {
        info!("the local displays were left off by privacy mode, restoring them");
        if let Err(e) = topology::restore() {
            warn!("{e:#}");
        }
        device::set_isolated(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 拓扑瞬时查不到不清计时：那一刻“看不见屏”不是“屏回来了”的正面证据，
    /// 查询恢复后还卡着就照报超时
    #[test]
    fn a_transient_topology_failure_keeps_the_episode_timing() {
        let t0 = Instant::now();
        let mut watch = AbsentWatch::new();
        assert!(!watch.update(true, true, false, t0));
        assert_eq!(watch.since, Some(t0));
        // 查询失败：计时保持（since 不清、reported 不重置）
        assert!(!watch.update(false, false, false, t0 + Duration::from_secs(1)));
        assert_eq!(watch.since, Some(t0));
        // 查询恢复还卡着：距 t0 已超过 APPEAR，该报了
        assert!(watch.update(
            true,
            true,
            false,
            t0 + APPEAR + Duration::from_secs(1)
        ));
        watch.mark_reported();
        // 报过了：同一 episode 不再报
        assert!(!watch.update(
            true,
            true,
            false,
            t0 + APPEAR + Duration::from_secs(2)
        ));
    }

    /// 只有正面证据才结束 episode：屏接上之后再卡住是新一轮，计时从头开始，
    /// 上一轮等的时长不算数
    #[test]
    fn only_positive_evidence_ends_the_episode() {
        let t0 = Instant::now();
        let mut watch = AbsentWatch::new();
        assert!(!watch.update(true, true, false, t0));
        // 屏回来了（正面证据）：计时清掉
        assert!(!watch.update(true, false, false, t0 + Duration::from_secs(5)));
        assert_eq!(watch.since, None);
        // 又卡住了：新一轮，计时从现在起算
        let t1 = t0 + Duration::from_secs(5);
        assert!(!watch.update(true, true, false, t1));
        assert_eq!(watch.since, Some(t1));
        assert!(!watch.update(true, true, false, t1 + APPEAR));
        assert!(watch.update(
            true,
            true,
            false,
            t1 + APPEAR + Duration::from_millis(1)
        ));
    }

    /// 新的加屏请求来了是新一轮：上一轮报过了，队列又有货也要再报
    #[test]
    fn a_new_request_starts_a_new_report_round() {
        let t0 = Instant::now();
        let mut watch = AbsentWatch::new();
        assert!(!watch.update(true, true, false, t0));
        assert!(watch.update(
            true,
            true,
            false,
            t0 + APPEAR + Duration::from_secs(1)
        ));
        watch.mark_reported();
        // 同一 episode、没有新请求：不再报
        assert!(!watch.update(
            true,
            true,
            false,
            t0 + APPEAR + Duration::from_secs(2)
        ));
        // 又有加屏请求排队：新一轮，再报
        assert!(watch.update(
            true,
            true,
            true,
            t0 + APPEAR + Duration::from_secs(3)
        ));
    }

    /// 一轮中途新排的加屏请求：desired 按锁内最新的 extras 重算，不能按回合开头的
    /// 快照清队，否则刚落队的请求会被误清（之后一次不相干的失败会退还它）
    #[test]
    fn a_request_queued_mid_round_survives_reconcile() {
        // 本机屏在桌面上：base = 0，块数全由手动加屏决定
        let wants = Wants {
            sessions: true,
            ..Wants::default()
        };
        let f0 = Facts {
            enabled: true,
            physical_active: true,
            ..Facts::default()
        };
        // 回合开头的快照 extras=0：desired=0、0 块接上，"够数"——但那是过期信息
        assert!(count_reached(&wants, 0, &f0));
        // 中途真排进了一个请求（最新 extras=1）：desired=1、0 块接上，不清队
        assert!(!count_reached(&wants, 1, &f0));
        // 1 块接上了：够数，可以兑现清队
        let f1 = Facts {
            enabled: true,
            physical_active: true,
            virtual_connected: 1,
            ..Facts::default()
        };
        assert!(count_reached(&wants, 1, &f1));
    }

    /// “缺屏”的判据：没启用、没认出来、认出来没接上桌面都算缺；接上了不缺；
    /// 没有显示需求、防窥、查不到拓扑都不算
    #[test]
    fn absence_covers_enabled_not_connected_and_not_on_desktop() {
        let wants = Wants {
            sessions: true,
            ..Wants::default()
        };
        // 设备没启用
        assert!(is_absent(&wants, Some(&Facts::default())));
        // 启用了但没认出来
        let enabled = Facts {
            enabled: true,
            ..Facts::default()
        };
        assert!(is_absent(&wants, Some(&enabled)));
        // 认出来了但没接上桌面
        let connected = Facts {
            enabled: true,
            virtual_connected: 1,
            ..Facts::default()
        };
        assert!(is_absent(&wants, Some(&connected)));
        // 接上桌面了：不缺
        let on_desktop = Facts {
            virtual_active: 1,
            ..connected
        };
        assert!(!is_absent(&wants, Some(&on_desktop)));
        // 没有显示需求（本机屏在桌面、没会话没手动加屏）：不缺
        let idle = Wants::default();
        assert!(!is_absent(&idle, Some(&Facts::default())));
        // 防窥不算缺屏（防窥有自己的失败判定）
        let private = Wants {
            sessions: true,
            privacy: true,
            ..Wants::default()
        };
        assert!(!is_absent(&private, Some(&Facts::default())));
        // 查不到拓扑：不算缺屏（计时保不保持由 [`AbsentWatch::update`] 决定）
        assert!(!is_absent(&wants, None));
    }
}
