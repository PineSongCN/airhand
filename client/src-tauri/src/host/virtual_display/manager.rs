//! 管理虚拟显示器的线程（Windows）：每一轮看一眼现在的样子，按 [`Plan`] 走一步（见 `super::plan`）。
//!
//! 有会话的时候第一个会话加入时启动，进程退出时（[`super::shutdown`]）恢复原样再结束。改显示设置、启用停用设备
//! 都要几百毫秒到几秒，放在自己的线程上，不挡会话的任务；改完了告诉会话（`Hub::displays`），
//! 会话马上重新列出显示器，不等定时检查。

use std::time::{Duration, Instant};

use tracing::{debug, info, warn};

use airhand_proto::session::VirtualDisplayAction;

use super::block::Blocker;
use super::plan::{Facts, Plan, Step, Wants, desired};
use super::{HUB, Mode, device, fail, topology};
use crate::host::desktop;

/// 失败诊断快照多久才重新采集一次。`device::describe()` / `topology::describe()` 都要查
/// 注册表、令牌和整个显示配置，失败时每 [`BUSY`] 一轮就调用会放大卡顿；只在首次和相隔
/// 这么久之后才重新采集，中间复用上一次的结果。
const DIAG_STALE: Duration = Duration::from_secs(5);

/// 有事的时候多久看一次（启用之后等它出来、改完设置之后看结果）
const BUSY: Duration = Duration::from_millis(500);
/// 有会话的时候多久看一次（发现显示器关了电源）
const WATCH: Duration = Duration::from_secs(1);
/// 没事的时候多久看一次（有会话加入、开关防窥都会马上叫醒它）
const IDLE: Duration = Duration::from_secs(30);
/// 启用之后这么久虚拟显示器还没出来 / 设备还没真正启用，就算失败（防窥、普通补屏都算）
const APPEAR: Duration = Duration::from_secs(15);
/// 查不到显示设置时，先这么多次每 [`BUSY`] 再看一次，之后每 5 秒
const LOOK_TRIES: u32 = 10;
/// 连着这么多轮都要"只留虚拟显示器"（改不成，或者改完了又被放回去），防窥就算失败
const MAX_FAILURES: u32 = 4;

pub(super) fn spawn() {
    if let Err(e) = std::thread::Builder::new()
        .name("airhand-virtual-display".into())
        .spawn(run)
    {
        warn!("can't start the virtual display manager: {e}");
        let mut w = HUB.wants.lock().unwrap();
        w.running = false;
    }
}

fn bump() {
    HUB.displays.send_modify(|g| *g = g.wrapping_add(1));
}

/// 记录一次失败：日志里写**完整错误链**（含 Windows 本地化的错误说明）和当时的状态快照，
/// 事后从文件能直接定位；发给控制端的 detail 仍用不含本机语言的错误码（见 `capture::wire_detail`）。
///
/// 失败往往连续几轮都出现，这里记一条 `warn`（完整错误链 + 状态快照），级别够高、会落盘、不会刷屏。
/// `rollback` 只在失败确实对应控制端那次“加屏”时为 true：自动补屏里的撤旧屏、接上新屏
/// 也会失败，那些失败不能把刚发出来的加屏请求还回去（MSI 那台机器第一次点击就是这样丢的）。
///
/// 设备/拓扑快照很重（注册表 + 令牌 + 全量显示配置），失败每 500ms 就重复调用会卡顿；
/// 这里把快照采集交给 [`Diagnostics`]，只在首次和间隔足够久时重新采集，其余轮次复用缓存。
fn report_change_failure(
    e: &anyhow::Error,
    facts: &Facts,
    step: Step,
    action: VirtualDisplayAction,
    rollback: bool,
    diag: &mut Diagnostics,
) {
    let detail = crate::host::capture::wire_detail(e);
    let (device_state, topology_state) = diag.snapshot();
    warn!(
        "virtual display {action:?} failed ({step:?}): {e:#} | {device_state} | {topology_state} | {facts:?}",
    );
    super::report_failure(action, detail, rollback);
}

/// 失败诊断快照的采集器：把重量级的 [`device::describe`] / [`topology::describe`] 缓存起来，
/// 只有首次或结果过期（超过 [`DIAG_STALE`]）时才重新查，避免 manager 每 500ms 重试时反复执行。
struct Diagnostics {
    last: Option<(Instant, String, String)>,
}

impl Diagnostics {
    fn new() -> Self {
        Self { last: None }
    }

    /// 返回（设备状态, 拓扑状态）的文本快照；缓存未过期就复用，不重复查。
    fn snapshot(&mut self) -> (String, String) {
        let now = Instant::now();
        let fresh = self
            .last
            .as_ref()
            .is_some_and(|(at, _, _)| now.duration_since(*at) < DIAG_STALE);
        if !fresh {
            let (d, t) = (device::describe(), topology::describe());
            self.last = Some((now, d.clone(), t.clone()));
            return (d, t);
        }
        let (_, d, t) = self.last.as_ref().unwrap();
        (d.clone(), t.clone())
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
    // 这次启用之后已经把虚拟显示器换成了 `mode`
    let mut mode_set = false;
    // 失败诊断快照（节流 + 缓存，避免每 500ms 重试时反复执行重量级查询）
    let mut diag = Diagnostics::new();
    loop {
        let now = Instant::now();
        let (wants, stopping) = {
            let w = HUB.wants.lock().unwrap();
            let wants = Wants {
                privacy: w.privacy(now),
                sessions: w.sessions(now),
                extras: w
                    .extras
                    .values()
                    .fold(0u8, |a, b| a.saturating_add(*b))
                    .min(super::MAX_VIRTUAL),
                fill_in: w.fill_in,
            };
            (wants, w.stopping)
        };
        // 要退出了：什么都不要了，恢复原样
        let wants = if stopping { Wants::default() } else { wants };
        if wants.privacy && blocker.is_none() {
            blocker = Some(Blocker::start());
        } else if !wants.privacy {
            blocker = None;
        }
        desktop::follow();
        // 645575 那台机器实测：VDD 停在 CM_PROB_DISABLED 时，CCD 查询会报
        // `QueryDisplayConfig: 参数错误 (0x80070057)`。`query()` 已按"空集短路 + 降级 flags"
        // 根治（见 topology.rs），但万一所有档都失败，仍要有最后一道防线：原来
        // `enabled().and_then(facts)` 一查不到就 continue，plan.step 永远走不到、
        // Step::Enable 永远不执行，设备就一直 disabled。这里先记住设备状态，失败时按下面的
        // 兜底路径直接启用，不再依赖查询成功。
        let device_enabled = device::enabled();
        let device_disabled = matches!(&device_enabled, Ok(false));
        let facts = device_enabled.and_then(topology::facts);
        let facts = match facts {
            Ok(f) => {
                look_failures = 0;
                f
            }
            Err(e) => {
                look_failures += 1;
                if look_failures == 1 || look_failures.is_multiple_of(LOOK_TRIES) {
                    warn!("can't look at the displays: {e:#}");
                }
                // 设备没了（例如刚在卸载时删掉了）：不再管了，下一个会话加入时重新看能不能用
                if stopping || !device::usable() {
                    break;
                }
                // 设备是停用的、会话又确实要屏（采不到屏而补屏，或者开了防窥）：直接启用一次。
                // 这一步只写设置文件、启用设备，不碰刚才失败的拓扑查询；也不改 plan 的状态，
                // 避免用合成的 Facts 污染 headless（那会把第三方虚拟屏误判成"新接上的"再停用掉）。
                // 启用后 APPEAR 之内不重试，免得每半秒停启一次。
                if device_disabled
                    && (wants.privacy || wants.sessions)
                    && enabled_at.is_none_or(|at| now.duration_since(at) > APPEAR)
                {
                    let count = wants.extras.max(1);
                    info!(
                        ?mode,
                        count,
                        "enabling the virtual display while the display topology is unavailable"
                    );
                    if let Err(e) = device::write_settings(mode, count) {
                        warn!("can't write the virtual display settings: {e:#}");
                    }
                    match device::set_enabled(true) {
                        Ok(()) => {
                            plan.enable_succeeded();
                            enabled_at = Some(now);
                            mode_set = false;
                            bump();
                        }
                        Err(e) => warn!("can't enable the virtual display: {e:#}"),
                    }
                }
                // 插拔显示器的那一下常常查不到（实测拔掉 HDMI 时 `ERROR_GEN_FAILURE`），马上就好：很快再看，
                // 不然补屏要晚好几秒。一直查不到就慢下来
                wait(if look_failures < LOOK_TRIES {
                    BUSY
                } else {
                    Duration::from_secs(5)
                });
                continue;
            }
        };
        if facts.physical_active
            && !plan.isolated
            && let Some(m) = topology::primary_mode()
        {
            mode = m;
        }
        let step = plan.step(wants, &facts, now);
        // 非防窥下，启用指令返回成功、但设备一直没真正启用（例如 VDD 停留在问题码 22），
        // 原来只会每 500ms 再启用一次，既不成功也不报错，控制端只能等 20 秒本地超时。
        // 这里明确回传失败，控制端就能把真实原因（带设备/拓扑诊断的日志）显示出来。
        if !wants.privacy
            && enabled_at.is_some_and(|at| now.duration_since(at) > APPEAR)
            && (!facts.enabled || facts.virtual_connected == 0)
        {
            report_add_failure(
                &anyhow::anyhow!("the virtual display didn't appear after enabling"),
                &facts,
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
                // 补屏卡住时（VDD 启用着却没有输出上桌面）这里每轮留一条，方便 DebugView 定位
                if facts.enabled && facts.virtual_active == 0 && !facts.physical_active {
                    debug!(?facts, "no display on the desktop");
                }
                if facts.virtual_active > 0 && !mode_set {
                    match topology::apply_modes(mode) {
                        Ok(true) => mode_set = true,
                        Ok(false) => {}
                        Err(e) => {
                            info!("{e:#}");
                            mode_set = true;
                        }
                    }
                }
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
                let count = desired(wants, &facts).max(1);
                info!(?mode, count, "enabling the virtual display");
                if let Err(e) = device::write_settings(mode, count) {
                    report_add_failure(&e, &facts, step, &mut diag);
                }
                match device::set_enabled(true) {
                    Ok(()) => {
                        plan.enable_succeeded();
                        enabled_at = Some(now);
                        mode_set = false;
                        bump();
                    }
                    Err(e) => {
                        report_add_failure(&e, &facts, step, &mut diag);
                        if wants.privacy {
                            fail(crate::host::capture::wire_detail(&e));
                        }
                    }
                }
            }
            Step::Reconfigure(count) => {
                // 驱动只在启用时读设置文件：先停用、按新的块数写，再启用。
                // 增加块数才是加屏失败（要回滚）；减少块数是关屏失败，不能动加屏计数。
                let adding = count > facts.virtual_connected;
                let mut report = |e: &anyhow::Error| {
                    if adding {
                        report_add_failure(e, &facts, step, &mut diag);
                    } else {
                        report_remove_failure(e, &facts, step, &mut diag);
                    }
                };
                info!(count, "changing the number of virtual displays");
                let mut ok = true;
                if let Err(e) = device::set_enabled(false) {
                    report(&e);
                    ok = false;
                } else {
                    plan.enable_succeeded();
                }
                if ok && let Err(e) = device::write_settings(mode, count) {
                    report(&e);
                    ok = false;
                }
                if ok {
                    match device::set_enabled(true) {
                        Ok(()) => {
                            plan.enable_succeeded();
                            enabled_at = Some(now);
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
                    plan.reconfigure_failed(now);
                }
            }
            Step::Disable => {
                info!("disabling the virtual display");
                match device::set_enabled(false) {
                    Ok(()) => {
                        plan.enable_succeeded();
                        enabled_at = None;
                        bump();
                    }
                    Err(e) => {
                        warn!("{e:#}, trying again in a moment");
                        plan.disable_failed(Instant::now());
                    }
                }
            }
            // 停用刚失败过：等着再试（要退出了也等：不然虚拟显示器就留在桌面上了）
            Step::Backoff => {}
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
            Step::Prune => {
                // 不记进注册表（不是防窥）：进程意外退出之后停用虚拟显示器就够了，Windows 记着的设置没动过
                info!(
                    "the local display was unplugged but is still on the desktop, leaving only the virtual display"
                );
                match topology::isolate() {
                    Ok(()) => {
                        mode_set = false;
                        bump();
                    }
                    Err(e) => {
                        report_topology_failure(&e, &facts, step, &mut diag);
                    }
                }
            }
            Step::Activate => {
                info!("the virtual display is connected but not on the desktop, attaching it");
                // 桌面上还有本机显示器（包括第三方虚拟屏）时不能 isolate：那会把它们撤下来，
                // 等于悄悄开了防窥。只把新认出来的虚拟屏扩展进去。
                let r = if facts.physical_active {
                    topology::attach_virtual()
                } else {
                    topology::isolate()
                };
                match r {
                    Ok(()) => {
                        mode_set = false;
                        bump();
                    }
                    Err(e) => {
                        report_topology_failure(&e, &facts, step, &mut diag);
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
        }
        // 只留着虚拟显示器、本机的显示器都撤下了，才算开着
        {
            let mut w = HUB.wants.lock().unwrap();
            let on = plan.isolated && step == Step::Idle && w.privacy(now);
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
        } else if wants.privacy || wants.sessions || facts.enabled {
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
    w.usable = device::usable();
    super::publish(&w);
    HUB.wake.notify_all();
    info!("virtual display manager stopped");
}

/// 等 `period`，有人叫醒（会话加入、离开，开关防窥，要退出了）就提前回来
fn wait(period: Duration) {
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
