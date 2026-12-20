//! 文件面板（被控端的文件传输，见 [`crate::host::file_panel`] 和 `airhand_link::files`）在 Windows
//! 安装版里：被控端是 SYSTEM，交给托盘做。
//!
//! 服务里的被控端没有登录用户的目录可浏览，以 SYSTEM 的权限写盘也不合适：面板的可浏览的根、
//! 列目录、读文件、上传、重命名、删除都经管道交给托盘（登录的用户）做——和剪贴板里的文件同一个办法
//! （见 [`super::clip`]）。管道 `\\.\pipe\airhand-panel-<会话>`，安全设置和 [`super::ipc`] 的一样
//! （只有交互登录的用户能连、不能冒充被控端，托盘核对管道的所有者）。被控端是服务端，同一时刻
//! 只认最近连上的那个托盘。没有托盘（没人登录、托盘退出了）时不提文件面板
//! （见 [`crate::host::file_panel::offered`]）。
//!
//! 每条消息和剪贴板管道同一个格式（见 [`super::pipe`]）：`u32 JSON 长度 | u32 数据长度 | JSON |
//! 数据`（数据是一块文件内容）。上传一块一块地发、一块一块地写：被控端等托盘确认了
//! 再发下一块（接收循环是串行的，不会乱序），慢的盘把背压一路传到控制端。临时文件和收尾
//! （重名、覆盖、取消清掉半成品）的语义和 [`LocalFs::create`] 一样，只是发生在托盘那边。

use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::time::Duration;

use airhand_link::files::{CreatedUpload, LocalFs, Provider};
use airhand_proto::files::{FileEntry, FileError};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, watch};
use tracing::{debug, info, warn};

use super::pipe::{READ_CHUNK, pump};

/// 管道上的一条消息：JSON 和后面的数据（格式见 [`super::pipe`]）
type Frame = super::pipe::Frame<Msg>;
/// 一条管道连接（见 [`super::pipe::Conn`]）
type Conn = super::pipe::Conn<Msg>;

/// 等托盘的回答最多这么久（对方的目录可能很大、盘可能很忙）
const WAIT: Duration = Duration::from_secs(120);

fn pipe_name(session: u32) -> String {
    format!(r"\\.\pipe\airhand-panel-{session}")
}

/// 管道上的消息（见模块说明）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "camelCase", rename_all_fields = "camelCase")]
enum Msg {
    // ── 被控端 → 托盘（请求）──
    /// 开文件面板：托盘以登录用户的身份算可浏览的根、建一个 [`LocalFs`]（编号 `id`），回答 `Items`
    Panel {
        req: u64,
        id: u64,
    },
    List {
        req: u64,
        id: u64,
        path: Vec<String>,
    },
    /// 打开一个文件（编号 `file`，从 `offset` 开始读），回答 `Opened`
    Open {
        req: u64,
        id: u64,
        file: u64,
        path: Vec<String>,
        offset: u64,
    },
    /// 从打开的文件接着读最多 `len` 字节，回答 `Data`
    Read {
        req: u64,
        file: u64,
        len: u32,
    },
    Close {
        file: u64,
    },
    /// 面板关了（或者会话结束了）：可浏览的集合不要了，没传完的上传清掉半成品
    Drop {
        id: u64,
    },
    /// 上传：在面板目录 `dir` 里建临时文件（上传编号 `upload`），回答 `Created`
    Create {
        req: u64,
        id: u64,
        upload: u64,
        dir: Vec<String>,
        name: String,
        overwrite: bool,
    },
    /// 上传的一块数据（在帧的数据部分），写进临时文件，回答 `Written`
    Write {
        req: u64,
        upload: u64,
    },
    /// 上传收尾（`done`：收完了；不是：取消或失败了，清掉半成品），回答 `Finished`
    Finish {
        req: u64,
        upload: u64,
        done: bool,
    },
    /// 把面板里的一项改名为 `name`（同一个目录里），回答 `Done`
    Rename {
        req: u64,
        id: u64,
        path: Vec<String>,
        name: String,
    },
    /// 删掉面板里的一项，回答 `Done`
    Remove {
        req: u64,
        id: u64,
        path: Vec<String>,
    },

    // ── 托盘 → 被控端（都是回答）──
    Items {
        req: u64,
        items: Vec<FileEntry>,
    },
    Listed {
        req: u64,
        entries: Vec<FileEntry>,
        error: Option<FileError>,
    },
    Opened {
        req: u64,
        entry: Option<FileEntry>,
        error: Option<FileError>,
    },
    /// 数据在后面；`eof`：到末尾了
    Data {
        req: u64,
        error: Option<FileError>,
        eof: bool,
    },
    Created {
        req: u64,
        error: Option<FileError>,
    },
    Written {
        req: u64,
        error: Option<FileError>,
    },
    Finished {
        req: u64,
        error: Option<FileError>,
    },
    /// 重命名、删除的结果（`error` 为空就是成了）
    Done {
        req: u64,
        error: Option<FileError>,
    },
}

impl Msg {
    /// 回答的是哪个请求（托盘发来的都是回答；`Close`、`Drop` 不用回答）
    fn reply_to(&self) -> Option<u64> {
        match self {
            Msg::Items { req, .. }
            | Msg::Listed { req, .. }
            | Msg::Opened { req, .. }
            | Msg::Data { req, .. }
            | Msg::Created { req, .. }
            | Msg::Written { req, .. }
            | Msg::Finished { req, .. }
            | Msg::Done { req, .. } => Some(*req),
            _ => None,
        }
    }
}

// ───────────────────────────── 被控端一侧 ─────────────────────────────

#[derive(Default)]
struct AgentSide {
    conn: Mutex<Option<Arc<Conn>>>,
}

fn agent() -> &'static Arc<AgentSide> {
    static A: OnceLock<Arc<AgentSide>> = OnceLock::new();
    A.get_or_init(Arc::default)
}

fn tray() -> Option<Arc<Conn>> {
    agent().conn.lock().unwrap().clone()
}

/// 托盘连着（被控端的面板管道有人服务）：文件面板才提得出去（见 [`crate::host::file_panel::offered`]）
pub fn connected() -> bool {
    tray().is_some()
}

/// 托盘连着 / 断开了的变化（[`crate::host::session`] 盯着它：托盘中途断了，文件操作
/// 没人做，开着的面板要马上撤下）
static TRAY: LazyLock<watch::Sender<bool>> = LazyLock::new(|| watch::channel(false).0);

/// 托盘连着 / 断开了的变化
pub fn tray_changes() -> watch::Receiver<bool> {
    TRAY.subscribe()
}

/// 记下托盘连着 / 断开了（只在真的变了的时候说一声，见 [`tray_changes`]）
fn tray_live(on: bool) {
    if *TRAY.borrow() != on {
        TRAY.send_replace(on);
    }
}

/// 开文件面板：请托盘以登录用户的身份算可浏览的根、建可浏览的文件集合（见模块说明）。
/// 阻塞的管道通信在 `spawn_blocking` 里。没有托盘、一个根都没有时是 `None`（不提面板）
pub async fn provider() -> Option<Arc<dyn Provider>> {
    let Some(conn) = tray() else {
        info!("no tray to browse the logged-in user's files, not opening the panel");
        return None;
    };
    tokio::task::spawn_blocking(move || {
        let id = conn.id();
        let f = conn.call(|req| Msg::Panel { req, id }, WAIT)?;
        let Msg::Items { items, .. } = f.msg else {
            return None;
        };
        if items.is_empty() {
            conn.send(Msg::Drop { id }, Vec::new());
            return None;
        }
        Some(Arc::new(PanelFs { conn, id, items }) as Arc<dyn Provider>)
    })
    .await
    .ok()
    .flatten()
}

/// 托盘代浏览的文件面板（被控端这边）：列目录、读文件、上传都经管道请托盘做（见模块说明）
struct PanelFs {
    conn: Arc<Conn>,
    id: u64,
    items: Vec<FileEntry>,
}

impl Provider for PanelFs {
    fn items(&self) -> Vec<FileEntry> {
        self.items.clone()
    }

    fn read_dir(&self, path: &[String]) -> std::result::Result<Vec<FileEntry>, FileError> {
        let (id, path) = (self.id, path.to_vec());
        let f = self
            .conn
            .call(|req| Msg::List { req, id, path }, WAIT)
            .ok_or(FileError::Io)?;
        match f.msg {
            Msg::Listed { error: Some(e), .. } => Err(e),
            Msg::Listed { entries, .. } => Ok(entries),
            _ => Err(FileError::Io),
        }
    }

    fn open(
        &self,
        path: &[String],
        offset: u64,
    ) -> std::result::Result<(Box<dyn Read + Send>, FileEntry), FileError> {
        let (id, file) = (self.id, self.conn.id());
        let path = path.to_vec();
        let f = self
            .conn
            .call(
                |req| Msg::Open {
                    req,
                    id,
                    file,
                    path,
                    offset,
                },
                WAIT,
            )
            .ok_or(FileError::Io)?;
        match f.msg {
            Msg::Opened {
                entry: Some(entry), ..
            } => Ok((
                Box::new(TrayReader {
                    conn: self.conn.clone(),
                    file,
                    eof: false,
                }),
                entry,
            )),
            Msg::Opened { error, .. } => Err(error.unwrap_or(FileError::Io)),
            _ => Err(FileError::Io),
        }
    }

    fn create(
        &self,
        path: &[String],
        name: &str,
        overwrite: bool,
    ) -> std::result::Result<CreatedUpload, FileError> {
        let (id, upload) = (self.id, self.conn.id());
        let (dir, name) = (path.to_vec(), name.to_string());
        let f = self
            .conn
            .call(
                |req| Msg::Create {
                    req,
                    id,
                    upload,
                    dir,
                    name,
                    overwrite,
                },
                WAIT,
            )
            .ok_or(FileError::Io)?;
        match f.msg {
            Msg::Created { error: None, .. } => {
                let conn = self.conn.clone();
                Ok(CreatedUpload {
                    writer: Box::new(TrayWriter {
                        conn: conn.clone(),
                        upload,
                    }),
                    finish: Box::new(move |done| {
                        let f = conn
                            .call(|req| Msg::Finish { req, upload, done }, WAIT)
                            .ok_or(FileError::Io)?;
                        match f.msg {
                            Msg::Finished { error: Some(e), .. } => Err(e),
                            Msg::Finished { .. } => Ok(()),
                            _ => Err(FileError::Io),
                        }
                    }),
                })
            }
            Msg::Created { error: Some(e), .. } => Err(e),
            _ => Err(FileError::Io),
        }
    }

    fn remove(&self, path: &[String]) -> std::result::Result<(), FileError> {
        let (id, path) = (self.id, path.to_vec());
        let f = self
            .conn
            .call(|req| Msg::Remove { req, id, path }, WAIT)
            .ok_or(FileError::Io)?;
        match f.msg {
            Msg::Done { error: None, .. } => Ok(()),
            Msg::Done { error: Some(e), .. } => Err(e),
            _ => Err(FileError::Io),
        }
    }

    fn rename(&self, path: &[String], name: &str) -> std::result::Result<(), FileError> {
        let (id, path, name) = (self.id, path.to_vec(), name.to_string());
        let f = self
            .conn
            .call(|req| Msg::Rename { req, id, path, name }, WAIT)
            .ok_or(FileError::Io)?;
        match f.msg {
            Msg::Done { error: None, .. } => Ok(()),
            Msg::Done { error: Some(e), .. } => Err(e),
            _ => Err(FileError::Io),
        }
    }
}

impl Drop for PanelFs {
    fn drop(&mut self) {
        // 面板关了（或者会话结束了）：托盘把可浏览的集合、没传完的上传的半成品清掉
        self.conn.send(Msg::Drop { id: self.id }, Vec::new());
    }
}

/// 托盘打开的一个文件（被控端一块一块地读，办法和 [`super::clip`] 的 TrayReader 一样）
struct TrayReader {
    conn: Arc<Conn>,
    file: u64,
    eof: bool,
}

impl Read for TrayReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.eof || buf.is_empty() {
            return Ok(0);
        }
        let (file, len) = (self.file, buf.len().min(READ_CHUNK) as u32);
        let f = self
            .conn
            .call(|req| Msg::Read { req, file, len }, WAIT)
            .ok_or_else(|| std::io::Error::other("the tray is gone"))?;
        match f.msg {
            Msg::Data {
                error: None, eof, ..
            } => {
                let n = f.data.len().min(buf.len());
                buf[..n].copy_from_slice(&f.data[..n]);
                self.eof = eof;
                Ok(n)
            }
            Msg::Data {
                error: Some(e), ..
            } => {
                // 别把托盘回的原因都塌缩成"io 错误"：取的一方靠它决定要不要重试
                warn!(file, err = ?e, "the tray failed to read a file");
                Err(tray_read_error(e))
            }
            _ => Err(std::io::Error::other(
                "unexpected message while reading a file",
            )),
        }
    }
}

/// 托盘读文件失败时回给 [`TrayReader`] 的 io 错误。
///
/// 映射刻意保留"可重试"的信号：`Expired`/`Closed` 多半是托盘重连过
/// （每次连接都是一个新的 [`TraySide`]，之前打开的文件都没了），转成
/// [`std::io::ErrorKind::WouldBlock`]，被控端 [`airhand_link::files::serve`]
/// 的 kind 映射会把它变成 [`FileError::Busy`]，取的一方
/// （`airhand_link::files::fetch` 的 `RemoteFile::read`）就会重试。
/// 改动这条链路的任何一环之前，先看这三处是不是还连着。
fn tray_read_error(e: FileError) -> std::io::Error {
    match e {
        FileError::Denied => std::io::ErrorKind::PermissionDenied.into(),
        FileError::NotFound => std::io::ErrorKind::NotFound.into(),
        FileError::Expired | FileError::Closed => std::io::Error::new(
            std::io::ErrorKind::WouldBlock,
            e.name().unwrap_or("the tray went away"),
        ),
        other => std::io::Error::other(other.name().unwrap_or("io")),
    }
}

impl Drop for TrayReader {
    fn drop(&mut self) {
        self.conn.send(Msg::Close { file: self.file }, Vec::new());
    }
}

/// 托盘正在写的一个上传文件（被控端这边）。接收循环是串行地写的：一块等托盘确认了再发下一块，
/// 阻塞地等在这里和本机磁盘的写一样（见 `airhand_link::files::upload` 的接收循环），
/// 背压经会话一路传到控制端
struct TrayWriter {
    conn: Arc<Conn>,
    upload: u64,
}

impl Write for TrayWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        // 一块最多 [`super::pipe::READ_CHUNK`]：管道上一条消息的数据有上限
        let n = buf.len().min(READ_CHUNK);
        let data = buf[..n].to_vec();
        let (upload, len) = (self.upload, n);
        let f = self
            .conn
            .call_with(|req| Msg::Write { req, upload }, data, WAIT)
            .ok_or_else(|| std::io::Error::other("the tray is gone"))?;
        match f.msg {
            Msg::Written { error: None, .. } => Ok(len),
            Msg::Written { error: Some(e), .. } => Err(io_error(e)),
            _ => Err(std::io::Error::other("writing through the tray failed")),
        }
    }

    /// 每块写都在 [`Write::write`] 里等托盘确认了才回来：没有攒着没发的，不用刷
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn io_error(e: FileError) -> std::io::Error {
    match e {
        FileError::Denied => std::io::ErrorKind::PermissionDenied.into(),
        FileError::NotFound => std::io::ErrorKind::NotFound.into(),
        FileError::AlreadyExists => std::io::ErrorKind::AlreadyExists.into(),
        _ => std::io::Error::other("writing through the tray failed"),
    }
}

/// 被控端：在本会话的管道上等托盘（同一时刻只认最近连上的那个，办法和 [`super::clip::serve`] 一样）
pub async fn serve() {
    let session = super::ipc::my_session();
    let name = pipe_name(session);
    let mut server = match super::ipc::create(&name, true) {
        Ok(s) => Some(s),
        Err(e) => {
            warn!("the file panel won't reach the tray: {e:#}");
            return;
        }
    };
    loop {
        // 接上的那条连接先交给处理任务，再重建服务实例：重建可能失败（下面每秒重试），
        // 不能让已经连上的托盘干等（先重建再处理的话，重试期间托盘的请求没人接）
        let Some(listening) = server.take() else {
            match super::ipc::create(&name, false) {
                Ok(s) => server = Some(s),
                Err(e) => {
                    warn!("{e:#}");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
            continue;
        };
        if let Err(e) = listening.connect().await {
            warn!("panel pipe connect failed: {e}");
            server = Some(listening);
            tokio::time::sleep(Duration::from_millis(200)).await;
            continue;
        }
        let client = listening;
        tokio::spawn(async move {
            let mut client_session = u32::MAX;
            unsafe {
                use std::os::windows::io::AsRawHandle;
                let _ = windows::Win32::System::Pipes::GetNamedPipeClientSessionId(
                    windows::Win32::Foundation::HANDLE(client.as_raw_handle()),
                    &mut client_session,
                );
            }
            if client_session != session {
                warn!(client_session, "rejected a panel pipe from another session");
                return;
            }
            info!("the tray is handling the file panel");
            let (tx, rx) = mpsc::unbounded_channel();
            let conn = Conn::new(tx);
            *agent().conn.lock().unwrap() = Some(conn.clone());
            tray_live(true);
            // 托盘发来的都是回答（pump 按编号交给了在等的）；走到这里的都是不该有的
            pump(
                client,
                conn.clone(),
                rx,
                "file panel",
                Msg::reply_to,
                |f| debug!(?f.msg, "unexpected file panel pipe message from the tray"),
            )
            .await;
            {
                let mut current = agent().conn.lock().unwrap();
                if current.as_ref().is_some_and(|x| Arc::ptr_eq(x, &conn)) {
                    *current = None;
                    tray_live(false);
                }
            }
            debug!("the tray stopped handling the file panel");
        });
    }
}

// ───────────────────────────── 托盘一侧 ─────────────────────────────

#[derive(Default)]
struct TraySide {
    /// 被控端开着的可浏览文件集合（面板编号 → 文件）
    locals: Mutex<HashMap<u64, Arc<LocalFs>>>,
    /// 打开着的本机文件（编号 → 读的一半）
    readers: Mutex<HashMap<u64, SharedReader>>,
    /// 正在收的上传（编号 → 写的一半）
    uploads: Mutex<HashMap<u64, UploadRec>>,
}

type SharedReader = Arc<Mutex<Box<dyn Read + Send>>>;

/// 上传的收尾：`done` 为真临时文件改成正式的名字，为假清掉半成品（语义见 [`LocalFs::create`]）
type FinishUpload = dyn FnOnce(bool) -> std::result::Result<(), FileError> + Send;

/// 正在收的一个上传：临时文件被一块一块地写，收尾时改成正式的名字（语义见 [`LocalFs::create`]）
struct UploadRec {
    /// 属于哪个面板（面板撤下时半成品清掉）
    panel: u64,
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    finish: Option<Box<FinishUpload>>,
}

impl Drop for TraySide {
    fn drop(&mut self) {
        // 连接没了（被控端重启了、换了托盘……）：在收的上传别留下半成品
        let uploads: Vec<UploadRec> = self
            .uploads
            .lock()
            .unwrap()
            .drain()
            .map(|(_, rec)| rec)
            .collect();
        for rec in uploads {
            drop(rec.writer);
            if let Some(finish) = rec.finish {
                let _ = finish(false);
            }
        }
    }
}

/// 托盘：一直连着本会话里服务的被控端（断了自动重连），替它浏览、读写、上传文件。一直跑到
/// 进程退出（丢掉返回的句柄不会停，办法和 [`super::clip::start_tray`] 一样）
pub fn start_tray() -> tauri::async_runtime::JoinHandle<()> {
    tauri::async_runtime::spawn(async {
        let name = pipe_name(super::ipc::my_session());
        loop {
            if let Ok(pipe) = super::ipc::open_pipe(&name, true) {
                debug!("handling the file panel for the host");
                let (tx, rx) = mpsc::unbounded_channel();
                let conn = Conn::new(tx);
                let side = Arc::new(TraySide::default());
                let c = conn.clone();
                pump(pipe, conn, rx, "file panel", Msg::reply_to, move |f| {
                    from_agent(&c, &side, f)
                })
                .await;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    })
}

/// 被控端发来的请求。都是请托盘读本机的东西、写本机的文件：以登录的用户的身份做，
/// 磁盘上的事都在 `spawn_blocking` 里（pump 的读写不被占住）
fn from_agent(conn: &Arc<Conn>, side: &Arc<TraySide>, f: Frame) {
    match f.msg {
        Msg::Panel { req, id } => {
            let (conn, side) = (conn.clone(), side.clone());
            tokio::task::spawn_blocking(move || {
                // 可浏览的根是登录用户的（用户目录、盘符）：被控端（SYSTEM）算不出来
                let fs = Arc::new(LocalFs::panel(crate::host::file_panel::roots()));
                let items = fs.items();
                if !items.is_empty() {
                    side.locals.lock().unwrap().insert(id, fs);
                }
                conn.send(Msg::Items { req, items }, Vec::new())
            });
        }
        Msg::List { req, id, path } => {
            let (conn, side) = (conn.clone(), side.clone());
            tokio::task::spawn_blocking(move || {
                let fs = side.locals.lock().unwrap().get(&id).cloned();
                let r = fs.map_or(Err(FileError::Expired), |fs| fs.read_dir(&path));
                let (entries, error) = match r {
                    Ok(e) => (e, None),
                    Err(e) => (Vec::new(), Some(e)),
                };
                conn.send(
                    Msg::Listed {
                        req,
                        entries,
                        error,
                    },
                    Vec::new(),
                );
            });
        }
        Msg::Open {
            req,
            id,
            file,
            path,
            offset,
        } => {
            let (conn, side) = (conn.clone(), side.clone());
            tokio::task::spawn_blocking(move || {
                let fs = side.locals.lock().unwrap().get(&id).cloned();
                let r = fs.map_or(Err(FileError::Expired), |fs| fs.open(&path, offset));
                let (entry, error) = match r {
                    Ok((reader, entry)) => {
                        side.readers
                            .lock()
                            .unwrap()
                            .insert(file, Arc::new(Mutex::new(reader)));
                        (Some(entry), None)
                    }
                    Err(e) => (None, Some(e)),
                };
                conn.send(Msg::Opened { req, entry, error }, Vec::new());
            });
        }
        Msg::Read { req, file, len } => {
            let (conn, side) = (conn.clone(), side.clone());
            tokio::task::spawn_blocking(move || {
                let reader = side.readers.lock().unwrap().get(&file).cloned();
                let Some(reader) = reader else {
                    return conn.send(
                        Msg::Data {
                            req,
                            error: Some(FileError::Expired),
                            eof: true,
                        },
                        Vec::new(),
                    );
                };
                let mut r = reader.lock().unwrap();
                let mut buf = vec![0u8; (len as usize).min(READ_CHUNK)];
                let mut got = 0;
                let mut error = None;
                let mut eof = false;
                while got < buf.len() {
                    match r.read(&mut buf[got..]) {
                        Ok(0) => {
                            eof = true;
                            break;
                        }
                        Ok(n) => got += n,
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                        Err(e) => {
                            error = Some(io_error_kind(&e));
                            break;
                        }
                    }
                }
                buf.truncate(got);
                conn.send(Msg::Data { req, error, eof }, buf)
            });
        }
        Msg::Close { file } => {
            side.readers.lock().unwrap().remove(&file);
        }
        Msg::Drop { id } => {
            side.locals.lock().unwrap().remove(&id);
            // 没传完的上传：半成品清掉（被控端那边停了这一路，收尾的请求不会再来）
            let stuck: Vec<u64> = side
                .uploads
                .lock()
                .unwrap()
                .iter()
                .filter(|(_, rec)| rec.panel == id)
                .map(|(u, _)| *u)
                .collect();
            if stuck.is_empty() {
                return;
            }
            let side = side.clone();
            tokio::task::spawn_blocking(move || {
                for upload in stuck {
                    let Some(rec) = side.uploads.lock().unwrap().remove(&upload) else {
                        continue;
                    };
                    drop(rec.writer);
                    if let Some(finish) = rec.finish {
                        let _ = finish(false);
                    }
                }
            });
        }
        Msg::Create {
            req,
            id,
            upload,
            dir,
            name,
            overwrite,
        } => {
            let (conn, side) = (conn.clone(), side.clone());
            tokio::task::spawn_blocking(move || {
                let fs = side.locals.lock().unwrap().get(&id).cloned();
                let r = fs.map_or(Err(FileError::Expired), |fs| {
                    fs.create(&dir, &name, overwrite)
                });
                match r {
                    Ok(CreatedUpload { writer, finish }) => {
                        side.uploads.lock().unwrap().insert(
                            upload,
                            UploadRec {
                                panel: id,
                                writer: Arc::new(Mutex::new(writer)),
                                finish: Some(finish),
                            },
                        );
                        conn.send(Msg::Created { req, error: None }, Vec::new());
                    }
                    Err(e) => {
                        conn.send(
                            Msg::Created {
                                req,
                                error: Some(e),
                            },
                            Vec::new(),
                        );
                    }
                }
            });
        }
        Msg::Write { req, upload } => {
            let (conn, side) = (conn.clone(), side.clone());
            let data = f.data;
            tokio::task::spawn_blocking(move || {
                let error = match side
                    .uploads
                    .lock()
                    .unwrap()
                    .get(&upload)
                    .map(|r| r.writer.clone())
                {
                    None => Some(FileError::Expired),
                    Some(writer) => {
                        let r = match writer.lock() {
                            Ok(mut w) => w.write_all(&data).err().map(|_| FileError::Io),
                            Err(_) => Some(FileError::Io),
                        };
                        // 先放开引用再确认：被控端马上可能来收尾，Windows 上开着句柄 rename 不了
                        drop(writer);
                        r
                    }
                };
                conn.send(Msg::Written { req, error }, Vec::new());
            });
        }
        Msg::Finish { req, upload, done } => {
            let (conn, side) = (conn.clone(), side.clone());
            tokio::task::spawn_blocking(move || {
                let rec = side.uploads.lock().unwrap().remove(&upload);
                let result = match rec {
                    // 已经收尾过了（重复的请求）：当成功
                    None => Ok(()),
                    Some(rec) => {
                        drop(rec.writer);
                        match rec.finish {
                            Some(finish) => finish(done),
                            None => Ok(()),
                        }
                    }
                };
                let error = result.err();
                conn.send(Msg::Finished { req, error }, Vec::new())
            });
        }
        Msg::Rename {
            req,
            id,
            path,
            name,
        } => {
            let (conn, side) = (conn.clone(), side.clone());
            tokio::task::spawn_blocking(move || {
                let fs = side.locals.lock().unwrap().get(&id).cloned();
                let error = fs
                    .map_or(Err(FileError::Expired), |fs| fs.rename(&path, &name))
                    .err();
                conn.send(Msg::Done { req, error }, Vec::new());
            });
        }
        Msg::Remove { req, id, path } => {
            let (conn, side) = (conn.clone(), side.clone());
            tokio::task::spawn_blocking(move || {
                let fs = side.locals.lock().unwrap().get(&id).cloned();
                let error = fs.map_or(Err(FileError::Expired), |fs| fs.remove(&path)).err();
                conn.send(Msg::Done { req, error }, Vec::new());
            });
        }
        other => debug!(?other, "unexpected file panel pipe message"),
    }
}

fn io_error_kind(e: &std::io::Error) -> FileError {
    if e.kind() == std::io::ErrorKind::PermissionDenied {
        FileError::Denied
    } else {
        FileError::Io
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 临时目录（测试结束时删掉）
    fn temp(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "airhand-panel-{name}-{}-{}",
            std::process::id(),
            rand::random::<u32>()
        ));
        std::fs::create_dir_all(dir.join("d")).unwrap();
        dir
    }

    /// 内存里的一对管道，两端各跑一个 pump（像真的连接那样）：返回被控端那一侧和托盘的状态
    fn pair() -> (Arc<Conn>, Arc<TraySide>) {
        let (host_end, tray_end) = tokio::io::duplex(1 << 20);
        let (htx, hrx) = mpsc::unbounded_channel();
        let host = Conn::new(htx);
        let (ttx, trx) = mpsc::unbounded_channel();
        let tray = Conn::new(ttx);
        let side = Arc::new(TraySide::default());
        let t = tray.clone();
        let s = side.clone();
        tokio::spawn(pump(
            tray_end,
            tray,
            trx,
            "file panel",
            Msg::reply_to,
            move |f| from_agent(&t, &s, f),
        ));
        let h = host.clone();
        tokio::spawn(pump(host_end, h, hrx, "file panel", Msg::reply_to, |_| {}));
        (host, side)
    }

    /// 被控端请托盘浏览、读本机的文件（经过管道）：列目录和读出来的内容和文件一样
    #[tokio::test]
    async fn the_tray_browses_and_reads_for_the_host() {
        let dir = temp("read");
        let data: Vec<u8> = (0..3_000_000u32).map(|i| (i % 253) as u8).collect();
        std::fs::write(dir.join("d").join("big"), &data).unwrap();
        let (host, side) = pair();
        let id = host.id();
        side.locals.lock().unwrap().insert(
            id,
            Arc::new(LocalFs::panel(vec![(dir.join("d"), "root".to_string())])),
        );
        let got = tokio::task::spawn_blocking(move || {
            let fs = PanelFs {
                conn: host,
                id,
                items: Vec::new(),
            };
            let list = fs.read_dir(&["root".to_string()]).unwrap();
            assert_eq!(list[0].name(), "big");
            let (mut r, e) = fs.open(&["root".into(), "big".into()], 10).unwrap();
            assert_eq!(e.size, 3_000_000);
            let mut out = Vec::new();
            r.read_to_end(&mut out).unwrap();
            let _ = std::fs::remove_dir_all(&dir);
            out
        })
        .await
        .unwrap();
        assert!(got == data[10..]);
    }

    /// 被控端请托盘改名、删除本机文件（经过管道）：磁盘上的文件跟着变
    #[tokio::test]
    async fn the_tray_renames_and_removes_for_the_host() {
        let dir = temp("edit");
        std::fs::write(dir.join("d").join("a.txt"), b"hello").unwrap();
        std::fs::write(dir.join("d").join("b.txt"), b"bye").unwrap();
        let (host, side) = pair();
        let id = host.id();
        side.locals.lock().unwrap().insert(
            id,
            Arc::new(LocalFs::panel(vec![(dir.join("d"), "root".to_string())])),
        );
        tokio::task::spawn_blocking(move || {
            let fs = PanelFs {
                conn: host,
                id,
                items: Vec::new(),
            };
            fs.rename(&["root".into(), "a.txt".into()], "c.txt").unwrap();
            assert!(!dir.join("d").join("a.txt").exists());
            assert_eq!(std::fs::read(dir.join("d").join("c.txt")).unwrap(), b"hello");
            fs.remove(&["root".into(), "b.txt".into()]).unwrap();
            assert!(!dir.join("d").join("b.txt").exists());
            // 改不成重名的：同一个目录里已经有 d.txt
            std::fs::write(dir.join("d").join("d.txt"), b"x").unwrap();
            assert_eq!(
                fs.rename(&["root".into(), "c.txt".into()], "d.txt").err(),
                Some(FileError::AlreadyExists)
            );
            let _ = std::fs::remove_dir_all(&dir);
        })
        .await
        .unwrap();
    }

    /// 被控端请托盘代上传（经过管道）：数据进托盘的临时文件、收尾之后才落到目标位置；
    /// 取消的清掉半成品；面板撤下（`PanelFs` 丢掉）时没传完的也清掉
    #[tokio::test]
    async fn the_tray_uploads_for_the_host() {
        let dir = temp("upload");
        let data: Vec<u8> = (0..1_500_000u32).map(|i| (i % 199) as u8).collect();
        let (host, side) = pair();
        let id = host.id();
        side.locals.lock().unwrap().insert(
            id,
            Arc::new(LocalFs::panel(vec![(dir.join("d"), "root".to_string())])),
        );
        let temps_dir = dir.clone();
        let temps = move || {
            std::fs::read_dir(temps_dir.join("d"))
                .unwrap()
                .filter_map(|e| e.ok())
                .filter(|e| {
                    e.file_name()
                        .to_string_lossy()
                        .starts_with(".airhand-upload-")
                })
                .count()
        };
        tokio::task::spawn_blocking(move || {
            let fs = PanelFs {
                conn: host.clone(),
                id,
                items: Vec::new(),
            };
            // 传一个：写完收尾，内容落到目标位置，临时文件没了
            let CreatedUpload { writer, finish } =
                fs.create(&["root".into()], "up.bin", true).unwrap();
            let mut w = writer;
            w.write_all(&data).unwrap();
            drop(w);
            finish(true).unwrap();
            assert_eq!(std::fs::read(dir.join("d").join("up.bin")).unwrap(), data);
            assert_eq!(temps(), 0);
            // 取消一个：目标位置不留东西
            let CreatedUpload { mut writer, finish } =
                fs.create(&["root".into()], "gone.bin", false).unwrap();
            writer.write_all(b"partial").unwrap();
            drop(writer);
            finish(false).unwrap();
            assert!(!dir.join("d").join("gone.bin").exists());
            // 面板撤下：传了一半的、还没收尾的清掉
            let CreatedUpload { mut writer, .. } =
                fs.create(&["root".into()], "half.bin", false).unwrap();
            writer.write_all(b"x").unwrap();
            assert_eq!(temps(), 1);
            drop(fs);
            for _ in 0..50 {
                if temps() == 0 {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            assert!(!dir.join("d").join("half.bin").exists());
            assert_eq!(temps(), 0);
            let _ = std::fs::remove_dir_all(&dir);
        })
        .await
        .unwrap();
    }

    /// 托盘读文件失败的映射：可重试的信号（WouldBlock）不能被塌缩成硬失败。
    /// 这条链路连着被控端 `airhand_link::files::serve` 的 kind 映射和
    /// `airhand_link::files::fetch` 的 RemoteFile::read 重试，改动时先看这里。
    #[test]
    fn tray_read_errors_keep_their_retry_signals() {
        // 没权限、文件不在了：如实映射，不重试
        assert_eq!(
            tray_read_error(FileError::Denied).kind(),
            std::io::ErrorKind::PermissionDenied
        );
        assert_eq!(
            tray_read_error(FileError::NotFound).kind(),
            std::io::ErrorKind::NotFound
        );
        // 托盘重连过（reader 没了）：可重试，被控端会把它变成 Busy
        assert_eq!(
            tray_read_error(FileError::Expired).kind(),
            std::io::ErrorKind::WouldBlock
        );
        assert_eq!(
            tray_read_error(FileError::Closed).kind(),
            std::io::ErrorKind::WouldBlock
        );
        // 其余（含对方版本新增的 Unknown）：普通 io 错误，消息里带上原因的名字
        assert_eq!(tray_read_error(FileError::Io).kind(), std::io::ErrorKind::Other);
        assert_eq!(
            tray_read_error(FileError::Unknown(99)).kind(),
            std::io::ErrorKind::Other
        );
        assert!(tray_read_error(FileError::Io).to_string().contains("io"));
    }
}
