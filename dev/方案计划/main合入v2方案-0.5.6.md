# main → v2 合入方案（0.5.6 轮）

> 生成日期：2026-12-21。干跑依据：`git merge-tree --write-tree main v2`（v2@`2a8cb43` × main@`480b7e1`），冲突全景以该次干跑为准。
> 上一轮方案见 `main合入v2方案.md`（已执行：origin/main@`8db1534` 经 merge `f07a2f0` 合入 v2）。本轮是上游 0.5.6 入库后的**第二轮**合入。
> 2026-12-21 二次复核修订：修正 mf.rs 改动归属与 pump 调用点表述（实为 #362，main 侧未碰 pump）；验证补 web 独立工作区检查、RIV 默认值边界与 src-tauri 内嵌单测说明；调整 console 并集的验证对象表述；收尾补 android/ios 残余风险归属。
> 2026-12-22 合入后代码审查（`origin/v2..HEAD`，11 条）的复核结论补记：#4 原生尺寸守卫**被推翻**（上游 `riv-core` 的 `Size::new` 已拦 `h > 2304`，Err 分支本来就有日志），严重度中 → 低，只做了阈值对齐；#11 `flush()` 排不空 RIV 是串行提交的不变量而非疏漏，**降级为只补注释**；#7 的畸形头分支在 `ConsoleUi::packet` 路径上**当前不可达**（入队前已用 `VideoHeader::decode` 校验），改法是给未来不做校验的调用方兜底；#10 由上游规格 `riv-hybrid/src/canvas.rs` 确认「No video rectangle removes the overlay」，**代码是对的，改注释**。逐条处理状态见 `dev/私有/代码审查任务状态-20261222.md`。
> 方式：merge commit（`--no-ff --no-commit`），保留两边历史；**不 rebase**（85 个 v2 提交逐个重放代价极高）。

---

## 一、范围与目标

把 **`main`（`480b7e1`，含上游 0.5.6：RIV 混合流 opt-in、RIV v0.1.1 + NVENC AV1/HEVC 协商、release 0.5.6）** 合入 **`v2`（`2a8cb43`）**。

- 远程拓扑：`origin` = PineSongCN/airhand（fork，v2 在此），`upstream` = sqlpxc/airhand；`main` 已同步到 `upstream/main`（`3bbfdbf`）。
- 共同祖先：`8db1534`（上一轮合入的 origin/main 顶点）。
- v2 侧自上一轮合入后新积累 **85 个提交**（解锁面板迁移、还原按钮布局、采集拓扑防抖、编码器宽限、剪贴板退避、Metal 修复、文档归档等）。

## 二、分支现状

| 项 | 值 |
|---|---|
| 共同祖先 | `8db1534` |
| v2 独有提交 | **85 个** |
| main 独有提交 | **6 个**（5 个上游 + 1 个同步 merge `480b7e1`） |
| 改动面 | main 侧 74 文件 / v2 侧 148 文件；两侧都改过的交集 **29 文件**（附录二） |
| 干跑冲突 | **5 文件**（Cargo.lock、`console.rs` ×3、`client/src/lib/session.ts`） |
| 版本号 | v2 = 0.5.5 → main = 0.5.6（`tauri.conf.json` 等版本行**自动并入**，无冲突） |

## 三、冲突全景与解决策略（5 文件）

### 1. `client/src-tauri/Cargo.lock`

锁文件冲突，**不手工逐行并**。策略同上一轮 M1：代码冲突解完后跑 `cargo check`/`cargo build` 让 cargo 按合并后的 `Cargo.toml` 最小修正锁文件；仅当某个依赖具体报错才 `cargo update -p <pkg>` 定点升。不要 `cargo update --workspace`（会引入与合并无关的版本跳动）。

### 2. `client/src-tauri/src/console.rs` / `crates/airhand-link/src/console.rs` / `web/src/console.rs`（3 处）

- v2 侧：会话内双向文件传输面板（`7f25808`、`9486e42`）——console 命令分发里加了文件面板相关命令。
- main 侧：RIV opt-in（#362/#364/#370）——console 里加了 RIV/编码协商相关命令与开关。
- **策略：取并集**。两侧加的是不同命令分支，冲突集中在分发 match/枚举区；合并时把两组命令分支都保留。
  验证归属：`client/tests/console.test.ts` 测的是前端 `client/src/lib/console.ts` 与它的 Worker，**覆盖不到 Rust 侧分发**；Rust 侧并集靠 `cargo test -p airhand-link`、src-tauri 内嵌单测与实机冒烟（文件面板、RIV 开关各触达一次）。

### 3. `client/src/lib/session.ts`

- v2 侧：解锁设置迁移（`81293c8`）、hover 快捷键接管（`749b6fa`）等会话流程改动。
- main 侧：RIV opt-in 与 AV1/HEVC 协商接线（#362/#370）。
- **策略：取并集**（两侧是不同功能的接线）。冲突块解完后确认：v2 的 unlock 消息链路与 main 的 codec 协商/RIV 开关各自完整，互不吞掉对方的接线；跑 `client/tests/session.test.ts`、`client/tests/video.test.ts`、`client/tests/riv.test.ts`。

## 四、自动合并但语义必须复核（文本干净 ≠ 语义正确）

交集 29 文件里除上述冲突外其余 24 个文本自动合并成功，但以下文件两侧改的是**同一块逻辑**，合并后必须人工复核：

| 文件 | v2 侧改动 | main 侧改动 | 复核要点 |
|---|---|---|---|
| `host/encoder/mf.rs` | `pump` 改返回 `Result<bool>` + 新增 `pump_event` 3s 宽限（`2a8cb43`） | #362 重构硬件编码器枚举与协商上下文（`enum_hardware`、`GPU_TARGETS`、`GpuInput`，hunk @@32–@@511）及 MfEncoder 少数上下文行（@@749/@@1105/@@1113）；**main 侧未碰 pump**（diff 无 pump 行，两个 `self.pump` 调用点是 base 既有；二次复核修正初稿误归 #370、误称"新调用点"） | 合并后确认：(a) v2 的 `pump_event` 仍包住合并后唯一的两个 pump 等待循环；(b) #362 新增协商路径的 `bail!` 经 `pump_event` 的 Err 分支原样透传、不被 3s 宽限吞掉；(c) MfEncoder 协商上下文与 v2 的 deadline/grace 管理不交叉重置 |
| `host/pipeline.rs` | 编出帧后清零 `hw_failures`/`gpu_failures`、`hw_failures < 3` 闸门（`2a8cb43`） | 新增 `Codec::Riv` 分支、`failures.riv_source` 单源停用、RIV 无损回填 `refine_left`（#362/#370） | 失败计数口径对账：v2 的本地 `hw_failures` 清零点要覆盖 RIV 编出帧的路径；main 的 `riv_source` 停用逻辑与 v2 闸门并存时不要互相重置对方 |
| `host/capture/mod.rs` | 拓扑防抖闸门限定 `Source::Display(_)`（`2a8cb43`） | RIV 采集相关改动（dxgi.rs +15、mod.rs +3） | 确认防抖 `matches!(source, Source::Display(_))` 在 main 新增采集路径下是否仍成立；若 RIV 走了新的 Source 变体，评估防抖是否要覆盖 |
| `crates/airhand-proto/src/session.rs` | 私有变体负编号（上一轮决策 1） | 新增**字段级** `#[cbor(n(7), skip_if)] pub riv_video_mask: u8` 与 `RIV_HEVC/RIV_AV1` 常量（#362/#370） | 字段级 n(7) 与该结构体既有字段编号是否撞号——以编译期 `check_uniq` 为准（`cargo check -p airhand-proto` 触发），不要全局 grep（字段级 n(0) 假阳性，上一轮 M2） |
| `locales/en.ts` / `zh.ts` | 解锁面板文案（还原/状态等） | RIV/编码质量文案 | 并集确认：两侧新增键都在、无重复键；跑 `client/tests/i18n.test.ts` |
| `devices.rs` / `api.ts` / `console.ts` / `tests/protocol.test.ts` / `tests/session.test.ts` | 解锁/剪贴板/键盘等接线（`devices.rs` 含 v2 的 `81293c8` 等） | `devices.rs` 由 #370 改动（协商相关），`api.ts`/`console.ts` 等 RIV 接线 | `devices.rs` 是本轮交集里少数**两侧都改**的文件之一（自动合并成功）；抽查两侧接线都在、RIV 默认值没被吞，边界检查见七节 |

## 五、main 带来、v2 缺失的新文件（干净并入，6 个）

```
client/scripts/build-riv-web.mjs
client/src-tauri/src/host/encoder/riv.rs
client/src-tauri/src/host/encoder/riv/gpu.rs
client/src/lib/riv-module.ts
client/src/lib/riv.ts
client/tests/riv.test.ts
```

其余 main 侧改动（android/ios 的 RIV 解码识别、web/Dockerfile、vite.config.ts、docs 等）均为单侧新增或单侧修改，自动并入。

## 六、执行步骤

```bash
# 0. 前置：工作树干净；已 git fetch（本文档生成时已做）
git checkout v2
git branch backup/v2-before-merge-0.5.6        # 回滚锚点

# 1. 发起合并（不自动提交，留出手工解冲突与复核）
git merge --no-ff --no-commit main

# 2. 解 5 个冲突：console.rs ×3 / lib/session.ts 取并集（三节）；
#    Cargo.lock 先放一边，等代码解完由 cargo 最小修正（三节 1）
# 3. 按四节清单逐文件语义复核（mf.rs 调用点、pipeline 计数、capture 闸门、proto 字段撞号）
# 4. 验证（七节）全绿再提交
git add -A
git commit -m "Merge main (0.5.6) into v2"
```

> 用 `--no-commit` 先把冲突与语义复核全部做完、验证通过再落提交，避免中途产生不可编译的合并提交。

## 七、验证（提交前必须全绿）

```bash
# Rust 工作区（根：proto/link/mobile/server）
cargo check -p airhand-proto          # check_uniq 触发字段/变体撞号检查（四节 proto 行）
cargo test -p airhand-proto           # 协议序列化往返
cargo build                           # 根工作区（按需最小修正 Cargo.lock）
# 桌面客户端（独立工作区）
cd client/src-tauri && cargo check --workspace && cargo test && cd -
# web 独立工作区（根 members 不含 web，web/Cargo.toml 自带 [workspace]；web/src/console.rs 是冲突文件）
cd web && cargo check && cd -
# 前端
cd client && npm run typecheck && npm test && cd -
```

- **RIV 是 opt-in**：默认桌面路径不变，合并后实机抽查一次普通远程会话（画面/终端/剪贴板/解锁面板）即可确认默认路径无回归；RIV 开关打开的路径按 main 侧自带测试（`client/tests/riv.test.ts`、pipeline 单测）覆盖。
- **RIV 默认关边界**：RIV 开关/默认值接线多为 main 侧单侧改动（config.rs、QualityPanel.tsx、presets.ts 不在交集，自动合并原样取 main），但 `devices.rs` 在交集两侧都改；合并后抽查 RIV opt-in 开关与默认 codec 仍为关/原值（配置默认值 + QualityPanel 初始态 + presets），防自动合并吞掉默认值接线。
- **前端 RIV bundle 无需新增命令**：合并后 package.json 的 `test` = `typecheck && riv:web && node --test`，vite.config.ts 非 desktop 时 import `build-riv-web.mjs`，`npm test`/`npm run build` 会自动跑 RIV web 构建（v2 侧 package.json 自 base 只加了依赖、没碰 scripts，不冲突）。
- **src-tauri 单测内嵌于 src**：无 tests/ 目录（main 的 pipeline.rs 带 3 个 `#[test]`、v2 带 2 个）；`cargo test` 输出短不代表没覆盖。
- 锁文件处置同上一轮 M1：不让 `cargo update --workspace`；`package-lock.json` 自动合并成功，若 `npm ci` 报错位再 `npm install` 协调。

## 八、收尾与 CI 影响

- **版本号**自动并入为 **0.5.6**（根 Cargo.toml / package.json / tauri.conf.json / src-tauri/Cargo.toml），无需手改。
- **dev-release rc 号衔接**：`dev-release.yml` 仅手动触发；rc 号 = max(最近正式版 tag, 源码版本)，源码不领先 tag 时 patch +1。合并后源码 0.5.6、tag 已有 `v0.5.6` → 预期首个开发版为 **`0.5.7-rc.<run_number>`**；需严格大于各机已装版本（本机 0.5.5、801/803 以实际为准），触发前核对。
- **残余风险归属**：android/ios 本轮 main 侧改动较多，但 v2 侧自 base 起零改动（不在交集），自动合并原样取 main，风险低；本地无 Android SDK/Xcode、dev-release 也只编 win+mac，这两端由 CI tag 构建与实机覆盖，不在本地验证矩阵里——"验证全绿"不等于双端都验过。
- 推送属于影响共享状态的操作，**push 前单独确认**。

## 九、回滚

任一步出问题：`git merge --abort`（合并中）或 `git reset --hard backup/v2-before-merge-0.5.6`（已提交后）。备份分支在验证通过前不删。

---

## 附录一 · main 独有提交（6）

```
480b7e1 Merge branch 'sqlpxc:main' into main (sync to 0.5.6)
3bbfdbf feat(video): upgrade RIV to v0.1.1 and negotiate AV1 and HEVC on NVENC (#370)
b853424 chore: release 0.5.6 (#367)
9d8c60e fix(android): recognize RIV without advertising decoder support (#366)
83e248f feat(video): include RIV in standard desktop and web builds (#364)
6b6f0ce feat(client,video): add opt-in RIV hybrid desktop streaming (#362)
```

## 附录二 · 两侧都改过的交集文件（29，冲突 5 + 自动合并 24）

```
.gitignore
README.zh-CN.md
client/package-lock.json
client/package.json
client/src-tauri/Cargo.lock                      [冲突]
client/src-tauri/Cargo.toml
client/src-tauri/src/console.rs                  [冲突]
client/src-tauri/src/devices.rs
client/src-tauri/src/host/capture/dxgi.rs
client/src-tauri/src/host/capture/mod.rs
client/src-tauri/src/host/encoder/mf.rs
client/src-tauri/src/host/pipeline.rs
client/src/lib/api.ts
client/src/lib/console.ts
client/src/lib/session.ts                        [冲突]
client/src/locales/en.ts
client/src/locales/zh.ts
client/tests/protocol.test.ts
client/tests/session.test.ts
crates/airhand-link/src/console.rs               [冲突]
crates/airhand-link/tests/protocol.rs
crates/airhand-proto/src/session.rs
crates/airhand-proto/tests/v10.rs
docs/building.md
docs/building.zh-CN.md
docs/usage.md
docs/usage.zh-CN.md
web/Cargo.lock
web/src/console.rs                               [冲突]
```