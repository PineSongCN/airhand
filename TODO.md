# sync-v2 待办事项

## 已完成

- [x] 阶段 A：多屏协议层与 device 块数地基
- [x] 阶段 B+C：多屏虚拟显示器标签 UI（Rust 后端 + 前端）
- [x] NumLock 自动开启（移植自 v2 `10158df`）
- [x] attach_virtual 修复（移植自 v2 `cd2b47e`）

## 待办

### 3. ordered_virtual_names 虚拟屏顺序一致性（移植自 v2 `d612f3c`）

**问题**：虚拟屏在控制端标签里的显示顺序可能不一致，新增的屏不一定排在物理屏之后。

**需要的工作**：
- [ ] `topology.rs`：新增 `virtual_names_in_order()` 查询桌面虚拟屏顺序（按 x 坐标排序）
- [ ] `mod.rs`：新增 `VIRTUAL_ORDER` 静态变量（记录虚拟屏首次出现顺序）
- [ ] `mod.rs`：新增 `merge_virtual_order()` 合并历史顺序和当前顺序
- [ ] `mod.rs`：新增 `current_virtual_names()` 和 `ordered_virtual_names()` 公开函数
- [ ] `dxgi.rs`：更新显示列表排序逻辑，使用 `ordered_virtual_names()` 而非默认顺序
- [ ] 测试：验证虚拟屏顺序一致性

**影响**：仅影响用户体验一致性，不影响核心功能。

---

### 4. 其他虚拟显示器 bug 修复（移植自 v2 多个提交）

**相关提交**：
- `5ef0d32` perf(virtual-display): 降低补屏失败诊断开销并修复编译错误
- `316c1f9` fix(virtual-display): 修复 Windows 编译字段访问错误
- `d612f3c` fix: 修复虚拟显示器新增/关闭异常与排序错乱并补齐落盘日志（部分）
- `1637f3c` fix(host): activate connected virtual display on lid-closed laptops

**需要评估**：
- [ ] 检查 sync-v2 是否已有类似的编译修复
- [ ] 评估补屏失败诊断开销是否需要优化
- [ ] 评估合盖笔记本场景是否需要支持
- [ ] 决定是否移植这些修复

**影响**：性能优化和特定硬件场景支持，非核心功能。

---

## 备注

- 功能 3 和 4 原计划在合并时不移植（用户决定），但用户现在要求记录为待办
- 功能 1 和 2 已成功移植并提交（`ff27524`）
- 当前 sync-v2 分支：`ff27524` feat: 移植 v2 的 NumLock 自动开启和 attach_virtual 修复