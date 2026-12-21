# macOS CI 构建失败排查归档（dev-release 管线）

> 归档时间：2026-12-21。供后续会话（尤其 macOS 机器上的会话）接手排查用。
> 背景目标：v2 分支推送自动发开发版（`.github/workflows/dev-release.yml`，仅 Windows x64 + macOS arm64，
> Pre-release），发布后验证客户端更新检测（预发布通道）。Windows 侧管线已修通，macOS 侧卡在代码编译错误。

## 当前结论（截至本文档提交时）

macOS arm64 job 的 Build step 失败，**不是 CI 环境或签名问题，是 Rust 编译错误**：

```
error[E0004]: non-exhaustive patterns: `airhand_link::host::Request::Unlock(_)` not covered
  --> src/host/session.rs:1229:15
   |
   |         match req {
   |               ^^^ pattern `airhand_link::host::Request::Unlock(_)` not covered
   = note: `airhand_link::host::Request` defined here
   --> crates/airhand-link/src/host/session.rs:141:1
```

原因：`client/src-tauri/src/host/session.rs` 的 `request()` 里，覆盖 `Request::Unlock` 的两个分支
都带 `#[cfg(windows)]` 门控（约 1243 行的 `Request::Unlock(_) if self.injector.is_none() => {}`
和约 1475 行的 `Request::Unlock(req) => { ... }`）。Windows 上编译时分支存在、match 穷尽；
macOS 上门控掉之后 match 缺 `Unlock` 分支，直接 E0004。Windows x64 job 因此一直能过。

**修复方向（待 macOS 会话定夺）**：给非 Windows 补一个 `#[cfg(not(windows))]` 的 `Unlock` 分支——
要么 no-op（远程解锁锁屏本来就是 Windows 场景：LockApp/Winlogon），要么给控制端回一个"不支持"的
响应；属于产品行为决策，别静默吞掉 unless 确认过。修完后 macOS job 才能过，Publish 才会跑。

## CI 历史与已排除/已修复的问题（按 run 顺序）

| Run | 结果 | 原因与处置 |
|---|---|---|
| 50703878352 / 50706669109 | job 未启动即失败 | 账号账单锁定（"account is locked due to a billing issue"）。GitHub Support 工单 #5182732；Support 回复重新授权支付方式后已解锁 |
| 50714001423 / 50714595528 | Prepare 失败 | ① fork 仓库 Actions Variables 为空（`AIRHAND_SERVER`/`AIRHAND_SERVER_FP` 未配）→ 已在 Settings → Actions variables 补配；② 补配后仍失败：fork 无 vX.Y.Z tag（只有 `mac-20261207-232608`），`git tag \| grep` 无匹配返回 1，`bash -eo pipefail` 杀死 step（注解里只有 exit code 1，没有 `::error::`）→ grep 加 `|| true`（commit 11c68df） |
| 50715193256 | macOS Build 失败 | 版本号方案隐患一并修复：semver 下 `0.5.3-rc.N < 0.5.3`，客户端 `pick()` 用 `v <= current` 跳过，开发版永远检测不到 → base 改为 max(最近 tag, 源码版本) 且源码不领先时 patch +1（0.5.3 → `0.5.4-rc.N`，commit 11c68df）。macOS 失败原因当时误判为签名 |
| 50716683782 | macOS Build 失败 | 已加 ad-hoc 签名覆盖（commit 2de96e9）仍失败 → 签名假设排除（覆盖保留：发布说明本就承诺 ad-hoc signed） |
| 50722079658 | macOS Build 失败 | Build step 用 `tee` + 失败时 `::error::` 回传日志尾部（commit 7c1aebb）拿到真错误：上面的 E0004 |
| 50729522200 | 进行中 | 解耦后首次运行（commit 2114701）：macos job `continue-on-error`、Publish `needs: [prepare, windows]`、Release notes 按实际产物生成。预期发 Windows-only `v0.5.4-rc.N` Pre-release；macOS 仍卡 E0004 |

Windows x64 job 自 50715193256 起稳定成功。Publish job `needs: [prepare, windows, macos]`，
macOS 不过则 Publish 被 skip，**至今没有任何 Release 发布**，更新检测测试仍未开始。

## 远程排错手段（日志拿不到时的经验）

- job 日志 API（`/actions/jobs/{id}/logs`）未认证 403 "Must have admin rights"，浏览器里 Actions 页面
  在内置浏览器加载不出来（空白 / ERR_CONNECTION_RESET）；check-runs 的 `output.annotations` 常为空。
- 可用的公开接口：`GET /repos/{owner}/{repo}/check-runs/{check_run_id}/annotations`（check_run_id == job id），
  只能看到 `::error::`/`::warning::` 工作流命令产生的注解。
- 因此 workflow 里排错步骤用 `2>&1 | tee <file>`，失败分支把 `tail -c 3000 <file> | tr '\n\r' '  '`
  塞进 `::error::` 回传（见 dev-release.yml macOS Build step）。
- 未认证 GitHub API 限 60 次/小时/IP：轮询脚本间隔 ≥2 分钟，且对响应做 `Array.isArray` 保护
  （限流时返回对象，`.find` 会炸）。

## GitHub 打包限制与调试手段（2026-12-21 补充）

**限制现状**（本 fork 是公开仓库）：

- 公共仓库 + 标准 GitHub 托管 runner：分钟数**免费且不计量**，CI 失败重跑不消耗付费额度；用量在 Settings → Billing → GitHub Actions 查看（按仓库/系统细分）。
- Free 计划的 2000 分钟/月只计量**私有仓库**（Pro/Team 3000、Enterprise 50000）。
- 实际会碰到的限制：Free 并发 20 个 job（macOS job 最多同时 5 个）；单 job 最长 6 小时；workflow 文件 ≤500KB；未认证 API 60 次/小时（影响轮询脚本，见上节）。
- macOS runner 费率是 Linux 的 10 倍（$0.08/min），但公共仓库仍然免费。

**调试打包的方式**（按成本从低到高）：

1. **本地复现（最便宜）**：Rust 编译错误（如本次 E0004）在 Mac 上 `cargo check` 秒级复现，不用碰 CI。
2. **workflow_dispatch 手动触发**：给 dev-release.yml 加 `workflow_dispatch:` 后可在 Actions 页面点 "Run workflow" 调试构建，不用推提交。（尚未加；加的时候注意别造成两个 run 并行、同时发布两个 rc Release。）
3. **self-hosted runner（官方"不限量调试"的答案）**：自托管运行器**不计量分钟数、无配额限制**。可把调试用的 Mac 注册成 self-hosted runner（自定义 label），macOS job 直接在自己机器上跑。注意公共仓库上自托管 runner 有安全含义（任何能触发 workflow 的代码都会在你机器上跑）；本 fork 无外部 PR，风险可控。
4. **详细日志与 CLI**：Secrets 配 `ACTIONS_STEP_DEBUG=true` / `ACTIONS_RUNNER_DEBUG=true` 输出详细日志；`gh run view --log`、`gh run rerun --failed`、`gh run watch`。
5. **act**（本地 Docker 跑 workflow）不适合本项目：跑不了 macOS job。

## 仓库现状备忘

- 分支 `v2`；相关提交：ec6cfba（dev-release.yml 初版）、11c68df（版本推导 + pipefail）、
  2de96e9（macOS ad-hoc 覆盖）、7c1aebb（日志回传）。
- fork 仓库 Actions Variables：`AIRHAND_SERVER` 2026-12-21 起改为 `rd.aie.10000.wiki:4433`
  （域名解析到同一台机器 111.229.181.38；QUIC 地址格式是 `host:port`，**不能带 `http://` 前缀**），
  `AIRHAND_SERVER_FP=<64 位 hex 证书指纹>` 不变（同一台服务器、同一张证书、指纹不变；指纹取自客户端
  `config.toml` 的 trust 记录 `fp = ...`）。
- 中转地址 2026-12-21 起统一为 `rd.aie.10000.wiki:4433`：CI Variables、`build-host.bat` /
  `build-mac-arm64.sh` 默认值、`docs/building*.md`、仓库外的 `airhand-deploy.md` /
  `airhand-build-pitfalls.md`（含 grep 自检模式）都已更新。
  **注意**：`config.toml` 里 `[[device]]` / `[[device_unlock]]` 的 `server` 字段按地址字符串匹配归属，
  改地址时必须把文件里**所有** `server = "..."` 出现处一起替换，否则已有配对/解锁记录会被当成属于旧服务器。
- `client/src-tauri/tauri.macos.conf.json` 的 `signingIdentity` 是本地自签名证书名
  `Airhand Local Signing`（commit defc0b4，为 TCC 授权跨重编译持久）；CI 上由 workflow 覆盖为 `-`，
  本地 Mac 构建不受影响。**同样的隐患在 `release.yml` / `build-mac.yml` 的 macOS job 里还在**（没有覆盖），
  下次 tag 发正式版或跑 build-mac.yml 会以签名失败的形式再挂一次。
- 版本号规则（dev-release）：`max(最近 vX.Y.Z tag, tauri.conf.json 版本)`，源码不领先 tag 时 patch +1，
  再拼 `-rc.<github.run_number>`；必须严格大于已安装版本，否则客户端 semver 比较判为"不更新"。

## macOS 会话接手建议

1. 先在本机（Mac）直接 `cargo check`（或 `./build-mac-arm64.sh` 到编译阶段）复现 E0004，比等 CI 快；
2. 定 `Request::Unlock` 在非 Windows 上的行为（no-op / 回不支持），补 `#[cfg(not(windows))]` 分支；
3. 修完推送 v2，观察 `Dev release (v2)` run：Windows 已稳，macOS 过后 Publish 会发
   `v0.5.4-rc.<N>` Pre-release（两个安装包 + SHA256SUMS.txt）；
4. 然后做更新检测验证：客户端 `config.toml` 写 `update_channel = "prerelease"`、重启，
   启动 1 分钟后（或托盘手动检查）应提示新版本；
5. ~~可选决策：是否把 Publish 的 `needs` 放宽（macOS 失败也先发 Windows 产物）~~ 已做（2026-12-21）：
   macos job 加 `continue-on-error: true`，Publish `needs: [prepare, windows]`，Release notes 按实际产物
   生成表格。现在 macOS 失败只影响 run 里的 job 状态，Windows Pre-release 照常发布。