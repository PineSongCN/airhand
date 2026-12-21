# main → v2 合入方案

> 生成日期：2026-12-21（已按 code review 复核修订；同日按 v2 HEAD `71ebd2c` 干跑合并复核冲突全景）
> ✅ 已执行（2026-12-21）：origin/main 经 merge commit `f07a2f0` 合入 v2；正文将来时描述以合入前状态为准，本文保留作方案记录
> 目标：把 `origin/main` 最新代码合入 `v2` 分支
> 方式：merge commit（`--no-ff`），保留两边历史
> 三个待决策项已与用户确认（决策 1 经复核后重新确认：维持负编号、不考虑向前兼容），结论见第三节

---

## 一、范围与目标

把 **`origin/main`（`8db1534`，含上游 0.5.4/0.5.5 + fork 合并）** 合入 **`v2`（`71ebd2c`）**，采用 merge commit 方式，保留两边历史。**不 rebase**（72 个 v2 提交逐个重放 32 处冲突，代价极高）。

- **不合并本地 `main`**：本地 `main`（`8e11fb7`）已落后 `origin/main` 22 个提交，真正的最新 main 是 `origin/main`。
- 远程拓扑：`origin` = PineSongCN/airhand（fork，v2 在此），`upstream` = sqlpxc/airhand。`origin/main` 完整包含 `upstream/main`。
- 共同祖先：`7834ffd`（release 0.5.3）。

## 二、分支现状

| 项 | 值 |
|---|---|
| 共同祖先 | `7834ffd`（release 0.5.3） |
| v2 独有提交 | **72 个**（解锁面板、多屏虚拟显示器、文件传输、剪贴板图片、修饰键映射、原生键盘钩子、CI 定制、更新配额缓解等） |
| origin/main 独有提交 | **25 个**（0.5.4/0.5.5、扩展屏摆放、AV1、ConPTY、签名更新、移动端浮鼠/多中转、USB HID 扫码等） |
| 冲突文件 | **16 个**，共 **32 处冲突块** |
| 版本号 | base/v2 = 0.5.3 → main = 0.5.5（**自动并入，无冲突**） |

main 新增、v2 缺失的 28 个文件均为纯新增，**干净并入**（清单见附录）。

> 冲突全景初稿基于 `v2@2266638`（13 文件/24 处）。`71ebd2c`（更新配额缓解）入库后于 2026-12-21 干跑合并复核：变为 **16 文件/32 处**，新增 `client/src-tauri/src/update/install.rs`（4 处）、`client/src-tauri/src/update/mod.rs`（3 处）、`docs/usage.zh-CN.md`（1 处），解决策略见四节 B/D 类；其余 13 个文件的 hunk 数与初稿一致。

## 三、已确认的决策

### 决策 1 · proto `ControllerMsg` 撞号 → v2 私有变体改负数编号 ✅

**问题**：`ControllerMsg` 编号 1–22 两侧完全一致；v2 占用 `n(23)AddVirtualDisplay / n(24)RemoveVirtualDisplay / n(25)FilePanel / n(26)Unlock`，main 的 `PositionExtension` 也要 `n(23)` → 撞号。

**可行性已验证**：序列化用 minicbor 2.3.1（derive 0.19.5）。枚举索引以 `i64` 存储，派生宏对 `#[n(-1)]` 有显式 `is_negative()` 分支、编解码都走 `i64()`，`check_uniq` 在**编译期拒绝重复编号**。负编号是一等支持，撞号必然编译报错而非静默错码。`protocol.json` 用 JSON 命令名（`"cmd": "extend"` 等），不含 CBOR `#[n]` 标签，改编号不影响契约测试。

**结论（用户确认，经复核后重新确认）**：把 v2 独有的变体改为负数编号，main 的 `PositionExtension` 保留 `n(23)`；**HostMsg 的 v2 私有变体也一并改负数**（不再是可选）。具体映射见第五节。

**已知代价（复核 H1，用户明确接受）**：合并后 `ControllerMsg` 的 `n(23)` 语义从 v2 的 `AddVirtualDisplay` 翻转为 main 的 `PositionExtension`。若出现"控制端已更新、被控端未更新"的混跑会话，任一端发 `n(23)` 会被另一端当作**另一个已知变体**硬解（`PositionExtension` 带字段、`AddVirtualDisplay` 是单元变体），导致**解码错误**而非 cbor 的"未知变体优雅跳过"（因为 23 两侧都认识、只是含义变了）。用户已确认**不考虑向前兼容**：v2 为 dev/rc 预发布通道、两端通常随同一安装包同步更新，混跑窗口可接受，不加版本守卫。

**附带核实**：`HostMsg` **无当前撞号**——v2 的 n(23)–n(27) 与 main 完全一致（VirtualDisplay/PathReport/ViewOnly/Camera/Annotation），v2 独有的 FilePanel/Lock/UnlockResult 在 n(28)–n(30)，而 main 只到 n(27)，自动并入安全。上游下个版本极可能在 HostMsg 继续加 n(28)+，故一并改负数做前向防护（用户已确认，见第五节）。

### 决策 2 · input 修饰键映射 → 以 v2 的 modifierMap 为准 ✅

**核实**：v2 的 `modifierMap` 是 main `shouldSwapCtrlCommand` 的**泛化替代**——`devices.ts` 把旧 `swapCtrlCommand` 配置转成 `swapCtrlCommandMap()` 预设；v2 的 `pressCode/releaseCode` 重构（支持原生键盘钩子）是 main 内联逻辑的**超集**，已核对 main 的 gamepad 锁定、Esc 长按、mac CapsLock 行为均已在 v2 `pressCode` 内。

**结论（用户确认）**：`input.ts`/`session.ts` 一律取 v2 重构版，弃用 main 的 `shouldSwapCtrlCommand`/`swapForChord` 字段。**注意**：`windows.rs` 仍要折入 main 的 `wait_usb`（USB HID 扫码）与新增的 `mod text` 子模块——这部分是合并而非弃用。

### 决策 3 · virtual_display 扩展屏模型 → 统一到 main 的 ExtensionLayout ✅

**核实**：main 的 `ExtensionLayout { size: ExtensionResolution, position: ExtensionPosition }`（`layout.rs`）是 v2 尺寸模型的**严格超集**——已包含 v2 的 `ExtensionResolution`（作为 `size` 字段）+ 新增 `position`。

**结论（用户确认）**：统一到 main 的 `ExtensionLayout` 模型。把 v2 的 `extension_size`/`set_extension`/`orient_extension` 及 `mac.rs`、`manager.rs` 引用迁移到 layout 模型。前向兼容、与上游 `PositionExtension`/`placement_pending` 一致。具体见第四节 C 类。

**迁移落点（复核 M4，已具体化）**：
- `ExtensionPosition` 有 `#[default] Right`（`handshake.rs`）。v2 原传 size 的调用点构造 `ExtensionLayout { size, position: ExtensionPosition::default() }`，或在该会话已有 position 时保留之。
- main 的 Extend 路径本就是 `set_extension(on, None)`（layout=None，见 `host/session.rs:1278`），position 由后续 `PositionExtension` 消息设定——v2 迁移后沿用此约定即可，无需自造默认 position。
- v2 的 `orient_extension(landscape)` 映射到 main **已存在**的 `adjust` 闭包（`mod.rs:300-420`，已有按 landscape 交换 `size.width/height` 的同款逻辑），不必新写。

## 四、冲突全景与逐文件解决策略

### A 类 · 简单加性（取并集，5 文件）

| 文件 | 冲突块 | 策略 |
|---|---|---|
| `client/src-tauri/Cargo.toml` | 1 | 依赖取并集：v2 的 `dirs="7"` + main 的 `ring="0.17"` |
| `client/src-tauri/src/host/session.rs` | 1 | import 取并集：v2 的 `files::{...}` + main 的 `ExtensionPosition` |
| `client/src/components/SessionView.tsx` | 1 | import 取并集：v2 的 `FilePanel` 懒加载 + main 的 `ExtensionPositionPicker`。**必检（复核 M3）**：冲突只在 import 处，若 main 的 `<ExtensionPositionPicker>` JSX 渲染落在 v2 重写（+340/-151）的邻近区域，文本自动合并可能保留 v2 侧而**静默丢掉 main 的渲染**（import 进来但组件没被用，编译通过、功能缺失）。合并后必须搜 SessionView.tsx 确认 `ExtensionPositionPicker` 真被渲染且接入了 props/状态，而非仅 import |
| `client/src/lib/session.ts` | 1 | **取 v2**：`input.modifierMap` 接线（决策 2，取代 main 的 `shouldSwapCtrlCommand`） |
| `client/tests/input.test.ts` | 1 | **保留 v2** 的 Ctrl+V 粘贴测试（依赖 modifierMap） |

### B 类 · 文案并集（3 文件）

| 文件 | 策略 |
|---|---|
| `locales/en.ts` / `zh.ts` | `combo.*` 块取并集：以 main 的带括号详解文案为准 + main 新增的 `combo.ctrlAltDel` + 保留 v2 独有的 `combo.winL`；确认 v2 其余解锁/文件面板/虚拟显示器键已自动并入 |
| `docs/usage.zh-CN.md` | 1 | **文案并集**：保留 v2 扩充的"自动检查更新"条目（ETag 条件请求、`update_github_token`、配额措辞），并入 main 新增的"更新加速"条目（直连/GH-Proxy/自定义前缀、签名清单）；措辞与合并后 `install.rs` 的行为（proxy 前缀 × token × ETag 交叉）保持一致 |

### C 类 · 语义协调（3 文件）

| 文件 | 冲突块 | 策略 |
|---|---|---|
| `config.rs` | 1 | 文档注释取并集（v2 的 `file_transfer` + main 的 `update_proxy`）；确认两侧新增配置字段都在结构体里 |
| `crates/airhand-proto/src/session.rs` | 1 | **决策 1**：`ControllerMsg` 撞号，v2 私有变体改负数（见第五节） |
| `virtual_display/mod.rs` + `manager.rs` | 2 + 2 | **决策 3**：统一到 `ExtensionLayout`。`Wanted` 结构体用 main 的 `extension_layout: Option<ExtensionLayout>` + `placement_pending` 取代 v2 的 `extension_size`；`set_extension` 签名改用 `ExtensionLayout`；v2 的多屏字段（`extras`/`pending_add`/`pending_remove`）保留；manager 里 v2 的 absent_watch/pending_add 逻辑与 main 的 placement_pending/position_extension 逻辑**并存**（不同关注点）；`layout.rs`/`ExtensionPosition` 新文件并入；`set_extension` 调用点（session.rs/controller）统一签名 |

### D 类 · 高难度（4 文件）

| 文件 | 冲突块 | 策略 |
|---|---|---|
| `host/input/windows.rs` | **6**（实为结构重构，见下注） | ① 顶部 `mod` 声明三者并存：`mod text;`（main 新）+ `mod usb;`（v2）+ `mod window;`；② import 取并集（v2 的 `KEYEVENTF_UNICODE`/`VK_NUMLOCK`）；③ `lock_key_on` 泛化**取 v2**（NumLock 特性依赖，main 是旧的单 `caps_lock_on`）；④ **折入 main 的 `wait_usb`**（USB HID，#343/#349）到 v2 的 `send` 开头；⑤ IME 文本路径见下方 H2 注 |
| `client/src/lib/input.ts` | **5** | **决策 2**：整体取 v2 的 `pressCode/releaseCode/keyEventFor` 重构（是 main 内联逻辑的超集，且支持原生钩子）；`modifierMap` 取代 `shouldSwapCtrlCommand`；确认 main 的 gamepad/esc/macCaps 行为已在 v2 `pressCode` 内（已核对：是） |
| `client/src-tauri/src/update/install.rs` + `src/update/mod.rs` | **4 + 3** | **平行演进协调（`71ebd2c` vs main 0.5.4/0.5.5）**：v2 侧新增配额缓解（`releases()` 带 `token` 参数、`ReleaseCache` ETag 条件请求、`rate_limit_detail` 限流文案）；main 侧新增更新加速（`proxy` 前缀拼 URL）+ 签名清单（`check()` 带 `agent`/`proxy`/`manifest::PUBLIC_KEY`）。策略：统一签名同时携带 proxy 与 token；请求 = proxy 前缀 URL + `If-None-Match` + `Bearer`；保留 v2 的 404+Stable→空 vec 语义，但 main 的 404 分支带 `proxy.is_empty()` 守卫，经代理的 404 与签名清单校验失败如何处置要重新定（校验失败不得静默当"无新版本"）；同步改 mod.rs 调用点与测试（1 处 `check` 调用 + 2 处测试 `releases` 签名） |

> **H2 注 · windows.rs 需整体复核，不能只解 6 个冲突块**：main 把 IME 文本/扫码逻辑**重构进 `windows/text.rs`**（`unicode()`/`stroke()`/`scan_codes()`/`console_focus()`），而 v2 在 `windows.rs:414-419` **内联**做了同一件事（`KEYEVENTF_UNICODE` 逐 UTF-16 单元发送，注释"HID 只能表示物理键；输入法提交的文字…"）——两者是**同一功能的两种组织**。v2 对 windows.rs 改动达 +231 行，6 个冲突块**之外**的自动合并 hunk 可能语义不一致（重构方与功能方代码交织）。处置：优先采用 main 的 `text.rs` 模块化结构、移除 v2 内联重复；合并后 `cargo check --workspace` + **实机验证** IME 文本、终端扫码、NumLock/CapsLock，而非只看冲突标记消失。

## 五、决策 1 落地细节：负数编号映射

> `HostMsg` 与 `ControllerMsg` 是不同枚举，n() 空间独立，负数可各自从 -1 起。改的只是 `#[n(X)]` 属性，**变体名不变**，故 `SessionLane` 等 match 分支无需改动。

### ControllerMsg（撞号，必须改）

| 变体 | 现编号 | 新编号 | 归属 |
|---|---|---|---|
| `AddVirtualDisplay` | n(23) | **n(-1)** | v2 独有 |
| `RemoveVirtualDisplay` | n(24) | **n(-2)** | v2 独有 |
| `FilePanel` | n(25) | **n(-3)** | v2 独有 |
| `Unlock` | n(26) | **n(-4)** | v2 独有 |
| `PositionExtension` | —（main） | **n(23) 保留** | main 独有，占上游正数位 |

### HostMsg（无当前撞号，一并改负数做前向防护 · 已确认）

| 变体 | 现编号 | 新编号 | 理由 |
|---|---|---|---|
| `FilePanel` | n(28) | n(-1) | 上游下个版本极可能加 HostMsg n(28)+，改负数永久避让 |
| `Lock` | n(29) | n(-2) | 同上 |
| `UnlockResult` | n(30) | n(-3) | 同上 |

> HostMsg 部分用户已确认一并改（复核 L2）。**与 ControllerMsg 的 `n(23)` 不同，这里混跑是优雅降级而非硬误码**：n(28)–n(30) 只有 v2 用、main 不涉及，改负数后这两个号段在两侧都空出——旧端发 `n(28)` 新端当未知变体跳过，新端发 `n(-1)` 旧端也当未知跳过，不存在"同一号号两侧含义翻转"的问题。前向防护理由：上游 0.5.3→0.5.5 已把 HostMsg 从 ~22 推到 n27，后续大概率继续加 n28+。

### 改完必验

```bash
# 1. 权威去重检查：minicbor 派生的编译期 check_uniq 按枚举校验变体索引唯一
cd client/src-tauri && cargo check -p airhand-proto && cd -
#    （根工作区同样跑一遍：cargo check -p airhand-proto）
# 2. 负编号往返测试：编码再解码 ControllerMsg::AddVirtualDisplay / HostMsg::Lock，确认线格式为负整数且能还原
cargo test -p airhand-proto
```

> **M2 修正**：不要用 `grep -oE "n\(-?[0-9]+\)" | sort | uniq -d` 做撞号自检——它会把各枚举**字段级**的 `#[n(0)]`/`#[cbor(n(0)…)]` 也计入，不同枚举的 `n(0)` 并不冲突，产生大量假阳性。权威检查是编译期 `check_uniq`（`cargo check` 即触发）；若要脚本自检，必须**按枚举分组**且只看变体级（4 空格缩进）标签。
>
> **L1（利好）**：已核实 `crates/airhand-proto/tests/v10.rs` 的 `golden()` 字节断言只覆盖**共享变体**（n1–27，如 `HostMsg::VirtualDisplay`/`Annotation`），**不覆盖**被改号的 v2 私有变体，故负编号**不破坏现有 golden 测试**；仍跑 `cargo test -p airhand-proto` 验往返即可。

## 六、执行步骤

```bash
# 0. 前置：工作树已干净；已 fetch（本会话已做）
git checkout v2
git branch backup/v2-before-merge          # 回滚锚点

# 1. 发起合并（不自动提交，留出手工解冲突）
git merge --no-ff --no-commit origin/main

# 2. 按 A→B→C→D 顺序解 16 个文件的 32 处冲突
#    决策1：proto 负数编号（第五节）；决策2：input 取 v2；决策3：virtual_display 统一到 ExtensionLayout
#    更新模块按 D 类协调：proxy × token × ETag 平行演进，统一 releases()/check() 签名

# 3. 解完后编译/测试验证（第七节），全绿再提交
git add -A
git commit -m "Merge origin/main (0.5.5) into v2"
```

> 用 `--no-commit` 先把冲突全部解完、验证通过再落提交，避免中途产生不可编译的合并提交。

## 七、验证（提交前必须全绿）

```bash
# Rust 工作区（根：proto/link/mobile/server）
cargo test -p airhand-proto               # 协议序列化，重点验负编号往返
cargo build                               # 根工作区（cargo 会按需最小修正 Cargo.lock）
# 桌面客户端（独立工作区）
cd client/src-tauri && cargo check --workspace && cd -
# 前端
cd client && npm run typecheck && npm test && cd -   # typecheck + node --test
```

> **撞号自检**：以编译期 `check_uniq` 为准（`cargo check -p airhand-proto` 即触发，见第五节 M2），不要用全局 grep（字段级 `n(0)` 会假阳性）。
>
> **更新模块合并后必须实机验证**：检查更新按 直连/代理 × 带 token/匿名 四种组合各跑一次，确认 304 条件请求、限流文案（`rate_limit_detail` 区分认证/匿名措辞）与签名清单校验路径都正确——静态编译通过不够（同 H2 注的要求）。
>
> **M1 修正 · 锁文件**：合并自动并入了 `Cargo.lock`/`package-lock.json`，文本合并可能语义错位。处置：
> - **不要** `cargo update --workspace`——它会把所有依赖升到最新兼容版，引入与合并无关的版本跳动甚至破坏构建，违背"只并入 main 代码"的意图。
> - 让 `cargo build`/`cargo check` 在构建过程中**按需最小修正** Cargo.lock；仅当某个具体依赖报错时才 `cargo update -p <pkg>` 定点升级。
> - `package-lock.json` 用 `npm install` 协调；若严重错位再删锁重装（`rm package-lock.json && npm install`）。

## 八、收尾与 CI 影响（重要）

- **版本号**自动并入为 **0.5.5**（根 Cargo.toml / package.json / tauri.conf.json / src-tauri/Cargo.toml 版本行），无需手改。
- **L3 · dev-release 版本号衔接**：`dev-release.yml` 按"max(最近 vX.Y.Z tag, 源码版本) + 1 patch"算 rc 号。合并后源码版本变 0.5.5，故触发后首个开发版预期为 `0.5.6-rc.<run_number>`（若无更高 tag）；客户端按 semver 只升不降，需严格大于已安装版本——触发前留意现有 v tag 与已装 rc 版本，避免算出不比已装大的号。
- **`dev-release.yml` 现在仅手动触发**（`workflow_dispatch`；2026-12-21 由 `aeb09d1` 从 push 自动触发改为手动，入口是 Actions 页 "Run workflow" 或仓库根 `./trigger-dev-release.sh`）。推到 `v2` 不会再触发开发版构建；手动触发后仍编译 Windows x64 + macOS arm64 并发布 Pre-release（rc 号计算见 L3）。
- 推送属于影响共享状态的操作，**push 前单独确认**。

## 九、回滚

任一步出问题：`git merge --abort`（合并中）或 `git reset --hard backup/v2-before-merge`（已提交后）。备份分支在验证通过前不删。

---

## 附录 · main 带来、v2 缺失的新文件（干净并入，28 个）

```
.github/scripts/sign-update.mjs
.github/scripts/sign-update.test.mjs
.github/scripts/test-update.json
android/.../core/UpdateManifest.kt
android/.../data/Relays.kt
android/.../ui/UpdateProxyDialog.kt
android/.../ui/session/VirtualMouse.kt
android/.../res/drawable/ic_extension.xml
android/.../controller/GamepadsTest.kt
android/.../controller/VideoQueueTest.kt
android/.../data/RelaysTest.kt
android/.../terminal/TerminalWheelTest.kt
client/scripts/fetch-conpty.mjs
client/src-tauri/licenses/libaom.txt
client/src-tauri/src/host/encoder/av1.rs
client/src-tauri/src/host/encoder/av1_high.rs
client/src-tauri/src/host/input/windows/text.rs
client/src-tauri/src/host/terminal/conpty/backend.rs
client/src-tauri/src/host/virtual_display/layout.rs
client/src-tauri/src/update/manifest.rs
client/src-tauri/windows/conpty.json
client/src-tauri/windows/conpty/LICENSE.txt
client/src/components/ExtensionPositionPicker.tsx
ios/Airhand/Assets.xcassets/ExtensionDisplay.imageset/Contents.json
ios/Airhand/Assets.xcassets/ExtensionDisplay.imageset/ExtensionDisplay.svg
ios/Airhand/Session/VirtualMouse.swift
ios/Shared/Relays.swift
ios/Tests/RelayTests.swift
```