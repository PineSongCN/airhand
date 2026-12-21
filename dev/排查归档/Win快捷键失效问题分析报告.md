# 嵌套远程场景下 Windows 快捷键全部失效 —— 问题分析报告

> 本报告供第三方 AI / 工程师接手分析使用，已尽量做到自包含：包含症状、拓扑、已核查的完整调用链（带文件行号与代码原文）、已排除的假设、剩余嫌疑与判别实验。
>
> 仓库：`airhand-v2`（Rust + Tauri + React 远程桌面）
> 分支：`v2`，HEAD `ea98cd4`
> 报告日期：2026-12-20
> 状态：**根因未定**。调用链已逐段核查并确认"代码层面不丢 Win 键"，剩余嫌疑集中在被控端 C 的注入状态机。
>
> 核对注记（2026-12-21，HEAD `10d723d`）：本报告为历史快照，行号以 `ea98cd4` 为准；其后 `749b6fa`（hover 快捷键接管模式）等提交使 input.ts / session.ts 等行号漂移，§7.1 所述问题已被处理——见该节末尾注记。状态描述保留分析时点原样。

---

## 1. 问题概述

### 1.1 拓扑

三跳嵌套远程桌面：

```
A（一级控制端，物理键盘）
   │  远程控制
   ▼
B（本机 = 本文的"本机"）
   ├─ 角色 1：airhand 被控端（接受 A 的控制）
   └─ 角色 2：airhand 控制端（控制 C）
   │  远程控制
   ▼
C（三级被控端，Windows，桌面会话 / desktop session）
```

- **B 同时承担两个角色**：既是 A 的被控端，又是 C 的控制端。
- 所有远程连接都走 airhand 自有协议（QUIC）。
- C 的会话类型是 **桌面会话**（`mode === "desktop"`），不是应用/窗口会话。

### 1.2 症状

用户在 **B 的 airhand 客户端窗口里、B→C 那个会话的"键盘面板"上点击快捷键预设按钮**（注意：是点击面板按钮，**不是**在物理键盘上按键）。

具体表现（用户原话）：

> 例如点击 `WIN+R`，`WIN+R` 无效，`Win` 无效，`R` 有效

拆解为三条可观测事实：

| # | 事实 | 含义 |
|---|---|---|
| F1 | 点击 `Win+R` 预设 → C 上没有打开"运行"对话框 | `MetaLeft` 没起作用 |
| F2 | 点击 `Win`（开始菜单）预设 → C 上没有弹出开始菜单 | `MetaLeft` 单独也没起作用 |
| F3 | 同一批事件里的 `KeyR` **是有效的**（字符 R 确实到了 C 上并被打进焦点窗口） | 事件确实送达 C，且 C 的注入通路对普通键是通的 |

**关键推论**：F3 证明"面板点击 → B 的 client → 网络 → C 的 host → C 的注入器"这条链路整体是**通的**，批次里的事件**没有被整体丢弃**。失效是**按键选择性的**——只有 `MetaLeft`（Win 键）没生效。

### 1.3 触发条件

用户描述的触发条件是"**当本机同时作为控制端去控制第三层机器时**"。

即：B 不兼任 C 的控制端时（例如只有 A→B 这一跳），未观察到该失效。**但这一点尚未经受控验证**，见 §6 实验 E4。

### 1.4 失效范围

"所有包含 windows 的快捷键都失效"——对照面板预设列表（见 §2.1），凡 `keys` 里含 `MetaLeft` 的全部失效：

- `combo.winStart` = `["MetaLeft"]`
- `combo.winD` = `["MetaLeft", "KeyD"]`
- `combo.winE` = `["MetaLeft", "KeyE"]`
- `combo.winR` = `["MetaLeft", "KeyR"]`
- `combo.winL` = `["MetaLeft", "KeyL"]`

不含 `MetaLeft` 的预设（`Alt+Tab`、`Ctrl+Shift+Esc`、`Alt+F4`、`PrintScreen`）用户未报告失效。

**这把问题收敛到唯一一个键：`MetaLeft`。** 它是 HID Usage Page 0x07 的修饰键 0xE3，也是 Windows 的 `VK_LWIN`。

---

## 2. 已核查的完整调用链（逐段，附代码原文）

以下每一段都实际读过代码并核对行号。**结论：整条链路对 `MetaLeft` 没有任何特殊处理，不存在"某处代码把 Win 键丢掉"的情况。**

### 2.1 前端：面板按钮 → `sendCombo`

`client/src/components/SessionView.tsx:112-122` —— 预设列表本体：

```ts
const WINDOWS_COMBOS: Combo[] = [
  { label: "combo.winStart", keys: ["MetaLeft"] },
  { label: "combo.altTab", keys: ["AltLeft", "Tab"] },
  { label: "combo.winD", keys: ["MetaLeft", "KeyD"] },
  { label: "combo.winE", keys: ["MetaLeft", "KeyE"] },
  { label: "combo.winR", keys: ["MetaLeft", "KeyR"] },
  { label: "combo.winL", keys: ["MetaLeft", "KeyL"] },
  { label: "combo.taskManager", keys: ["ControlLeft", "ShiftLeft", "Escape"] },
  { label: "combo.altF4", keys: ["AltLeft", "F4"] },
  { label: "combo.printScreen", keys: ["PrintScreen"] },
];
```

`client/src/components/SessionView.tsx:509-516` —— 点击处理：

```tsx
{combosFor(s.hostPlatform, s.hostOs).map((c) => (
  <button
    key={c.label}
    className="dd-item combo"
    onClick={() => {
      s.sendCombo(c.keys);
      closeMenu();
      s.focus();
    }}
  >
    <span>{t(c.label)}</span>
    <KeyCaps keys={c.keys} platform={s.hostPlatform} />
  </button>
))}
```

面板按钮在 `SessionView.tsx:458` 处由 `s.mode === "desktop"` 把关（桌面会话才显示），与用户的"C 是桌面会话"一致。

`client/src/lib/session.ts:2861-2867` —— 组包：

```ts
/** 发送一组按键（例如 Win、Alt+Tab 等无法在本地直接按下的组合键） */
sendCombo(codes: string[]) {
  const evs: InputEvent[] = [];
  for (const code of codes) evs.push({ type: "key", code, down: true });
  for (const code of [...codes].reverse()) evs.push({ type: "key", code, down: false });
  this.enqueue(evs, true);
}
```

对 `["MetaLeft", "KeyR"]` 产出**恰好 4 个事件、顺序固定**：

```
key MetaLeft down
key KeyR     down
key KeyR     up
key MetaLeft up
```

**重要**：`sendCombo` **不经过** modifier-map（`client/src/lib/modifier-map.ts`）。修饰键重映射（ctrl/alt/meta/shift 互换）只挂在**物理按键路径**的 `outgoingCode()` 上，见 `client/src/lib/input.ts:702` / `:719` / `:746`：

```ts
this.enqueue([this.keyEvent(e, this.outgoingCode(code), true)], true);   // keydown
```

所以面板点击发出的就是字面的 `"MetaLeft"`，不会被映射成别的 code。**这条路径上不存在映射丢失的可能。**

### 2.2 前端：`enqueue` 合并逻辑不会吃掉按键

`client/src/lib/input.ts:342-370`：

```ts
enqueue(events: InputEvent[], urgent: boolean) {
  if (!this.connected()) return;
  for (const event of events) {
    const last = this.queue[this.queue.length - 1];
    // 连续的绝对移动只留最后一个，连续的相对移动加起来（不越过点击和按键）；同一个手柄连续几个按钮没变的状态只留最后一个
    if (event.type === "mouseMove" && last?.type === "mouseMove") {
      this.queue[this.queue.length - 1] = event;
    } else if (
      event.type === "gamepad" && last?.type === "gamepad"
      && last.pad === event.pad && (last.buttons ?? 0) === (last.buttons ?? 0)
    ) {
      this.queue[this.queue.length - 1] = event;
    } else if (event.type === "mouseDelta" && last?.type === "mouseDelta") {
      this.queue[this.queue.length - 1] = { type: "mouseDelta", dx: last.dx + event.dx, dy: last.dy + event.dy };
    } else this.queue.push(event);
    // Bound even a synchronous sendText loop. Keyboard edges stay ordered.
    if (this.queue.length >= 64) this.flush();
  }
  // 已经约好在这个任务结束时发了：一起发
  if (this.scheduled || this.queue.length === 0) return;
  const gen = this.generation;
  const wait = urgent ? 0 : this.lastSent + MOVE_INTERVAL_MS - performance.now();
  if (wait <= 0) {
    this.scheduled = true;
    queueMicrotask(() => { if (gen === this.generation) this.flush(); });
  } else if (this.timer === undefined) {
    this.timer = setTimeout(() => { if (gen === this.generation) this.flush(); }, wait);
  }
}
```

- 合并只针对 `mouseMove` / `gamepad` / `mouseDelta`。**`key` 事件一律 `this.queue.push(event)`，原样入队，绝不丢弃、绝不重排。**
- `sendCombo` 传 `urgent = true` ⇒ `wait = 0` ⇒ 走 `queueMicrotask(flush)`，4 个事件在**同一个微任务**里一次性发出。

**唯一的丢弃点是第一行 `if (!this.connected()) return;`**，但那样 4 个事件会**全部**丢掉，与 F3（`KeyR` 有效）矛盾。`connected()` 的定义在 `client/src/lib/session.ts:551`：

```ts
() => !this.viewOnly && (!this.extension || this.extensionState === "on") && this.sid !== null && !this.disposed,
```

### 2.3 前端：发送闸门

`client/src/lib/session.ts:549-560`：

```ts
(events) => {
  // 标注或等应用首帧时仍允许松开之前按着的键，不转发晚到的移动或快捷键。
  if (this.annotating || (this.application && !this.appInteractive)) {
    if (!events.some((e) => e.type === "releaseAll")) return;
    events = [{ type: "releaseAll" }];
  }
  if (this.sid !== null) this.command({ cmd: "input", sid: this.sid, events });
},
```

`this.application` 的定义在 `session.ts:193`：`get application() { return this.mode === "application"; }`。C 是桌面会话 ⇒ `application === false` ⇒ 闸门直通。**不丢事件。**

### 2.4 协议层（`crates/airhand-proto`）

- `crates/airhand-proto/src/session.rs:1591` `coalesce`：只合并 `MouseMove` / `MouseDelta` / `Gamepad`，其余事件（含 `Key`）**逐个 push，原样保留**。
- `crates/airhand-proto/src/session.rs:1621` `understood`：`Key` 命中 `_ => true` 分支，不会被判为"不支持"而丢弃。
- `MAX_CONTROL_MSG` 定义在 `crates/airhand-proto/src/lib.rs:66`（使用处 `crates/airhand-link/src/controller/queue.rs`），预算只影响**批次大小**，4 个按键事件远小于预算。

### 2.5 被控端 C：注入线程

C 侧每个会话一个注入线程（`client/src-tauri/src/host/input/thread.rs:76-123`）。桌面会话走 `InjectorThread::new()` → `Injector::new` → Windows 上是 `WinInjector`。

**注意**：`InjectorThread::window()`（`thread.rs:90-93`）只在**应用/窗口会话**下使用，返回 `WindowInput`。C 是桌面会话 ⇒ 用不到它。

`thread.rs:127-130` 有一个整批丢弃的闸门：

```rust
pub fn handle(&mut self, events: Vec<InputEvent>, displays: &[DisplayInfo]) {
    if self.tx.is_none() || displays.is_empty() {
        return;
    }
```

以及队列满时的丢弃（`thread.rs` 模块注释第 10-11 行说明）：排不下的**整批**丢掉，并在那个位置塞一个 `ReleaseAll`。同样地，整批丢弃与 F3 矛盾。

### 2.6 被控端 C：键表 —— `MetaLeft` 映射**正确**

`client/src-tauri/src/host/input/keymap.rs:164-171`：

```rust
"ControlLeft" => key(0xe0, 0x1d),
"ShiftLeft"   => key(0xe1, 0x2a),
"AltLeft"     => key(0xe2, 0x38),
"MetaLeft" | "OSLeft"   => ext(0xe3, 0x5b),
"ControlRight" => ext(0xe4, 0x1d),
"ShiftRight"   => key(0xe5, 0x36),
"AltRight"     => ext(0xe6, 0x38),
"MetaRight" | "OSRight" => ext(0xe7, 0x5c),
```

`ext(usage, scan)` 构造 `Key { hid: Some(Keyboard(usage)), win: Scan(scan, true) }`，即：

- **HID 路径**：Usage Page 0x07 的修饰位 `0xE3` = 左 Win（ modifiers 位图 bit 3）
- **SendInput 回落路径**：PC/AT Set-1 扫描码 `0x5B` + `E0` 前缀（`KEYEVENTF_EXTENDEDKEY`）

两者都是**标准且正确**的左 Win 键表示。`keymap::lookup` 未命中时 `_ => return None`，但 `"MetaLeft"` 明确在表里。

### 2.7 被控端 C：`WinInjector::handle` 的 Key 分支

`client/src-tauri/src/host/input/windows.rs:349-430`（节选相关部分）：

```rust
pub fn handle(&mut self, events: &[InputEvent], display: &DisplayInfo) {
    let shared = self.shared.get_or_insert_with(Shared::get);
    let mut shared = shared.lock().unwrap_or_else(|e| e.into_inner());
    // SendInput 也必须跟随当前输入桌面。
    let on_desktop = crate::host::desktop::follow();
    let allow_usb = shared.usb.is_some() && usb::allowed(on_desktop);
    for ev in events {
        let device = shared.device().filter(|_| allow_usb);
        match ev {
            ...
            InputEvent::Key { code, down, caps_lock } => self.batch.extend(shared.key(
                &mut self.own, code, *down,
                caps_lock.filter(|_| on_desktop), allow_usb,
            )),
            ...
            InputEvent::ReleaseAll => release(&mut shared, &mut self.own, &mut self.batch),
            ...
        }
        flush(shared.device(), &mut self.batch);
    }
}
```

**没有任何按 code 过滤的逻辑**；每个 `Key` 事件都进 `shared.key(...)`。

`usb::allowed` 在 `client/src-tauri/src/host/input/windows/usb.rs:17-19`：

```rust
pub(super) fn allowed(on_desktop: bool) -> bool {
    on_desktop && !virtual_display::blocking_input() && active_console()
}
```

这是**全局开关**，一旦为 false，**所有**键都回落 SendInput，不会只挑 Win 键。与"只有 Win 失效"不符。

### 2.8 被控端 C：HID 报告 —— 键盘报告**不会被合并或丢弃**

外部依赖 `airhand-dock` v0.5.0（`client/src-tauri/Cargo.toml:129`，git 依赖，不在本仓库内）。

`airhand-dock/src/devices/hid.rs:161-174`：

```rust
fn enqueue(&mut self, report: Report) {
    // A stopped reader must not grow the queue indefinitely. On overflow discard old input
    // but reassert every held control, including releases the host may not have read yet.
    if self.pending.len() >= MAX_PENDING {
        self.pending.clear();
        self.pending.push_back(Report::Keyboard(self.keys));
        self.pending.push_back(Report::Consumer(self.consumer));
        self.pending.push_back(self.mouse(0, 0, 0, 0));
    }
    if matches!(report, Report::Pointer(..)) && matches!(self.pending.back(), Some(Report::Pointer(..))) {
        self.pending.pop_back();
    }
    self.pending.push_back(report);
}
```

**只有 `Pointer` 报告会被去重合并；`Keyboard` 报告逐条 `push_back`。** 4 个按键状态变化会产生 4 份独立的 HID 报告，顺序保留。

报告布局：`State { keys: [u8; 21] }`（`hid.rs:134-144`），`Report::Keyboard([u8; 21])`（`hid.rs:84`）= `[report_id] + keys`，其中 `keys[0]` 是 8 位修饰键位图（0xE0..0xE7 → bit 0..7），`keys[1..21]` 是 160 位按键位图。**左 Win = `keys[0]` bit 3。**

---

## 3. 已排除的假设（附排除依据）

| # | 假设 | 排除依据 |
|---|---|---|
| R1 | 某处代码针对 Win/Meta 键做了过滤或丢弃 | 全仓库 grep `MetaLeft`/`MetaRight`，前端命中处全部是**预设列表、图标映射、修饰键集合定义**，无过滤逻辑；Rust 侧唯一硬丢 Win 键的地方见 R2 |
| R2 | `window.rs` 的 `shortcut()` 丢掉了 Win 键 | **成立但不可达**，见下方详解 |
| R3 | modifier-map 把 `MetaLeft` 映射成了别的 code | `sendCombo` 不走 modifier-map（§2.1）；映射只挂在物理按键的 `outgoingCode()` 上 |
| R4 | 前端 `enqueue` / 协议 `coalesce` 合并掉了按键 | 两处都只对鼠标/手柄合并，按键原样保留（§2.2、§2.4） |
| R5 | `KeyR` 有效说明链路通，所以是网络丢包 | 同一批次里 R 到、Win 不到，且批次是单个 QUIC 消息，不存在选择性丢包 |
| R6 | HID 报告被合并/塌缩导致 Win 按下丢失 | `hid.rs:170` 只对 `Pointer` 去重，键盘报告逐条入队（§2.8） |
| R7 | `usb::allowed()` 为 false 导致走了别的分支 | 那是全局开关，会让**所有**键回落 SendInput，不会只挑 Win（§2.7） |
| R8 | C 的会话是应用会话，命中 `shortcut()` | 用户明确 C 是"Windows，桌面会话"；且 `InjectorThread::window()` 只在应用会话下调用 |
| R9 | 浏览器 `navigator.keyboard.lock()` 没生效导致 Win 键被本机吃掉 | **与本症状无关**：面板点击是程序化发送 `InputEvent`，不产生也不依赖任何真实键盘事件。（但见 §7 的附带发现——物理按键在窗口模式下确实发不出去，那是另一个独立问题） |
| R10 | B 同时作被控端会干扰 B→C 的注入 | B 的 host 注入器往 **B** 插虚拟 USB 键盘（接收 A 的输入），B 的 client 往 **C** 发事件完全不经过它；两台机器的 `airhand-dock` 设备互不相干。**未找到嵌套专属的代码路径**，见 §5.3 |

### R2 详解：全仓库唯一硬丢 Win 键的地方

`client/src-tauri/src/host/input/windows/window.rs:52-64`：

```rust
fn shortcut(&self, code: &str) -> bool {
    let alt = ...; let ctrl = ...;
    matches!(code, "MetaLeft" | "MetaRight" | "PrintScreen" | "Sleep" | "Power")
        || code.starts_with("Audio") || code.starts_with("Media") || code.starts_with("Launch")
        || (alt && matches!(code, "Tab" | "Escape" | "Space"))
        || (ctrl && code == "Escape") || (ctrl && alt && code == "Delete")
}
```

调用点只有一处，`window.rs:121-127`：

```rust
if (!*down || !self.shortcut(code))
```

而 `WindowInput` 只通过 `InjectorThread::window(target)`（`thread.rs:90-93`）创建，即**应用/窗口会话**专用。

**为什么这条路径值得保留怀疑**：它的行为与症状**高度吻合**——`MetaLeft` / `MetaRight` / `PrintScreen` 被无条件丢弃，而 `KeyR` 照常注入。这正好是"Win 无效、R 有效"。

**为什么判定为不可达**：用户确认 C 是桌面会话。

**⇒ 请接手者务必先验证这一点**（见 §6 实验 E1）：C 的 airhand 是否真的把 B→C 会话识别为 desktop 而非 application。如果 C 上跑的是**旧版本** airhand，或者会话协商结果与用户认知不符，R2 就会直接成为根因。

---

## 4. 剩余嫌疑（按可能性排序）

### 4.1 主嫌疑：C 侧 `Shared.held` 计数泄漏，导致 `MetaLeft` 被永久短路

这是**全代码库里唯一能同时满足"只有 Win 失效"和"持续失效"两个条件**的机制。

#### 相关数据结构（进程级单例）

`client/src-tauri/src/host/input/windows.rs:96-113`：

```rust
struct Held {
    sessions: usize,
    usb: bool,
}

struct UsbInput {
    device: KeyboardMouse,
    _keep: mpsc::Sender<()>,
}

struct Shared {
    usb: Option<UsbInput>,
    held: HashMap<Control, Held>,
    /// USB 报告已被取走不等于 Windows 已经处理了它。在系统状态跟上之前避免再次翻转。
    pending_caps: Option<(bool, Instant)>,
}

static ACTIVE: Mutex<Weak<Mutex<Shared>>> = Mutex::new(Weak::new());
```

`Shared::get()`（`windows.rs:157-170`）：

```rust
fn get() -> Arc<Mutex<Self>> {
    let mut active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(existing) = active.upgrade() {
        return existing;
    }
    let shared = Arc::new_cyclic(|owner| {
        Mutex::new(Self::new(crate::host::usb_keyboard_mouse(), |device| {
            usb::start(device, owner.clone())
        }))
    });
    *active = Arc::downgrade(&shared);
    shared
}
```

**要点**：`Shared` 是**进程级单例**，通过 `ACTIVE` 里的 `Weak` 共享。只要**还有任何一个 injector 存活**，`Shared` 就不会被释放，`held` 里的残留条目就会一直毒化后续所有会话。

#### 短路逻辑一：按下时

`windows.rs:218-246`：

```rust
/// 同一个键要等最后一个按着它的会话松开。返回需要交给 SendInput 的事件。
fn change(
    &mut self,
    own: &mut HashSet<Control>,
    key: Control,
    down: bool,
    allow_usb: bool,
) -> Option<INPUT> {
    if !down {
        return if own.remove(&key) {
            self.release(key)
        } else {
            None
        };
    }
    let first = own.insert(key);
    if let Some(held) = self.held.get_mut(&key) {
        if first {
            held.sessions += 1;
        } else if !held.usb && matches!(key, Control::Key(_)) {
            // USB 键盘的按住重复由 Windows 产生；兼容路径仍用控制端发来的重复。
            return Some(key.fallback(true));
        }
        return None;          // ← 已经在 held 里：一个字节都不注入
    }
    let usb = allow_usb && self.device().is_some_and(|device| key.hid(device, true));
    self.held.insert(key, Held { sessions: 1, usb });
    (!usb).then(|| key.fallback(true))
}
```

#### 短路逻辑二：松开时

`windows.rs:248-266`：

```rust
fn release(&mut self, key: Control) -> Option<INPUT> {
    let held = self.held.get_mut(&key)?;
    held.sessions -= 1;
    if held.sessions != 0 {
        return None;          // ← 计数没归零：不真松开，也不清 HID 位
    }
    let usb = held.usb;
    self.held.remove(&key);
    // 即使中途开了防窥也要在原设备上松开（钩子放过松开事件）；设备断了则补一个软件松开。
    // 不能只把松开排入队列就忘掉它：若恰好这时停读，丢弃积压报告后会粘键。
    if usb && self.device().is_some_and(|device| key.hid(device, false)) {
        self.drain_usb();
        // 中途断开或重置也会清空队列，但 Windows 未必取到了松开。
        if self.usb_ready() {
            return None;
        }
    }
    Some(key.fallback(false))
}
```

#### 泄漏后的行为推演

假设 `held` 里残留一条 `MetaLeft`，计数为 1（本应不存在）：

| 步骤 | `own` | `held[MetaLeft].sessions` | 注入结果 |
|---|---|---|---|
| 点击 Win+R，`MetaLeft down` | `{MetaLeft}` | 1 → **2** | 命中 `if let Some(held)` 分支 → `return None` → **什么都不注入** |
| `KeyR down` | `{MetaLeft, KeyR}` | — | `held` 无 KeyR → 正常注入 ✓ |
| `KeyR up` | `{MetaLeft}` | — | 正常松开 ✓ |
| `MetaLeft up` | `{}` | 2 → **1** | `sessions != 0` → `return None` → **不归零、不释放** |
| 再次点击 Win+R | `{MetaLeft}` | 1 → **2** | 同样 `return None` → **永久失效** |

**计数在 1↔2 之间永远振荡，`MetaLeft` 再也不会被注入。而 `KeyR` 每次都不在 `held` 里，照常工作。**

这与症状 F1/F2/F3 **完全吻合**，且能解释"持续失效"（不是一次性的）。

#### 泄漏可能的成因（待查）

代码里有多重防护，正常路径**不应该**泄漏：

1. `Injector::drop` 会调 `release_all()`（`client/src-tauri/src/host/input/mod.rs:66-70`）：
   ```rust
   impl Drop for Injector {
       fn drop(&mut self) {
           self.release_all();
       }
   }
   ```
   ⇒ 即使注入线程 panic  unwind，也会释放。
2. `InjectorThread::run()` 结束时显式调 `injector.release_all()`。
3. `cancel()` 把 `tx` 置 `None`，接收端拿到 `Err` 后退出循环并释放。
4. 自由函数 `release()`（`windows.rs:445-452`）用 `own.drain()` 一次性释放该 injector 持有的所有键：
   ```rust
   fn release(shared: &mut Shared, own: &mut HashSet<Control>, batch: &mut Vec<INPUT>) {
       batch.extend(own.drain().filter_map(|key| shared.release(key)));
       if shared.held.is_empty()
           && let Some(device) = shared.device()
       {
           device.release_all();
       }
   }
   ```
5. `WinInjector::release_all()`（`windows.rs:432-443`）有 `!self.own.is_empty()` 守卫。

**因此需要排查的泄漏窗口包括**（均未证实）：

- **L1**：`WinInjector::release_all` 里 `if let Some(shared) = &self.shared` —— `shared` 是 `Option<Weak<Mutex<Shared>>>`。若 `Weak` upgrade 失败但 `own` 非空，会怎样？需要读完整实现确认是否有静默跳过。
- **L2**：`Mutex` 中毒。代码统一用 `unwrap_or_else(|e| e.into_inner())`，理论上能继续，但需确认没有别处用 `.lock().unwrap()`。
- **L3**：注入线程被硬杀（`std::process::exit`、`abort`、线程 detached 后进程退出）——但那样 `Shared` 也随进程消失，不会残留。
- **L4**：**同一进程内存在第二个长期存活的 injector**（例如 C 上还有别的会话、或线程泄漏），使得 `Shared` 不被释放，而某个已死 injector 的 `held` 条目没被清掉。
- **L5**：`own` 与 `held` 不同步的边界情形——例如 `own.remove(&key)` 返回 false 时（`change()` 的 `!down` 分支）直接 `return None`，此时若 `held` 计数已因别的原因偏高，就永远降不下来。

### 4.2 次嫌疑：HID 位图残留（`set_bit` 幂等短路）

`airhand-dock/src/devices/hid.rs:302-330`：

```rust
pub fn key(&self, key: HidKey, down: bool) -> bool {
    self.update(|s| {
        match key {
            HidKey::Keyboard(usage) => {
                let bit = match usage {
                    0xe0..=0xe7 => usage - 0xe0,
                    4..=0xa3 => usage + 4,
                    _ => return false,
                };
                let byte = &mut s.keys[usize::from(bit / 8)];
                if !set_bit(byte, bit % 8, down) {
                    return down;      // ← 位已是目标状态：不入队报告，但返回 down
                }
                s.enqueue(Report::Keyboard(s.keys));
            }
            ...
        }
        true
    })
}
```

`hid.rs:398-402`：

```rust
fn set_bit(byte: &mut u8, bit: u8, down: bool) -> bool {
    let before = *byte;
    *byte = (before & !(1 << bit)) | (u8::from(down) << bit);
    *byte != before
}
```

**配合 `windows.rs:243`：**

```rust
let usb = allow_usb && self.device().is_some_and(|device| key.hid(device, true));
```

若 `keys[0]` bit 3 **残留为已按下**，则 `set_bit` 无变化 → 返回 `false` → `key()` 返回 `down = true` → `is_some_and` 为真 → **`usb = true`，于是既不回落 SendInput，也不入队任何报告 → 这次 Win 按下被静默吞掉。**

**为什么把它列为次嫌疑**：这个状态**会自愈**。残留位在下一次 `release` 时会被 `set_bit(..., false)` 真正清掉并入队一份"清除"报告，于是再下一次 `down` 就能正常入队。所以它只能解释**失败一次**，解释不了"一直失效"。

**除非**：每次点击前面都有别的东西把 bit 3 重新置上。需要排查是否有并发 injector 或 `release_all` 竞态。

另注：`hid.rs:291-300` 的 `update()` 在 `!s.ready` 时直接返回 `false`，`release_all()`（`hid.rs:378-395`）同样依赖 `update`，所以**设备未就绪时 `release_all` 是空操作**，HID 内部状态里的残留位不会被清掉。这是一个可能的"卡住"窗口。

### 4.3 再次嫌疑：Win 按下与松开之间没有任何间隔

`sendCombo` 把 4 个事件放在同一个微任务里发出（§2.2），C 侧 `handle()` 对每个事件调一次 `flush()`，而纯 USB 路径下 `batch` 是空的：

`windows.rs:453-458`：

```rust
fn flush(device: Option<&KeyboardMouse>, batch: &mut Vec<INPUT>) {
    if !batch.is_empty() {
        send(device, batch);
        batch.clear();
    }
}
```

`windows.rs:459-468` 的 `wait_idle(20ms)` 只在 `batch` 非空（即走了 SendInput 回落）时才生效：

```rust
fn send(device: Option<&KeyboardMouse>, batch: &[INPUT]) -> usize {
    // 不让文字等软件事件抢在还排着的 USB 按键之前。
    if let Some(device) = device {
        device.wait_idle(Duration::from_millis(20));
    }
    crate::host::dpi_aware(|| unsafe {
        SendInput(batch, std::mem::size_of::<INPUT>() as i32) as usize
    })
}
```

**⇒ 纯 USB HID 路径下，4 份报告背靠背 `notify_in`，之间没有任何人为延迟。** C 的 Windows 可能在 1–3 ms 内看到"LWin+R 按下 → R 松开 → LWin 松开"。

**支持这个假设的点**：`Win` 键和 `Win+R` 都需要**shell**（开始菜单 / 运行对话框）去响应修饰键，而普通字符键 `R` 只是投递 `WM_KEYDOWN/WM_KEYUP` 给焦点窗口。shell 对修饰键的响应可能有时序要求。

**反对这个假设的点**：物理键盘快速轻点 Win 键（约 20–30 ms）也能正常打开开始菜单；且 HID 报告是逐条入队的（§2.8），不会被塌缩成一份。**这个假设解释力较弱**，但成本低，可用 §6 实验 E5 快速排除。

---

## 5. 关于"嵌套时才出现"这个条件

### 5.1 诚实说明

**我没有找到任何嵌套专属的代码路径能导致这个症状。** 已核查的推理：

- B 的 host 注入器（响应 A 的输入）会往 **B** 插一个虚拟 USB 键盘/鼠标（`airhand-dock` + `usbip-win2`）。
- B 的 client（发往 C）**完全不经过** B 的 host 注入器——它直接 `command({ cmd: "input", sid, events })` 走 QUIC 到 C。
- B 和 C 是两台机器，各自的 `airhand-dock` `KeyboardMouse` 设备互不相干。
- `Shared` 单例是**进程内**的，不跨机器。

### 5.2 更可能的解释

嵌套更像是**触发条件而非原因**。最可能的情况是：在搭嵌套环境、反复连接/断开 B→C 会话的过程中，C 上发生过某次**会话异常终止**，留下了 §4.1 描述的 `held` 残留条目。之后无论点多少次 Win 键都失效，直到 C 的 airhand 进程重启。

用户感知到的因果（"嵌套导致失效"）实际上是相关而非因果。

### 5.3 仍值得接手者排查的嵌套相关方向

- **N1**：B 上是否存在**多个 airhand 进程/实例**（client 与 host 是否同进程？debug 构建与 release 构建的进程模型是否不同？），导致 `Shared` 单例的持有者数量与预期不符。
- **N2**：B 同时作被控端时，`crate::host::desktop::follow()` 与 `usb::allowed(on_desktop)` 在 **C** 上的求值是否会受影响——不会，但值得确认 C 上 `on_desktop` 的取值，因为它决定 `allow_usb`。
- **N3**：C 上是否同时存在**多个会话**（例如别的机器也在控制 C），使得 `held.sessions` 的跨会话计数逻辑被真正触发。`change()`/`release()` 的计数设计**就是为多会话准备的**，而 §4.1 的泄漏正是计数失衡。**这是最有可能与"嵌套"产生真实关联的方向**：嵌套测试时 C 上可能不止一个控制端连过。
- **N4**：B→C 会话是否经历过**重连**（`sid` 变化）。重连时旧 injector 与新 injector 的交接是否有窗口会让 `held` 失衡。

---

## 6. 判别实验设计（按顺序执行，每步都能独立缩小范围）

> 这些实验的目的是在**不修改代码**的前提下把根因锁定到具体层。E5 需要改代码，放最后。

### E1（最高优先级）确认 C 的会话类型

**做法**：在 C 的 airhand 客户端/服务端 UI 或日志里确认 B→C 这个会话到底是 `desktop` 还是 `application`（窗口）会话。也可直接看 C 的 airhand 日志里有没有 `WindowInput` / `capture::window::Target` 相关字样。

**判读**：
- 若是 **application** ⇒ §3 的 R2 直接成为根因（`window.rs:52` 的 `shortcut()` 无条件丢弃 `MetaLeft`/`MetaRight`/`PrintScreen`）。**问题结束。**
- 若确实是 **desktop** ⇒ R2 排除，继续 E2。

### E2 在 C 上插物理键盘直接按 Win+R

**做法**：到 C 机器前（或用 C 本地的物理输入），直接按物理键盘的 `Win+R`。

**判读**：
- **也失效** ⇒ 与 airhand 完全无关。排查 C 的 Windows 侧：组策略是否禁用了 Win 键、是否 kiosk/锁定模式、是否有第三方键盘钩子或"游戏模式"键盘驱动拦了 Win 键、`HKCU\Software\Microsoft\Windows\CurrentVersion\Policies\Explorer` 下的 `NoWinKeys` 之类。**问题不在本仓库。**
- **正常** ⇒ C 的 Windows 本身没问题，失效发生在 airhand 注入路径上。继续 E3。

### E3 只断开重连 B→C 会话（不重启 C 的 airhand）

**做法**：在 B 上断开 B→C 会话再重连，然后点面板的 Win+R。

**判读**：
- **恢复** ⇒ 泄漏是会话级的，但 `Shared` 单例被新会话继承后条目还在；说明存在 §4.1 的 L4/L5 类泄漏，且**重连能重建 injector**。
- **仍失效** ⇒ 残留条目在进程级 `Shared` 里且没有活跃 injector 去清它。做 E3b。

### E3b 重启 C 的 airhand 服务/进程后再试

**判读**：
- **恢复** ⇒ **确认 §4.1（`Shared.held` 泄漏）就是根因。** 这是最强的确认信号，因为重启进程会销毁 `ACTIVE` 里的 `Weak` 和整个 `Shared`。
- **仍失效** ⇒ 转向 §4.2（HID 位图 / `s.ready` 状态）或 §4.3（时序），或回到 E2 的结论（C 系统侧）。

### E4 验证"嵌套"是否真的是必要条件

**做法**：在**不嵌套**的情况下复现——例如让 B 只作控制端（A 不参与），或者让另一台机器 D 作控制端去控制 C，然后点面板 Win+R。

**判读**：
- **同样失效** ⇒ "嵌套"是伪相关，问题是 C 侧状态或 C 侧注入路径本身。重点查 §4.1。
- **正常** ⇒ 嵌套确实相关，重点查 §5.3 的 N1–N4，特别是 N3（C 上是否存在多个控制端会话）。

### E5（需改代码，最直接的确认手段）在短路分支加日志

**做法**：在 `client/src-tauri/src/host/input/windows.rs:234` 的 `if let Some(held) = self.held.get_mut(&key)` 分支里，`return None` 之前临时加一行：

```rust
tracing::warn!(?key, sessions = held.sessions, usb = held.usb, "key already held, skipping injection");
```

同时在 `release()`（`windows.rs:250` 附近）加一行打印 `held.sessions -= 1` 之后的值。

然后在 C 上点一次 Win+R，看日志。

**判读**：
- 看到 `key already held, skipping injection` 且 `key = Key(...)` 对应 `MetaLeft` ⇒ **§4.1 确认**。
- 没有这条日志 ⇒ `held` 是干净的，转向 §4.2：在 `hid.rs:312` 的 `if !set_bit(...)` 分支加日志，确认是否走了"位已是目标状态"的静默吞掉路径。
- 两处日志都没有，但 Win 仍失效 ⇒ 事件根本没到 C 的注入器，需要在 `WinInjector::handle` 的 Key 分支入口打印收到的 `code`，确认 4 个事件是否都到了。

### E6 确认 `usb_keyboard_mouse` 开关状态

**做法**：在 C 上查看 airhand 设置里"USB 键盘鼠标"（`config::usb_keyboard_mouse`）是否开启。测试显示默认是开的（`client/src-tauri/src/config.rs:2395` 有 `usb_keyboard_mouse_defaults_on_and_is_independent_of_privacy` 测试）。

**判读**：
- 开启 ⇒ Win 键走 HID 修饰位路径（§4.2 相关）。
- 关闭 ⇒ Win 键走 SendInput 扫描码 `E0 5B` + `KEYEVENTF_EXTENDEDKEY` 路径，此时应重点检查 C 上是否有低级键盘钩子或安全软件拦截了带 `dwExtraInfo = INJECTED`（`windows.rs:35`，值 `0x4169_7248`，ASCII "AirH"）的事件。

---

## 7. 附带发现（与本 bug 无直接关系，但建议一并处理）

### 7.1 `keygrab.rs` 是未编译的死代码，且引用了不存在的函数

`client/src-tauri/src/keygrab.rs` 是一个系统级 `WH_KEYBOARD_LL` 低级键盘钩子实现，模块文档（第 1–19 行）说明了它的目的：

> 浏览器只在**网页全屏**时才让 `navigator.keyboard.lock()` 把 Win、Alt+Tab 这些系统快捷键交给网页…窗口模式下它们在本机就被系统处理了，根本到不了网页，所以不点全屏就发不出去。

**现状**：

1. **没有编译**：`client/src-tauri/src/lib.rs` 的模块列表（第 21–54 行）里**没有** `mod keygrab;`。
2. **无人引用**：全仓库 grep `keygrab|KeyGrab|grab_keys|setGrab`，命中**只在 keygrab.rs 自己内部**。
3. **打开就编译不过**：`keygrab.rs:219` 调用 `crate::host::code_for(k.scanCode as u16, ...)`，而 `code_for` 在 `client/src-tauri/src/host/input/keymap.rs` 和 `client/src-tauri/src/host/input/mod.rs` 里**都不存在**。

**来历**：据 `.workbuddy/memory/2026-12-04.md`（本地记录，不在 git 仓库内），这套东西原本是配套交付的——Tauri 命令 `grab_keys(owner, on)`、前端 `api.keyGrab` / `KeyGrab`、`RemoteInput.setGrab` 全都有，现在**全部丢失**，很可能是在 v2 的两次合并 `500aef9` / `66412ec` 中掉的。

**影响**：
- **不影响本 bug**——面板点击是程序化发送 `InputEvent`，与键盘钩子无关（见 §3 的 R9）。
- **影响另一个独立问题**：在窗口模式（非全屏）下，用**物理键盘**按 Win / Alt+Tab 确实发不到远端。`client/src/lib/keyboard-lock.ts` 的锁门禁也印证了这一点：

```ts
// keyboard-lock.ts:86-88
private syncLock() {
  if (!this.focused || !this.doc.fullscreenElement || !(this.immersive || this.windowed)) return this.unlock();
  ...
}
```

其中 `this.windowed` 只在 `mode === "focus"` 时通过 `activate` 回调设置（`keyboard-lock.ts:131-143`，赋值点在 `:137`），且 `activate` 里还要求 `doc.documentElement.requestFullscreen` 存在，否则 `report("failed")`（`:136`）。

**建议**：要么把 `keygrab` 模块补全（修掉 `code_for` 的引用、恢复 Tauri 命令与前端 API），要么彻底删掉这个文件，避免后人误以为它生效了。

> **后续（2026-12-21 核对）**：上述建议已由 `749b6fa` 落实——`lib.rs:36` 已有 `mod keygrab;`（参与编译），`host/input/mod.rs:12` 补上 `pub(crate) use keymap::code as code_for;`，前端键盘接管 API 已恢复（`input.ts:256/259` 的 `setGrab`、`session.ts:595` 的 `setGrabArmed`）。影响段提到的"窗口模式下物理键盘 Win / Alt+Tab 发不到远端"也由 hover 模式的原生低级键盘钩子接管解决。正文保留 `ea98cd4` 时点的诊断状态。

### 7.2 `keygrab.rs:229` 的钩子过滤条件值得留意

```rust
if (down || up) && !k.flags.contains(LLKHF_INJECTED)
```

它**故意忽略**带 `LLKHF_INJECTED` 标志的事件（即其它远程工具注入的按键），以避免钩子回环。如果将来要在同一台机器上叠多个远程工具，这个过滤会导致互相看不见对方的注入。这与本 bug 无关，但属于设计上的已知取舍。

---

## 8. 希望接手分析者回答的问题

按优先级排列：

1. **§4.1 的泄漏窗口到底在哪？** 代码里有 5 重防护（`Drop for Injector`、`run()` 末尾显式释放、`cancel()`、`own.drain()`、`!own.is_empty()` 守卫），正常路径不应泄漏。请特别核查 **L1**（`release_all` 里 `Weak` upgrade 失败时是否会静默跳过释放）和 **L5**（`own` 与 `held` 不同步的边界）。
2. **`Shared.held` 的跨会话计数设计本身是否有缺陷？** 它的语义是"同一个键要等最后一个按着它的会话松开"（`windows.rs:218` 注释）。在**单会话**场景下，`sessions` 是否有可能因为某个中间状态而卡住不归零？特别是 `change()` 的 `!down` 分支：`own.remove(&key)` 返回 `false` 时直接 `return None`，此时 `held` 的计数**不会**减少——如果 `own` 因为任何原因少了这个键，计数就永久偏高。**请确认 `own` 与 `held` 是否存在任何能失同步的路径。**
3. **R2 是否真的不可达？** 请独立验证 C 的会话类型判定逻辑（`mode` 是怎么来的、在什么条件下会是 `"application"`）。如果判定依赖 C 上 airhand 的版本或协商结果，用户认知可能不准。
4. **§4.3 的时序假设是否站得住？** 即：C 的 Windows shell 对"按下与松开间隔 1–3 ms 的注入 Win 键"是否会漏响应？有没有已知的 Windows 行为或 USB HID 报告时序要求？
5. **嵌套条件**：§5.3 的 N1–N4 里，哪条最可能？特别是 N3——嵌套测试时 C 上是否可能有多个控制端连过，从而真正触发了 `held.sessions` 的跨会话计数？
6. **有没有更简单的解释被忽略了？** 例如 C 上运行的 airhand 版本与本机仓库代码不一致（旧版本可能真有 `shortcut()` 相关的 bug 或不同的 `keymap`）。

---

## 9. 附录：关键文件索引

| 文件 | 关键位置 | 作用 |
|---|---|---|
| `client/src/components/SessionView.tsx` | `:112-122` `WINDOWS_COMBOS`；`:458` 桌面会话门禁；`:509-516` 点击处理 | 键盘面板预设与发送入口 |
| `client/src/lib/session.ts` | `:193` `get application()`；`:347` `shortcutMode` 默认值；`:549-560` 发送闸门；`:2861-2867` `sendCombo`；`:2945-2948` `canCaptureKeyboard`；`:2966` `enqueue` 转发 | 会话状态机与输入发送 |
| `client/src/lib/input.ts` | `:57-58` `META_KEYS`/`MODIFIERS`；`:342-370` `enqueue`（合并逻辑）；`:683-720` keydown；`:721-748` keyup；`:749-752` blur→`releaseAll` | 物理按键路径与队列 |
| `client/src/lib/keyboard-lock.ts` | `:86-88` `syncLock`；`:122-125` `blur`；`:131-143` `activate`（`windowed` 唯一设置点 `:137`）；`:151-158` `unbind` | 浏览器键盘锁门禁 |
| `client/src-tauri/src/host/input/windows.rs` | `:35` `INJECTED`；`:96-113` `Held`/`Shared`/`ACTIVE`；`:157-170` `Shared::get`；`:196-215` `drain_usb`；**`:218-246` `change`**；**`:248-266` `release`**；`:268-292` `key`；`:349-430` `handle`；`:432-443` `release_all`；`:445-452` 自由 `release`；`:453-458` `flush`；`:459-468` `send`；`:486-499` `keybd` | **C 侧注入器（主嫌疑所在）** |
| `client/src-tauri/src/host/input/keymap.rs` | `:164-171` 修饰键表；`ext()`/`key()` 构造；末尾 `_ => return None` | code → HID usage + 扫描码 |
| `client/src-tauri/src/host/input/windows/window.rs` | **`:52-64` `shortcut()`**；`:121-127` 调用点 | 应用会话专用注入器（唯一硬丢 Win 键处） |
| `client/src-tauri/src/host/input/thread.rs` | `:26` `MAX_QUEUED`；`:76-123` `InjectorThread`；`:90-93` `window()`；`:127-130` `handle` 丢弃闸门 | 每会话注入线程 |
| `client/src-tauri/src/host/input/mod.rs` | `:60-63` `release_all`；**`:66-70` `Drop for Injector`** | 注入器释放保证 |
| `client/src-tauri/src/host/input/windows/usb.rs` | `:17-19` `allowed()`；`:21-28` `active_console()` | USB HID 启用条件 |
| `client/src-tauri/src/host/mod.rs` | `:158` `USB_KEYBOARD_MOUSE`；`:161-163` `usb_keyboard_mouse()`；`:166-175` `set_usb_keyboard_mouse` | USB 键盘鼠标开关 |
| `client/src-tauri/src/keygrab.rs` | `:1-19` 模块文档；`:219` `code_for`（**不存在的函数**）；`:229` `LLKHF_INJECTED` 过滤 | **死代码，未编译** |
| `crates/airhand-proto/src/session.rs` | `:1591` `coalesce`；`:1621` `understood` | 协议层事件合并与能力判定 |
| `airhand-dock`（外部 git 依赖 v0.5.0）`src/devices/hid.rs` | `:84` `Report::Keyboard([u8;21])`；`:134-144` `State`；`:161-174` `enqueue`；`:291-300` `update`；`:302-330` `key`；`:378-395` `release_all`；`:398-402` `set_bit` | HID 报告生成（次嫌疑所在） |
| `client/src-tauri/Cargo.toml` | `:129` `airhand-dock` git 依赖 | 外部依赖声明 |

### 关键常量

```rust
// windows.rs:35
pub(crate) const INJECTED: usize = 0x4169_7248;   // ASCII "AirH"，写进 dwExtraInfo 用于自识别

// thread.rs:26
const MAX_QUEUED: usize = 4 << 20;

// hid.rs 修饰键位映射
0xe0..=0xe7 => usage - 0xe0    // Ctrl/Shift/Alt/Win × L/R → bit 0..7
```

### `MetaLeft` 的完整编码

| 层 | 表示 |
|---|---|
| W3C `KeyboardEvent.code` | `"MetaLeft"` |
| 协议 `InputEvent` | `{ type: "key", code: "MetaLeft", down: bool }` |
| `keymap::lookup("MetaLeft")` | `ext(0xe3, 0x5b)` = `Key { hid: Some(Keyboard(0xE3)), win: Scan(0x5B, true) }` |
| HID 报告 | `keys[0]` bit 3 置位（修饰键位图 `0x08`） |
| SendInput 回落 | `wVk = 0`，`wScan = 0x5B`，`dwFlags = KEYEVENTF_SCANCODE \| KEYEVENTF_EXTENDEDKEY`，`dwExtraInfo = 0x4169_7248` |
| Windows VK | `VK_LWIN` (0x5B) |