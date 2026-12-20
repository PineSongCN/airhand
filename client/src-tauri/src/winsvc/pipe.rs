//! winsvc 委托管道共用的消息格式（剪贴板文件见 [`super::clip`]、文件面板见 [`super::panel`]）：
//! 每条消息是 `u32 JSON 长度 | u32 数据长度 | JSON | 数据`（数据是文件内容这类大块负载）。
//! 请求带编号（`req`），回答带同一个编号。[`Conn`] 发消息、发请求、等回答（阻塞地等：
//! 在平台线程、`spawn_blocking` 的线程上）；[`pump`] 读写一条管道连接：回答（[`Conn::reply`]
//! 按编号交给在等的）之外的都交给 `handle`。
//!
//! 管道本身的安全设置、创建和核对所有者见 [`super::ipc`]（`create`、`open_pipe`、`my_session`）。

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;
use tracing::debug;

/// 一条消息的 JSON、数据最多这么长
pub(super) const MAX_JSON: usize = 16 << 20;
pub(super) const MAX_DATA: usize = 2 << 20;
/// 一次最多读这么多
pub(super) const READ_CHUNK: usize = 1 << 20;

/// 管道上的一条消息：JSON（`M`）和后面的大块数据
pub(super) struct Frame<M> {
    pub msg: M,
    pub data: Vec<u8>,
}

pub(super) async fn write_frame<M: Serialize, W: AsyncWrite + Unpin>(
    w: &mut W,
    f: &Frame<M>,
) -> Result<()> {
    let json = serde_json::to_vec(&f.msg)?;
    let mut head = [0u8; 8];
    head[..4].copy_from_slice(&(json.len() as u32).to_le_bytes());
    head[4..].copy_from_slice(&(f.data.len() as u32).to_le_bytes());
    w.write_all(&head).await?;
    w.write_all(&json).await?;
    w.write_all(&f.data).await?;
    Ok(())
}

pub(super) async fn read_frame<M: DeserializeOwned, R: AsyncRead + Unpin>(
    r: &mut R,
    what: &str,
) -> Result<Option<Frame<M>>> {
    let mut head = [0u8; 8];
    match r.read_exact(&mut head).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let json_len = u32::from_le_bytes(head[..4].try_into().unwrap()) as usize;
    let data_len = u32::from_le_bytes(head[4..].try_into().unwrap()) as usize;
    if json_len > MAX_JSON || data_len > MAX_DATA {
        bail!("a {what} pipe message is too large");
    }
    let mut json = vec![0u8; json_len];
    r.read_exact(&mut json).await?;
    let mut data = vec![0u8; data_len];
    r.read_exact(&mut data).await?;
    Ok(Some(Frame {
        msg: serde_json::from_slice(&json).with_context(|| format!("bad {what} pipe message"))?,
        data,
    }))
}

/// 一条管道连接：发消息，发请求、等回答。`M` 是这条管道的消息类型
pub(super) struct Conn<M> {
    tx: mpsc::UnboundedSender<Frame<M>>,
    next: AtomicU64,
    replies: Mutex<HashMap<u64, std::sync::mpsc::Sender<Frame<M>>>>,
}

impl<M> Conn<M> {
    pub(super) fn new(tx: mpsc::UnboundedSender<Frame<M>>) -> Arc<Self> {
        Arc::new(Self {
            tx,
            next: AtomicU64::new(1),
            replies: Mutex::default(),
        })
    }

    pub(super) fn id(&self) -> u64 {
        self.next.fetch_add(1, Ordering::Relaxed)
    }

    pub(super) fn send(&self, msg: M, data: Vec<u8>) -> bool {
        self.tx.send(Frame { msg, data }).is_ok()
    }

    /// 发请求 `make(编号)`，等回答（最多 `wait`）。连接断了、等不到是 `None`
    pub(super) fn call(&self, make: impl FnOnce(u64) -> M, wait: Duration) -> Option<Frame<M>> {
        self.call_with(make, Vec::new(), wait)
    }

    /// [`Conn::call`]，带上后面的大块数据
    pub(super) fn call_with(
        &self,
        make: impl FnOnce(u64) -> M,
        data: Vec<u8>,
        wait: Duration,
    ) -> Option<Frame<M>> {
        let req = self.id();
        let (tx, rx) = std::sync::mpsc::channel();
        self.replies.lock().unwrap().insert(req, tx);
        if !self.send(make(req), data) {
            self.replies.lock().unwrap().remove(&req);
            return None;
        }
        let got = rx.recv_timeout(wait).ok();
        self.replies.lock().unwrap().remove(&req);
        got
    }

    /// 一个回答到了：交给在等它的
    pub(super) fn reply(&self, req: u64, f: Frame<M>) {
        if let Some(tx) = self.replies.lock().unwrap().remove(&req) {
            let _ = tx.send(f);
        }
    }

    /// 连接断了：在等的都不用等了
    pub(super) fn close(&self) {
        self.replies.lock().unwrap().clear();
    }
}

/// 读写一条管道：`which` 从收到的消息里提出"回答的是哪个请求"（有编号的回答交给在等的），
/// 其余的交给 `handle`（阻塞地处理，读写本身不被它占住）
pub(super) async fn pump<P, M>(
    pipe: P,
    conn: Arc<Conn<M>>,
    mut rx: mpsc::UnboundedReceiver<Frame<M>>,
    what: &'static str,
    which: impl Fn(&M) -> Option<u64>,
    handle: impl Fn(Frame<M>),
) where
    P: AsyncRead + AsyncWrite + Unpin,
    M: Serialize + DeserializeOwned,
{
    let (mut r, mut w) = tokio::io::split(pipe);
    let writer = async {
        while let Some(f) = rx.recv().await {
            if let Err(e) = write_frame(&mut w, &f).await {
                debug!("{what} pipe write failed: {e:#}");
                break;
            }
        }
    };
    let reader = async {
        loop {
            match read_frame(&mut r, what).await {
                Ok(Some(f)) => match which(&f.msg) {
                    Some(req) => conn.reply(req, f),
                    None => handle(f),
                },
                Ok(None) => break,
                Err(e) => {
                    debug!("{what} pipe read failed: {e:#}");
                    break;
                }
            }
        }
    };
    tokio::select! {
        () = writer => {}
        () = reader => {}
    }
    conn.close();
}
