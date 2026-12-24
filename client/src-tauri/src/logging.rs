//! 日志落盘：安装版出了问题能事后拿到日志文件定位原因。
//!
//! 之前日志只写 stderr（主程序）或 `OutputDebugString`（Windows 服务/被控端），装好的程序没有控制台，
//! 出了事只能挂着 DebugView 实时看，事后什么都没有。现在所有进程都额外写一份到固定目录，带时间戳、
//! 级别、目标模块和进程角色，写满自动轮转（保留两份），失败时静默降级（日志写不了不能影响主流程）。
//!
//! 日志目录（每个进程写自己的 `airhand-<role>.log`，避免多进程抢同一个文件）：
//! * Windows 系统服务与被控端（SYSTEM，`--service` / `--agent`）：`%PROGRAMDATA%\Airhand\logs\`。
//!   SYSTEM 的用户目录是 systemprofile，登录用户取不到；ProgramData 是 SYSTEM 写得了、登录用户也读得到的地方。
//!   托盘、控制台、终端助手（登录用户）写 `%LOCALAPPDATA%\Airhand\logs\`，各写各的、不争权限
//!   （为所有用户安装时普通用户对 `ProgramData\Airhand` 只有读权限）。
//! * macOS：`~/Library/Application Support/app.airhand.client/logs/`（配置目录旁边）；
//! * Linux：`~/.config/airhand/logs/`（配置目录旁边）。
//!
//! 原输出（stderr / 调试输出）保留，方便开发时直接看：用 [`MakeWriterExt::and`] 把两个 sink 合成一个。
//! 级别仍由 `AIRHAND_LOG` 控制；默认 `info,quinn=warn,quinn_proto=warn`，设 `debug` 能看到补屏的每轮状态。

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

use tracing_subscriber::fmt::writer::{MakeWriter, MakeWriterExt};

/// 单个日志文件写多大就轮转（1 MiB）
const MAX_BYTES: u64 = 1 << 20;
/// 轮转时保留的旧文件数（`.1`、`.2`）
const KEEP: u8 = 2;

/// 进程角色，决定文件名和日志里的标记
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// 托盘 / 控制台（普通启动，stderr）
    App,
    /// 为所有用户安装时的系统服务（`--service`，SYSTEM，会话 0）
    Service,
    /// 服务在控制台会话里起的被控端（`--agent`，SYSTEM）
    Agent,
    /// 远程终端的助手（`--terminal`）
    Terminal,
    /// 安装、卸载等命令行（`--install` 等）
    Cli,
}

impl Role {
    /// 全部角色：设置页「缓存」按文件名校验日志时用（见 [`is_log_file`]）
    pub const ALL: [Role; 5] = [Role::App, Role::Service, Role::Agent, Role::Terminal, Role::Cli];

    fn file_name(self) -> &'static str {
        match self {
            Role::App => "app",
            Role::Service => "service",
            Role::Agent => "agent",
            Role::Terminal => "terminal",
            Role::Cli => "cli",
        }
    }

    fn label(self) -> &'static str {
        self.file_name()
    }
}

/// 日志目录：和配置文件放一起（Windows 按进程身份分，见模块说明）
fn log_dir(role: Role) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        // 服务和被控端是 SYSTEM：必须写 ProgramData（登录用户能读）；托盘/终端是登录用户，
        // 写自己的 LOCALAPPDATA，免得对 ProgramData\Airhand 没有写权限时日志丢掉。
        let system = matches!(role, Role::Service | Role::Agent);
        let base = if system {
            std::env::var_os("PROGRAMDATA")
                .map(PathBuf::from)
                .or_else(|| {
                    std::env::var_os("SystemDrive").map(|d| PathBuf::from(d).join("ProgramData"))
                })
                .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"))
        } else {
            std::env::var_os("LOCALAPPDATA")
                .map(PathBuf::from)
                .or_else(|| {
                    std::env::var_os("USERPROFILE")
                        .map(|p| PathBuf::from(p).join("AppData").join("Local"))
                })?
        };
        Some(base.join("Airhand").join("logs"))
    }
    #[cfg(not(windows))]
    {
        let _ = role;
        let base = dirs::config_dir()?;
        #[cfg(target_os = "macos")]
        let dir = base.join("app.airhand.client");
        #[cfg(not(target_os = "macos"))]
        let dir = base.join("airhand");
        Some(dir.join("logs"))
    }
}

/// 日志文件的完整路径（导出给托盘/控制台显示给用户时用）
pub fn path(role: Role) -> Option<PathBuf> {
    log_dir(role).map(|d| d.join(format!("airhand-{}.log", role.file_name())))
}

/// 本机可能存在的日志目录，按写它的进程身份分组、带稳定标识：`user` 是登录用户的进程
/// （托盘/控制台/终端；非 Windows 平台只有这一个根），`system` 是 Windows 系统服务与被控端。
/// 给设置页「缓存」枚举用；不存在的目录不返回。标识与路径的对应关系由这里定，调用方拿不到
/// 前端传来的路径（见 `super::cache` 的安全边界）
pub fn dirs() -> Vec<(&'static str, PathBuf)> {
    let mut out: Vec<(&'static str, PathBuf)> = Vec::new();
    if let Some(d) = log_dir(Role::App) {
        out.push(("user", d));
    }
    #[cfg(windows)]
    if let Some(d) = log_dir(Role::Service)
        && !out.iter().any(|(_, p)| *p == d)
    {
        out.push(("system", d));
    }
    out
}

/// 是不是我们的日志文件名（含轮转后缀 `.1`/`.2`）：设置页「缓存」按文件名查文件时只认
/// 这个形状，其余一律拒（防路径穿越、防误删别人的文件）
pub fn is_log_file(name: &str) -> bool {
    let Some(rest) = name
        .strip_prefix("airhand-")
        .and_then(|r| r.strip_suffix(".log"))
    else {
        return false;
    };
    let (role, suffix) = match rest.split_once('.') {
        Some((r, s)) => (r, Some(s)),
        None => (rest, None),
    };
    if !Role::ALL.iter().any(|r| r.file_name() == role) {
        return false;
    }
    match suffix {
        None => true,
        Some(s) => s.parse::<u8>().is_ok_and(|n| (1..=KEEP).contains(&n)),
    }
}

/// 当前进程的文件 writer：进程只扮演一个角色，第一次用到时确定。
/// 用 LazyLock：即使创建目录/文件失败也只是 None，降级到只有原输出，不影响功能。
static FILE: LazyLock<Option<RotatingFile>> = LazyLock::new(|| {
    let role = current_role()?;
    let path = path(role)?;
    match RotatingFile::new(path.clone()) {
        Ok(f) => Some(f),
        Err(e) => {
            eprintln!("Airhand: can't open log file {}: {e}", path.display());
            None
        }
    }
});

/// 这个进程是哪个角色。Windows 上按命令行参数判断（和 `winsvc::cli` 用同一套参数）；
/// 其他平台只有 App（被控端在进程内，日志本来就一起写）。
fn current_role() -> Option<Role> {
    #[cfg(windows)]
    {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let role = match args.first().map(String::as_str) {
            Some("--service") => Role::Service,
            Some("--agent") => Role::Agent,
            Some("--terminal") => Role::Terminal,
            Some(a)
                if a.starts_with("--install") || a.starts_with("--uninstall") || a == "--stop" =>
            {
                Role::Cli
            }
            _ => Role::App,
        };
        Some(role)
    }
    #[cfg(not(windows))]
    {
        let _ = (); // 非 Windows 上用不到命令行参数
        Some(Role::App)
    }
}

/// 带轮转的文件 writer。多条 tracing 事件可能并发写，内部用 Mutex 串行化。
/// 直接写文件、不加缓冲：服务和被控端是常驻进程、随时可能被强杀，缓冲会让最近的日志
/// 停在内存里、进程被杀就丢，量小时甚至一直不落盘（排查问题时恰恰最需要最后那几行）。
struct RotatingFile(Arc<Mutex<Inner>>);

struct Inner {
    path: PathBuf,
    file: Option<File>,
    bytes: u64,
}

impl Clone for RotatingFile {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl RotatingFile {
    fn new(path: PathBuf) -> io::Result<Self> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        let bytes = file.metadata().map(|m| m.len()).unwrap_or(0);
        Ok(Self(Arc::new(Mutex::new(Inner {
            path,
            file: Some(file),
            bytes,
        }))))
    }

    /// 达到上限就轮转：关掉当前文件，`.2`←`.1`←当前，再开一个新的。
    /// 轮转失败就继续往原文件写（日志多几行总比丢了强）。
    fn rotate(inner: &mut Inner) {
        inner.file = None;
        let newest = inner.path.clone();
        for i in (1..=KEEP).rev() {
            let from = if i == 1 {
                newest.clone()
            } else {
                numbered(&newest, i - 1)
            };
            let to = numbered(&newest, i);
            let _ = fs::remove_file(&to);
            if from.exists() && fs::rename(&from, &to).is_ok() {
                break;
            }
        }
        match OpenOptions::new().create(true).append(true).open(&newest) {
            Ok(f) => {
                inner.bytes = f.metadata().map(|m| m.len()).unwrap_or(0);
                inner.file = Some(f);
            }
            Err(_) => inner.bytes = 0,
        }
    }
}

/// `airhand-app.log` → `airhand-app.1.log`
fn numbered(path: &Path, n: u8) -> PathBuf {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("airhand");
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("log");
    path.with_file_name(format!("{stem}.{n}.{ext}"))
}

impl Write for RotatingFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut inner = self.0.lock().unwrap();
        if inner.file.is_none() || inner.bytes.saturating_add(buf.len() as u64) > MAX_BYTES {
            Self::rotate(&mut inner);
        }
        match inner.file.as_mut() {
            Some(f) => {
                let n = f.write(buf)?;
                inner.bytes += n as u64;
                Ok(n)
            }
            // 轮转失败时文件可能打不开：丢弃这次日志，绝不让写日志影响主流程
            None => Ok(buf.len()),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        if let Some(f) = self.0.lock().unwrap().file.as_mut() {
            f.flush()
        } else {
            Ok(())
        }
    }
}

impl<'a> MakeWriter<'a> for RotatingFile {
    type Writer = Self;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// Windows 服务和被控端没有控制台：日志写到 Windows 调试输出，一条日志一次 `OutputDebugString`。
#[cfg(windows)]
struct DebugOut(Vec<u8>);

#[cfg(windows)]
impl Write for DebugOut {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(windows)]
impl Drop for DebugOut {
    fn drop(&mut self) {
        if self.0.is_empty() {
            return;
        }
        let text = format!("Airhand: {}", String::from_utf8_lossy(&self.0));
        unsafe {
            windows::Win32::System::Diagnostics::Debug::OutputDebugStringW(
                &windows::core::HSTRING::from(text),
            )
        };
    }
}

/// 原输出的 writer：Windows 服务/被控端/终端助手没有控制台，写调试输出（DebugView 可看）；其余写 stderr。
struct ConsoleMaker(ConsoleKind);

#[derive(Clone, Copy)]
enum ConsoleKind {
    Stderr,
    #[cfg(windows)]
    Debug,
}

enum ConsoleWriter {
    Stderr(io::Stderr),
    #[cfg(windows)]
    Debug(DebugOut),
}

impl Write for ConsoleWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            ConsoleWriter::Stderr(w) => w.write(buf),
            #[cfg(windows)]
            ConsoleWriter::Debug(w) => w.write(buf),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        match self {
            ConsoleWriter::Stderr(w) => w.flush(),
            #[cfg(windows)]
            ConsoleWriter::Debug(w) => w.flush(),
        }
    }
}

impl<'a> MakeWriter<'a> for ConsoleMaker {
    type Writer = ConsoleWriter;
    fn make_writer(&'a self) -> Self::Writer {
        match self.0 {
            ConsoleKind::Stderr => ConsoleWriter::Stderr(io::stderr()),
            #[cfg(windows)]
            ConsoleKind::Debug => ConsoleWriter::Debug(DebugOut(Vec::new())),
        }
    }
}

/// 统一初始化：原输出 + 文件。返回当前进程用的角色（写进日志的 `role` 字段）。
///
/// 两个 writer 用 [`MakeWriterExt::and`] 并联：任一个写失败都不影响另一个。两条输出共用同一套格式——
/// 带时间戳（UTC）、级别、目标模块，文件里能按时间线排；DebugView 里会多一个时间戳前缀，无妨。
/// 级别由 `AIRHAND_LOG` 控制。
///
/// 只能在进程启动早期调一次（tracing 的全局 subscriber 只能装一次）；重复调用被 `try_init` 忽略。
pub fn init() -> Role {
    let filter = tracing_subscriber::EnvFilter::try_from_env("AIRHAND_LOG")
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info,quinn=warn,quinn_proto=warn"));
    let role = current_role().unwrap_or(Role::App);

    #[cfg(windows)]
    let kind = if matches!(role, Role::Service | Role::Agent | Role::Terminal) {
        ConsoleKind::Debug
    } else {
        ConsoleKind::Stderr
    };
    #[cfg(not(windows))]
    let kind = ConsoleKind::Stderr;
    let console = ConsoleMaker(kind);

    match &*FILE {
        Some(file) => {
            let _ = tracing_subscriber::fmt()
                .with_env_filter(filter)
                .with_writer(console.and(file.clone()))
                .with_ansi(false)
                .try_init();
        }
        None => {
            let _ = tracing_subscriber::fmt()
                .with_env_filter(filter)
                .with_writer(console)
                .with_ansi(false)
                .try_init();
        }
    }

    tracing::info!(role = role.label(), "logging started");
    role
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbered_names() {
        let p = Path::new("/tmp/logs/airhand-agent.log");
        assert_eq!(
            numbered(p, 1),
            PathBuf::from("/tmp/logs/airhand-agent.1.log")
        );
        assert_eq!(
            numbered(p, 2),
            PathBuf::from("/tmp/logs/airhand-agent.2.log")
        );
    }

    /// 文件名校验白名单：只认 `airhand-<角色>[.1|.2].log`，带路径分隔符、别的扩展名、
    /// 未知角色、多余后缀的都拒（设置页「缓存」的安全边界之一）
    #[test]
    fn log_file_name_whitelist() {
        for ok in [
            "airhand-app.log",
            "airhand-service.log",
            "airhand-agent.log",
            "airhand-terminal.log",
            "airhand-cli.log",
            "airhand-app.1.log",
            "airhand-agent.2.log",
        ] {
            assert!(is_log_file(ok), "{ok} 应认");
        }
        for bad in [
            "",
            "airhand-app..log",
            "airhand-app.log.1",
            "airhand-x.log",
            "airhand-APP.log",
            "airhand-app.3.log",
            "airhand-app.0.log",
            "evil.log",
            "airhand-app.log.exe",
            "..\\airhand-app.log",
            "sub/airhand-app.log",
            "airhand-.log",
        ] {
            assert!(!is_log_file(bad), "{bad} 应拒");
        }
    }

    #[test]
    fn rotating_file_writes_and_rotates() {
        let dir = std::env::temp_dir().join(format!("airhand-log-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("airhand-app.log");
        let mut f = RotatingFile::new(path.clone()).unwrap();
        // 超过 MAX_BYTES（1 MiB）才轮转：120 KiB × 10 = 1.2 MiB
        let chunk = vec![b'x'; 120 * 1024];
        for _ in 0..10 {
            f.write_all(&chunk).unwrap();
        }
        assert!(path.exists());
        assert!(numbered(&path, 1).exists());
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.chars().all(|c| c == 'x') && !text.is_empty());
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn written_lines_reach_disk_without_rotation() {
        let dir = std::env::temp_dir().join(format!("airhand-log-test-disk-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("airhand-app.log");
        let mut f = RotatingFile::new(path.clone()).unwrap();
        f.write_all(b"one line\n").unwrap();
        // 不轮转、不显式 flush，直接读文件也必须看得到：
        // 服务和被控端就是这么被排查的，进程随时可能被强杀
        let text = fs::read_to_string(&path).unwrap();
        assert_eq!(text, "one line\n");
        let _ = fs::remove_dir_all(&dir);
    }
}
