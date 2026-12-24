//! 虚拟显示器下一步该做什么（纯逻辑，执行见 `super::manager`）。
//!
//! 每一轮看一眼现在的样子（[`Facts`]）和想要什么（[`Wants`]），只决定一步（[`Step`]）；执行完下一轮再看。
//! 中途发生了什么（显示器插拔、别的程序改了显示设置、启用之后虚拟显示器还没出来）都在下一轮按新的样子处理，
//! 不用记一长串计划、也不怕执行到一半被打断。
//!
//! * **防窥**：启用虚拟显示器 → 等它出来 → 只留它在桌面上（撤下本机的显示器）。之后本机又有显示器回到桌面上
//!   （有人重新插了显示器、Windows 按记着的设置放回去了）就再撤一次；
//! * **防窥结束**：先停用虚拟显示器（它是桌面上唯一的显示器，没了之后 Windows 自己就把本机的显示器放回去），
//!   再按 Windows 记着的设置恢复一遍；
//! * **补屏**：有会话、本机却没有显示器在桌面上（显示器关了电源，线上的热插拔信号也断了，Windows 就把它移走了；
//!   或者根本没接显示器）时启用虚拟显示器。本机的显示器回到桌面上一会儿之后停用。补着屏的时候接上了新的显示器
//!   （例如重新打开了显示器的电源）也停用一下，让 Windows 把它放回桌面；先等一会儿（Windows 可能自己就放回去了，
//!   它还在处理新显示器的时候停用常常失败）。放不回去（例如合着笔记本的盖子，接着但不能用）就过一会儿再补，
//!   直到接着的显示器又有变化才再试。停用失败了过一会儿再试（[`Plan::disable_failed`]：只试一次的话虚拟显示器
//!   就一直留着，接回来的显示器用不上）。最后一个会话结束后再留一会儿（等断线重连）；
//! * **无屏重连**（#191）：设备状态、Windows 显示设置和会话实际列出的显示器是三件事。即使查不到显示设置，
//!   仍可给持续无屏的会话启用设备。启用后一直没出屏才停用一次，下一轮按最新情况决定要不要重新启用；
//! * **拔掉的显示器还在桌面上**：拔掉最后一个显示器时 Windows 可能不改显示设置（实测：合着盖的笔记本拔掉 HDMI，
//!   NVIDIA），那条路径照样在桌面上，画面都在它上面、再也不动了（见 `super::topology::monitor`）。
//!   它不算本机的显示器在桌面上（连着 [`STALE_SETTLE`] 都是这样才算）：补屏。虚拟显示器出来时 Windows 实测会自己
//!   把拔掉的撤下桌面；没撤的话撤下来、只留虚拟显示器（[`Step::Prune`]）。插回去之后和上面一样
//!   （接上了新的显示器：停用一下虚拟显示器，让 Windows 把它放回桌面）。

use std::time::{Duration, Instant};

/// 一个显示器接口：显卡的 LUID 和接口编号
pub(super) type Target = (i64, u32);

/// 现在的样子
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Facts {
    /// 虚拟显示器的设备启用着
    pub enabled: bool,
    /// Windows 认出了几块虚拟显示器的显示器（启用之后要一会儿）。块数对账用，见 [`desired`]
    pub virtual_connected: u8,
    /// 桌面上有几块虚拟显示器
    pub virtual_active: u8,
    /// 复用本轮 CCD 查询读回的实际宽、高和缩放，不参与拓扑决策。
    pub virtual_mode: Option<(u32, u32, u16)>,
    /// 虚拟显示器是本机桌面上的独立副屏，不是镜像
    pub extended: bool,
    /// 有本机的显示器在桌面上（接着的，见 `physical_stale`）
    pub physical_active: bool,
    /// 有拔掉了的本机显示器还在桌面上（见模块说明）
    pub physical_stale: bool,
    /// 接着的本机显示器（不管在不在桌面上），排好序的
    pub physical_connected: Vec<Target>,
}

/// 会话实际列出的 DXGI 输出。只用来补屏，不用来撤下本机显示器。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Capture {
    /// 正常有屏，或没有足够的新鲜证据。以 Windows 的显示设置为准。
    #[default]
    Other,
    /// 连续多次成功枚举，桌面上一个输出也没有。
    Empty,
    /// 唯一能采集到的输出是补屏的虚拟显示器。
    VirtualOnly,
}

/// 想要什么
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Wants {
    /// 防窥模式
    pub privacy: bool,
    /// 有会话要独立的扩展屏
    pub extend: bool,
    /// 有会话（或者最后一个会话刚结束不久）：要有显示器可看
    pub sessions: bool,
    /// 控制端在 tab 上手动加的多块虚拟显示器（见 [`super::MAX_VIRTUAL`]）。与 extend 真叠加：独立桌面里也能有这几块
    pub extras: u8,
    /// 只有活跃的普通桌面会话才能报告，不包括等重连的时间。
    pub capture: Capture,
}

/// 下一步
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Step {
    /// 什么也不用做
    Idle,
    /// 等虚拟显示器出来
    Wait,
    /// 启用虚拟显示器
    Enable,
    /// 驱动已经报告了虚拟显示器，但没有活动路径：尝试把它接到空桌面上
    Attach,
    /// 停用虚拟显示器
    Disable,
    /// 只留虚拟显示器在桌面上（防窥）
    Isolate,
    /// 保留本机的显示器，给虚拟显示器单独的桌面坐标
    Extend,
    /// 按 Windows 记着的设置恢复本机的显示器（防窥结束）
    Restore,
    /// 补着屏：把拔掉了、还在桌面上的本机显示器撤下来，只留虚拟显示器（见模块说明）
    Prune,
    /// 块数不对：停用、按新块数重写设置、再启用（驱动只在启用时读设置文件）。参数是要几块，见 [`desired`]
    Reconfigure(u8),
    /// 虚拟显示器认出来了却没全接到桌面上：主动接一次（手动加的多块也会走到这里，见 [`desired`]）
    Activate,
    /// 启用或停用虚拟显示器刚失败了：等一会儿再试
    Backoff,
}

/// 本机的显示器回到桌面上这么久之后才停用补屏的虚拟显示器（Windows 一个一个放回去，别刚放回一个就停）
pub(super) const SETTLE: Duration = Duration::from_secs(2);
/// 补着屏时接上了新的显示器：停用虚拟显示器之后等这么久，Windows 还没把它放回桌面就再补屏
pub(super) const PROBE: Duration = Duration::from_secs(8);
/// 撤下拔掉的显示器没成（或者 Windows 又把它放回去了）：过这么久再试
pub(super) const PRUNE_RETRY: Duration = Duration::from_secs(5);
/// 主动把虚拟显示器接到桌面上没成（或者 Windows 还没接上）：过这么久再试
pub(super) const ACTIVATE_RETRY: Duration = Duration::from_secs(5);
/// 桌面上的本机显示器看起来拔掉了这么久才算（插拔的那一下设备节点可能一闪而过：别为它把好好的显示器撤下来）
pub(super) const STALE_SETTLE: Duration = Duration::from_secs(2);
/// 停用虚拟显示器失败了：过这么久再试。显示器刚插上、Windows 还在处理时停用会失败（实测：等了 5 秒，
/// `ERROR_INVALID_DATA`），只试一次的话补屏的虚拟显示器就一直留着，接回来的显示器用不上
pub(super) const RETRY: Duration = Duration::from_secs(2);
/// 补屏启用失败时不要每轮都重新探测 GPU、调用 SetupAPI。
const ENABLE_RETRY: Duration = Duration::from_secs(3);
/// 给 Windows 时间挂载显示器，也给会话开头的 15 秒等待留出重试的时间。
const FILL_WAIT: Duration = Duration::from_secs(8);
/// 同一台机器上所有会话共用这个间隔，重连不能触发连续的设备重启。
const RESTART_GAP: Duration = Duration::from_secs(30);

#[derive(Debug, Default)]
pub(super) struct Plan {
    /// 撤下了本机的显示器（防窥），还没恢复。由执行的一方在撤下 / 恢复成功之后设置
    pub isolated: bool,
    /// 已在有本机屏的桌面申请过扩展。Windows 若自动套用“仅虚拟显示器”，要撤回这次启用
    extending: bool,
    /// 为了补屏启用的：那时接着哪些本机显示器
    headless: Option<Vec<Target>>,
    /// 让新接上的显示器回到桌面上：这之前不补屏
    probing: Option<Instant>,
    /// 本机的显示器回到桌面上的时刻
    physical_since: Option<Instant>,
    /// 上次为补屏改显示拓扑的时刻（撤下拔掉的显示器，或把虚拟屏接到空桌面）
    pruned_at: Option<Instant>,
    /// 上次主动把虚拟显示器接到桌面上的时刻（[`ACTIVATE_RETRY`] 之内不重复接）
    activating_at: Option<Instant>,
    /// 桌面上的本机显示器看起来都拔掉了（`physical_stale`、没有 `physical_active`）的时刻
    stale_since: Option<Instant>,
    /// 补着屏时接上了新的显示器的时刻（等 [`SETTLE`] 再停用虚拟显示器：Windows 可能自己就把它放回桌面了）
    plugged_since: Option<Instant>,
    /// 为了让新接上的显示器回到桌面而停用时，`headless` 原来记着的（停用失败的话放回去，见 [`Plan::disable_failed`]）
    probe_seen: Option<Vec<Target>>,
    /// 停用失败了：这之前不再试
    retry_at: Option<Instant>,
    enable_retry_at: Option<Instant>,
    /// 补屏设备启用着、桌面却一直是空的。从发现无屏开始算，而不是从上次启用算。
    missing_since: Option<Instant>,
    /// 设备启用着、一块虚拟显示器都没认出来的时刻：给 Windows 挂载的时间（[`FILL_WAIT`]），
    /// 过了还没有就停启一次（见 `step` 里的对应分支）
    unseen_since: Option<Instant>,
    restart_at: Option<Instant>,
}

impl Plan {
    /// `isolated`：上次撤下了本机的显示器、还没恢复（进程意外退出过，见 `super::device::was_isolated`）
    pub fn new(isolated: bool) -> Self {
        Self {
            isolated,
            ..Self::default()
        }
    }

    /// 上一步的停用失败了（由执行的一方告诉这里）：过 [`RETRY`] 再试。为了让新接上的显示器回到桌面才停用的话，
    /// 它接着算新接上的
    pub fn disable_failed(&mut self, now: Instant) {
        self.retry_at = Some(now + RETRY);
        if self.probing.take().is_some() {
            self.headless = self.probe_seen.take();
        }
    }

    /// 改块数失败过：等一会儿再试（别每半秒就停启一次设备）
    pub(super) fn reconfigure_failed(&mut self, now: Instant) {
        self.retry_at = Some(now + RETRY);
    }

    /// 停用（或启用）成功了：清掉失败后的等待
    pub(super) fn enable_succeeded(&mut self) {
        self.retry_at = None;
    }

    /// 停用虚拟显示器（刚失败过的话先等着）
    pub(super) fn disable(&self, now: Instant) -> Step {
        if self.retry_at.is_some_and(|t| now < t) {
            Step::Backoff
        } else {
            Step::Disable
        }
    }

    /// 块数不对：停用、按新块数重写设置、再启用（驱动只在启用时读设置文件）。刚失败过的话先等着
    pub(super) fn reconfigure(&self, now: Instant, count: u8) -> Step {
        if self.retry_at.is_some_and(|t| now < t) {
            Step::Backoff
        } else {
            Step::Reconfigure(count)
        }
    }

    /// 新尺寸不在驱动的模式表中时，只有确定没有物理屏的普通补屏才能重建。
    /// 隔离时即使当前没有一条活动的物理路径，也绝不能靠停用设备来刷新模式。
    pub(super) fn can_resize_fill(&self, wants: Wants, f: &Facts) -> bool {
        !self.isolated
            && !wants.privacy
            && !wants.extend
            && wants.sessions
            && f.enabled
            && f.virtual_active > 0
            && !f.physical_active
            && !f.physical_stale
            && f.physical_connected.is_empty()
    }

    /// SetupAPI 即使返回成功，下一轮也可能仍是 Code 22。看到设备真的启用了才取消退避。
    pub fn fill_attempted(&mut self, now: Instant) {
        self.enable_retry_at = Some(now + ENABLE_RETRY);
    }

    /// 启用虚拟显示器（刚试过但设备还没真的 enabled 的话先退避）：补屏和手动加屏共用
    fn enable(&self, now: Instant) -> Step {
        if self.enable_retry_at.is_some_and(|t| now < t) {
            Step::Backoff
        } else {
            Step::Enable
        }
    }

    fn wait_for_fill(&mut self, now: Instant) -> Step {
        let since = *self.missing_since.get_or_insert(now);
        if now.saturating_duration_since(since) < FILL_WAIT
            || self.restart_at.is_some_and(|t| now < t)
        {
            return Step::Wait;
        }
        let step = self.disable(now);
        if step == Step::Disable {
            self.restart_at = Some(now + RESTART_GAP);
            self.missing_since = None;
        }
        step
    }

    /// CCD 查询失败不等于桌面是空的。只有设备状态已知、会话确实无屏时才补屏。
    /// 没有拓扑不能做隔离、扩展或撤屏；也不能打断给新接上的本机屏预留的探测时间。
    pub fn without_topology(&mut self, wants: Wants, enabled: bool, now: Instant) -> Option<Step> {
        if enabled {
            self.enable_retry_at = None;
        }
        if self.isolated || wants.privacy || wants.extend {
            self.missing_since = None;
            return None;
        }
        if !wants.sessions || wants.capture != Capture::Empty {
            self.missing_since = None;
            return (enabled && !wants.sessions).then(|| self.disable(now));
        }
        if enabled {
            return Some(self.wait_for_fill(now));
        }
        self.missing_since = None;
        if self.probing.is_some_and(|until| now < until) {
            return None;
        }
        // 不能把未知的已连接屏幕当成零块，否则查询恢复时会误判成新插入。
        self.headless = None;
        self.extending = false;
        self.probing = None;
        self.pruned_at = None;
        Some(self.enable(now))
    }

    pub fn step(&mut self, wants: Wants, f: &Facts, now: Instant) -> Step {
        if f.enabled {
            self.enable_retry_at = None;
        }
        // CCD 还列着本机屏、DXGI 却持续无屏：允许补一块，但绝不据此撤下任何物理路径。
        // 补上后若 DXGI 仍然只看得到它，也不能因为同一条残留路径马上又停用。
        let fill = wants.sessions && !wants.privacy && !wants.extend && !self.isolated;
        let empty = fill && wants.capture == Capture::Empty;
        let only_virtual =
            fill && f.enabled && f.virtual_active > 0 && wants.capture == Capture::VirtualOnly;
        let physical = f.physical_active && !empty && !only_virtual;
        let missing = empty && f.enabled && f.virtual_active == 0;
        if !missing {
            self.missing_since = None;
        }
        if f.physical_stale && !f.physical_active {
            let since = *self.stale_since.get_or_insert(now);
            // 刚看到拔掉：等它稳定下来（防窥、撤下过本机显示器的照常处理）
            if !wants.privacy
                && !self.isolated
                && now.saturating_duration_since(since) < STALE_SETTLE
            {
                return Step::Idle;
            }
        } else {
            self.stale_since = None;
        }
        if physical || (!f.enabled && f.physical_active) {
            self.physical_since.get_or_insert(now);
        } else {
            self.physical_since = None;
        }
        if !f.physical_stale && !missing {
            self.pruned_at = None;
        }
        // 桌面上有虚拟显示器了（或者本来就有本机屏）：上次"主动接一次"的时刻作废
        if f.physical_active || f.virtual_active > 0 {
            self.activating_at = None;
        }
        let desired = desired(wants, f);
        // "启用着却没认出来"的计时（下面停启重试那一步用）：别的状态都清掉，重新计时
        if !wants.privacy && desired > 0 && f.enabled && f.virtual_connected == 0 {
            self.unseen_since.get_or_insert(now);
        } else {
            self.unseen_since = None;
        }
        if wants.privacy {
            self.extending = false;
            self.headless = None;
            self.probing = None;
            if !f.enabled {
                return Step::Enable;
            }
            if f.virtual_connected == 0 {
                return Step::Wait;
            }
            // 防窥也要够块数：桌面上块数和要的对不上（控制端关屏减块也走这里）就停启一次对齐
            if f.virtual_connected != desired {
                return self.reconfigure(now, desired);
            }
            if !self.isolated || f.virtual_active == 0 || f.physical_active {
                return Step::Isolate;
            }
            return Step::Idle;
        }
        if !f.enabled {
            self.extending = false;
            self.retry_at = None;
            self.plugged_since = None;
            self.probe_seen = None;
        }
        if self.isolated {
            return if f.enabled {
                self.disable(now)
            } else {
                Step::Restore
            };
        }
        // 先结束防窥并恢复本机显示器，不能把防窥用的唯一显示器当成扩展屏。
        // 没有本机屏时照常补屏；只有补屏不算扩展成功，会话自己有超时。
        if wants.extend && f.physical_active {
            self.extending = true;
            self.headless = None;
            self.probing = None;
            return if !f.enabled {
                Step::Enable
            } else if f.virtual_connected == 0 {
                Step::Wait
            } else if f.virtual_connected != desired {
                // 真叠加：独立桌面的块数也要和 tab 要的对齐（加屏补齐、关屏减块都走这里，定位见 `Step::Extend`）
                self.reconfigure(now, desired)
            } else if !f.extended {
                Step::Extend
            } else {
                Step::Idle
            };
        }
        if self.extending && !f.physical_active && !f.physical_connected.is_empty() {
            // 虚拟屏出来后原来的显示器都被 Windows 撤下了（并没拔线）。停用一次让它恢复。
            return self.disable(now);
        }
        if !f.enabled {
            if let Some(until) = self.probing {
                if now < until && !physical {
                    return Step::Idle;
                }
                self.probing = None;
            }
            // 补屏要两边都说没屏才补：CCD 在热插拔 / 投影切换 / 驱动重置的瞬时窗口可能
            // 报 0 条路径（[`super::topology::query`] 把它当"空桌面"的正面事实），会话侧
            // DXGI 还看得见显示器时不能据此启用虚拟显示器。Capture::Empty 本身就是
            // "连续多次成功枚举都为空"，没有拓扑的降级路径（[`Plan::without_topology`]）也是这个口径。
            // 例外：CCD 说一块本机显示器都没接着（合盖无屏）时，DXGI 里剩下的只可能是虚拟输出
            // （例如第三方 IddCx 虚拟屏）或拔掉显示器的残留路径——都不是能用的本机屏，
            // 照样补，否则合盖机器永远补不上屏
            let nothing_connected = f.physical_connected.is_empty();
            if wants.sessions
                && !physical
                && (wants.capture == Capture::Empty || nothing_connected)
            {
                // 恢复过程中刚接上本机屏时，DXGI 的空列表可能比这次 CCD 查询旧。先等它追上。
                if f.physical_active
                    && self
                        .physical_since
                        .is_some_and(|t| now.saturating_duration_since(t) < SETTLE)
                {
                    return Step::Idle;
                }
                self.headless = Some(f.physical_connected.clone());
                return self.enable(now);
            }
            // 控制端手动加的屏（extras）：用户明确要了才启用，不等 capture 的无屏证据，本机有屏也启用。
            // Step::Enable 按 `desired` 写块数（驱动只在启用时读），设备出来后由下面的
            // Reconfigure / Activate 管接上桌面的块数。只有 base 的补屏仍须上面的 Capture::Empty 证据。
            if wants.sessions && wants.extras > 0 {
                return self.enable(now);
            }
            self.headless = None;
            return Step::Idle;
        }
        // 启用着（补屏，或者进程启动之前就启用着）
        // 块数不对就停启一次（驱动只在启用时读设置文件）；还没认出来（connected==0）就交给下面的补屏/等待
        if desired > 0 && f.virtual_connected > 0 && f.virtual_connected != desired {
            return self.reconfigure(now, desired);
        }
        // 启用着却一块都没认出来（本机有屏时手动加屏、或写进去的块数驱动没认）：不能一直
        // 停在 Idle 干等——给 Windows 挂载的时间（[`FILL_WAIT`]，与补屏一致），过了还没有就
        // 停启一次（[`Step::Reconfigure`] 按目标块数重写设置再启用）。失败由
        // [`Plan::reconfigure_failed`] 节流；补屏的 missing 路径不走这里（它有自己的停用重启循环）
        if desired > 0 && f.virtual_connected == 0 && !missing {
            return if self
                .unseen_since
                .is_some_and(|t| now.saturating_duration_since(t) >= FILL_WAIT)
            {
                self.reconfigure(now, desired)
            } else {
                Step::Wait
            };
        }
        if desired == 0 {
            // 不要虚拟屏了：没会话就停用；本机屏在桌面上（capture 认的 `physical`）就等它稳定后停用（补屏结束）
            if !wants.sessions {
                return self.disable(now);
            }
            if physical {
                let since = self.physical_since.unwrap_or(now);
                return if now.saturating_duration_since(since) >= SETTLE {
                    self.disable(now)
                } else {
                    Step::Idle
                };
            }
        }
        // 虚拟显示器认出来了却没全接到桌面上：主动接一次。手动加的多块（[`desired`] > 1）、
        // 以及有本机屏时只加了一块但还没上桌面（[`desired`] == 1）都走这里；
        // 无本机屏的单块补屏不抢下面的 [`Step::Attach`] 恢复路径（missing 时 Activate 会一直空转，
        // 停用重启用就再也不会发生）
        if (desired > 1 || physical)
            && !f.physical_stale
            && f.virtual_connected > f.virtual_active
            && f.virtual_active < desired
        {
            let due = self
                .activating_at
                .is_none_or(|t| now.saturating_duration_since(t) >= ACTIVATE_RETRY);
            if due {
                self.activating_at = Some(now);
                return Step::Activate;
            }
        }
        // 手动加的多块：照常留在桌面上，不用再管单屏的补屏/撤桌面（单屏补屏路径 desired<=1 时原样走下面）
        if desired > 1 {
            return Step::Idle;
        }
        if f.physical_stale && !f.physical_active && f.virtual_connected > 0 {
            let due = self
                .pruned_at
                .is_none_or(|t| now.saturating_duration_since(t) >= PRUNE_RETRY);
            if due {
                self.pruned_at = Some(now);
                return Step::Prune;
            }
        }
        match &self.headless {
            Some(seen) if f.physical_connected.iter().any(|t| !seen.contains(t)) => {
                // 接上了新的显示器：等一会儿（Windows 可能自己就把它放回桌面了，它还在处理的时候停用也常常失败），
                // 再停用虚拟显示器，让 Windows 把它放回桌面
                let since = *self.plugged_since.get_or_insert(now);
                if now.saturating_duration_since(since) < SETTLE {
                    return Step::Idle;
                }
                let step = self.disable(now);
                if step == Step::Disable {
                    self.probing = Some(now + PROBE);
                    self.probe_seen = self.headless.take();
                }
                return step;
            }
            Some(_) => {
                self.plugged_since = None;
            }
            None => {
                self.headless = Some(f.physical_connected.clone());
            }
        }
        if missing {
            let step = self.wait_for_fill(now);
            // Windows 可能记着“断开此显示器”。能看到虚拟输出时，先尝试接上它，不急着重启驱动。
            if step == Step::Wait
                && f.virtual_connected > 0
                && !f.physical_active
                && !f.physical_stale
                && self.pruned_at.is_none()
            {
                self.pruned_at = Some(now);
                return Step::Attach;
            }
            step
        } else {
            Step::Idle
        }
    }
}

/// 现在一共要几块虚拟显示器。防窥恒留一块给被控端看，控制端手动加的 extras 真叠加其上；
/// 别的：本机没显示器（或 `extend` 的独立桌面）时自动补一块，同样叠加 extras。都封顶
/// [`super::MAX_VIRTUAL`]。
pub(super) fn desired(wants: Wants, f: &Facts) -> u8 {
    if wants.privacy {
        // 基数恒为 1：防窥下 extend 会被重置（见 step 的 privacy 分支），桌面多于 1 块的虚拟屏
        // 只可能来自 extras。不能拿 virtual_active 当基数——extras 落地后它已含这几块，再叠
        // extras 会每轮把目标涨一份，一路顶到 MAX_VIRTUAL。
        return wants.extras.saturating_add(1).min(super::MAX_VIRTUAL);
    }
    let base = u8::from(wants.extend || (wants.sessions && !f.physical_active));
    (base + wants.extras).min(super::MAX_VIRTUAL)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_size_must_never_restart_an_isolated_or_shared_topology() {
        let wants = Wants {
            sessions: true,
            ..Wants::default()
        };
        let mut facts = Facts {
            enabled: true,
            virtual_active: 1,
            ..Facts::default()
        };
        let plan = Plan::default();
        assert!(plan.can_resize_fill(wants, &facts));
        assert!(!plan.can_resize_fill(
            Wants {
                privacy: true,
                ..wants
            },
            &facts
        ));
        assert!(!plan.can_resize_fill(
            Wants {
                extend: true,
                ..wants
            },
            &facts
        ));
        assert!(!Plan::new(true).can_resize_fill(wants, &facts));
        facts.physical_connected.push((1, 1));
        assert!(!plan.can_resize_fill(wants, &facts));
        facts.physical_connected.clear();
        facts.physical_stale = true;
        assert!(!plan.can_resize_fill(wants, &facts));
    }

    const MONITOR: Target = (1, 7);

    fn facts(enabled: bool, virtual_active: bool, physical_active: bool) -> Facts {
        Facts {
            enabled,
            virtual_connected: u8::from(enabled),
            virtual_active: u8::from(virtual_active),
            virtual_mode: None,
            extended: virtual_active && physical_active,
            physical_active,
            physical_stale: false,
            physical_connected: if physical_active {
                vec![MONITOR]
            } else {
                vec![]
            },
        }
    }

    const SESSION: Wants = Wants {
        privacy: false,
        extend: false,
        sessions: true,
        extras: 0,
        capture: Capture::Other,
    };
    const PRIVACY: Wants = Wants {
        privacy: true,
        ..SESSION
    };
    const NOBODY: Wants = Wants {
        sessions: false,
        ..SESSION
    };
    const EMPTY: Wants = Wants {
        capture: Capture::Empty,
        ..SESSION
    };

    #[test]
    fn reconnect_with_no_topology_uses_the_device_state() {
        let mut p = Plan::default();
        let t = Instant::now();
        let off = Facts::default();
        let on = facts(true, true, false);
        assert_eq!(p.step(EMPTY, &off, t), Step::Enable);
        assert_eq!(p.step(SESSION, &on, t), Step::Idle);
        assert_eq!(p.step(NOBODY, &on, t), Step::Disable);
        let t = t + Duration::from_secs(13 * 60);
        // Code 22，CCD 一直失败。只有会话也确认持续无屏才启用，不能因为一次查询失败就改桌面。
        assert_eq!(p.without_topology(SESSION, false, t), None);
        assert_eq!(p.without_topology(EMPTY, false, t), Some(Step::Enable));
        p.fill_attempted(t);
        assert_eq!(p.without_topology(EMPTY, false, t), Some(Step::Backoff));
        assert_eq!(p.step(EMPTY, &off, t), Step::Backoff);
        let t = t + ENABLE_RETRY;
        assert_eq!(p.without_topology(EMPTY, false, t), Some(Step::Enable));
        assert_eq!(p.without_topology(EMPTY, true, t), Some(Step::Wait));
        // CCD 恢复，原本就接着的本机屏不算新插入，不能打断刚补上的画面。
        let on = Facts {
            physical_connected: vec![MONITOR],
            ..on
        };
        assert_eq!(p.step(SESSION, &on, t), Step::Idle);
        assert_eq!(p.step(SESSION, &on, t + SETTLE), Step::Idle);
        assert_eq!(p.without_topology(SESSION, true, t + FILL_WAIT), None);
        assert_eq!(
            p.without_topology(NOBODY, true, t + FILL_WAIT),
            Some(Step::Disable)
        );
    }

    /// 防窥开启时控制端手动加的屏（`extras`）要真叠加到隔离基数（1 块）上：`desired` 给
    /// 1 + extras，桌面块数不够时 privacy 分支停启一次（Reconfigure）补齐，不再是无视 extras
    /// 的静默 no-op（控制端只能等本地超时）。
    #[test]
    fn privacy_honors_manually_added_displays() {
        let t = Instant::now();
        // 本机无物理屏，一块虚拟显示器已启用并接上桌面
        let on = facts(true, true, false);
        let wants = Wants {
            extras: 2,
            ..PRIVACY
        };

        // 防窥下 desired = 隔离基数 1 + extras 2 = 3（不再只看桌面现有块数）
        assert_eq!(desired(wants, &on), 3);
        // 对照：非防窥下 extras 也叠加（base 1 + extras 2 = 3）
        assert_eq!(desired(Wants { extras: 2, ..SESSION }, &on), 3);
        // extras=0 时防窥仍只要 1 块（隔离基数），与旧行为一致
        assert_eq!(desired(PRIVACY, &on), 1);

        // 桌面 1 块 < desired 3：停启一次补齐块数（Reconfigure），不再无视 extras
        let mut p = Plan::new(false);
        assert_eq!(p.step(wants, &on, t), Step::Reconfigure(3));

        // 块数接够（connected=3、active=3）且已隔离：Idle
        let enough = Facts {
            virtual_connected: 3,
            virtual_active: 3,
            ..on
        };
        p.isolated = true;
        assert_eq!(p.step(wants, &enough, t), Step::Idle);
    }

    /// 控制端关掉手动加的屏（extras 减一）后，防窥/扩展分支的块数对账也要减下来：
    /// `virtual_connected` 比 `desired` 多同样要停启一次对齐（Reconfigure）。旧逻辑只认
    /// "少了才补"，关屏永远 no-op，控制端只能等本地超时（0.5.6 切屏实测的关闭失败）
    #[test]
    fn closing_a_manually_added_display_reconfigures_down() {
        let t = Instant::now();
        // 防窥：隔离基数 1 + 控制端加过 2 块，桌面 3 块都已接上
        let three = Facts {
            virtual_connected: 3,
            virtual_active: 3,
            ..facts(true, true, false)
        };
        let privacy2 = Wants {
            extras: 2,
            ..PRIVACY
        };
        assert_eq!(desired(privacy2, &three), 3);
        let mut p = Plan::new(true); // 防窥中，已隔离
        assert_eq!(p.step(privacy2, &three, t), Step::Idle);

        // 关掉一块（extras 2→1）：desired 2 < connected 3，停启对齐到 2
        let privacy1 = Wants {
            extras: 1,
            ..PRIVACY
        };
        assert_eq!(p.step(privacy1, &three, t), Step::Reconfigure(2));
        // 全关掉（extras→0）：desired 1，对齐到 1
        assert_eq!(p.step(PRIVACY, &three, t), Step::Reconfigure(1));
        // 对齐之后（connected 回到 desired）：照常 Idle，不再反复停启
        let two = Facts {
            virtual_connected: 2,
            virtual_active: 2,
            ..three
        };
        assert_eq!(p.step(privacy1, &two, t), Step::Idle);

        // 扩展：独立桌面基数 1 + extras，本机屏在桌面上、虚拟 3 块已接上；关一块同样要减
        let mut q = Plan::default();
        let on = Facts {
            virtual_connected: 3,
            virtual_active: 3,
            ..facts(true, true, true)
        };
        let extend2 = Wants {
            extend: true,
            extras: 2,
            ..SESSION
        };
        assert_eq!(desired(extend2, &on), 3);
        assert_eq!(q.step(extend2, &on, t), Step::Idle);
        let extend1 = Wants {
            extend: true,
            extras: 1,
            ..SESSION
        };
        assert_eq!(q.step(extend1, &on, t), Step::Reconfigure(2));
    }

    #[test]
    fn inactive_fill_attaches_before_restarting_and_rechecks_demand() {
        let mut p = Plan::default();
        let t = Instant::now();
        let off = Facts::default();
        let pending = Facts {
            enabled: true,
            ..Facts::default()
        };
        let connected = facts(true, false, false);
        assert_eq!(p.step(EMPTY, &off, t), Step::Enable);
        assert_eq!(p.step(EMPTY, &pending, t), Step::Wait);
        assert_eq!(p.step(EMPTY, &connected, t), Step::Attach);
        assert_eq!(p.step(EMPTY, &connected, t + SETTLE), Step::Wait);
        // 接上来过一次，后来又没了：从再次无屏开始算，不沿用第一次启用的时刻。
        assert_eq!(
            p.step(EMPTY, &facts(true, true, false), t + SETTLE),
            Step::Idle
        );
        let t = t + FILL_WAIT;
        assert_eq!(p.step(EMPTY, &pending, t), Step::Wait);
        let t = t + FILL_WAIT;
        assert_eq!(p.step(EMPTY, &pending, t), Step::Disable);
        assert_eq!(p.step(NOBODY, &off, t), Step::Idle);
        assert_eq!(p.step(SESSION, &facts(false, false, true), t), Step::Idle);
        assert_eq!(p.step(EMPTY, &off, t), Step::Enable);
        // CCD 继续报错、刚发生重连都不能绕开设备级的冷却时间。
        assert_eq!(p.without_topology(EMPTY, true, t), Some(Step::Wait));
        assert_eq!(p.step(EMPTY, &pending, t + FILL_WAIT), Step::Wait);
        assert_eq!(
            p.without_topology(EMPTY, true, t + RESTART_GAP),
            Some(Step::Disable)
        );
    }

    #[test]
    fn a_stale_active_path_cannot_remove_the_only_capturable_display() {
        let mut p = Plan::default();
        let t = Instant::now();
        let local = facts(false, false, true);
        let both = facts(true, true, true);
        assert_eq!(p.step(SESSION, &local, t), Step::Idle);
        assert_eq!(p.step(EMPTY, &local, t), Step::Idle);
        let t = t + SETTLE;
        assert_eq!(p.step(EMPTY, &local, t), Step::Enable);
        let only_virtual = Wants {
            capture: Capture::VirtualOnly,
            ..SESSION
        };
        assert_eq!(p.step(only_virtual, &both, t), Step::Idle);
        let t = t + FILL_WAIT;
        assert_eq!(p.step(only_virtual, &both, t), Step::Idle);
        assert_eq!(p.step(SESSION, &both, t), Step::Idle);
        assert_eq!(p.step(SESSION, &both, t + SETTLE), Step::Disable);
    }

    #[test]
    fn no_fill_recovery_during_privacy_extension_or_hotplug_probe() {
        let t = Instant::now();
        for wants in [
            Wants {
                privacy: true,
                ..EMPTY
            },
            Wants {
                extend: true,
                ..EMPTY
            },
        ] {
            let mut p = Plan::default();
            assert_eq!(p.without_topology(wants, false, t), None);
            assert_eq!(p.without_topology(wants, true, t + FILL_WAIT), None);
        }
        assert_eq!(Plan::new(true).without_topology(EMPTY, false, t), None);
        let mut p = Plan::default();
        let plugged = Facts {
            physical_connected: vec![MONITOR],
            ..facts(true, true, false)
        };
        assert_eq!(p.step(EMPTY, &Facts::default(), t), Step::Enable);
        assert_eq!(p.step(SESSION, &plugged, t), Step::Idle);
        let t = t + SETTLE;
        assert_eq!(p.step(SESSION, &plugged, t), Step::Disable);
        assert_eq!(p.without_topology(EMPTY, false, t), None);
        assert_eq!(
            p.without_topology(EMPTY, false, t + PROBE),
            Some(Step::Enable)
        );
    }

    #[test]
    fn extension_keeps_local_displays_and_yields_to_privacy() {
        let mut p = Plan::default();
        let now = Instant::now();
        let extend = Wants {
            extend: true,
            ..SESSION
        };
        assert_eq!(
            p.step(extend, &facts(false, false, true), now),
            Step::Enable
        );
        let mut f = facts(true, false, true);
        f.virtual_connected = 0;
        assert_eq!(p.step(extend, &f, now), Step::Wait);
        f.virtual_connected = 1;
        assert_eq!(p.step(extend, &f, now), Step::Extend);
        f.virtual_active = 1; // 还在镜像
        assert_eq!(p.step(extend, &f, now), Step::Extend);
        f.extended = true;
        assert_eq!(p.step(extend, &f, now + SETTLE), Step::Idle);
        assert_eq!(p.step(SESSION, &f, now + SETTLE), Step::Disable);
        assert_eq!(
            p.step(
                Wants {
                    privacy: true,
                    ..extend
                },
                &f,
                now
            ),
            Step::Isolate
        );
        p.isolated = true;
        assert_eq!(
            p.step(extend, &facts(true, true, false), now),
            Step::Disable
        );
        assert_eq!(
            p.step(extend, &facts(false, false, true), now),
            Step::Restore
        );
    }

    #[test]
    fn extension_rolls_back_if_windows_disconnects_the_primary() {
        let now = Instant::now();
        let mut p = Plan::default();
        let extend = Wants {
            extend: true,
            ..SESSION
        };
        assert_eq!(
            p.step(extend, &facts(false, false, true), now),
            Step::Enable
        );
        let only_virtual = Facts {
            physical_connected: vec![MONITOR],
            ..facts(true, true, false)
        };
        assert_eq!(p.step(extend, &only_virtual, now), Step::Disable);
        assert_eq!(p.step(SESSION, &facts(false, false, true), now), Step::Idle);
    }

    /// 显示器开着：什么也不做；关了电源（从桌面上没了）：补一个，开回来一会儿之后停用
    #[test]
    fn fills_in_while_the_monitor_is_off() {
        let mut p = Plan::default();
        let t0 = Instant::now();
        assert_eq!(p.step(SESSION, &facts(false, false, true), t0), Step::Idle);
        assert_eq!(
            p.step(EMPTY, &facts(false, false, false), t0),
            Step::Enable
        );
        // 启用了，还没出来：等 Windows 挂载（超过 FILL_WAIT 还没有就停启对账）；出来了
        let waiting = Facts {
            enabled: true,
            ..Facts::default()
        };
        assert_eq!(p.step(SESSION, &waiting, t0), Step::Wait);
        assert_eq!(p.step(SESSION, &facts(true, true, false), t0), Step::Idle);
        // 显示器开回来了，Windows 把它放回了桌面
        assert_eq!(p.step(SESSION, &facts(true, true, true), t0), Step::Idle);
        assert_eq!(
            p.step(SESSION, &facts(true, true, true), t0 + SETTLE),
            Step::Disable
        );
        assert_eq!(
            p.step(SESSION, &facts(false, false, true), t0 + SETTLE),
            Step::Idle
        );
        // 没有会话了：不补屏；补着的停用
        assert_eq!(p.step(NOBODY, &facts(false, false, false), t0), Step::Idle);
        assert_eq!(p.step(NOBODY, &facts(true, true, false), t0), Step::Disable);
    }

    /// 补着屏时接上了显示器、Windows 却没把它放回桌面（例如它的设置是"只在 2 上显示"，或者合着盖子）：
    /// 停用一下让它试试，放不回去就过一会儿再补，同一组显示器不再反复试
    #[test]
    fn a_new_monitor_gets_one_try() {
        let mut p = Plan::default();
        let t0 = Instant::now();
        assert_eq!(
            p.step(EMPTY, &facts(false, false, false), t0),
            Step::Enable
        );
        assert_eq!(p.step(SESSION, &facts(true, true, false), t0), Step::Idle);
        let plugged = Facts {
            physical_connected: vec![MONITOR],
            ..facts(true, true, false)
        };
        // 先等一会儿：Windows 可能自己就把它放回桌面了
        assert_eq!(p.step(SESSION, &plugged, t0), Step::Idle);
        let t1 = t0 + SETTLE;
        assert_eq!(p.step(SESSION, &plugged, t1), Step::Disable);
        let disabled = Facts {
            physical_connected: vec![MONITOR],
            ..facts(false, false, false)
        };
        assert_eq!(p.step(SESSION, &disabled, t1), Step::Idle);
        assert_eq!(p.step(EMPTY, &disabled, t1 + PROBE), Step::Enable);
        let enabled = Facts {
            physical_connected: vec![MONITOR],
            ..facts(true, true, false)
        };
        assert_eq!(p.step(SESSION, &enabled, t1 + PROBE), Step::Idle);
        // 显示器拔掉了：不用试
        assert_eq!(
            p.step(SESSION, &facts(true, true, false), t1 + PROBE),
            Step::Idle
        );
    }

    /// 停用失败了（显示器刚插上、Windows 还在处理）：过一会儿再试，接回来的显示器还算新接上的，不会就此一直补着屏；
    /// 本机的显示器回到桌面之后要停用时失败了也一样
    #[test]
    fn a_failed_disable_is_retried() {
        let mut p = Plan::default();
        let t0 = Instant::now();
        assert_eq!(
            p.step(EMPTY, &facts(false, false, false), t0),
            Step::Enable
        );
        assert_eq!(p.step(SESSION, &facts(true, true, false), t0), Step::Idle);
        let plugged = Facts {
            physical_connected: vec![MONITOR],
            ..facts(true, true, false)
        };
        assert_eq!(p.step(SESSION, &plugged, t0), Step::Idle);
        let t1 = t0 + SETTLE;
        assert_eq!(p.step(SESSION, &plugged, t1), Step::Disable);
        p.disable_failed(t1);
        assert_eq!(p.step(SESSION, &plugged, t1), Step::Backoff);
        // 不用再等它稳定下来
        assert_eq!(p.step(SESSION, &plugged, t1 + RETRY), Step::Disable);
        p.disable_failed(t1 + RETRY);
        // Windows 自己把它放回了桌面：照常停用，刚失败过就先等着
        let back = Facts {
            physical_connected: vec![MONITOR],
            ..facts(true, true, true)
        };
        let t2 = t1 + RETRY;
        assert_eq!(p.step(SESSION, &back, t2), Step::Idle);
        assert_eq!(p.step(SESSION, &back, t2 + SETTLE), Step::Disable);
        p.disable_failed(t2 + SETTLE);
        assert_eq!(p.step(SESSION, &back, t2 + SETTLE), Step::Backoff);
        assert_eq!(p.step(SESSION, &back, t2 + SETTLE + RETRY), Step::Disable);
        // 停用了：之后接上的显示器照常
        let off = Facts {
            physical_connected: vec![MONITOR],
            ..facts(false, false, true)
        };
        assert_eq!(p.step(SESSION, &off, t2 + SETTLE + RETRY), Step::Idle);
    }

    /// 防窥：启用、等它出来、只留它；本机的显示器又回到桌面上就再撤；结束时先停用再恢复
    #[test]
    fn privacy_isolates_and_restores() {
        let mut p = Plan::default();
        let t0 = Instant::now();
        assert_eq!(
            p.step(PRIVACY, &facts(false, false, true), t0),
            Step::Enable
        );
        let waiting = Facts {
            enabled: true,
            virtual_connected: 0,
            ..facts(true, false, true)
        };
        assert_eq!(p.step(PRIVACY, &waiting, t0), Step::Wait);
        // Windows 把它扩展到了桌面上（本机的也还在）
        assert_eq!(p.step(PRIVACY, &facts(true, true, true), t0), Step::Isolate);
        p.isolated = true;
        assert_eq!(p.step(PRIVACY, &facts(true, true, false), t0), Step::Idle);
        // 有人插拔了显示器，Windows 把它放回了桌面
        assert_eq!(p.step(PRIVACY, &facts(true, true, true), t0), Step::Isolate);
        // 结束：先停用，再恢复
        assert_eq!(p.step(NOBODY, &facts(true, true, false), t0), Step::Disable);
        assert_eq!(
            p.step(NOBODY, &facts(false, false, true), t0),
            Step::Restore
        );
        p.isolated = false;
        assert_eq!(p.step(NOBODY, &facts(false, false, true), t0), Step::Idle);
    }

    /// 拔掉了最后一个显示器，Windows 却没把它撤下桌面（路径还在、画面不再动）：补屏，虚拟显示器出来之后把拔掉的撤下来；
    /// 撤不下来过一会儿再试；插回去之后停用虚拟显示器，让 Windows 把它放回桌面
    #[test]
    fn an_unplugged_monitor_left_on_the_desktop() {
        let mut p = Plan::default();
        let t0 = Instant::now();
        let unplugged = |enabled: bool, virtual_active: bool| Facts {
            physical_stale: true,
            ..facts(enabled, virtual_active, false)
        };
        // 刚拔掉：先等一下，一直是拔掉的才补屏
        assert_eq!(p.step(SESSION, &unplugged(false, false), t0), Step::Idle);
        let t1 = t0 + STALE_SETTLE;
        assert_eq!(p.step(EMPTY, &unplugged(false, false), t1), Step::Enable);
        // 启用了，还没出来：等 Windows 挂载（超过 FILL_WAIT 还没有就停启对账）
        let waiting = Facts {
            enabled: true,
            physical_stale: true,
            ..Facts::default()
        };
        assert_eq!(p.step(SESSION, &waiting, t1), Step::Wait);
        // 出来了（Windows 把它扩展到了拔掉的那个旁边）：撤下拔掉的
        assert_eq!(p.step(SESSION, &unplugged(true, true), t1), Step::Prune);
        // 没撤下来：过一会儿再试
        assert_eq!(p.step(SESSION, &unplugged(true, true), t1), Step::Idle);
        assert_eq!(
            p.step(SESSION, &unplugged(true, true), t1 + PRUNE_RETRY),
            Step::Prune
        );
        // 撤下来了：只剩虚拟显示器
        assert_eq!(p.step(SESSION, &facts(true, true, false), t1), Step::Idle);
        // 插回去了，Windows 没把它放回桌面：等一会儿，停用一下让它试试
        let plugged = Facts {
            physical_connected: vec![MONITOR],
            ..facts(true, true, false)
        };
        assert_eq!(p.step(SESSION, &plugged, t1), Step::Idle);
        assert_eq!(p.step(SESSION, &plugged, t1 + SETTLE), Step::Disable);
        // 只是一闪而过：不补屏
        let mut p = Plan::default();
        assert_eq!(p.step(SESSION, &unplugged(false, false), t0), Step::Idle);
        assert_eq!(p.step(SESSION, &facts(false, false, true), t0), Step::Idle);
        assert_eq!(p.step(SESSION, &unplugged(false, false), t1), Step::Idle);
        // 没有会话了：不撤
        let mut p = Plan::default();
        assert_eq!(p.step(NOBODY, &unplugged(true, true), t1), Step::Idle);
        assert_eq!(
            p.step(NOBODY, &unplugged(true, true), t1 + STALE_SETTLE),
            Step::Disable
        );
    }

    /// 补着屏的时候打开防窥：不用再启用，直接只留它
    #[test]
    fn privacy_while_filling_in() {
        let mut p = Plan::default();
        let t0 = Instant::now();
        assert_eq!(
            p.step(EMPTY, &facts(false, false, false), t0),
            Step::Enable
        );
        assert_eq!(
            p.step(PRIVACY, &facts(true, true, false), t0),
            Step::Isolate
        );
        p.isolated = true;
        assert_eq!(p.step(PRIVACY, &facts(true, true, false), t0), Step::Idle);
        // 关掉防窥：显示器还关着、会话还在，恢复之后又会补屏
        assert_eq!(
            p.step(SESSION, &facts(true, true, false), t0),
            Step::Disable
        );
        assert_eq!(
            p.step(SESSION, &facts(false, false, false), t0),
            Step::Restore
        );
        p.isolated = false;
        assert_eq!(
            p.step(EMPTY, &facts(false, false, false), t0),
            Step::Enable
        );
    }

    /// 控制端手动加的屏（extras）：本机有屏也要启用并接上桌面。
    /// 之前 `!f.enabled` 分支只管无本机屏的补屏，手动加屏在本机有屏时永远 Idle。
    #[test]
    fn manual_add_enables_and_attaches_with_a_local_display() {
        let t0 = Instant::now();
        let manual = Wants {
            extras: 1,
            ..SESSION
        };
        // 本机屏在桌面、设备未启用：手动加屏走 Enable（之前是 Idle）
        let mut p = Plan::default();
        assert_eq!(p.step(manual, &facts(false, false, true), t0), Step::Enable);
        // 没有手动加屏时，本机有屏的行为不变：Idle
        let mut p2 = Plan::default();
        assert_eq!(
            p2.step(SESSION, &facts(false, false, true), t0),
            Step::Idle
        );
        // 设备认出来了（connected=1）还没上桌面（active=0）：本机有屏、desired==1 也走 Activate
        let mut p3 = Plan::default();
        assert_eq!(
            p3.step(manual, &facts(true, false, true), t0),
            Step::Activate
        );
        // 已经接上桌面：Idle
        let mut p4 = Plan::default();
        assert_eq!(p4.step(manual, &facts(true, true, true), t0), Step::Idle);
    }

    /// 手动加屏的块数与接入：块数不对停启一次对账；headless 多屏把没上桌面的那块接上；
    /// headless 单块补屏（missing）不抢 Attach/停用重启的恢复路径。
    #[test]
    fn manual_add_reconfigures_count_and_headless_multi_attaches() {
        let t0 = Instant::now();
        // 本机屏在桌面 + 手动加两块：desired=2、connected=1 → 停启对账块数
        let mut p = Plan::default();
        let mut f = facts(true, true, true);
        f.virtual_connected = 1;
        assert_eq!(
            p.step(Wants { extras: 2, ..SESSION }, &f, t0),
            Step::Reconfigure(2)
        );
        // headless（base=1）+ 手动加一块：desired=2、connected=2、active=1 → Activate 接第二块
        let mut p2 = Plan::default();
        let mut f2 = facts(true, false, false);
        f2.virtual_connected = 2;
        f2.virtual_active = 1;
        assert_eq!(
            p2.step(Wants { extras: 1, ..SESSION }, &f2, t0),
            Step::Activate
        );
        // headless 单块补屏、missing：不是 Activate（Activate 会一直空转，抢掉恢复路径）
        let mut p3 = Plan::default();
        assert_eq!(p3.step(EMPTY, &facts(true, false, false), t0), Step::Attach);
    }

    /// 启用着却一块都没认出来：先给 Windows 挂载的时间，超过 FILL_WAIT 还没有就停启一次对账；
    /// 认出来了就转 Activate 接上桌面。没有 Capture::Empty 证据时，只要 CCD 还接着本机显示器
    /// 就不补屏（一块都没接着是合盖无屏的例外，照样补，见下）
    #[test]
    fn unseen_device_waits_then_reconfigures() {
        let t0 = Instant::now();
        // 没有 Empty 证据（capture=Other）但一块本机显示器都没接着（合盖无屏）：
        // DXGI 里剩下的只可能是虚拟输出或残留路径，照样补屏
        let mut no_evidence = Plan::default();
        assert_eq!(
            no_evidence.step(SESSION, &facts(false, false, false), t0),
            Step::Enable
        );
        // 接着本机显示器、又没有 Empty 证据：不补屏，等证据
        assert_eq!(
            no_evidence.step(SESSION, &facts(false, false, true), t0),
            Step::Idle
        );
        // 真机合盖形态：CCD 一块都没接着、残留路径还占着桌面（stale）：
        // 先等 STALE_SETTLE 防插拔一闪而过，稳定了照样补
        let stale_headless = Facts {
            physical_stale: true,
            ..facts(false, false, false)
        };
        assert_eq!(
            no_evidence.step(SESSION, &stale_headless, t0),
            Step::Idle
        );
        assert_eq!(
            no_evidence.step(SESSION, &stale_headless, t0 + STALE_SETTLE),
            Step::Enable
        );
        // 手动加屏 + 本机有屏 + 启用着但没认出来：先等
        let manual = Wants {
            extras: 1,
            ..SESSION
        };
        let mut waiting = facts(true, false, true);
        waiting.virtual_connected = 0;
        let mut p = Plan::default();
        assert_eq!(p.step(manual, &waiting, t0), Step::Wait);
        // 宽限期内：继续等，不每轮停启
        assert_eq!(p.step(manual, &waiting, t0 + FILL_WAIT / 2), Step::Wait);
        // 超过 FILL_WAIT 还没认出来：停启一次对账（按 desired 重写块数再启用）
        assert_eq!(
            p.step(manual, &waiting, t0 + FILL_WAIT),
            Step::Reconfigure(1)
        );
        // 认出来了还没上桌面：转 Activate 接上，不再停启
        assert_eq!(
            p.step(manual, &facts(true, false, true), t0 + FILL_WAIT),
            Step::Activate
        );
    }
}
