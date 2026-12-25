//! 剪贴板里的文件（协议见 `airhand_proto::files`）：复制时只发清单，粘贴时才传内容。
//!
//! 一个会话一个 [`Files`]，被控端和控制端用的是同一个：两端都既能**给**（本机剪贴板里有文件，[`Files::offer`]）
//! 又能**取**（对方的公告放进本机剪贴板，本机有程序粘贴时 [`RemoteOffer::list`] / [`RemoteOffer::open`]）。
//!
//! * 给的一方：本机的文件由平台的 [`Provider`] 读（桌面是 [`LocalFs`]，Android 是 content URI，网页控制台是浏览器里的
//!   File 对象）。只给公告里的东西；文件夹里的链接不跟随；取用编号必须递增；同时最多给 [`MAX_SERVING`] 个。
//!   直连通着就从直连发，不然经中转，这时一次粘贴（一个公告）的总量不能超过服务器的上限（见 `serve`）；
//! * 取的一方：[`RemoteFile`] 按本机程序读的位置去取（跳着读就换一条流），读走了多少就给多少额度（[`WINDOW`]）。
//!   平台的回调大多是阻塞的（Windows 的 `IStream::Read`、FUSE 的 `read`、Android 的代理文件描述符），所以它也有阻塞的读法
//!   （[`RemoteFile::read_blocking`]）。
//!
//! 公告、列表走大块通道，取用、额度、取消、失败走控制通道（发给对方的消息经 [`Peer`]：被控端是它的 `Outbox`，
//! 控制端是命令队列和大块通道）；文件的内容在文件通道上，每次取用一条帧流（见 `airhand_proto::files`）。
//!
//! 会话结束时调用 [`Files::close`]：给到一半的、取到一半的都停下（之后的读都是 [`FileError::Closed`]）。

mod fetch;
mod image;
mod local;
mod serve;
mod upload;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use airhand_proto::files::{FileEntry, FileError, FileKind, FileMsg, is_upload_id};
use tokio::sync::{mpsc, watch};
use tracing::debug;

use crate::lanes::LaneStreams;
use crate::paths::Paths;
use crate::secure::FileKeys;
use crate::tasks::OwnedTask;

pub use airhand_proto::files::{MAX_FETCHES, MAX_SERVING, WINDOW};
pub use fetch::{RemoteFile, RemoteOffer};
pub use local::LocalFs;
pub use upload::UploadSource;

/// 把文件消息发给对方。被控端经它的 `Outbox`，控制端经命令队列（控制通道）和大块通道
pub trait Peer: Send + Sync + 'static {
    /// 排进发送队列（走哪条通道看 [`FileMsg::lane`]）。排满了、会话结束了是 `false`
    fn send(&self, msg: FileMsg) -> bool;

    /// 会话结束了（[`Files::close`]）：放开发送队列，之后不再发
    fn close(&self) {}
}

/// 为上传建的文件（[`Provider::create`] 的回答）：写端，和怎么收尾
pub struct CreatedUpload {
    /// 写端：调用的一方把内容写进来。写完要先丢掉它（Windows 上开着句柄 rename 不了），再收尾
    pub writer: Box<dyn std::io::Write + Send>,
    /// 收尾：`true` 是传完了（让文件正式生效，比如临时文件改成目标名字），`false` 是取消、
    /// 失败了（清掉半成品，目标位置不留痕迹）。回 `Err`：收尾没成（原因告诉调用的一方）
    pub finish: Box<dyn FnOnce(bool) -> Result<(), FileError> + Send>,
}

/// 给的一方读本机的文件（见模块说明）。方法都是阻塞的：在 `spawn_blocking` 的线程上调用
pub trait Provider: Send + Sync + 'static {
    /// 公告里的那几项（用户选中的，按选中的顺序）：路径只有一段（名称），名称各不相同
    fn items(&self) -> Vec<FileEntry>;

    /// 列出目录 `path`（第一段是公告里的一项）下面的一层：每项的路径只有一段（名称）。链接不跟随，列成链接
    fn read_dir(&self, path: &[String]) -> Result<Vec<FileEntry>, FileError>;

    /// 打开文件 `path`，从 `offset` 开始读：读取端，和它现在的样子（大小、修改时间，和公告、列表里的对一下）
    fn open(
        &self,
        path: &[String],
        offset: u64,
    ) -> Result<(Box<dyn std::io::Read + Send>, FileEntry), FileError>;

    /// 为上传建一个文件（被控端的文件面板，见 `airhand_proto::files` 的"文件面板"）：
    /// `path` 是目标目录（第一段是公告里的一项），`name` 是新文件名，`overwrite` 决定重名时覆不覆盖。
    /// 目标目录还没有的那几段可以建出来（控制端传文件夹时子目录跟着文件一起建），但已经有的
    /// 每一段都必须是真目录、不是链接。
    /// 内容先写在临时文件里，收尾（[`CreatedUpload::finish`]）时才正式生效：取消、失败不留半成品，
    /// 重名要覆盖的原文件在传完之前一直好好的。默认不支持（图片公告之类的给不了可写的目录）
    fn create(
        &self,
        _path: &[String],
        _name: &str,
        _overwrite: bool,
    ) -> Result<CreatedUpload, FileError> {
        Err(FileError::Denied)
    }

    /// 删掉一项（被控端的文件面板，见 `airhand_proto::files` 的"文件面板"）：`path` 第一段是公告里的
    /// 一项；文件、链接删它自己，目录连里面一起删。默认不支持（图片公告之类的没有可删的东西）
    fn remove(&self, _path: &[String]) -> Result<(), FileError> {
        Err(FileError::Denied)
    }

    /// 把一项改名为 `name`（被控端的文件面板，同一个目录里）。默认不支持
    fn rename(&self, _path: &[String], _name: &str) -> Result<(), FileError> {
        Err(FileError::Denied)
    }
}

/// 只有目录公告能授权访问子路径；访问公告项本身时，类型也必须和公告时一致。
fn matches_offered_root(item: &FileEntry, path: &[String], kind: FileKind) -> bool {
    let [name] = item.path.as_slice() else {
        return false;
    };
    let root_kind = if path.len() == 1 { kind } else { FileKind::Dir };
    path.first() == Some(name) && item.kind == root_kind
}

/// 值得告诉用户的事（控制端交给界面显示）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileNotice {
    /// 哪个文件（名称）
    pub name: String,
    pub error: FileError,
}

/// 上传的进展（控制端界面的任务列表，见 [`Files::upload_status`]）
#[derive(Debug, Clone)]
pub struct UploadStatus {
    /// 上传编号（[`Files::upload`] 返回的，取消也用它）
    pub upload: u32,
    /// 文件名
    pub name: String,
    pub outcome: UploadOutcome,
}

/// 上传停在哪一步
#[derive(Debug, Clone)]
pub enum UploadOutcome {
    /// 已经写出这么多（字节）
    Sent(u64),
    Done,
    Failed(FileError),
}

/// 一个会话的剪贴板文件（见模块说明）。复制出来的是同一个
#[derive(Clone)]
pub struct Files(Arc<Inner>);

pub(crate) struct Inner {
    /// 这个进程里的第几个（[`RemoteOffer::key`] 用）
    id: u64,
    session_id: u64,
    paths: Paths,
    keys: FileKeys,
    /// 一次粘贴经中转最多多少（服务器在版本握手里说的；`None` 不限）
    limit: Option<u64>,
    peer: Box<dyn Peer>,
    rt: tokio::runtime::Handle,
    local: Mutex<serve::Local>,
    remote: Mutex<fetch::Remote>,
    /// 正在上传的（编号带最高位标记；见 `upload`）：控制端的在发、被控端的在收
    uploads: Mutex<HashMap<u32, upload::Upload>>,
    /// 本端最新的公告对方还没放好：它的编号（见 [`Files::await_ready`]）
    pending: watch::Sender<Option<u32>>,
    notices: Mutex<Option<mpsc::UnboundedSender<FileNotice>>>,
    /// 上传的进展（控制端的界面；只能取一次，见 [`Files::upload_status`]）
    upload_status: Mutex<Option<mpsc::UnboundedSender<UploadStatus>>>,
    closed: watch::Sender<bool>,
    paused: AtomicBool,
}

impl Files {
    /// 一个会话的剪贴板文件。`files`：对方开过来的文件流（中转、直连上的都在这里）；返回的任务收它们，丢掉时停止。
    /// 在 tokio 的运行时里调用
    pub fn start(
        session_id: u64,
        paths: Paths,
        keys: FileKeys,
        limit: Option<u64>,
        peer: impl Peer,
        files: LaneStreams,
    ) -> (Self, OwnedTask<()>) {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let inner = Arc::new(Inner {
            id: NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            session_id,
            paths,
            keys,
            limit,
            peer: Box::new(peer),
            rt: tokio::runtime::Handle::current(),
            local: Mutex::default(),
            remote: Mutex::default(),
            uploads: Mutex::new(HashMap::new()),
            pending: watch::Sender::new(None),
            notices: Mutex::default(),
            upload_status: Mutex::default(),
            closed: watch::Sender::new(false),
            paused: AtomicBool::new(false),
        });
        let task = OwnedTask(tokio::spawn(fetch::accept(inner.clone(), files)));
        (Self(inner), task)
    }

    /// 值得告诉用户的事（只能取一次；控制端交给界面）
    pub fn notices(&self) -> mpsc::UnboundedReceiver<FileNotice> {
        let (tx, rx) = mpsc::unbounded_channel();
        *self.0.notices.lock().unwrap() = Some(tx);
        rx
    }

    /// 上传的进展（只能取一次；控制端交给界面的任务列表）
    pub fn upload_status(&self) -> mpsc::UnboundedReceiver<UploadStatus> {
        let (tx, rx) = mpsc::unbounded_channel();
        *self.0.upload_status.lock().unwrap() = Some(tx);
        rx
    }

    /// 控制端：不要正在上传的了（编号是 [`Files::upload`] 返回的；不在就不动）
    pub fn cancel_upload(&self, upload: u32) {
        upload::cancel(&self.0, upload);
    }

    /// 被控端：正在上传的都停下（本机用户关掉了"允许文件传输"：权限撤了就不能再写盘，
    /// 临时文件由登记的 Drop 清掉），并把"没权限"告诉控制端
    pub fn cancel_uploads(&self) {
        upload::deny(&self.0);
    }

    /// 本机剪贴板里有了这些文件：公告给对方（之前的公告作废，正在取的照样给完）。返回公告的编号；
    /// 一项都没有时不公告（`None`）
    pub fn offer(&self, provider: Arc<dyn Provider>) -> Option<u32> {
        serve::offer(&self.0, provider, false)
    }

    /// 复制的是图片本身。与普通文件走相同的加密、流控和中转限额，但不用临时文件。
    pub fn offer_image(&self, png: bytes::Bytes) -> Option<u32> {
        let image = image::Png::new(png)?;
        serve::offer(&self.0, Arc::new(image), true)
    }

    /// 本机剪贴板换成了别的（文字、清空了）：之前的公告不再是最新的（正在取的照样给完）
    pub fn withdraw(&self) {
        serve::withdraw(&self.0);
    }

    /// 被控端：打开文件面板——把可浏览的根公告给对方（见 `airhand_proto::files` 的"文件面板"）。
    /// 返回公告的编号（会话结束了是 `None`）；已经开着面板的话取而代之
    pub fn open_panel(&self, provider: Arc<dyn Provider>) -> Option<u32> {
        serve::panel_offer(&self.0, provider)
    }

    /// 被控端：关掉文件面板（之后的上传会被拒绝；正在收的传到完或取消为止）
    pub fn close_panel(&self) {
        serve::close_panel(&self.0);
    }

    /// 被控端：面板开着吗（本机用户关掉了"允许文件传输"时要撤下，见桌面版的 `host::file_panel`）
    pub fn panel_open(&self) -> bool {
        self.0.local.lock().unwrap().panel.is_some()
    }

    /// 控制端：把本机文件上传到对方面板正在浏览的目录（`dir` 的第一段是公告里的一项）。
    /// 返回上传的编号（`None`：没开始——会话结束了不通知；名字、路径不合规矩或者
    /// 超过了中转限额时，原因经通知告诉用户）
    pub fn upload(
        &self,
        source: UploadSource,
        dir: Vec<String>,
        name: String,
        size: u64,
        mtime: Option<u64>,
        overwrite: bool,
    ) -> Option<u32> {
        upload::begin(&self.0, source, dir, name, size, mtime, overwrite)
    }

    /// 本机最新的公告对方还没放好时等它放好（最多 `wait`）。返回 `true`：没有在等的，或者等到了
    pub async fn await_ready(&self, wait: Duration) -> bool {
        let mut rx = self.0.pending.subscribe();
        tokio::time::timeout(wait, rx.wait_for(Option::is_none))
            .await
            .is_ok()
    }

    /// 本机最新的公告对方还没放好
    pub fn awaiting_ready(&self) -> bool {
        self.0.pending.borrow().is_some()
    }

    /// 对方的剪贴板换成了文字：它之前的公告不再是最新的（[`RemoteOffer::is_current`]；正在读的照样读完）
    pub fn remote_cleared(&self) {
        fetch::cleared(&self.0);
    }

    /// 对方发来的文件消息。公告交给平台放进本机剪贴板（返回它）；别的在这里处理掉
    pub fn handle(&self, msg: FileMsg) -> Option<RemoteOffer> {
        if self.0.is_closed() {
            return None;
        }
        match msg {
            FileMsg::Offer {
                clip,
                items,
                png,
                panel,
            } => {
                return Some(fetch::offered(&self.0, clip, items, png, panel));
            }
            FileMsg::Ready { clip } => {
                self.0.pending.send_if_modified(|p| {
                    let done = *p == Some(clip);
                    if done {
                        *p = None;
                    }
                    done
                });
            }
            FileMsg::List {
                req,
                clip,
                path,
                recursive,
                cursor,
            } => serve::list(&self.0, req, clip, path, recursive, cursor),
            FileMsg::Listing {
                req,
                entries,
                next,
                error,
            } => fetch::listing(&self.0, req, entries, next, error),
            FileMsg::Fetch {
                fetch,
                clip,
                path,
                offset,
                size,
                mtime,
                until,
            } => serve::fetch(
                &self.0,
                serve::Request {
                    fetch,
                    clip,
                    path,
                    offset,
                    size,
                    mtime,
                    until,
                },
            ),
            FileMsg::Credit { fetch, until } => serve::credit(&self.0, fetch, until),
            // 编号带最高位标记的是上传（见 airhand_proto::files 的"文件面板"）
            FileMsg::Cancel { fetch } if is_upload_id(fetch) => upload::cancel(&self.0, fetch),
            FileMsg::Cancel { fetch } => serve::cancel(&self.0, fetch),
            FileMsg::Failed { fetch, error } if is_upload_id(fetch) => {
                upload::failed(&self.0, fetch, error)
            }
            FileMsg::Failed { fetch, error } => fetch::failed(&self.0, fetch, error),
            FileMsg::UploadStart {
                upload,
                dir,
                name,
                size,
                // mtime 暂时不用（写完不把修改时间设成对方说的：要按平台调 utime，以后再说）
                mtime: _,
                overwrite,
            } => upload::start(&self.0, upload, dir, name, size, overwrite),
            FileMsg::UploadReady { upload } => upload::ready(&self.0, upload),
            FileMsg::Rename {
                req,
                clip,
                path,
                name,
            } => serve::rename(&self.0, req, clip, path, name),
            FileMsg::Remove { req, clip, path } => serve::remove(&self.0, req, clip, path),
            FileMsg::Done { req, error } => fetch::done(&self.0, req, error),
        }
        None
    }

    /// 仅观看时撤销双向公告、停止已有传输。恢复时沿用编号，不能复用流密钥或复活旧公告。
    pub(crate) fn set_paused(&self, paused: bool) {
        if self.0.paused.swap(paused, Ordering::AcqRel) != paused && paused {
            self.reset();
        }
    }

    pub(crate) fn paused(&self) -> bool {
        self.0.paused.load(Ordering::Acquire)
    }

    fn reset(&self) {
        serve::close(&self.0);
        fetch::close(&self.0);
        upload::close(&self.0);
        self.0.pending.send_replace(None);
    }

    /// 会话结束了：停下给到一半的、取到一半的（见模块说明）
    pub fn close(&self) {
        self.0.closed.send_replace(true);
        self.reset();
        self.0.peer.close();
    }
}

impl Inner {
    /// 发给对方；排满了一会儿再试（最多 10 秒：会话卡住这么久，也就要结束了）
    fn send(self: &Arc<Self>, msg: FileMsg) {
        if self.is_closed() {
            return;
        }
        if self.peer.send(msg.clone()) {
            return;
        }
        let inner = Arc::downgrade(self);
        self.rt.spawn(async move {
            for _ in 0..200 {
                tokio::time::sleep(Duration::from_millis(50)).await;
                let Some(inner) = inner.upgrade() else { return };
                if inner.is_closed() {
                    return;
                }
                if inner.peer.send(msg.clone()) {
                    return;
                }
            }
            debug!("couldn't send a file message: the session's queue stayed full");
        });
    }

    /// 告诉用户（控制端的界面）
    fn notice(&self, name: &str, error: FileError) {
        if let Some(tx) = &*self.notices.lock().unwrap() {
            let _ = tx.send(FileNotice {
                name: name.to_string(),
                error,
            });
        }
    }

    /// 上传的进展（控制端界面的任务列表）
    fn upload_status(&self, upload: u32, name: &str, outcome: UploadOutcome) {
        if let Some(tx) = &*self.upload_status.lock().unwrap() {
            let _ = tx.send(UploadStatus {
                upload,
                name: name.to_string(),
                outcome,
            });
        }
    }

    fn is_closed(&self) -> bool {
        self.paused.load(Ordering::Acquire) || *self.closed.borrow()
    }
}

#[cfg(test)]
mod tests;
