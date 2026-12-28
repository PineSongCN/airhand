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

### 4.4 日志去哪看（落盘）

每个进程都把日志写一份到固定目录（除了原来的 stderr / `OutputDebugString`），**事后直接从文件取，不用实时挂 DebugView**。按角色分文件，单文件到 1 MiB 自动轮转（保留 `.1`、`.2`）：

| 进程 | Windows 路径 | macOS / Linux 路径 |
| --- | --- | --- |
| 被控端（SYSTEM agent，`--agent`） | `%PROGRAMDATA%\Airhand\logs\airhand-agent.log` | `~/Library/Application Support/app.airhand.client/logs/airhand.log`（macOS）<br>`~/.config/airhand/logs/airhand.log`（Linux） |
| 系统服务（`--service`） | `%PROGRAMDATA%\Airhand\logs\airhand-service.log` | 同上（非 Windows 服务和被控端在同一个进程） |
| 托盘 / 控制台、终端助手、安装命令行 | `%LOCALAPPDATA%\Airhand\logs\airhand-{app,terminal,cli}.log` | 同上 |

- **定位虚拟显示器问题看 `airhand-agent.log`**：为所有用户安装时真正的被控端逻辑在 Session 5 的用户态 agent，服务那份日志里没有采集和补屏。`%PROGRAMDATA%` 通常是 `C:\ProgramData`，登录用户能读。**仅为当前用户安装**时没有服务、被控端在托盘进程里，日志在 `airhand-app.log`。
- 日志带 UTC 时间戳、级别、目标模块和进程角色。失败那一条是 `warn` 级，形如 `virtual display add failed (Activate): <完整错误链> | <设备状态> | <显示拓扑> | <facts>`：
  - 完整错误链含 Windows 本地化的错误说明（发给控制端的 detail 只有错误码，别拿它当根因）；
  - 设备状态把"能不能用"拆开：`recorded`（是不是 Airhand 装的设备）、`devnode`、`problem=`（问题码，22 = 被禁用）、`agent`、`elevated`、`usable`——一眼能看出是驱动没装、被禁用，还是没权限；
  - 显示拓扑列出每个输出在不在桌面上、认成虚拟还是本机，看得出"虚拟屏出来了没挂到桌面"。
- 级别由 `AIRHAND_LOG` 控制，默认 `info`（失败日志已是 `warn`，够定位）；要看到补屏每轮的完整状态再设 `debug`：桌面脚本 `enable-airhand-debug.bat` 给用户（`setx`）和服务（注册表 `Environment`）都设 `AIRHAND_LOG=debug` 并重启服务。
- DebugView 仍可用（`dbgviewcli64.exe --accepteula --global --win32`，需在 Session 5 抓 agent 的 `OutputDebugString`），但已不是必需——出了问题先取上面的日志文件。

### 4.5 特殊黄条：「the maximum number of virtual displays has been reached」

> **本节已被声明式布局取代（2026-12-28）**：下面记的机制（被控端按会话记 `extras` 请求次数、控制端按桌面虚拟屏数判完成）与让用户去日志里找的字符串，都只适用于当时的版本。现在加减虚拟屏是**整份布局替换**（`ControllerMsg::VirtualLayout` n(24) / `HostMsg::VirtualLayout` n(28)），`extras`、`Notice::VirtualDisplayFailed` n(9) 与 `can't add a virtual display: at the limit`、`rolled back a failed virtual display request` 这两条日志都不存在了；「已达上限」现在由控制端本地判（`virtualDisplayCount >= virtualDisplayLimit`），不再经被控端回传。现状见[工作原理 → 虚拟显示器、防窥模式、不熄屏](architecture.zh-CN.md#虚拟显示器防窥模式不熄屏)。**正文照原样保留**，作为那次排查的记录。

控制端点“新增虚拟显示器”报这个，通常**不是用户真加了 4 次**，而是补屏失败后计数空涨的连带症状：

- 被控端 `extras` 是“这个会话请求加几块”的计数，每次请求 +1，但虚拟屏**没真正加出来时也不回滚**；
- 控制端用“桌面实际虚拟屏数”判断要不要继续补，驱动异常时它一直是 0，于是每 20 秒自动补一次；
- 补到 `extras == 4`（`MAX_VIRTUAL`）后再请求就报“已达上限”——可此时桌面上可能一块虚拟屏都没有。

`airhand-agent.log` 里这条 `can't add a virtual display: at the limit | ...` 的 `warn` 会同时记下 `extras`、`device::describe()` 和 `topology::describe()`：若 `extras=4` 而拓扑里虚拟屏数为 0 / 设备 `problem=22 (disabled)`，就证实是驱动没加出来、而非真的满了。根因按 [4.4](#44-日志去哪看落盘) 的失败日志继续往下查（多半是 VDD 被禁用或第三方虚拟屏占着桌面）。

**已修复**：补屏失败时把最早的 add 请求还回去（`Wanted::rollback_add` 现在用待处理队列，manager 只在确认是加屏失败时才回滚），`extras` 不再空涨到上限；日志里会出现 `rolled back a failed virtual display request (before=… after=…)`。之后控制端再自动补时，看到的是真实的失败原因（VDD 没加上），不再是误导性的"已达上限"。自动补屏里的撤旧屏/接新屏失败不再误回滚手动 add（见 4.6）。

### 4.6 点一次没反应、再点却多了两块，关一块全没了

> **本节已被声明式布局取代（2026-12-28）**：同 4.5——「控制端按数量变化判完成」「被控端 `extras` 记请求次数」「`Step::Activate`（现名 `Step::Attach`）」以及下面列的那几条日志，都只适用于当时的版本。现在控制端发的是整份布局、被控端回的是 `VirtualLayoutStatus`（目标态 + 状态 + 读回的实际值），没有「请求次数」这个概念：每次点击发的都是「当前这几块 + 新的一块」的完整列表，所以就算两次点击叠在一起，第二次发的那份也已经含着第一次的结果，不会变成两块；连点另有 3 秒节流与 `addingVirtualDisplay` / `removingVirtualDisplay` 两个忙标志挡着。显示顺序仍按 `ordered_virtual_names` / `virtual_names_in_order` 的桌面 x 坐标定序，这一条没变。现状见[工作原理 → 虚拟显示器、防窥模式、不熄屏](architecture.zh-CN.md#虚拟显示器防窥模式不熄屏)。**正文照原样保留**，作为那次排查的记录。

复现于远程 MSI 主机，根因是**控制端和被控端对“加了几块”用了两套口径**：

- 控制端原来只要 `displays` 事件里出现**任意一块**虚拟屏就结束等待。自动补屏本来就有一块，改块数又要先停驱动再启用，中途列表里仍有那块旧屏，于是第一次点击被提前判定完成；3 秒节流一过，第二次点击就和还没落地的第一次叠在一起，管理线程下一次读到 `extras=2`，一次重配出两块。
- 被控端 `extras` 记的是**请求次数**，关屏时 `remove_virtual_display(index)` 又忽略 `index`、只减 1。MttVDD 只能按 `<count>` 整组重建，不能单独拔掉某块；当计数减到 0（本机有物理屏时）走的就是 `Step::Disable`，桌面上所有虚拟屏一起消失。
- 上一轮补的失败回滚还把 `Step::Prune` / `Step::Activate` 这些自动维护失败也当成“加屏失败”，会把刚发出的加屏计数抹掉，让第一次点击看起来没反应。

**已修复**：

- 控制端按**数量变化**判完成：加屏要等到虚拟屏数达到“当前数 + 1”，关屏要等到降到“当前数 - 1”；加/关不再互相穿插，失败或超时后目标按实际数量重置。
- 被控端区分 `Add` / `Remove` 和“加屏失败 / 维护失败”：只有确认是加屏失败才回滚，减少块数失败按 `Remove` 上报；待处理请求改成队列，取消的加屏不会在稍后被误回滚。
- 显示顺序：Windows 改块数时会把新虚拟屏放到 `x=0`、甚至设成主显示器，把原来的物理屏挤到右边，控制端按“主显示器先 + x 坐标”排就会把新屏插到前面。现在被控端按“本机显示器先、虚拟显示器按第一次出现顺序排后”给 `DisplayInfo` 编号；同时出现的虚拟屏按桌面 x 坐标定序（见 `ordered_virtual_names` / `virtual_names_in_order`），只改列表顺序，不改 Windows 里的实际桌面位置。
- 相关日志：`the controller added/removed a virtual display`、`virtual display Add/Remove failed (...)`、`rolled back a failed virtual display request`、`displays changed`。取日志仍按 4.4 的路径，看 `airhand-agent.log`。

### 4.7 有第三方虚拟屏撑着桌面时，加屏不上桌面（645575，2026-12-12）

黄条还是 `the remote computer didn't report a new display in time`，但这次的成因和 4.3 不一样：被控端桌面一直由 `GameViewer Virtual Display Adapter` 撑着，`topology::facts()` 只把 Airhand 自己的 VDD 认成虚拟屏，第三方虚拟屏按**本机显示器**算，于是 `physical_active=true`。原 `Step::Activate` 要求 `!physical_active`，所以新加出来的 Airhand 虚拟屏即使 `virtual_connected > 0`，也不会被接到桌面；控制端虚拟屏数始终不变，20 秒后只能报本地超时。

另一个静默分支：非防窥模式下，`set_enabled(true)` 返回成功但设备没有真正启用（例如 Airhand VDD 仍停在问题码 22），管理线程只会每 500ms 再启用一次，既不成功也不报错，控制端同样只收到本地超时。

**已修复**：

- `plan.rs`：`Step::Activate` 改为“已认出的虚拟屏比桌面上的多，并且确实还想加屏”，不再要求桌面上没有本机显示器；
- `topology.rs`：新增 `attach_virtual()`，把未上桌面的 Airhand 虚拟屏扩展进桌面，**保留**现有本机/第三方显示器；`manager.rs` 在有本机屏时走它，没有时才走原来的 `isolate()`，避免把加屏误变成防窥；
- `manager.rs`：启用 15 秒后设备仍未启用或虚拟屏仍未被认出，主动回传失败原因，控制端不再只显示误导性的“没及时报告”。

## 五、遗留与后续

- 真正的合盖无屏故障分支未真机触发，需专门环境复现。
- 静默安装自定义目录分支 `/S /D=目录` 未单独实机验证。
- DXGI `AcquireNextFrame` 反复中断（0x887A0026）待单独排查。
- 调试期产生的临时脚本、计划任务已清理；本机 dev 的 `config.toml` 中显式 server 配置与 DebugView 工具保留，供后续验证复用。

## 相关代码位置

> **2026-12-28 注**：虚拟显示器从增量命令改成声明式布局之后，下表有几行的主题描述已经过期（文件都还在）：「控制端 20 秒超时、黄条与"按数量判完成"」——现在没有"按数量判完成"了，超时看的是对方的布局报告；「状态机与 Activate 决策」——`Step::Activate` 改名 `Step::Attach`；「意图与异步失败通道 → `mod.rs`」——`report_failure` 与它的 watch 通道已删；「设备状态诊断（`describe()`） → `device.rs`」——`device::describe()` 已删，现在只有 `topology::describe()`（`manager.rs:422`、`:538` 调用）；「日志落盘与失败根因日志」——`report_change_failure` 已删，失败原因随 `VirtualLayoutStatus.state` 上报。现状见[工作原理 → 虚拟显示器、防窥模式、不熄屏](architecture.zh-CN.md#虚拟显示器防窥模式不熄屏)。其余各行按现状读。

| 主题 | 文件 |
| --- | --- |
| 控制端 20 秒超时、黄条与“按数量判完成” | `client/src/lib/session.ts` |
| 状态机与 Activate 决策 | `client/src-tauri/src/host/virtual_display/plan.rs` |
| 激活执行与失败上报 | `client/src-tauri/src/host/virtual_display/manager.rs` |
| 显示拓扑 CCD 操作 | `client/src-tauri/src/host/virtual_display/topology.rs` |
| 意图与异步失败通道 | `client/src-tauri/src/host/virtual_display/mod.rs` |
| 设备状态诊断（`describe()`） | `client/src-tauri/src/host/virtual_display/device.rs` |
| 日志落盘与失败根因日志 | `client/src-tauri/src/logging.rs`、`host/virtual_display/manager.rs` 的 `report_change_failure` |
| 会话回传与 join | `client/src-tauri/src/host/session.rs` |
| 单实例互斥 | `client/src-tauri/src/single_instance.rs` |
| Windows 安装包钩子 | `client/src-tauri/windows/hooks.nsh` |
