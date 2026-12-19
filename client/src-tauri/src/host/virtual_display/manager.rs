//! 管理虚拟显示器的线程（Windows）：每一轮看一眼现在的样子，按 [`Plan`] 走一步（见 `super::plan`）。
//!
//! 有会话的时候第一个会话加入时启动，进程退出时（[`super::shutdown`]）恢复原样再结束。改显示设置、启用停用设备
//! 都要几百毫秒到几秒，放在自己的线程上，不挡会话的任务；改完了告诉会话（`Hub::displays`），
//! 会话马上重新列出显示器，不等定时检查。

use std::time::{Duration, Instant};

use airhand_proto::session::{
    VirtualDisplayAction, VirtualDisplaySettings as Settings, VirtualDisplayState as State,
    VirtualDisplayStatus as Status,
};
use tracing::{info, warn};

use super::block::Blocker;
use super::plan::{Capture, Facts, Plan, Step, Wants, desired};
use super::{HUB, Mode, device, displays_changed as bump, fail, gpu, saver, topology};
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

fn run() {
    info!("virtual display manager started");
    let mut plan = Plan::new(device::was_isolated());
    let mut blocker: Option<Blocker> = None;
    let mut enabled_at: Option<Instant> = None;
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
        let now = Instant::now();
        let (wants, stopping, size, screen, usable, live, settings, applied) = {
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
                w.extension_size,
                w.wants_saver(now),
                w.usable,
                !w.sessions.is_empty(),
                settings,
                applied,
            )
        };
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
        // Code 22 是设备状态，不依赖 CCD。无屏时即使 QueryDisplayConfig 一直失败也可以重新启用。
        let state = device::enabled();
        let enabled = state.as_ref().ok().copied();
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
        // 非防窥下，启用指令返回成功、但设备一直没真正启用（例如 VDD 停留在问题码 22），
        // 原来只会每 500ms 再启用一次，既不成功也不报错，控制端只能等 20 秒本地超时。
        // 这里明确回传失败，控制端就能把真实原因（带拓扑诊断的日志）显示出来。
        if !wants.privacy
            && enabled_at.is_some_and(|at| now.duration_since(at) > APPEAR)
            && facts.as_ref().is_some_and(|f| !f.enabled || f.virtual_connected == 0)
        {
            report_add_failure(
                &anyhow::anyhow!("the virtual display didn't appear after enabling"),
                facts.as_ref().unwrap(),
                step,
                &mut diag,
            );
            enabled_at = None;
        }
        let mut busy = true;
        match step {
            Step::Idle => {
                busy = false;
                failures = 0;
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
                if let Err(e) = device::write_settings(target, &gpu, Some(mode), count) {
                    report_add_failure(&e, f, step, &mut diag);
                }
                let result = device::set_enabled(true);
                if !wants.privacy && !wants.extend {
                    plan.fill_attempted(Instant::now());
                }
                match result {
                    Ok(()) => {
                        plan.enable_succeeded();
                        enabled_at = Some(Instant::now());
                        configured = Some(target);
                        mode_set = false;
                        bump();
                    }
                    Err(e) => {
                        report_add_failure(&e, f, step, &mut diag);
                        if wants.privacy {
                            fail(crate::host::capture::wire_detail(&e));
                        } else if wants.extend {
                            super::fail_extension();
                        }
                    }
                }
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
                match topology::extend(target) {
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
                        report_add_failure(e, f, step, &mut diag);
                    } else {
                        report_remove_failure(e, f, step, &mut diag);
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
                }
            }
            Step::Activate => {
                info!("the virtual display is connected but not on the desktop, attaching it");
                // 桌面上还有本机显示器（包括第三方虚拟屏）时不能 isolate：那会把它们撤下来，
                // 等于悄悄开了防窥。只把新认出来的虚拟屏扩展进去。
                let r = if facts.as_ref().is_some_and(|f| f.physical_active) {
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
        // 只留着虚拟显示器、本机的显示器都撤下了，才算开着
        {
            let mut w = HUB.wants.lock().unwrap();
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
    drop(blocker);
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
    let mut w = HUB.wants.lock().unwrap();
    if w.stopping {
        // 要退出了：只差恢复原样那几步，不等太久（出了错也不空转）
        drop(w);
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
