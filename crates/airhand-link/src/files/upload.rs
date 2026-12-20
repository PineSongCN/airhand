//! 文件传输的上传方向（见 `airhand_proto::files` 的"文件面板"）：控制端把本机文件传到被控端。
//!
//! 流程和取用相反：控制端发 [`FileMsg::UploadStart`]（目标目录、文件名、大小、重名时覆不覆盖），
//! 被控端核对面板公告、把文件建好（[`Provider::create`]），回答 [`FileMsg::UploadReady`]；控制端这才在文件
//! 通道上开一条流——开头是明文的上传编号（`u32 LE`，带最高位标记，被控端按这一位路由），之后一帧一帧
//! 的密文（`u32 LE 长度 | 密封单元`，每帧最多 [`CHUNK`] 字节的内容，密钥按上传编号派生）。被控端解密
//! 写盘，核对长度，写完结束这条流。
//!
//! 写的过程中内容在被控端目标目录的临时文件里：写完了才收尾（改成正式的名字）；取消了、失败了
//! 临时文件清掉，目标位置不留半成品，重名要覆盖的原文件在这之前也一直好好的（见 [`CreatedUpload::finish`]）。
//!
//! 上传不用额度（取用有 [`WINDOW`]，因为给的一方主动写、要知道取的一方读走多少）：控制端主动写，
//! 被控端不读时 QUIC 流自身的窗口就是背压。控制端不要了：[`FileMsg::Cancel`]；被控端写不下去
//! （没权限、磁盘满了）：[`FileMsg::Failed`]，流随之 reset。
//!
//! 上传编号带最高位标记（[`UPLOAD_BIT`]），和取用编号（不带）在同一个 `u32` 空间里互不碰撞。
//! 只能走中转时单个文件不能超过服务器的上限（服务器还会按单条流兜底 reset）。

use std::io::{Read, Seek};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use airhand_proto::SessionLane;
use airhand_proto::files::{
    CHUNK, FileError, FileKind, FileMsg, UPLOAD_BIT, is_upload_id, reset, valid_name, valid_path,
};
use airhand_proto::framing::PREFIX;
use airhand_proto::handshake::SEAL_OVERHEAD;
use bytes::Bytes;
use quinn::{RecvStream, SendStream, VarInt, WriteError};
use tokio::sync::watch;
use tokio::task::AbortHandle;
use tracing::debug;

use super::{CreatedUpload, Inner, UploadOutcome, matches_offered_root};
use crate::lanes::open_lane;
use crate::secure::Opener;
use crate::wire::{WireError, read_packet};

/// 写一帧最多等这么久（对方不读、连接卡住）
const WRITE_TIMEOUT: Duration = Duration::from_secs(60);

/// 等被控端的 [`FileMsg::UploadReady`] 最多这么久：旧版本的被控端不认识上传的消息、
/// 会话策略受限时也会静默丢弃——等不到就报超时，别让任务一直停在"上传中"
const READY_TIMEOUT: Duration = Duration::from_secs(10);

/// 上传的内容从哪来（控制端的）
#[derive(Clone)]
pub enum UploadSource {
    /// 本机文件（桌面：用户在文件面板里选的）
    Path(PathBuf),
    /// 已经在内存里的（网页控制台：浏览器里的 File 对象读出来的）
    Bytes(Bytes),
}

/// 开好了准备发送的内容源：本机文件握着一个句柄顺序读（之前每个块重开一次文件，
/// 1 GiB 的文件要开四千多次）
#[derive(Clone)]
enum Source {
    File(Arc<Mutex<std::fs::File>>),
    Bytes(Bytes),
}

impl Source {
    /// 打开内容源。本机文件打不开时把错误带回去（调用方映射成 [`FileError`]）
    fn open(source: UploadSource) -> std::io::Result<Self> {
        match source {
            UploadSource::Path(p) => {
                Ok(Source::File(Arc::new(Mutex::new(std::fs::File::open(p)?))))
            }
            UploadSource::Bytes(b) => Ok(Source::Bytes(b)),
        }
    }

    /// 从 `pos` 起读 `buf.len()` 字节（发送任务是顺序读的）。
    /// 读不满就报错（`UnexpectedEof`）——调用方据此报"文件变了"，绝不能拿零头凑数发出去
    fn read_at(&self, pos: u64, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Source::File(f) => {
                let mut file = f.lock().unwrap();
                file.seek(std::io::SeekFrom::Start(pos))?;
                file.read_exact(buf)?;
                Ok(buf.len())
            }
            Source::Bytes(b) => {
                let start = usize::try_from(pos).unwrap_or(usize::MAX);
                let n = b.len().saturating_sub(start).min(buf.len());
                if n > 0 {
                    buf[..n].copy_from_slice(&b[start..start + n]);
                }
                Ok(n)
            }
        }
    }
}

/// 一次上传。同一个会话里只会是一种：控制端的在发（[`begin`]），被控端的在收（[`start`]）
pub(super) enum Upload {
    /// 控制端：`UploadStart` 发出去了，等 `UploadReady`（`ready` 之后是正在发）
    Outgoing(Outgoing),
    /// 被控端：文件建好了、`UploadReady` 发出去了，等流（[`receive`]）
    Incoming(Incoming),
}

pub(super) struct Outgoing {
    name: String,
    source: UploadSource,
    /// 公告出去的大小（[`begin`] 的 `size`）：发送就按它发，不再重新 stat——
    /// 不然两次 stat 之间文件变了，公告的大小和实发的字节会对不上
    size: u64,
    cancel: watch::Sender<bool>,
    /// `ready` 之后才有（发送任务）
    task: Option<AbortHandle>,
}

pub(super) struct Incoming {
    size: u64,
    writer: Option<Box<dyn std::io::Write + Send>>,
    /// 收尾（[`CreatedUpload::finish`]）：传完了把临时文件改成正式的名字；取消、失败了清掉它
    finish: Option<Box<dyn FnOnce(bool) -> Result<(), FileError> + Send>>,
    opener: Option<Opener>,
    cancel: watch::Sender<bool>,
}

impl Drop for Incoming {
    /// 正常路径上 [`receive`] 会把写端、收尾.take() 走、自己收尾；这里是兜底——登记没了而流
    /// 任务没跑过（会话结束了、流一直没来）：临时文件也清掉，目标目录里不留东西
    fn drop(&mut self) {
        if let Some(finish) = self.finish.take() {
            let _ = finish(false);
        }
    }
}

/// 控制端：开始一次上传（[`super::Files::upload`]）。编号带最高位标记。
/// `None`：会话结束了（不通知）；或者名字、路径不合规矩、只能走中转又超过了上限——
/// 这几种原因经通知告诉用户（[`Inner::notice`]）
pub(super) fn begin(
    inner: &Arc<Inner>,
    source: UploadSource,
    dir: Vec<String>,
    name: String,
    size: u64,
    mtime: Option<u64>,
    overwrite: bool,
) -> Option<u32> {
    if inner.is_closed() {
        return None;
    }
    if !valid_path(&dir) || !valid_name(&name) {
        inner.notice(&name, FileError::Invalid);
        return None;
    }
    // 只能走中转时单个文件不能超过服务器的上限（直连不受限；服务器还会按单条流兜底 reset）
    if let Some(limit) = inner.limit.filter(|_| inner.paths.direct().is_none()) {
        if size > limit {
            inner.notice(&name, FileError::TooLarge);
            return None;
        }
    }
    let upload = {
        let mut r = inner.remote.lock().unwrap();
        r.next_upload = r.next_upload.wrapping_add(1).max(1);
        UPLOAD_BIT | r.next_upload
    };
    inner.uploads.lock().unwrap().insert(
        upload,
        Upload::Outgoing(Outgoing {
            name: name.clone(),
            source,
            size,
            cancel: watch::channel(false).0,
            task: None,
        }),
    );
    debug!(upload, size, "starting an upload");
    // 等 UploadReady 的看门狗（见 READY_TIMEOUT）：对方一直没回答就报超时
    {
        let inner = inner.clone();
        let wd = inner.clone();
        inner.rt.spawn(async move {
            tokio::time::sleep(READY_TIMEOUT).await;
            let waiting = {
                let u = wd.uploads.lock().unwrap();
                match u.get(&upload) {
                    // 任务句柄还没有：[`ready`] 没来过（取消、失败都会把登记拿掉，不会走到这）
                    Some(Upload::Outgoing(o)) => o.task.is_none(),
                    _ => false,
                }
            };
            if waiting {
                debug!(upload, "an upload never got ready");
                failed(&wd, upload, FileError::Timeout);
            }
        });
    }
    inner.send(FileMsg::UploadStart {
        upload,
        dir,
        name,
        size,
        mtime,
        overwrite,
    });
    Some(upload)
}

/// 控制端：对方可以开始了（[`FileMsg::UploadReady`]）——开任务把内容写进流
pub(super) fn ready(inner: &Arc<Inner>, upload: u32) {
    let (name, source, size, cancel_rx) = {
        let u = inner.uploads.lock().unwrap();
        match u.get(&upload) {
            Some(Upload::Outgoing(o)) => (o.name.clone(), o.source.clone(), o.size, o.cancel.subscribe()),
            _ => return,
        }
    };
    let inner = inner.clone();
    let task = inner
        .rt
        .spawn(send(inner.clone(), upload, name, source, size, cancel_rx));
    match inner.uploads.lock().unwrap().get_mut(&upload) {
        // 登记还在：把任务记上（取消时 abort 用）
        Some(Upload::Outgoing(o)) => o.task = Some(task.abort_handle()),
        // 取消正好赶在这之前：任务看到了取消标记，自己会停
        _ => task.abort(),
    }
}

/// 被控端：对方要上传（[`FileMsg::UploadStart`]）。核对面板公告、建好文件，回答 Ready 或者 Failed
pub(super) fn start(
    inner: &Arc<Inner>,
    upload: u32,
    dir: Vec<String>,
    name: String,
    size: u64,
    overwrite: bool,
) {
    if inner.is_closed() || !is_upload_id(upload) {
        return;
    }
    let fail = |error: FileError| {
        debug!(upload, ?error, "refusing an upload");
        inner.send(FileMsg::Failed { fetch: upload, error });
    };
    // 上传只在文件面板开着的时候允许，目标目录必须是面板公告里的目录（见 airhand_proto::files）
    let provider = {
        let l = inner.local.lock().unwrap();
        match &l.panel {
            None => return fail(FileError::Denied),
            Some(offer) => {
                if !valid_path(&dir) || !valid_name(&name) {
                    return fail(FileError::Invalid);
                }
                if !offer
                    .items
                    .iter()
                    .any(|i| matches_offered_root(i, &dir, FileKind::Dir))
                {
                    return fail(FileError::NotFound);
                }
                offer.provider.clone()
            }
        }
    };
    // 先建好文件（重名策略、权限都在这里核对）：建不了就别让对方开始写
    let CreatedUpload { writer, finish } = match provider.create(&dir, &name, overwrite) {
        Ok(c) => c,
        Err(e) => return fail(e),
    };
    inner.uploads.lock().unwrap().insert(
        upload,
        Upload::Incoming(Incoming {
            size,
            writer: Some(writer),
            finish: Some(finish),
            opener: Some(inner.keys.opener_upload(upload)),
            cancel: watch::channel(false).0,
        }),
    );
    debug!(upload, size, "ready for an upload");
    inner.send(FileMsg::UploadReady { upload });
}

/// 一条上传流为什么停下
enum Stop {
    /// 收完了
    Done,
    /// 控制端取消了（不是失败，不用再说一遍）
    Cancelled,
    /// 出错了（原因告诉控制端）
    Failed(FileError),
}

/// 一条上传流：解密、写盘、核对长度（被控端；编号已经由 [`super::fetch::accept`] 读过并路由过来）
pub(super) async fn receive(inner: Arc<Inner>, mut recv: RecvStream, upload: u32) {
    let (mut opener, mut writer, finish, expected, mut cancel_rx) = {
        let mut u = inner.uploads.lock().unwrap();
        match u.get_mut(&upload) {
            Some(Upload::Incoming(i)) => {
                match (i.opener.take(), i.writer.take(), i.finish.take()) {
                    (Some(opener), Some(writer), Some(finish)) => {
                        (opener, writer, finish, i.size, i.cancel.subscribe())
                    }
                    _ => return cleanup_stop(&inner, upload, &mut recv, Stop::Cancelled),
                }
            }
            _ => return cleanup_stop(&inner, upload, &mut recv, Stop::Cancelled),
        }
    };
    let max = SessionLane::File.max_frame_size();
    let mut got = 0u64;
    // 本地磁盘上的写很快（[`Provider::create`] 给的是本机的写端）；将来有慢的写端时挪进阻塞任务
    let outcome = loop {
        tokio::select! {
            _ = cancel_rx.wait_for(|c| *c) => break Stop::Cancelled,
            pkt = read_packet(&mut recv, max) => match pkt {
                Ok(Some(mut frame)) => {
                    if opener.open(&mut frame).is_err() {
                        debug!(upload, "an upload frame failed authentication");
                        break Stop::Failed(FileError::Io);
                    }
                    got += frame.len() as u64;
                    if got > expected {
                        break Stop::Failed(FileError::Io);
                    }
                    if writer.write_all(&frame).is_err() {
                        break Stop::Failed(FileError::Io);
                    }
                }
                Ok(None) if got == expected => break Stop::Done,
                // 截短了
                Ok(None) => break Stop::Failed(FileError::Io),
                Err(WireError::Io(e)) => {
                    let code = e
                        .get_ref()
                        .and_then(|inner| inner.downcast_ref::<quinn::ReadError>())
                        .and_then(|r| match r {
                            quinn::ReadError::Reset(c) => Some(c.into_inner()),
                            _ => None,
                        });
                    break match code {
                        // 服务器：这条流超过了中转的上限
                        Some(c) if c == u64::from(reset::RELAY_LIMIT) => {
                            Stop::Failed(FileError::TooLarge)
                        }
                        // 控制端叫停了这条流
                        Some(c) if c == u64::from(reset::CANCELLED) => Stop::Cancelled,
                        _ => Stop::Failed(FileError::Io),
                    };
                }
                Err(_) => break Stop::Failed(FileError::Io),
            },
        }
    };
    match outcome {
        Stop::Done => {
            // 写完了：先丢掉写端（Windows 上开着句柄 rename 不了），再收尾——临时文件改成正式
            // 的名字。收尾没成（目标位置有了重名的、盘的问题……）当失败说
            drop(writer);
            match finish(true) {
                Ok(()) => {
                    debug!(upload, "an upload was received");
                    inner.uploads.lock().unwrap().remove(&upload);
                }
                Err(error) => {
                    debug!(upload, ?error, "an upload could not be committed");
                    inner.send(FileMsg::Failed {
                        fetch: upload,
                        error,
                    });
                    cleanup_stop(&inner, upload, &mut recv, Stop::Failed(error));
                }
            }
        }
        // 取消了：不是失败，但半成品要清掉，目标位置不留痕迹（要覆盖的原文件也还在）
        Stop::Cancelled => {
            drop(writer);
            let _ = finish(false);
            cleanup_stop(&inner, upload, &mut recv, Stop::Cancelled);
        }
        Stop::Failed(error) => {
            debug!(upload, ?error, "an upload failed");
            drop(writer);
            let _ = finish(false);
            inner.send(FileMsg::Failed {
                fetch: upload,
                error,
            });
            cleanup_stop(&inner, upload, &mut recv, Stop::Failed(error));
        }
    }
}

/// 停下的上传流：清掉登记；不是正常收完的就停掉这条流（让对面知道为什么）
fn cleanup_stop(inner: &Arc<Inner>, upload: u32, recv: &mut RecvStream, outcome: Stop) {
    inner.uploads.lock().unwrap().remove(&upload);
    match outcome {
        Stop::Done => {}
        Stop::Cancelled => {
            let _ = recv.stop(VarInt::from_u32(reset::CANCELLED));
        }
        Stop::Failed(_) => {
            let _ = recv.stop(VarInt::from_u32(reset::SOURCE));
        }
    }
}

/// 发送任务停下来的方式
enum Sent {
    /// 写完了
    Done,
    /// 控制端取消了（停掉这条流，让被控端知道，不算失败）
    Cancelled,
}

/// 控制端：把内容写进流（[`ready`] 开的任务）
async fn send(
    inner: Arc<Inner>,
    upload: u32,
    name: String,
    source: UploadSource,
    size: u64,
    mut cancel: watch::Receiver<bool>,
) {
    // 先打开内容源（本机文件打不开：报原因，流都不用开）
    let source = match Source::open(source) {
        Ok(s) => s,
        Err(e) => {
            inner.uploads.lock().unwrap().remove(&upload);
            let error = match e.kind() {
                std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied => FileError::Denied,
                _ => FileError::Io,
            };
            inner.upload_status(upload, &name, UploadOutcome::Failed(error));
            return;
        }
    };
    let conn = match inner.paths.direct() {
        Some(direct) => direct,
        None => inner.paths.relay().clone(),
    };
    let mut stream = match open_lane(&conn, inner.session_id, SessionLane::File)
        .await
        .ok()
    {
        Some(s) => s,
        None => {
            // 编号已经回了（界面的任务列表在等），失败也经 upload 事件说
            inner.uploads.lock().unwrap().remove(&upload);
            inner.upload_status(upload, &name, UploadOutcome::Failed(FileError::Closed));
            return;
        }
    };
    match write_all(&inner, &mut stream, upload, &name, &source, size, &mut cancel).await {
        Ok(Sent::Done) => {
            debug!(upload, "an upload was sent");
            inner.upload_status(upload, &name, UploadOutcome::Done);
            let _ = stream.finish();
        }
        // 取消了：不是失败，但要说一声（被控端据此停下，不再报错）
        Ok(Sent::Cancelled) => {
            debug!(upload, "an upload was cancelled");
            let _ = stream.reset(VarInt::from_u32(reset::CANCELLED));
        }
        Err(error) => {
            // 登记没了就是有人先说过原因了（[`failed`]：被控端报了撤权限、传不了，
            // 或者看门狗报了超时）：别再报一遍，把原因盖成"连接断了"
            if inner.uploads.lock().unwrap().contains_key(&upload) {
                inner.upload_status(upload, &name, UploadOutcome::Failed(error));
            }
            let _ = stream.reset(VarInt::from_u32(reset::SOURCE));
        }
    }
    inner.uploads.lock().unwrap().remove(&upload);
}

/// 开流写内容：编号、一帧一帧。`size` 是公告出去的大小（[`begin`] 记下的），实发字节以它为准。
/// 出错时原因是给用户的（[`Inner::upload_status`] 由 [`send`] 统一发）
async fn write_all(
    inner: &Arc<Inner>,
    s: &mut SendStream,
    upload: u32,
    name: &str,
    source: &Source,
    size: u64,
    cancel: &mut watch::Receiver<bool>,
) -> Result<Sent, FileError> {
    write(s, upload.to_le_bytes().to_vec()).await?;
    let mut sealer = inner.keys.sealer_upload(upload);
    let total = size;
    let mut pos = 0u64;
    // 进展最多按总量的十分之一报一次（至少 1 MiB）：一帧 256 KiB，每帧都报太密了
    let step = (total / 10).max(1 << 20);
    let mut next = step;
    while pos < total {
        if *cancel.borrow() {
            return Ok(Sent::Cancelled);
        }
        let n = CHUNK.min((total - pos) as usize);
        let source = source.clone();
        let (r, mut frame) = tokio::task::spawn_blocking(move || {
            // 和 [`serve`] 一样：长度恰好是 `PREFIX + 内容`，容量留够密封的开销
            let mut frame = Vec::with_capacity(PREFIX + n + SEAL_OVERHEAD);
            frame.resize(PREFIX + n, 0);
            let r = source.read_at(pos, &mut frame[PREFIX..]);
            (r, frame)
        })
        .await
        .map_err(|_| FileError::Io)?;
        // 文件在上传中途变了（读短了）：马上报，不能让帧里预填的零凑数发出去
        let r = r.map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied => {
                FileError::Denied
            }
            std::io::ErrorKind::UnexpectedEof => FileError::Changed,
            _ => FileError::Io,
        })?;
        if r != n {
            return Err(FileError::Changed);
        }
        sealer.seal_frame(&mut frame).map_err(|_| FileError::Io)?;
        write(s, Bytes::from(frame)).await?;
        pos += n as u64;
        if pos >= next {
            inner.upload_status(upload, name, UploadOutcome::Sent(pos));
            next += step;
        }
    }
    Ok(Sent::Done)
}

async fn write(s: &mut SendStream, b: impl Into<Bytes>) -> Result<(), FileError> {
    match tokio::time::timeout(WRITE_TIMEOUT, s.write_chunk(b.into())).await {
        Ok(Ok(())) => Ok(()),
        // 对方停掉了这条流（reset、不读了）：连接等于是断了
        Ok(Err(WriteError::Stopped(_))) => Err(FileError::Closed),
        // 等太久写不进去：对方不读、连接卡住——和"对方关了"是两回事，分开说
        Err(_) => Err(FileError::Timeout),
        Ok(Err(_)) => Err(FileError::Closed),
    }
}

/// 控制端：不要正在上传的了（[`FileMsg::Cancel`]，编号带最高位标记）
pub(super) fn cancel(inner: &Arc<Inner>, upload: u32) {
    let task = {
        let mut u = inner.uploads.lock().unwrap();
        if matches!(u.get(&upload), Some(Upload::Outgoing(_))) {
            // 发送的：置标记、任务停下，登记也马上拿掉——取消赶在 [`ready`] 之前时
            // 靠它生效（之后来了找不到登记就不会起任务），看门狗也不会再对着
            // "任务还没起来"的登记误报超时
            let taken = match u.get_mut(&upload) {
                Some(Upload::Outgoing(o)) => {
                    o.cancel.send_replace(true);
                    o.task.take()
                }
                _ => None,
            };
            u.remove(&upload);
            taken
        } else {
            // 被控端的：马上把登记拿掉——Drop 清掉临时文件；流还没来的话，来了之后
            // [`receive`] 找不到登记、只把流 reset 掉（之前只置标记，流一直不来时登记
            // 和临时文件要滞留到会话结束）；已经在收的话，Sender 一放 cancel_rx 就
            // 出错，收流任务照样从取消分支停下
            u.remove(&upload);
            None
        }
    };
    // 放开了锁再 abort（任务停下来的路径上还要拿这把锁）
    if let Some(t) = task {
        t.abort();
    }
}

/// 一边说传不了（[`FileMsg::Failed`]，编号带最高位标记）
pub(super) fn failed(inner: &Arc<Inner>, upload: u32, error: FileError) {
    if let Some(Upload::Outgoing(mut o)) = inner.uploads.lock().unwrap().remove(&upload) {
        o.cancel.send_replace(true);
        if let Some(t) = o.task.take() {
            t.abort();
        }
        inner.upload_status(upload, &o.name, UploadOutcome::Failed(error));
    }
}

/// 被控端：本机用户撤了权限（关掉了"允许文件传输"）：正在收的上传都停下，并且把原因
/// 告诉控制端——只 reset 流的话控制端看到的是"连接断了"（[`FileError::Closed`]），
/// 不是"没权限"
pub(super) fn deny(inner: &Arc<Inner>) {
    let incoming: Vec<u32> = inner
        .uploads
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, u)| matches!(u, Upload::Incoming(_)))
        .map(|(id, _)| *id)
        .collect();
    for upload in incoming {
        inner.send(FileMsg::Failed {
            fetch: upload,
            error: FileError::Denied,
        });
    }
    close(inner);
}

/// 会话结束了：正在上传的都停下
pub(super) fn close(inner: &Arc<Inner>) {
    for (_, upload) in inner.uploads.lock().unwrap().drain() {
        match upload {
            Upload::Outgoing(mut o) => {
                o.cancel.send_replace(true);
                if let Some(t) = o.task.take() {
                    t.abort();
                }
            }
            Upload::Incoming(i) => {
                i.cancel.send_replace(true);
            }
        }
    }
}