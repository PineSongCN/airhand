# sync-v2 待办事项

> **状态（2026-12-21 按 v2 最新代码核对）**：sync-v2 分支已不存在，相关提交已在 v2 历史中（本地仅存 `backup/v2-before-merge`）。功能 3 已全部落地（见下勾选）；合盖场景已由 `c4a13d4` 解决；仅剩补屏诊断开销评估未做。本文保留作记录。

## 已完成

- [x] 阶段 A：多屏协议层与 device 块数地基
- [x] 阶段 B+C：多屏虚拟显示器标签 UI（Rust 后端 + 前端）
- [x] NumLock 自动开启（移植自 v2 `10158df`）
- [x] attach_virtual 修复（移植自 v2 `cd2b47e`）

## 待办

### 3. ordered_virtual_names 虚拟屏顺序一致性（移植自 v2 `d612f3c`）

**问题**：虚拟屏在控制端标签里的显示顺序可能不一致，新增的屏不一定排在物理屏之后。

**需要的工作**（2026-12-21 核对：已全部在 v2 落地）：
- [x] `topology.rs`：新增 `virtual_names_in_order()` 查询桌面虚拟屏顺序（按 x 坐标排序）——`virtual_display/topology.rs:832`
- [x] `mod.rs`：新增 `VIRTUAL_ORDER` 静态变量（记录虚拟屏首次出现顺序）——`virtual_display/mod.rs:626`
- [x] `mod.rs`：新增 `merge_virtual_order()` 合并历史顺序和当前顺序——`mod.rs:636`
- [x] `mod.rs`：新增 `current_virtual_names()` 和 `ordered_virtual_names()` 公开函数——`mod.rs:798/808`
- [x] `dxgi.rs`：更新显示列表排序逻辑，使用 `ordered_virtual_names()` 而非默认顺序——`host/capture/dxgi.rs:451`
- [x] 测试：验证虚拟屏顺序一致性——`mod.rs` tests 有 `stale_names_in_the_virtual_order_are_dropped_oldest_first` 等用例

**影响**：仅影响用户体验一致性，不影响核心功能。

---

### 4. 其他虚拟显示器 bug 修复（移植自 v2 多个提交）

**相关提交**：
- `5ef0d32` perf(virtual-display): 降低补屏失败诊断开销并修复编译错误
- `316c1f9` fix(virtual-display): 修复 Windows 编译字段访问错误
- `d612f3c` fix: 修复虚拟显示器新增/关闭异常与排序错乱并补齐落盘日志（部分）
- `1637f3c` fix(host): activate connected virtual display on lid-closed laptops

**需要评估**：
- [x] 检查 sync-v2 是否已有类似的编译修复
- [ ] 评估补屏失败诊断开销是否需要优化
- [x] 评估合盖笔记本场景是否需要支持（`1637f3c`）——已由 v2 `c4a13d4` 解决：合盖无屏机器补屏，CCD 无本机屏连接时不再干等 `Capture::Empty`

**核实结论（黑屏修复重做）**：`fill_in` 那条链路已被上游 `Capture` 枚举取代，不再移植——

| fork 原改动 | 处置 |
| --- | --- |
| `Lease::ensure_fill_in()` | 不做：`session.rs` 的 `report_displays(listed, fill_in)` 已覆盖 |
| `Wanted.fill_in` / `plan::Wants.fill_in` | 不做：`Wants.capture`（`Capture::Empty` / `VirtualOnly`）已覆盖，且带抖动抑制与过期守卫 |
| `desired()` 里加 `\|\| wants.fill_in` | 不做：会污染块数计算，和 `enable_fill` 状态机打架 |
| manager 里 `set_enabled(true)` 兜底 | 不做：`plan::without_topology()` 已覆盖，手写会绕开 `probing` / `enable_retry_at` 节流 |

仍缺失且必要的只有 `topology::query()` 的加固，已重做：`QDC_ALL_PATHS` 报 `0x80070057` 时降级到
`QDC_ONLY_ACTIVE_PATHS`、空路径集当成"桌面没有显示器"这个正面事实而非 API 失败、逐档累积原始错误码。
`QDC_VIRTUAL_MODE_AWARE` 不进阶梯——它会换掉 `sourceInfo` 联合体布局，而 `source_mode_idx()` 读的是
`modeInfoIdx`，只有不带该 flag 时才成立（fork 当年的 VMA 分支本就是死代码，无调用点）。

**影响**：性能优化和特定硬件场景支持，非核心功能。

---

## 备注

- 功能 3 和 4 原计划在合并时不移植（用户决定），但用户现在要求记录为待办
- 功能 1 和 2 已成功移植并提交（`ff27524`）
- ~~当前 sync-v2 分支：`ff27524`~~（2026-12-21 核对：sync-v2 分支已不存在，`ff27524` 已在 v2 历史中）