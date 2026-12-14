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
//!   就一直留着，接回来的显示器用不上）。Windows 认出了虚拟显示器却没把它接到桌面上（合盖、没有物理屏）
//!   时主动接一次，不然桌面一直是空的（[`Step::Activate`]）。最后一个会话结束后再留一会儿（等断线重连）；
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
    /// Windows 认出了几块虚拟显示器（启用之后要一会儿；一块输出在多条路径上出现，按输出去重）
    pub virtual_connected: u8,
    /// 桌面上有几块虚拟显示器
    pub virtual_active: u8,
    /// 有本机的显示器在桌面上（接着的，见 `physical_stale`）
    pub physical_active: bool,
    /// 有拔掉了的本机显示器还在桌面上（见模块说明）
    pub physical_stale: bool,
    /// 接着的本机显示器（不管在不在桌面上），排好序的
    pub physical_connected: Vec<Target>,
}

/// 想要什么
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Wants {
    /// 防窥模式
    pub privacy: bool,
    /// 有会话（或者最后一个会话刚结束不久）：要有显示器可看
    pub sessions: bool,
    /// 控制端手动加的虚拟显示器总数（在没有显示器时还会至少补一块）
    pub extras: u8,
    /// 会话侧确认"拓扑看着有屏、DXGI 却采不到"（第三方虚拟屏撑桌面、VDD 又停用时最常见）。
    /// 这时不能被 `physical_active` 骗了：照常补一块，走和"本机没屏"相同的 Enable 路径。
    /// 和控制端加屏的 `extras` 是两件事，避免两边叠加把块数弄成 2、触发停启重配打断采集。
    pub fill_in: bool,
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
    /// 已经启用着，要改块数：停用、按新的块数写设置、再启用（见 `super::manager`）
    Reconfigure(u8),
    /// 停用虚拟显示器
    Disable,
    /// 只留虚拟显示器在桌面上（防窥）
    Isolate,
    /// 按 Windows 记着的设置恢复本机的显示器（防窥结束）
    Restore,
    /// 补着屏：把拔掉了、还在桌面上的本机显示器撤下来，只留虚拟显示器（见模块说明）
    Prune,
    /// 虚拟显示器认出来了却没接到桌面（合盖、没有物理屏）：主动把它接上（见 [`Plan::step`]）
    Activate,
    /// 停用虚拟显示器刚失败了：等一会儿再试（见 [`Plan::disable_failed`]）
    Backoff,
}

/// 本机的显示器回到桌面上这么久之后才停用补屏的虚拟显示器（Windows 一个一个放回去，别刚放回一个就停）
pub(super) const SETTLE: Duration = Duration::from_secs(2);
/// 补着屏时接上了新的显示器：停用虚拟显示器之后等这么久，Windows 还没把它放回桌面就再补屏
pub(super) const PROBE: Duration = Duration::from_secs(8);
/// 撤下拔掉的显示器没成（或者 Windows 又把它放回去了）：过这么久再试
pub(super) const PRUNE_RETRY: Duration = Duration::from_secs(5);
/// 认出了虚拟显示器、它却没接到桌面：过这么久再试着接一次（别每半秒改一次显示设置）
pub(super) const ACTIVATE_RETRY: Duration = Duration::from_secs(5);
/// 桌面上的本机显示器看起来拔掉了这么久才算（插拔的那一下设备节点可能一闪而过：别为它把好好的显示器撤下来）
pub(super) const STALE_SETTLE: Duration = Duration::from_secs(2);
/// 停用虚拟显示器失败了：过这么久再试。显示器刚插上、Windows 还在处理时停用会失败（实测：等了 5 秒，
/// `ERROR_INVALID_DATA`），只试一次的话补屏的虚拟显示器就一直留着，接回来的显示器用不上
pub(super) const RETRY: Duration = Duration::from_secs(2);

#[derive(Debug, Default)]
pub(super) struct Plan {
    /// 撤下了本机的显示器（防窥），还没恢复。由执行的一方在撤下 / 恢复成功之后设置
    pub isolated: bool,
    /// 为了补屏启用的：那时接着哪些本机显示器
    headless: Option<Vec<Target>>,
    /// 让新接上的显示器回到桌面上：这之前不补屏
    probing: Option<Instant>,
    /// 本机的显示器回到桌面上的时刻
    physical_since: Option<Instant>,
    /// 上次撤下拔掉的显示器的时刻
    pruned_at: Option<Instant>,
    /// 上次试着把认出来的虚拟显示器接到桌面的时刻
    activating_at: Option<Instant>,
    /// 桌面上的本机显示器看起来都拔掉了（`physical_stale`、没有 `physical_active`）的时刻
    stale_since: Option<Instant>,
    /// 补着屏时接上了新的显示器的时刻（等 [`SETTLE`] 再停用虚拟显示器：Windows 可能自己就把它放回桌面了）
    plugged_since: Option<Instant>,
    /// 为了让新接上的显示器回到桌面而停用时，`headless` 原来记着的（停用失败的话放回去，见 [`Plan::disable_failed`]）
    probe_seen: Option<Vec<Target>>,
    /// 停用失败了：这之前不再试
    retry_at: Option<Instant>,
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

    /// 停用虚拟显示器（刚失败过的话先等着）
    fn disable(&self, now: Instant) -> Step {
        if self.retry_at.is_some_and(|t| now < t) {
            Step::Backoff
        } else {
            Step::Disable
        }
    }

    /// 改块数失败过：等一会儿再试（别每半秒就停启一次设备）
    pub fn reconfigure_failed(&mut self, now: Instant) {
        self.retry_at = Some(now + RETRY);
    }

    /// 停用（或启用）成功了：清掉失败后的等待
    pub fn enable_succeeded(&mut self) {
        self.retry_at = None;
    }

    fn reconfigure(&self, now: Instant, count: u8) -> Step {
        if self.retry_at.is_some_and(|t| now < t) {
            Step::Backoff
        } else {
            Step::Reconfigure(count)
        }
    }

    pub fn step(&mut self, wants: Wants, f: &Facts, now: Instant) -> Step {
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
        if f.physical_active {
            self.physical_since.get_or_insert(now);
        } else {
            self.physical_since = None;
        }
        if !f.physical_stale {
            self.pruned_at = None;
        }
        if f.physical_active || f.virtual_active > 0 {
            self.activating_at = None;
        }
        let desired = desired(wants, f);
        if wants.privacy {
            self.headless = None;
            self.probing = None;
            if !f.enabled {
                return Step::Enable;
            }
            if f.virtual_connected == 0 {
                return Step::Wait;
            }
            if f.virtual_connected < desired {
                return self.reconfigure(now, desired);
            }
            if !self.isolated || f.virtual_active == 0 || f.physical_active {
                return Step::Isolate;
            }
            return Step::Idle;
        }
        if !f.enabled {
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
        if !f.enabled {
            if self.retry_at.is_some_and(|t| now < t) {
                return Step::Backoff;
            }
            if let Some(until) = self.probing {
                if now < until && !f.physical_active {
                    return Step::Idle;
                }
                self.probing = None;
            }
            if desired > 0 {
                self.headless = Some(f.physical_connected.clone());
                return Step::Enable;
            }
            self.headless = None;
            return Step::Idle;
        }
        // 启用着：块数不对就停启一次（驱动只在启用时读设置文件）；还没认出来就等它出来
        if desired > 0 && f.virtual_connected > 0 && f.virtual_connected != desired {
            return self.reconfigure(now, desired);
        }
        if desired == 0 {
            if !wants.sessions {
                return self.disable(now);
            }
            if f.physical_active {
                let since = self.physical_since.unwrap_or(now);
                return if now.saturating_duration_since(since) >= SETTLE {
                    self.disable(now)
                } else {
                    Step::Idle
                };
            }
        }
        // Windows 认出了虚拟显示器却不一定把它接到桌面上：没有 active 的输出，DXGI 就列不出画面，
        // 补屏等于没做。这里主动接一次。放在 `desired > 1` 的 Idle 之前：手动加的多块也会走到这里。
        //
        // 以前只在“桌面上没有任何本机显示器”时才接；645575 那种机器上第三方虚拟屏一直撑着桌面，
        // 它被当成普通的本机显示器（`physical_active`），于是新加的 Airhand 虚拟屏认出来了却没人接上桌面，
        // 控制端只等到一个 20 秒超时。现在只要虚拟屏认出来的比桌面上的多，就试着接上：
        // 有本机屏时由 manager 走 `attach_virtual`（保留本机屏），没有时才走 `isolate`。
        if desired > 0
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
        // 手动加的多块：本机的显示器也在桌面上，照常留着，不用再管补屏/撤桌面
        if f.physical_active || desired > 1 {
            return Step::Idle;
        }
        if f.physical_stale && f.virtual_connected > 0 {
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
                step
            }
            Some(_) => {
                self.plugged_since = None;
                Step::Idle
            }
            None => {
                self.headless = Some(f.physical_connected.clone());
                Step::Idle
            }
        }
    }
}

/// 现在一共要几块虚拟显示器（本机没显示器时自动补一块，加上控制端手动要的）
pub(super) fn desired(wants: Wants, f: &Facts) -> u8 {
    if wants.privacy {
        // 防窥的时候桌面上有几块就用几块，至少一块
        return f.virtual_active.max(1);
    }
    // 会话明确说采不到屏时，即使拓扑上有"显示器"在桌面（第三方虚拟屏撑着）也补一块
    let fill = u8::from(wants.sessions && (!f.physical_active || wants.fill_in));
    (fill + wants.extras).min(super::MAX_VIRTUAL)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MONITOR: Target = (1, 7);

    fn facts(enabled: bool, virtual_active: bool, physical_active: bool) -> Facts {
        Facts {
            enabled,
            virtual_connected: if enabled { 1 } else { 0 },
            virtual_active: if virtual_active { 1 } else { 0 },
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
        sessions: true,
        extras: 0,
        fill_in: false,
    };
    const PRIVACY: Wants = Wants {
        privacy: true,
        sessions: true,
        extras: 0,
        fill_in: false,
    };
    const NOBODY: Wants = Wants {
        privacy: false,
        sessions: false,
        extras: 0,
        fill_in: false,
    };

    /// 显示器开着：什么也不做；关了电源（从桌面上没了）：补一个，开回来一会儿之后停用
    #[test]
    fn fills_in_while_the_monitor_is_off() {
        let mut p = Plan::default();
        let t0 = Instant::now();
        assert_eq!(p.step(SESSION, &facts(false, false, true), t0), Step::Idle);
        assert_eq!(
            p.step(SESSION, &facts(false, false, false), t0),
            Step::Enable
        );
        // 启用了，还没出来；出来了
        let waiting = Facts {
            enabled: true,
            ..Facts::default()
        };
        assert_eq!(p.step(SESSION, &waiting, t0), Step::Idle);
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

    /// 第三方虚拟屏撑着桌面（`physical_active` 为真）、VDD 又停用时：会话侧确认采不到屏
    /// （`fill_in`）就照常补一块；`fill_in` 与手动 `extras` 各算各的，不会静默叠成 2。
    #[test]
    fn fills_in_when_only_a_third_party_virtual_display_is_active() {
        let mut p = Plan::default();
        let t0 = Instant::now();
        let on_desktop = facts(false, false, true); // 桌面上有屏（其实是第三方虚拟屏）
        assert_eq!(p.step(SESSION, &on_desktop, t0), Step::Idle);
        let wants = Wants {
            fill_in: true,
            ..SESSION
        };
        assert_eq!(p.step(wants, &on_desktop, t0), Step::Enable);
        // 会话侧补的这一块和控制端手动加的一块分开记：desired 是 1 + 1 = 2，不是 3
        let wants = Wants {
            fill_in: true,
            extras: 1,
            ..SESSION
        };
        assert_eq!(desired(wants, &on_desktop), 2);
    }

    /// 手动加虚拟显示器：本机有显示器也加，再加一块就停启一次改块数，会话结束收回去
    #[test]
    fn adds_and_removes_extra_virtual_displays() {
        let mut p = Plan::default();
        let t0 = Instant::now();
        let one = Wants {
            sessions: true,
            extras: 1,
            ..SESSION
        };
        assert_eq!(p.step(one, &facts(false, false, true), t0), Step::Enable);
        let first = facts(true, true, true);
        assert_eq!(p.step(one, &first, t0), Step::Idle);
        let two = Wants { extras: 2, ..one };
        assert_eq!(p.step(two, &first, t0), Step::Reconfigure(2));
        let both = Facts {
            virtual_connected: 2,
            virtual_active: 2,
            ..facts(true, true, true)
        };
        assert_eq!(p.step(two, &both, t0), Step::Idle);
        assert_eq!(p.step(NOBODY, &both, t0), Step::Disable);
        assert_eq!(p.step(NOBODY, &facts(false, false, true), t0), Step::Idle);
    }

    /// 补着屏时接上了显示器、Windows 却没把它放回桌面（例如它的设置是"只在 2 上显示"，或者合着盖子）：
    /// 停用一下让它试试，放不回去就过一会儿再补，同一组显示器不再反复试
    #[test]
    fn a_new_monitor_gets_one_try() {
        let mut p = Plan::default();
        let t0 = Instant::now();
        assert_eq!(
            p.step(SESSION, &facts(false, false, false), t0),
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
        assert_eq!(p.step(SESSION, &disabled, t1 + PROBE), Step::Enable);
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
            p.step(SESSION, &facts(false, false, false), t0),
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
        assert_eq!(p.step(SESSION, &unplugged(false, false), t1), Step::Enable);
        // 启用了，还没出来：等
        let waiting = Facts {
            enabled: true,
            physical_stale: true,
            ..Facts::default()
        };
        assert_eq!(p.step(SESSION, &waiting, t1), Step::Idle);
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
            p.step(SESSION, &facts(false, false, false), t0),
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
            p.step(SESSION, &facts(false, false, false), t0),
            Step::Enable
        );
    }

    /// 合盖、没有物理屏：虚拟显示器认出来了却没接到桌面上：主动接一次；没留住就过一会儿再接
    #[test]
    fn activates_a_virtual_display_left_off_the_desktop() {
        let mut p = Plan::default();
        let t0 = Instant::now();
        let connected = Facts {
            enabled: true,
            virtual_connected: 1,
            ..Facts::default()
        };
        assert_eq!(p.step(SESSION, &connected, t0), Step::Activate);
        assert_eq!(p.step(SESSION, &connected, t0), Step::Idle);
        assert_eq!(
            p.step(SESSION, &connected, t0 + ACTIVATE_RETRY),
            Step::Activate
        );
        // 手动加过一块（desired = 2）也一样，不会在 `desired > 1` 那里 Idle
        let mut p = Plan::default();
        let two = Wants {
            extras: 1,
            ..SESSION
        };
        let connected_two = Facts {
            virtual_connected: 2,
            ..connected
        };
        assert_eq!(p.step(two, &connected_two, t0), Step::Activate);
        // 接上桌面之后不用再管；掉下来再接一次
        let active = Facts {
            virtual_active: 2,
            ..connected_two.clone()
        };
        assert_eq!(p.step(two, &active, t0), Step::Idle);
        assert_eq!(
            p.step(two, &connected_two, t0 + ACTIVATE_RETRY),
            Step::Activate
        );
    }

    /// 第三方虚拟屏一直撑着桌面（被认成本机显示器）：手动加的 Airhand 虚拟屏认出来了却没上桌面，也要接一次
    #[test]
    fn activates_an_extra_display_while_a_local_display_is_active() {
        let mut p = Plan::default();
        let t0 = Instant::now();
        let wants = Wants {
            extras: 1,
            ..SESSION
        };
        let connected = Facts {
            enabled: true,
            virtual_connected: 1,
            physical_active: true,
            physical_connected: vec![MONITOR],
            ..Facts::default()
        };
        assert_eq!(p.step(wants, &connected, t0), Step::Activate);
        let active = Facts {
            virtual_active: 1,
            ..connected
        };
        assert_eq!(p.step(wants, &active, t0), Step::Idle);
    }
}
