# 排障记录：合盖笔记本虚拟显示器补屏失败

[← 返回 README](../README.zh-CN.md)

本文记录一次完整的问题处理过程：Windows 被控端（合盖笔记本、无物理显示器）远程连接时无法自动补出虚拟显示器、控制端出现黄色报错，从诊断到修复、再到 Windows 安装包与本机 dev 实机验证的全过程。供以后遇到同类问题时按图索骥。

## 结论先行

1. 黄色提示是**控制端本地 20 秒超时**（`VIRTUAL_DISPLAY_WAIT_MS = 20_000`）：20 秒内没收到“新显示器列表”或明确失败通知就提示，不等于被控端真的断言失败。
2. 被控端根因：合盖无物理屏时，虚拟显示器设备**已经启用、Windows 也认出来了，但没有挂到桌面**。DXGI 只列桌面上的输出，于是采集端看不到画面，补屏等于没做。原来的状态机缺少“主动把已连接的虚拟显示器接到桌面”这一步。
3. 修复后被控端会主动 `isolate()` 把虚拟显示器接上桌面，并把异步失败通过会话回传控制端；控制端收到迟到的成功事件会撤掉黄条。
4. 本机 dev 实机验证确认了“有屏稳态下不误报、不失败”；但**真正的合盖无屏故障分支（Step::Activate）未在真机触发过**——被控端环境有第三方虚拟屏一直撑着桌面。详见[验证与局限](#43-验证与局限)。

## 一、现象

- 被控端是 Windows 笔记本，**合盖后不睡眠、且没有接物理显示器**。
- 控制端远程过去时，顶部出现黄色提示：**“对方电脑没能加上虚拟显示器：the remote computer didn't report a new display in time”**。
- 控制端手动点“新建虚拟显示器”也没有效果。

## 二、诊断

### 2.1 认清黄色提示的来源

控制端 `client/src/lib/session.ts` 里，加屏请求发出后启动一个 20 秒定时器；期间收到 `displays` 事件（新显示器列表）或失败通知就结束等待。超时就显示黄条。所以“没及时报告新显示器”可能是：被控端根本没产生新显示器；产生了但没挂到桌面（本例）；或消息回传慢 / 丢失。

### 2.2 被控端虚拟显示器状态机

相关代码在 `client/src-tauri/src/host/virtual_display/`：

- `plan.rs`：决定下一步动作（`Step::Enable` / `Reconfigure` / `Activate` / `Prune` / `Idle`）；
- `manager.rs`：异步执行动作，维护显示器模式；
- `topology.rs`：用 Windows CCD（`QueryDisplayConfig` / `SetDisplayConfig`）读写显示拓扑，`isolate()` 负责“只留虚拟显示器在桌面”；
- `mod.rs`：维护意图 `Wanted`（有几个会话、是否防窥）与异步失败通知通道。

判定“虚拟显示器是否真的在桌面”靠两个量：`virtual_connected`（设备连着，devnode 存在）与 `virtual_active`（桌面活动输出里有它）。原 bug 场景正是 `virtual_connected > 0` 但 `virtual_active == 0`。

### 2.3 根因

合盖无物理屏时：Windows 认出了虚拟显示器设备（`virtual_connected > 0`），但没把它接到桌面（`virtual_active == 0`）；原状态机在这种情况下直接回到 `Idle`，没有主动去接；DXGI 只枚举桌面上的输出，采集端看不到画面；控制端 20 秒没等到新显示器列表 → 黄条。

## 三、修复

### 3.1 `1637f3c` — 被控端主动激活

- `plan.rs` 新增 `Step::Activate` 与 `ACTIVATE_RETRY`（5 秒）。当 `!physical_active && !physical_stale && virtual_connected > 0 && virtual_active == 0` 时每隔 5 秒尝试一次，不再每半秒改一次显示设置。
- `manager.rs` 在 `Step::Activate` 里调用 `topology::isolate()` 把虚拟显示器接到桌面；失败时通过 `report_failure` 记原因。
- `mod.rs` 新增 `report_failure(action, detail)`，把异步失败写入 watch 通道。
- `session.rs` 新增 `virtual_failures` 接收端与 `Tick::VirtualDisplayFailed`，把异步失败作为 `Notice::VirtualDisplayFailed` 回传控制端。
- `client/src/lib/session.ts` 收到迟到的成功 `displays` 事件时撤掉黄条。

### 3.2 `91da765` — Windows 静默安装与快速安装

同一批改动还完成：`hooks.nsh` 支持 `/S` 静默安装、检测到历史版本时的“快速安装”按钮，两者都关闭旧程序、覆盖更新、装好后自启动（服务/托盘 + 主窗口）；`plan.rs` 常量缩进与 rustfmt 差异也在此提交修正。文档 `usage.md` / `usage.zh-CN.md` 同步补充静默安装用法。

## 四、验证

### 4.1 Windows 安装包实机

本机 macOS 无 `makensis`，通过 SSH 连 Windows 构建机（`song.xu@aieshanghai.com@192.168.160.161`，远程用户 `msi\songx`，公钥登录）执行 `build-host.bat`：

- 前端 Vite 构建 → Rust release 编译 → usbip-win2 下载 → `makensis` 编译 NSIS 钩子成功，产出 `Airhand_0.4.2_x64-setup.exe`（35.26 MiB）。证明 NSIS 钩子语法与变量引用真实可编译。
- `/S` 静默安装退出码 0；`C:\Program Files\Airhand\config.toml` 保留；服务与控制台进程 PID 全部换新，自动关闭旧程序 → 覆盖更新 → 重启成功。
- 快速安装：NSIS 自绘按钮不支持 UIAutomation 的 Invoke / Legacy 模式，最后用 Win32 `EnumChildWindows` + `BM_CLICK (0x00F5)` 成功触发，验证同一条“关闭 → 覆盖 → 启动”链路。

注：静默安装自定义目录分支 `/S /D=目录` 已修复（`AirhandSaveInstDir` 暂存并恢复被 MultiUser 函数重置的 `$INSTDIR`），但未单独实机验证。

### 4.2 本机 dev 环境搭建的三个坑

1. **单实例冲突**：macOS 用 Mach 端口 `app.airhand.single-instance.<uid>` 做单实例（见 `single_instance.rs`）。安装版占着端口时 `target/debug/airhand` 启动即退出。必须先退出安装版。
2. **中转站地址**：dev 编译未带 `AIRHAND_SERVER` 时，`DEFAULT_SERVER` 默认是 `127.0.0.1:4433`；`config.toml` 里 `server` / `server_fp` 都注释着，于是 host 一直连本地超时。解决：在 `~/Library/Application Support/app.airhand.client/config.toml` 显式写真实地址与指纹。
3. **主窗口不显示**：macOS 上主窗口显示条件是 `show = !background && first_run`，配置目录已存在时 `first_run=false`，dev 只剩托盘。解决：启动时带 `AIRHAND_DEV_CONTROLLER=1`（debug 构建专用，强制开主窗口且只当控制端）。

最终启动命令：

```bash
CARGO_HOME=/tmp/airhand-cargo-home AIRHAND_DEV_CONTROLLER=1 \
  npm --prefix client run tauri dev
```

其中 `CARGO_HOME=/tmp/airhand-cargo-home` 是为了绕开 `airhand-dock` git 依赖拉取失败（用本地 patch，不改仓库文件）。

### 4.3 验证与局限

- 控制端以 dev 新代码连上被控端（`MMSI 645575`）：先确认了终端会话**不会**触发补屏（`Desktop::new → virtual_display::join` 只有桌面会话才走），后来用桌面会话连上，agent 日志出现 `virtual display manager started` 与 `desktop session starting`，编码器正常创建（NVIDIA HEVC，源 2560×1440）。
- 稳态确认：`displays=1`，`attaching it` / `no display on the desktop` / `no displays waiting` / `late retrying` / `virtual display failed` 计数全为 0，控制端无黄条。说明“有屏时不误报、不失败”。
- **局限**：被控端 `ROOT\AIRHANDVIRTUALDISPLAY\0000` 处于 `CM_PROB_DISABLED`（问题码 22，设备被禁用），而桌面的 `WinDisc` 实际来自另一个软件 `GameViewer Virtual Display Adapter`（`ROOT\DISPLAY\0000`）。有第三方虚拟屏一直撑着桌面，就不会进入“合盖后完全没有显示器”的状态，`Step::Activate` 修复分支无法被真机触发。要在真机覆盖该分支，需要一台**没有第三方虚拟屏**的被控端，合盖后彻底无显示输出。
- 另一个独立观察：桌面会话中日志每约 5 秒刷一次 `capture interrupted, reopening: AcquireNextFrame: 0x887A0026`，DXGI 采集反复中断重开、编码器跟着重建。这是采集稳定性问题，与虚拟显示器补屏无关，值得单独排查。

### 4.4 日志去哪看

Windows 服务和 agent 都通过 `OutputDebugString` 写日志，用 Sysinternals DebugView 查看，级别由 `AIRHAND_LOG` 控制：

- 桌面脚本 `enable-airhand-debug.bat`：给用户（`setx`）和服务（注册表 `Environment`）都设 `AIRHAND_LOG=debug`，并重启服务。
- 抓日志：`dbgviewcli64.exe --accepteula --global --win32 --log <file> --duration <秒>`。
- **关键**：为所有用户安装时，真正的被控端逻辑在 Session 5 的用户态 agent，不在 Session 0 的服务里。Session 0 抓不到 agent 的 `OutputDebugString`，必须用计划任务以交互用户身份（`New-ScheduledTaskPrincipal -UserId 'MSI\songx' -LogonType Interactive -RunLevel Highest`）在 Session 5 抓。

## 五、遗留与后续

- 真正的合盖无屏故障分支未真机触发，需专门环境复现。
- 静默安装自定义目录分支 `/S /D=目录` 未单独实机验证。
- DXGI `AcquireNextFrame` 反复中断（0x887A0026）待单独排查。
- 调试期产生的临时脚本、计划任务已清理；本机 dev 的 `config.toml` 中显式 server 配置与 DebugView 工具保留，供后续验证复用。

## 相关代码位置

| 主题 | 文件 |
| --- | --- |
| 控制端 20 秒超时与黄条 | `client/src/lib/session.ts` |
| 状态机与 Activate 决策 | `client/src-tauri/src/host/virtual_display/plan.rs` |
| 激活执行与失败上报 | `client/src-tauri/src/host/virtual_display/manager.rs` |
| 显示拓扑 CCD 操作 | `client/src-tauri/src/host/virtual_display/topology.rs` |
| 意图与异步失败通道 | `client/src-tauri/src/host/virtual_display/mod.rs` |
| 会话回传与 join | `client/src-tauri/src/host/session.rs` |
| 单实例互斥 | `client/src-tauri/src/single_instance.rs` |
| Windows 安装包钩子 | `client/src-tauri/windows/hooks.nsh` |
