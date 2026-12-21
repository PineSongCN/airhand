# Airhand 打包事故复盘：裸 `npx tauri build` 把中转服务器默认值烤成 127.0.0.1

> 本文档在仓库 `dev/排查归档/` 下（进 git）。姊妹篇：`dev/私有/打包部署与安装流程.md`（打包与安装到 801/803 的完整流程，只留本地、不进 GitHub）。
> 事故时间：2026-12-19 晚。后果：本机新装的客户端"中转服务器"显示 127.0.0.1:4433、离线、反复超时，用户发现后回炉重装。

## 一句话规则

**给分发包打包，永远走 `build-host.bat`（或显式设 `AIRHAND_SERVER=rd.aie.10000.wiki:4433`），发版前 grep 自检二进制。裸 `npx tauri build` 只能用于临时 dev 验证，产物不可分发。**

## 事故现象

用户打开客户端 → 设置 → 中转服务器：

- 主服务器（本机被控）显示 `127.0.0.1:4433`（应为 `rd.aie.10000.wiki:4433`，2026-12-21 起；事故当时是 `111.229.181.38:4433`，同一台机器换了域名）
- 状态"离线"，报 `无法连接服务器：timed out connecting to 127.0.0.1:4433 · 正在自动重试...`

## 根因链条（每一环都核实过代码）

1. **默认值是编译期常量**：`client/src-tauri/src/config.rs:52`
   ```rust
   pub const DEFAULT_SERVER: &str = match option_env!("AIRHAND_SERVER") {
       Some(v) => v,
       None => "127.0.0.1:4433",   // ← 没设环境变量时的兜底，是开发用回环地址
   };
   ```
   `option_env!` 在**编译时**读环境变量，编译完就固化进二进制，运行时无从更改。

2. **官方脚本知道这个坑，所以设了默认值**：`build-host.bat:70`
   ```bat
   if not defined AIRHAND_SERVER set "AIRHAND_SERVER=rd.aie.10000.wiki:4433"
   ```
   （`build-mac-arm64.sh` 同理；`build-host.bat` 不设 `AIRHAND_SERVER_FP`，指纹走"首次连接即信任"，见 config.rs:61。）

3. **这次打包绕过了脚本**：直接在 `client/` 下跑了裸 `npx tauri build`，环境变量缺失 → `option_env!` 取 None → `127.0.0.1:4433` 被烤进 exe。

4. **为什么 UI 直接显示了这个错值**：客户端读取顺序是 `config.toml` 的 `server` 优先、编译默认值兜底（`client/src/lib/store.ts:353`：`cfg?.server ?? app.server`）。本机 config.toml 里 `server` 行是注释状态，于是显示烤进去的错值。

5. **为什么没能提前拦住**：
   - 构建成功、安装成功、`npm test` 全过——**没有任何测试覆盖编译期默认值**；
   - 版本号仍是 0.5.3（没 bump），新旧包从版本号上分不出；
   - 只有运行时用户点开中转服务器页才暴露。这个坑其实早有文档：`docs/troubleshooting.zh-CN.md:70` 记录过 mac dev 编译的同样问题，但打包路径没人对应检查。

## 给其它会话的硬性检查（打包时逐条执行）

- [ ] 用 `AIRHAND_NO_PAUSE=1 AIRHAND_NO_OPEN=1 cmd //c build-host.bat`（仓库根目录），或 `cd client && AIRHAND_SERVER=rd.aie.10000.wiki:4433 npx tauri build`。
- [ ] **不要**跑裸 `npx tauri build` / `npm run tauri build` 出分发包。
- [ ] 构建完对 `client/src-tauri/target/x86_64-pc-windows-msvc/release/airhand.exe` 自检：
  ```bash
  grep -ao 'rd\.aie\.10000\.wiki:4433' airhand.exe | head -1   # 必须有输出
  grep -ao '127\.0\.0\.1:4433' airhand.exe | head -1           # 必须无输出
  ```
- [ ] 不用版本号判断新旧（一直是 0.5.3），用文件修改时间或 SHA-256。
- [ ] 产物在 `client/src-tauri/target/x86_64-pc-windows-msvc/release/bundle/nsis/`，不在 `target/release/`。

## 如果已经装出了坏包：两种救法

**A. 急救（不重新打包，1 分钟）**：改目标机的 `C:\Program Files\Airhand\config.toml`，把 `server` 行显式写上：
```toml
server = "rd.aie.10000.wiki:4433"
```
然后重启服务生效：`net stop Airhand & net start Airhand`。config.toml 里的配对码、密钥、设备信任安装器和这次修改都不会碰，**不用重新配对**。

**B. 根治**：按上面规则重新打包、重装（流程见 `dev/私有/打包部署与安装流程.md` 第三、四步）。装之前先停服务杀进程，静默参数 `/S /ALLUSERS` 不能省。

## 本次事故连带踩到的其它坑（一并记住）

1. **校验安装是否成功，别拿构建目录的 exe 对比**：`tauri build` 收尾会 "Patch ... with bundle type information"，构建目录里 exe 的哈希和安装包内嵌的可能对不上。正确做法：`C:\Windows\System32\7z.exe x -y "-o<目录>" <安装包>` 解出内嵌 `airhand.exe` 算哈希（`-o` 值要加引号，否则静默解出空目录），与目标机 `C:\Program Files\Airhand\airhand.exe` 的哈希比，两者应一致。
2. **后台等构建/安装时不要发无意义的轮询命令**（每发一次就空转一轮），更不要 `TaskStop` 一个还在健康运行的构建——这次就误杀过一次正常构建，只能重来。等完成通知即可。
3. 远端（801/803）命令串联用 `&` 不用 `;`，输出 GBK 接 `iconv -f GBK -t UTF-8`；细节见 `dev/私有/打包部署与安装流程.md`。