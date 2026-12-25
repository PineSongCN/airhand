//! 给的一方（见 [`super`]）：公告本机剪贴板里的文件，回答列表，按取的一方给的额度把文件写进文件通道。
//!
//! 一次取用一个任务：打开文件（核对大小、修改时间），挑一条路（直连通着就走直连；只能走中转时，第一次要经中转发
//! 这个公告里的东西之前先算整个公告有多大，超过服务器的上限就回答 [`FileError::TooLarge`]），开一条文件通道上的帧流，
//! 一帧一帧加密写进去。取的一方取消了、读不下去了，就 reset 这条流（[`reset::CANCELLED`] / [`reset::SOURCE`]）。

use std::collections::{HashMap, VecDeque};
use std::io::Read;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use airhand_proto::SessionLane;
use airhand_proto::files::{
    CHUNK, FileEntry, FileError, FileKind, FileMsg, MAX_DEPTH, MAX_OFFER, MAX_SERVING, MAX_TREE,
    PAGE, reset, valid_path,
};
use airhand_proto::framing::PREFIX;
use airhand_proto::handshake::SEAL_OVERHEAD;
use bytes::Bytes;
use quinn::{SendStream, VarInt, WriteError};
use tokio::sync::watch;
use tokio::task::AbortHandle;
use tracing::{debug, warn};

use super::{Inner, Provider, matches_offered_root};
use crate::lanes::open_lane;

/// 最多留着这么多个本端的公告（最新的和之前的：对方可能还在从之前的那个复制）
const KEEP_OFFERS: usize = 2;
/// 一个公告最多记着这么多棵列过的树（分页用）
const KEEP_TREES: usize = 8;
/// 一页列表最多这么多字节（估计的，远小于大块通道的上限）
const PAGE_BYTES: usize = 1 << 20;
/// 写一帧最多等这么久（额度之内还写不进去，就是连接出问题了）
const WRITE_TIMEOUT: Duration = Duration::from_secs(60);

/// 本端给的东西
#[derive(Default)]
pub(super) struct Local {
    next_clip: u32,
    offers: VecDeque<Arc<Offer>>,
    /// 文件面板的公告（见 `airhand_proto::files` 的"文件面板"）：不进 `offers`、不受 [`KEEP_OFFERS`] 淘汰、
    /// 不参与剪贴板的 `pending`（它不放进对方的剪贴板）。同一个会话最多一个
    pub(super) panel: Option<Arc<Offer>>,
    /// 最近一次取用的编号（必须递增，见 `airhand_proto::files`）
    last_fetch: Option<u32>,
    serving: HashMap<u32, Serving>,
}

impl Local {
    /// 按公告编号找（面板公告和剪贴板公告同一个编号空间，面板的先找）
    fn find(&self, clip: u32) -> Option<Arc<Offer>> {
        self.panel
            .as_ref()
            .filter(|o| o.clip == clip)
            .cloned()
            .or_else(|| self.offers.iter().find(|o| o.clip == clip).cloned())
    }
}

/// 本端的一个公告
pub(super) struct Offer {
    clip: u32,
    pub(super) provider: Arc<dyn Provider>,
    pub(super) items: Vec<FileEntry>,
    /// 文件面板的公告（见 [`Local::panel`]）：经中转时按单个文件核对上限，不走整棵树的 [`Offer::within`]
    is_panel: bool,
    /// 整个公告不超过中转的上限（第一次要经中转发时才算，见模块说明）
    relay_ok: OnceLock<bool>,
    /// 列过的树（分页时接着用）
    trees: Mutex<VecDeque<Tree>>,
}

/// 列过的一棵树：路径、是不是整棵树、列表
type Tree = (Vec<String>, bool, Arc<Vec<FileEntry>>);

/// 正在给的一次取用
struct Serving {
    credit: watch::Sender<u64>,
    cancel: watch::Sender<bool>,
    task: AbortHandle,
}

/// 取的一方要取什么（[`FileMsg::Fetch`]）
pub(super) struct Request {
    pub fetch: u32,
    pub clip: u32,
    pub path: Vec<String>,
    pub offset: u64,
    pub size: u64,
    pub mtime: Option<u64>,
    pub until: u64,
}

pub(super) fn offer(inner: &Arc<Inner>, provider: Arc<dyn Provider>, png: bool) -> Option<u32> {
    if inner.is_closed() {
        return None;
    }
    let mut items = provider.items();
    items.truncate(MAX_OFFER);
    // 公告是一条大块通道上的消息：太长的（成千上万个很长的名字）去掉后面的
    let budget = airhand_proto::MAX_BULK_MSG / 2;
    while !items.is_empty() && encoded_len(&items) > budget {
        items.truncate(items.len() * 3 / 4);
    }
    if items.is_empty() {
        return None;
    }
    let clip = {
        let mut l = inner.local.lock().unwrap();
        if inner.is_closed() {
            return None;
        }
        l.next_clip = l.next_clip.wrapping_add(1).max(1);
        let clip = l.next_clip;
        l.offers.push_back(Arc::new(Offer {
            clip,
            provider,
            items: items.clone(),
            is_panel: false,
            relay_ok: OnceLock::new(),
            trees: Mutex::default(),
        }));
        while l.offers.len() > KEEP_OFFERS {
            l.offers.pop_front();
        }
        inner.pending.send_replace(Some(clip));
        clip
    };
    debug!(clip, items = items.len(), "offering clipboard files");
    inner.send(FileMsg::Offer {
        clip,
        items,
        png,
        panel: false,
    });
    Some(clip)
}

/// 打开文件面板：把 `provider` 的根（盘符、用户目录）公告给对方（[`FilePanelRequest::Open`] 的回答）。
/// 和剪贴板公告不同：不进 `offers`（不受淘汰）、不动 `pending`（不放进对方的剪贴板）。
/// 面板已经开着时先撤下旧的再公告新的（控制端重新打开面板）。返回公告的编号
pub(super) fn panel_offer(inner: &Arc<Inner>, provider: Arc<dyn Provider>) -> Option<u32> {
    if inner.is_closed() {
        return None;
    }
    let mut items = provider.items();
    items.truncate(MAX_OFFER);
    // 公告是一条大块通道上的消息：太长的去掉后面的（根不会很多，一般到不了这里）
    let budget = airhand_proto::MAX_BULK_MSG / 2;
    while !items.is_empty() && encoded_len(&items) > budget {
        items.truncate(items.len() * 3 / 4);
    }
    if items.is_empty() {
        return None;
    }
    let clip = {
        let mut l = inner.local.lock().unwrap();
        if inner.is_closed() {
            return None;
        }
        l.next_clip = l.next_clip.wrapping_add(1).max(1);
        let clip = l.next_clip;
        l.panel = Some(Arc::new(Offer {
            clip,
            provider,
            items: items.clone(),
            is_panel: true,
            relay_ok: OnceLock::new(),
            trees: Mutex::default(),
        }));
        clip
    };
    debug!(clip, items = items.len(), "offering the file panel");
    inner.send(FileMsg::Offer {
        clip,
        items,
        png: false,
        panel: true,
    });
    Some(clip)
}

/// 关闭文件面板：撤下面板公告（正在给完的取用不受影响：[`serve_one`] 拿着公告的引用）
pub(super) fn close_panel(inner: &Arc<Inner>) {
    inner.local.lock().unwrap().panel = None;
}

fn encoded_len(items: &[FileEntry]) -> usize {
    items
        .iter()
        .map(|i| 24 + i.path.iter().map(String::len).sum::<usize>())
        .sum()
}

pub(super) fn withdraw(inner: &Arc<Inner>) {
    inner.pending.send_replace(None);
}

/// 在仍保留的公告里找允许这次列目录或读文件的顶层项。
fn find(
    inner: &Inner,
    clip: u32,
    path: &[String],
    kind: FileKind,
) -> Result<Arc<Offer>, FileError> {
    if !valid_path(path) {
        return Err(FileError::Invalid);
    }
    let l = inner.local.lock().unwrap();
    let offer = l.find(clip).ok_or(FileError::Expired)?;
    if !offer
        .items
        .iter()
        .any(|i| matches_offered_root(i, path, kind))
    {
        return Err(FileError::NotFound);
    }
    Ok(offer.clone())
}

/// 重命名、删除（见模块说明的"文件面板"）只认面板公告：剪贴板的公告是用户复制出来的快照，
/// 删它等于删对方剪贴板里的东西，不做。最上层那一项文件、目录都行；子路径要求最上层是目录
fn find_op(inner: &Inner, clip: u32, path: &[String]) -> Result<Arc<Offer>, FileError> {
    if !valid_path(path) {
        return Err(FileError::Invalid);
    }
    let l = inner.local.lock().unwrap();
    let offer = l
        .panel
        .as_ref()
        .filter(|o| o.clip == clip)
        .cloned()
        .ok_or(FileError::Expired)?;
    if !offer
        .items
        .iter()
        .any(|i| {
            i.path.len() == 1
                && i.path[0] == path[0]
                && (path.len() == 1 || i.kind == FileKind::Dir)
        })
    {
        return Err(FileError::NotFound);
    }
    Ok(offer)
}

/// 重命名、删除的共同部分：请 [`Provider`] 做（阻塞的，挪进 `spawn_blocking`），做完回答 [`FileMsg::Done`]。
/// 面板撤下了（公告没了）就不回答：取的一方的登记跟着会话结束清掉
fn edit(inner: &Arc<Inner>, req: u32, clip: u32, path: Vec<String>, rename: Option<String>) {
    let offer = match find_op(inner, clip, &path) {
        Ok(o) => o,
        Err(e) => return inner.send(FileMsg::Done { req, error: Some(e) }),
    };
    let inner = inner.clone();
    inner.rt.clone().spawn(async move {
        let error = {
            let offer = offer.clone();
            let (path, rename) = (path.clone(), rename.clone());
            tokio::task::spawn_blocking(move || match rename {
                Some(name) => offer.provider.rename(&path, &name),
                None => offer.provider.remove(&path),
            })
            .await
            .unwrap_or(Err(FileError::Io))
            .err()
        };
        if inner.local.lock().unwrap().panel.as_ref().map(|o| o.clip) != Some(clip) {
            return;
        }
        inner.send(FileMsg::Done { req, error });
    });
}

/// 被控端：把面板公告 `clip` 里的 `path` 改名为 `name`（见模块说明的"文件面板"）
pub(super) fn rename(inner: &Arc<Inner>, req: u32, clip: u32, path: Vec<String>, name: String) {
    edit(inner, req, clip, path, Some(name));
}

/// 被控端：删掉面板公告 `clip` 里的 `path`（文件、链接删它自己，目录连里面一起删）
pub(super) fn remove(inner: &Arc<Inner>, req: u32, clip: u32, path: Vec<String>) {
    edit(inner, req, clip, path, None);
}

pub(super) fn list(
    inner: &Arc<Inner>,
    req: u32,
    clip: u32,
    path: Vec<String>,
    recursive: bool,
    cursor: u32,
) {
    let offer = match find(inner, clip, &path, FileKind::Dir) {
        Ok(o) => o,
        Err(e) => return inner.send(listing_error(req, e)),
    };
    let inner = inner.clone();
    inner.rt.clone().spawn(async move {
        let tree = {
            let offer = offer.clone();
            tokio::task::spawn_blocking(move || offer.tree(&path, recursive))
                .await
                .unwrap_or(Err(FileError::Io))
        };
        if inner.local.lock().unwrap().find(clip).is_none() {
            return;
        }
        let msg = match tree {
            Ok(all) => page(req, &all, cursor as usize),
            Err(e) => listing_error(req, e),
        };
        inner.send(msg);
    });
}

fn listing_error(req: u32, error: FileError) -> FileMsg {
    FileMsg::Listing {
        req,
        entries: Vec::new(),
        next: None,
        error: Some(error),
    }
}

/// 从第 `cursor` 项开始的一页（[`PAGE`] 项、大约 [`PAGE_BYTES`] 字节以内）
fn page(req: u32, all: &[FileEntry], cursor: usize) -> FileMsg {
    let rest = all.get(cursor..).unwrap_or_default();
    let mut bytes = 0;
    let n = rest
        .iter()
        .take(PAGE)
        .take_while(|e| {
            bytes += 32
                + e.path.iter().map(|p| p.len() + 2).sum::<usize>()
                + e.target.as_ref().map_or(0, String::len);
            bytes <= PAGE_BYTES
        })
        .count()
        .max(rest.len().min(1));
    let end = cursor + n;
    FileMsg::Listing {
        req,
        entries: rest[..n].to_vec(),
        next: (end < all.len()).then_some(end as u32),
        error: None,
    }
}

impl Offer {
    /// 目录 `path` 下面的一层，或者整棵树（路径相对 `path`），列过的接着用。阻塞的
    fn tree(&self, path: &[String], recursive: bool) -> Result<Arc<Vec<FileEntry>>, FileError> {
        let cached = self
            .trees
            .lock()
            .unwrap()
            .iter()
            .find(|(p, r, _)| p == path && *r == recursive)
            .map(|(_, _, t)| t.clone());
        if let Some(t) = cached {
            return Ok(t);
        }
        let all = if recursive {
            walk(&*self.provider, path, None)?.0
        } else {
            self.provider.read_dir(path)?
        };
        let all = Arc::new(all);
        let mut trees = self.trees.lock().unwrap();
        trees.push_back((path.to_vec(), recursive, all.clone()));
        while trees.len() > KEEP_TREES {
            trees.pop_front();
        }
        Ok(all)
    }

    /// 整个公告不超过 `limit` 字节（超过了就停下，不用走完）。阻塞的
    fn within(&self, limit: u64) -> bool {
        *self.relay_ok.get_or_init(|| {
            let mut total = 0u64;
            for item in &self.items {
                total += item.size;
                if total > limit {
                    return false;
                }
                if item.kind == FileKind::Dir {
                    match walk(&*self.provider, &item.path, Some(limit - total)) {
                        Ok((_, size)) => total += size,
                        Err(_) => return false,
                    }
                    if total > limit {
                        return false;
                    }
                }
            }
            true
        })
    }
}

/// 整棵树（路径相对 `root`，先浅后深，每个目录里按 [`Provider::read_dir`] 的先后）和其中文件的总大小。
/// 链接不跟随。超过 [`MAX_TREE`] 项是 [`FileError::TooMany`]；给了 `budget` 时总大小超过它就停下（返回到那时为止的）。
/// 深到 [`MAX_DEPTH`] 的子目录不往下展开、也不报错——这条是存量口径（剪贴板传输一直这么走），
/// 控制端上传那侧撞到自己的深度封顶是**报错**的，两边不对称：下载一个特别深的文件夹可能悄悄少几项
fn walk(
    provider: &dyn Provider,
    root: &[String],
    budget: Option<u64>,
) -> Result<(Vec<FileEntry>, u64), FileError> {
    let mut out = Vec::new();
    let mut total = 0u64;
    let mut dirs: VecDeque<Vec<String>> = VecDeque::from([Vec::new()]);
    while let Some(rel) = dirs.pop_front() {
        let mut full = root.to_vec();
        full.extend(rel.iter().cloned());
        for e in provider.read_dir(&full)? {
            let mut path = rel.clone();
            path.extend(e.path);
            if e.kind == FileKind::Dir {
                if path.len() + root.len() < MAX_DEPTH {
                    dirs.push_back(path.clone());
                } else {
                    continue;
                }
            }
            total += e.size;
            out.push(FileEntry { path, ..e });
            if out.len() > MAX_TREE {
                return Err(FileError::TooMany);
            }
            if budget.is_some_and(|b| total > b) {
                return Ok((out, total));
            }
        }
    }
    Ok((out, total))
}

pub(super) fn fetch(inner: &Arc<Inner>, req: Request) {
    let fetch = req.fetch;
    let started = (|| {
        {
            let mut l = inner.local.lock().unwrap();
            // 同一把密钥不能加密两份内容：编号必须递增
            if l.last_fetch.is_some_and(|last| fetch <= last) {
                return Err(FileError::Invalid);
            }
            l.last_fetch = Some(fetch);
            if l.serving.len() >= MAX_SERVING {
                return Err(FileError::Busy);
            }
        }
        let offer = find(inner, req.clip, &req.path, FileKind::File)?;
        if req.offset > req.size {
            return Err(FileError::Invalid);
        }
        let (credit, credit_rx) = watch::channel(req.until);
        let (cancel, cancel_rx) = watch::channel(false);
        // 拿着锁开任务、登记：任务结束时才删得掉自己（很快就结束的任务不会留下一个删不掉的登记）
        let mut l = inner.local.lock().unwrap();
        if l.find(req.clip).is_none() {
            return Err(FileError::Expired);
        }
        let task = inner
            .rt
            .spawn(serve_one(inner.clone(), offer, req, credit_rx, cancel_rx));
        l.serving.insert(
            fetch,
            Serving {
                credit,
                cancel,
                task: task.abort_handle(),
            },
        );
        Ok(())
    })();
    if let Err(error) = started {
        debug!(fetch, ?error, "refusing a file fetch");
        inner.send(FileMsg::Failed { fetch, error });
    }
}

/// 正在给的有几个（测试用）
#[cfg(test)]
pub(super) fn serving(inner: &Inner) -> usize {
    inner.local.lock().unwrap().serving.len()
}

pub(super) fn credit(inner: &Inner, fetch: u32, until: u64) {
    if let Some(s) = inner.local.lock().unwrap().serving.get(&fetch) {
        s.credit.send_if_modified(|u| {
            let more = until > *u;
            if more {
                *u = until;
            }
            more
        });
    }
}

pub(super) fn cancel(inner: &Inner, fetch: u32) {
    if let Some(s) = inner.local.lock().unwrap().serving.get(&fetch) {
        s.cancel.send_replace(true);
    }
}

pub(super) fn close(inner: &Inner) {
    let mut l = inner.local.lock().unwrap();
    for (_, s) in l.serving.drain() {
        s.cancel.send_replace(true);
        s.task.abort();
    }
    l.offers.clear();
    l.panel = None;
}

/// 一次取用为什么停下
#[derive(Debug)]
enum Stop {
    /// 取的一方取消了
    Cancelled,
    /// 给不了（原因告诉取的一方）
    Failed(FileError),
    /// 对方（或者中转）叫停了这条流
    Stopped(VarInt),
    /// 连接出了问题
    Broken,
}

impl From<FileError> for Stop {
    fn from(e: FileError) -> Self {
        Stop::Failed(e)
    }
}

/// 一次取用（见模块说明）
async fn serve_one(
    inner: Arc<Inner>,
    offer: Arc<Offer>,
    req: Request,
    mut credit: watch::Receiver<u64>,
    mut cancel: watch::Receiver<bool>,
) {
    let fetch = req.fetch;
    let name = req.path.last().cloned().unwrap_or_default();
    let mut stream: Option<SendStream> = None;
    let r = tokio::select! {
        r = send_file(&inner, &offer, &req, &mut credit, &mut stream) => r,
        _ = cancel.wait_for(|c| *c) => Err(Stop::Cancelled),
    };
    let code = |c: u32| VarInt::from_u32(c);
    match r {
        Ok(()) => debug!(fetch, "a clipboard file was sent"),
        Err(Stop::Cancelled) => {
            if let Some(s) = &mut stream {
                let _ = s.reset(code(reset::CANCELLED));
            }
        }
        Err(Stop::Failed(error)) => {
            warn!(fetch, ?error, "can't send a clipboard file");
            // 原因先发（控制通道优先级高，多半比 reset 先到），取的一方就知道为什么
            inner.send(FileMsg::Failed { fetch, error });
            if let Some(s) = &mut stream {
                let _ = s.reset(code(reset::SOURCE));
            }
            inner.notice(&name, error);
        }
        // 中转说太大了（给的一方算过整个公告，一般到不了这里）
        Err(Stop::Stopped(c)) if c == code(reset::RELAY_LIMIT) => {
            inner.send(FileMsg::Failed {
                fetch,
                error: FileError::TooLarge,
            });
            inner.notice(&name, FileError::TooLarge);
        }
        // 写不下去、连接断了：取的一方收不到任何解释，只会一直干等——原因也要发过去
        Err(Stop::Stopped(_) | Stop::Broken) => {
            warn!(fetch, ?r, "a clipboard file transfer broke");
            inner.send(FileMsg::Failed {
                fetch,
                error: FileError::Closed,
            });
            if let Some(s) = &mut stream {
                let _ = s.reset(code(0));
            }
            inner.notice(&name, FileError::Closed);
        }
    }
    inner.local.lock().unwrap().serving.remove(&fetch);
}

async fn send_file(
    inner: &Arc<Inner>,
    offer: &Arc<Offer>,
    req: &Request,
    credit: &mut watch::Receiver<u64>,
    stream: &mut Option<SendStream>,
) -> Result<(), Stop> {
    let (mut reader, now) = {
        let provider = offer.provider.clone();
        let (path, offset) = (req.path.clone(), req.offset);
        tokio::task::spawn_blocking(move || provider.open(&path, offset))
            .await
            .map_err(|_| Stop::Failed(FileError::Io))??
    };
    if now.kind != FileKind::File {
        return Err(FileError::Invalid.into());
    }
    let mtime_changed = matches!((now.mtime, req.mtime), (Some(a), Some(b)) if a != b);
    if now.size != req.size || mtime_changed {
        return Err(FileError::Changed.into());
    }
    // 直连通着就走直连；只能走中转时不能超过服务器的上限：剪贴板公告算整个公告的总大小，
    // 面板公告是整个盘、算不了也不该算——按单个文件核对（见 airhand_proto::files 的"文件面板"）
    let conn = match inner.paths.direct() {
        Some(direct) => direct,
        None => {
            if let Some(limit) = inner.limit {
                if offer.is_panel {
                    if req.size > limit {
                        return Err(FileError::TooLarge.into());
                    }
                } else {
                    let offer = offer.clone();
                    let ok = tokio::task::spawn_blocking(move || offer.within(limit))
                        .await
                        .unwrap_or(false);
                    if !ok {
                        return Err(FileError::TooLarge.into());
                    }
                }
            }
            inner.paths.relay().clone()
        }
    };
    // 开流失败时 stream 还没建立，落到"断了"的分支连 reset 都没有——取的一方完全无感。
    // 这里直接当成给不了，把原因发过去
    let s = stream.insert(
        open_lane(&conn, inner.session_id, SessionLane::File)
            .await
            .map_err(|e| {
                warn!(
                    fetch = req.fetch,
                    ?e,
                    "can't open a file lane to serve a file"
                );
                Stop::Failed(FileError::Closed)
            })?,
    );
    write(s, Bytes::copy_from_slice(&req.fetch.to_le_bytes())).await?;
    let mut sealer = inner.keys.sealer(req.fetch);
    let mut pos = req.offset;
    while pos < req.size {
        // 取的一方给了额度才发（见 airhand_proto::files 的"额度"）
        let until = *credit
            .wait_for(|u| *u > pos)
            .await
            .map_err(|_| Stop::Broken)?;
        let n = (until - pos).min(CHUNK as u64).min(req.size - pos) as usize;
        let (r, frame) = tokio::task::spawn_blocking(move || {
            let mut frame = Vec::with_capacity(PREFIX + n + SEAL_OVERHEAD);
            frame.resize(PREFIX + n, 0);
            let r = reader.read_exact(&mut frame[PREFIX..]);
            (r.map(|()| reader), frame)
        })
        .await
        .map_err(|_| Stop::Failed(FileError::Io))?;
        reader = r.map_err(|e| {
            Stop::Failed(match e.kind() {
                // 比复制时短了
                std::io::ErrorKind::UnexpectedEof => FileError::Changed,
                std::io::ErrorKind::PermissionDenied => FileError::Denied,
                // 被控端是 Windows 服务时读文件要经托盘（winsvc/panel.rs 的 TrayReader）：
                // 托盘重连过会把 Expired/Closed 映射成 WouldBlock 送过来，
                // 这里必须接住变成 Busy，否则取的一方（files::fetch 的 RemoteFile::read）
                // 的重试就失效了——两处是一根链，改任何一头都要看另一头
                std::io::ErrorKind::WouldBlock => FileError::Busy,
                std::io::ErrorKind::NotFound => FileError::NotFound,
                _ => FileError::Io,
            })
        })?;
        let mut frame = frame;
        sealer
            .seal_frame(&mut frame)
            .map_err(|_| Stop::Failed(FileError::Io))?;
        write(s, Bytes::from(frame)).await?;
        pos += n as u64;
    }
    s.finish().map_err(|_| Stop::Broken)?;
    Ok(())
}

async fn write(s: &mut SendStream, b: Bytes) -> Result<(), Stop> {
    match tokio::time::timeout(WRITE_TIMEOUT, s.write_chunk(b)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(WriteError::Stopped(c))) => Err(Stop::Stopped(c)),
        _ => Err(Stop::Broken),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(path: &[&str], kind: FileKind, size: u64) -> FileEntry {
        FileEntry {
            path: path.iter().map(|s| s.to_string()).collect(),
            kind,
            size,
            mtime: None,
            target: None,
        }
    }

    #[test]
    fn pages_fit_and_continue() {
        let all: Vec<_> = (0..2500)
            .map(|i| entry(&["d", &format!("f{i}")], FileKind::File, 1))
            .collect();
        let FileMsg::Listing { entries, next, .. } = page(1, &all, 0) else {
            panic!()
        };
        assert_eq!((entries.len(), next), (PAGE, Some(PAGE as u32)));
        let FileMsg::Listing { entries, next, .. } = page(1, &all, 2000) else {
            panic!()
        };
        assert_eq!((entries.len(), next), (500, None));
        // 名字很长的：按字节分页，至少一项
        let long: Vec<_> = (0..10)
            .map(|i| entry(&[&"x".repeat(600_000), &i.to_string()], FileKind::File, 1))
            .collect();
        let FileMsg::Listing { entries, next, .. } = page(1, &long, 0) else {
            panic!()
        };
        assert_eq!((entries.len(), next), (1, Some(1)));
        let FileMsg::Listing { entries, next, .. } = page(1, &[], 0) else {
            panic!()
        };
        assert!(entries.is_empty() && next.is_none());
    }
}
