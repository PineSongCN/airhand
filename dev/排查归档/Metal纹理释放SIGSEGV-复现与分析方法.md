# Metal 纹理释放 SIGSEGV —— 复现与分析方法

> 归档时间：2026-12-21。本文档系统记录本次崩溃从「崩溃报告」到「实锤根因 + 修复」的
> **完整排查流程、所用方法与最终结论**，供后续同类 macOS Metal/CoreVideo 竞态排查复用。
> 结论概要见 `解锁设置偶发崩溃排查归档.md`，本文侧重「怎么查出来的」与「为什么这么查」。
>
> 复现程序源码在本目录 `metal-texture-repro/` 下（三个 `.m` 文件），均可独立 `clang` 编译运行，不依赖 Xcode 工程。

---

## 一、结论（TL;DR）

| 项 | 结论 |
| --- | --- |
| 根因 | `ah_metal_close` 释放 `CVMetalTextureCache`（`CFRelease(p->cache)`）时，与**在途命令缓冲的完成回调**释放 `CVMetalTexture` 并发，两个线程同时触碰同一个 `CVBufferBacking`，触发 use-after-free（`CFArrayAppendValue → CF_IS_OBJC(NULL)`）。是**竞态**，故偶发、未复现。 |
| 修复 | `player.m` 的 `ah_metal_close`：`CFRelease(p->cache)` 之前先「提交空 fence + `waitUntilCompleted`」排空命令队列（含所有已完成回调），再释放 cache。 |
| 改动文件 | 仅 `client/src-tauri/src/metal/player.m`（+10 行）。 |
| `mod.rs` | **无需修改**（详见第六节）。 |
| `video.metal` | **无需修改**（详见第六节）。 |

---

## 二、排查流程（步骤化复盘）

### 第 1 步：解析 .ips，先定位「崩溃线程」而非「崩溃符号」

`.ips` 是「首行 JSON 头 + 次行 JSON 主体」两行格式，每行独立完整 JSON。用 Python 直接
`json.loads` 逐行解析，先找 `faultingThread` / `threads[].triggered`，再打印该线程 `frames`。
关键产出：

- 崩溃线程 = `queue: com.Metal.CompletionQueueDispatch`（Metal 完成回调队列）。
- 栈自顶向下是**对象析构链**：`didCompleteWithStartTime:` → `_Block_release` → `__NSArrayI dealloc`
  → `_CFRelease` → `CVMetalTexture::finalize` → `CVMetalTextureBacking::releaseUsage` →
  `CVBufferBacking::releaseUsage` → `CVMetalTextureCache::bufferBackingNotInUse` → `CFArrayAppendValue`
  → `CF_IS_OBJC(NULL)`。
- 异常 `EXC_BAD_ACCESS / SIGSEGV`，`KERN_INVALID_ADDRESS at 0x0`，`esr: Address size fault`。

**方法论要点**：空地址解引用 + 全在系统框架析构链内、无 `airhand` 自身帧，直接指向
「对象生命周期竞态 / 双重释放」，而不是我们代码里的显式空指针。

### 第 2 步：把符号栈映射到代码

`surface.rs` 是 Objective-C 薄封装，真正所有权逻辑在 `player.m` 的 `-[AHMetalPlayer draw:]`。
`CVMetalTexture::finalize` 对应 `draw:` 里 `CFBridgingRelease(y/uv)` 进 `keep` 数组、由 completed
handler 捕获的纹理；`bufferBackingNotInUse` 说明释放纹理时 cache 里的 backing 登记已失效。

### 第 3 步：独立复核两个嫌疑点（这是关键转折）

不盲从已有分析，逐个用「生命周期规则」推演：

1. **「`keep` 存活期不够」——不成立。** `MTLCommandBuffer` 的 completed handler 只在 **GPU 执行完
   命令缓冲之后**才被调用；`keep` 被 handler block 强捕获、直到 `_Block_release` 才释放，因此
   `keep` 覆盖 GPU 使用纹理全程。`draw:` 里的 `return NO` 早退路径（101/112/119/123/129 行）都发生在
   `commit` 之前——那时没有命令缓冲引用纹理、cache 也活着，释放 `keep` 是安全的。
2. **「`p->back` use-after-free」——不成立。** `ah_metal_close` 里 `dispatch_async` 的 block
   **强捕获** `p`，`p` 会活到 block 在主线程执行完，`[p->back removeFromSuperview]` 不是野指针。

两个嫌疑点都被推翻了——这是正确信号：说明真凶另有其人。

### 第 4 步：从崩溃栈反推「并发」，并回代码找并发源

回看崩溃栈，`bufferBackingNotInUse` 里在操作 cache 内部数组（`CFArrayAppendValue`），说明
**另一个线程正在动 cache**。在报告所有线程里 grep `CVMetalTextureCache::finalize`，发现
`airhand-metal` 渲染线程**同时停在这里**——即 `ah_metal_close` 的 `CFRelease(p->cache)` 正在析构 cache。

由此锁定：**close 释放 cache，与 completion 线程释放纹理，是两条并发路径**。对应旁证
「no drawable presented → switching to WebCodecs」路径里 `fail()` → `stop()` → 渲染线程退出 →
`Surface::drop` → `ah_metal_close`，此刻仍有刚提交、未完成的命令缓冲。

### 第 5 步：用最小复现程序实证（不猜、直接跑）

写一个脱离 app 的 `.m`（`repro5b_race.m`），**忠实复刻 `draw:` 的所有权模式**：
`render` + `setFragmentTexture` + `NSArray keep` + `addCompletedHandler`，循环提交 N 帧后
**在同一线程立即 `CFRelease(cache)`**，模拟 close 时序。**第 1 次运行就 SIGSEGV**。

### 第 6 步：逐帧字节级比对崩溃栈（证明是「同一个 bug」而非「又一个类似的崩」）

把复现程序的 `.ips` 与 airhand 原始 `.ips` 的 faultingThread 栈逐帧比对，**每个符号偏移完全一致**：
`CF_IS_OBJC +12` / `CFArrayAppendValue +60` / `bufferBackingNotInUse +384` / `releaseUsage +180` /
`CVMetalTextureBacking::releaseUsage +44` / `CVMetalTexture::finalize +128` / `-[__NSArrayI dealloc] +76` /
`_Block_release +236` / `MTLDispatchListApply +60` / `didCompleteWithStartTime +612`，且复现程序里
另一线程同样停在 `CVMetalTextureCache::finalize()`。**这排除了「近似复现」的偶然性**。

### 第 7 步：修复 + 双重验证

- 修复（`repro5c_fixed.m`）：`CFRelease(cache)` 前插入「空 fence + `waitUntilCompleted`」排空队列。
- 验证 A（压力）：修复版 40 轮 0 崩溃（未修复版第 1 轮就崩）。
- 验证 B（fence 语义）：`timing_test.m` 提交 5 个「completed handler 各睡 50ms」的命令缓冲后 fence
  wait，实测阻塞 **~283ms ≈ 5×50ms**，证明 `waitUntilCompleted` 确实等到**之前所有 completed handler
  释放完 `keep`** 才返回，而非只等 fence 自身完成。
- 语法检查：`clang -fsyntax-only` 通过。

---

## 三、方法（为什么这么做，以及为什么不用别的）

### 为什么用「最小复现程序」而不是直接改代码

崩溃偶发一次、未复现；直接改 Metal 生命周期有引入回归/新竞态的风险。最小复现能：
1. 把「竞态」变成「确定性崩溃」（`MallocScribble=1` 把已释放内存写成 0x55，让 UAF 从偶发变稳定）；
2. 隔离变量，排除 app 其他子系统（前端 dialog、IPC、网络）的干扰；
3. 产出可逐帧比对的崩溃栈，把「推断」升级成「证据」。

### 为什么不用 ASan（局限说明）

崩溃发生在 CoreVideo / Metal / CoreFoundation **系统框架内部**，而系统框架**不是 ASan 插桩对象**，
ASan 抓不到这个 UAF——它只能抓到 `player.m` 自身代码的 UAF（本例不存在）。若真开 ASan，崩溃报告会
指到 CoreVideo 帧而非 `airhand`，这本身只佐证「内鬼在系统框架」，不能定位，也不能直接修复。

### 为什么不用 CoreVideo Zombie

CoreVideo **没有公开的 CVPixelBuffer / CVMetalTexture zombie 开关**（不同于 NSZombie）。Zombie 只能
抓 ObjC 对象的过度释放（Instruments 的 Zombies 模板），对 CF 类型桥接的 backing 竞态帮助有限。

### 用到的运行时手段清单

| 手段 | 作用 | 适用场景 |
| --- | --- | --- |
| `MallocScribble=1` | 已释放内存填 0x55，UAF 稳定化 | 复现阶段放大竞态 |
| `MTL_DEBUG_LAYER=1` | 打开 Metal API 校验层 | 抓 API 误用 |
| Instruments **Zombies** | 抓 ObjC 过度释放 | 补充排查（非本次主力） |
| Instruments **Allocations** + `MallocStackLogging` | 定位被释放对象的分配栈 | 补充排查（非本次主力） |
| 逐帧比对 `.ips` 符号偏移 | 证明「同一个 bug」 | 证据链关键环节 |

---

## 四、复现程序（`metal-texture-repro/`）

| 文件 | 作用 | 运行 |
| --- | --- | --- |
| `repro5b_race.m` | **bug 复现**：提交 N 帧后立即释放 cache，复现竞态崩溃 | `./repro5b 2000`（必崩） |
| `repro5c_fixed.m` | **修复验证**：释放 cache 前 fence 排空 | 压力 40 轮 0 崩溃 |
| `timing_test.m` | **fence 语义验证**：证明 fence wait 等到所有 completed handler 结束 | 输出 ~250ms 量级 |

编译（三者同）：
```bash
clang -fobjc-arc -fblocks \
  -framework Metal -framework CoreVideo -framework CoreMedia -framework Foundation \
  -o repro5b repro5b_race.m
```

复现（bug 版）：
```bash
MallocScribble=1 ./repro5b 2000     # 第 1 次即 SIGSEGV；崩溃报告在 ~/Library/Logs/DiagnosticReports/repro5b-*.ips
```

> 注：`repro5b` 无 drawable（不连窗口），把命令缓冲渲染到离线 `MTLTexture`，因此最小化、可无界面复现。
> 崩溃点仍在「completion 线程释放纹理 vs 渲染线程释放 cache」这一层，与 app 崩溃链一致。

---

## 五、修复与验证（在 player.m 的落点）

`client/src-tauri/src/metal/player.m` 的 `ah_metal_close`，`CFRelease(p->cache)` 之前插入：

```objc
if (p->queue) {
    id<MTLCommandBuffer> fence = [p->queue commandBuffer];
    [fence commit];
    [fence waitUntilCompleted];
}
```

**为什么能消除崩溃**：命令缓冲按提交顺序执行，等这个空 fence 完成即保证**此前所有命令缓冲及其
completed handler 都已执行完**（handler 里持有纹理的 `keep` 已释放、纹理已析构）。此时再释放 cache，
不再与 completion 回调线程并发。这是 close 阶段的一次性同步点，只在退出时阻塞一次，不影响正常渲染帧率。

> 注：`MTLCommandQueue` 没有 `waitUntilCompleted`（只有 `MTLCommandBuffer` 有），故用「提交空 fence +
> `waitUntilCompleted`」标准写法排空队列。
> 调用线程安全：`ah_metal_close` 由 `Surface::drop` 在**渲染线程** `airhand-metal` 上触发（见 mod.rs
> `render()` 返回后的闭包末尾），非主线程、非 completion handler 内部，`waitUntilCompleted` 不会死锁。

---

## 六、mod.rs 与 video.metal 核对结论（本轮新增）

### mod.rs（线程编排）—— 无需修改

逐项核对后，线程模型是安全的：

1. **渲染线程退出顺序安全。** `close(ch)` → `*slot = None` → `Slot::drop` → `playback.stop()`
   （`live=false` + `wake.notify_one`）。`render()` 的 `next()` 在 `running()` 为 false 时立即返回，
   render 循环快速退出，`renderer`（`Surface`）在闭包末尾 drop → `ah_metal_close`。
2. **`ah_metal_close` 的 fence 排空不会死锁。** drop 发生在 `airhand-metal` 后台线程，不在主线程、
   也不在 completion handler 内，`waitUntilCompleted` 只是阻塞该后台线程等队列排空。
3. **渲染线程 close 与解码线程 `airhand-vt` 的并发无竞争。** close 后解码线程最多再活 250ms
   （`recv_timeout`），期间 `publish` 的 `CVPixelBuffer`（`Image`）不经 `CVMetalTextureCache`（draw
   已停止），只最终 `CFRelease`，与 cache/queue 的释放互不依赖。
4. **无数据竞争。** `live`/`prepared` 是原子量，`pending` 是 `Mutex`，`presented`/`failed` 在 player.m
   是 `atomic_*`；`Playback` 用 `Arc` 共享，线程 `detach`（未 join）由 Arc 引用计数兜底。
5. **`VideoToolbox` decoder 与 `CVMetalTextureCache` 唯一共享物是 `CVPixelBuffer`**，跨线程靠引用计数
   （decode 线程 `CF_RETURNS_RETAINED` +1，draw 线程 `keep` +1，各自释放），线程安全。

结论：`mod.rs` 与修复后的 `player.m` 协同正确，**无需处理**。

### video.metal（着色器）—— 无需修改

逐项核对 YCbCr → RGB 数学，全部正确：

1. **Y 归一化**：`(sample*255 - black)/matrix.z`，full range `black=0/255`，video range `black=16/219`，
   与 `draw:` 传入的 `color[] = {kr, kb, limited?219:255, limited?224:255}` 一致。
2. **CbCr 归一化**：`(sample*255 - 128)/matrix.w`，full `255`、video `224`（128±112），标准做法。
3. **RGB 还原**：`R = Y + (2-2kr)·Cr`、`B = Y + (2-2kb)·Cb`，`G` 由恒等式
   `Y = kr·R + kb·B + (1-kr-kb)·G` 反解，数学恒等，正确。
4. **矩阵取值**：`matrix.x/y/z/w = kr/kb/range/range`，与 601/709/2020 三套 `kr/kb` 分支对应。
5. **浮点比较** `matrix.z == 219.0`：219/255 均可精确表示且为字面量传入，安全。
6. 输出 `float4(r,g,b,1)` 不做二次 gamma（注释已说明），交给 BGRA8 drawable 饱和截断，符合预期。

结论：`video.metal` 数学与传参自洽，**无需处理**。

---

## 七、macOS 上复现 / 验证步骤（实操）

**1. 确定性复现（已产出实锤证据）**
```bash
cd dev/排查归档/metal-texture-repro
clang -fobjc-arc -fblocks -framework Metal -framework CoreVideo -framework CoreMedia -framework Foundation -o repro5b repro5b_race.m
MallocScribble=1 ./repro5b 2000    # 必崩
```

**2. ASan（注意局限，仅佐证）**：崩溃在系统框架内、非 ASan 插桩对象，抓不到该 UAF。若要开：
`build.rs` 给 `cc::Build` 加 `.flag("-fsanitize=address")`，Rust 侧
`RUSTFLAGS="-C link-arg=-fsanitize=address"`，跑远程会话触发视频路径；崩溃报告指到 CoreVideo 帧
即佐证「内鬼在系统框架」。

**3. 运行时手段（替代 Zombie，更有效）**：
```bash
MallocScribble=1 ./app        # 已释放内存填 0x55，UAF 稳定化
MTL_DEBUG_LAYER=1 ./app       # Metal API 校验
```
Instruments：**Zombies** 模板抓 ObjC 过度释放；**Allocations** 开 `MallocStackLogging` 定位被释放对象分配栈。

---

## 八、边界

- 未 `git commit` / `push`（按约定）。
- 复现源码已从 `/tmp/airhand-repro/` 长期留档到本目录 `metal-texture-repro/`。
- 崩溃与「点解锁设置按钮」仅为时间巧合，解锁面板是纯前端 dialog + IPC，不触碰 Metal。
