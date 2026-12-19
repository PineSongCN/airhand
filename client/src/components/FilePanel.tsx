// 会话内的文件面板（只有桌面版；协议和被控端那半边见 crates/airhand-link/src/files）：
// 按文件传输 demo 做双栏浏览——左"本机文件"（本机目录，local_list / local_mkdir 命令，
// 见 src-tauri/src/local_browse.rs），右"远程文件"（被控端公告的根），中间一列
// ↑发送 / ↓接收 两个方向按钮，下半是传输任务（表格式任务行：方向/名字/大小/进度/
// 速度/剩余/状态/操作，带汇总头、总进度条、清除已完成、全部重试）。
//
// 浏览：点目录进去、面包屑回去；本机栏能刷新、新建文件夹；文件点一下就是选中/取消
// （多选）。发送：本机勾选的文件逐个 s.startUpload 传过去，目的地是远程栏正在浏览
// 的目录。接收：远程勾选的文件 remoteRead 一块块取、在内存里拼完整（单个最多
// 1 GiB，和 files.ts 的上限一致），经 panel_download_save 写到本机栏正在浏览的目录
// （信封格式，见 src-tauri/src/panel_download.rs）。每个文件一个任务行，可取消、
// 重试、移除；重名时 Rust 端回 "exists"，问用户跳过还是覆盖。
import { invoke } from "@tauri-apps/api/core";
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import type { FileEntry } from "../lib/api";
import { useT } from "../lib/i18n";
import { OS } from "../lib/platform";
import type { RemoteSession } from "../lib/session";
import {
  IconArrowDown,
  IconArrowUp,
  IconClose,
  IconFileKind,
  IconFolder,
  IconFolderPlus,
  IconMonitor,
  IconRefresh,
  IconServer,
  IconTrash,
  fileKind,
  type FileKind,
} from "./Icons";

/** 一次取多少（和 files.ts 的 download 一致） */
const CHUNK = 1 << 20;
/** 单个文件最多这么多字节（panel_download_save 的上限） */
const MAX_BYTES = 1 << 30;

let nextFile = 1;

const key = (path: string[]) => path.join("/");
/** 对方那里一项的名字（path 的最后一段） */
const lastName = (path: string[]) => path[path.length - 1] ?? "";

function fmtSize(n: number): string {
  if (n < 1024) return `${n} B`;
  const units = ["KiB", "MiB", "GiB"];
  let v = n;
  let i = -1;
  do {
    v /= 1024;
    i++;
  } while (v >= 1024 && i < units.length - 1);
  return `${v.toFixed(v >= 100 ? 0 : 1)} ${units[i]}`;
}

/** 还剩多久（mm:ss 或 h:mm:ss；算不出来给 "—"） */
function fmtEta(seconds: number): string {
  if (!Number.isFinite(seconds) || seconds <= 0) return "—";
  const s = Math.ceil(seconds);
  const pad = (n: number) => String(n).padStart(2, "0");
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  return h > 0 ? `${h}:${pad(m)}:${pad(s % 60)}` : `${pad(m)}:${pad(s % 60)}`;
}

/** 修改时间（Unix 毫秒）→ "2026-12-18 14:22"（demo 的 fsub 格式） */
function fmtMtime(ms: number | null): string {
  if (ms == null) return "—";
  const d = new Date(ms);
  const p = (n: number) => String(n).padStart(2, "0");
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}`;
}

/** 下载写盘的信封：[u32 LE 路径长度][路径 UTF-8][u8 标志][内容]（见 src-tauri/src/panel_download.rs） */
function envelope(target: string, parts: Uint8Array[], overwrite: boolean): Uint8Array {
  const name = new TextEncoder().encode(target);
  const size = parts.reduce((n, p) => n + p.length, 0);
  const out = new Uint8Array(5 + name.length + size);
  new DataView(out.buffer).setUint32(0, name.length, true);
  out.set(name, 4);
  out[4 + name.length] = overwrite ? 1 : 0;
  let pos = 5 + name.length;
  for (const p of parts) {
    out.set(p, pos);
    pos += p.length;
  }
  return out;
}

/** 本机目录里的一项（local_list 命令的回答，见 src-tauri/src/local_browse.rs） */
interface LocalEntry {
  name: string;
  kind: "dir" | "file" | "link";
  size: number | null;
  /** 修改时间（Unix 毫秒） */
  mtime: number | null;
  /** 绝对路径 */
  path: string;
}

/** 本机栏的面包屑一节 */
interface Crumb {
  name: string;
  path: string;
}

/** 任务行的状态（上传、下载合起来的看法；上传的 "uploading" 在这里是 "running"） */
type TaskState = "queued" | "running" | "done" | "failed" | "cancelled";

/** 一个下载任务（编号是本地排的；上传任务在 s.uploads 里，见 lib/session.ts） */
interface DlTask {
  id: number;
  name: string;
  /** 对方那项的完整路径（第一段是根名）、大小、修改时间 */
  entry: FileEntry;
  /** 存到本机哪儿 */
  target: string;
  state: TaskState;
  sent: number;
  /** 失败的原因（本地化过的，chip 的提示用） */
  error: string | null;
  /** 当前速度（字节/秒，平滑过的） */
  speed: number;
  /** 什么时候起的（performance.now()，任务列表排序用） */
  startedAt: number;
}

/** 任务面板里渲染的一行（上传、下载统一成这个） */
interface Row {
  id: string;
  dir: "up" | "down";
  name: string;
  size: number;
  sent: number;
  state: TaskState;
  speed: number;
  errorText: string | null;
  startedAt: number;
}

export default function FilePanel({ s }: { s: RemoteSession }) {
  const t = useT();
  const panel = s.filePanel;
  const dialog = useRef<HTMLDialogElement>(null);
  useLayoutEffect(() => {
    if (!dialog.current?.open) dialog.current?.showModal();
  }, []);

  // 远程栏浏览状态：现在在哪儿（null 是根列表）、当前目录的项、勾选的文件（"整条路径"做键）
  const [here, setHere] = useState<string[] | null>(null);
  const [items, setItems] = useState<FileEntry[]>(panel?.roots ?? []);
  const [loading, setLoading] = useState(false);
  const [loadFailed, setLoadFailed] = useState(false);
  const [remoteSelected, setRemoteSelected] = useState<ReadonlySet<string>>(new Set());
  /** 列出来过的项（下载时要大小、修改时间，remoteRead 要完整路径）：键同上，值的 path 是完整路径 */
  const entries = useRef(new Map<string, FileEntry>());
  /** 点进一个目录时排个号：快速切换时只认最后一次的回答 */
  const navSeq = useRef(0);

  // 本机栏浏览状态：面包屑（空数组是"此电脑"）、当前目录的项、勾选的文件（绝对路径做键）
  const [localCrumb, setLocalCrumb] = useState<Crumb[]>([]);
  const [localItems, setLocalItems] = useState<LocalEntry[]>([]);
  const [localLoading, setLocalLoading] = useState(false);
  const [localLoadFailed, setLocalLoadFailed] = useState(false);
  const [localSelected, setLocalSelected] = useState<ReadonlySet<string>>(new Set());
  const localNavSeq = useRef(0);
  /** 新建文件夹：输入条开没开、名字 */
  const [mkdir, setMkdir] = useState(false);
  const [mkdirName, setMkdirName] = useState("");

  // 任务面板：下载任务（本地的）、下载队列的忙闲、出错、重名询问
  const [dlTasks, setDlTasks] = useState<DlTask[]>([]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [conflict, setConflict] = useState<{ name: string; resolve: (overwrite: boolean) => void } | null>(null);
  /** 上传任务编号 → 本机文件（重试、重名覆盖重试用） */
  const origins = useRef(new Map<number, { dir: string[]; path: string; name: string }>());
  const asked = useRef(new Set<number>());
  const dlSeq = useRef(1);
  /** 下载任务的取消标记（读一块、写盘之前都看一眼） */
  const cancelFlags = useRef(new Set<number>());
  /** 下载任务的速度计（时间窗）：{ 窗口起点, 窗口起点时的 sent, 累计 sent } */
  const dlMeter = useRef(new Map<number, { t0: number; s0: number; sent: number }>());

  /** 等用户决定重名怎么办；面板关了（组件卸载）时当作跳过，别让任务一直挂着 */
  const pendingConflict = useRef<((overwrite: boolean) => void) | null>(null);
  useEffect(() => () => pendingConflict.current?.(false), []);

  function askOverwrite(name: string): Promise<boolean> {
    return new Promise((resolve) => {
      pendingConflict.current = resolve;
      setConflict({ name, resolve });
    });
  }

  // 对方说重名（alreadyExists）：问一次跳过还是覆盖（同一个任务只问一次）；
  // 覆盖就把失败的那行拿掉、带 overwrite 重起
  useEffect(() => {
    for (const u of s.uploads) {
      if (u.state !== "failed" || u.error !== "alreadyExists" || asked.current.has(u.id)) continue;
      asked.current.add(u.id);
      const o = origins.current.get(u.id);
      void askOverwrite(u.name).then((overwrite) => {
        if (!overwrite || !o) return;
        s.removeUploadTask(u.id);
        void s.startUpload(o.dir, o.path, o.name, true).then((task) => {
          if (task) origins.current.set(task.id, o);
        });
      });
    }
  });

  // ── 本机栏 ──

  /** 列一个本机目录（crumb 空数组是"此电脑"）；快速切换时只认最后一次的回答 */
  async function loadLocalAt(crumb: Crumb[]) {
    const seq = ++localNavSeq.current;
    setLocalItems([]);
    setLocalLoadFailed(false);
    setLocalLoading(true);
    try {
      const list = await invoke<LocalEntry[]>("local_list", {
        path: crumb.length ? crumb[crumb.length - 1].path : null,
      });
      if (seq !== localNavSeq.current) return;
      setLocalItems(list);
    } catch {
      if (seq === localNavSeq.current) setLocalLoadFailed(true);
    } finally {
      if (seq === localNavSeq.current) setLocalLoading(false);
    }
  }

  function enterLocal(e: LocalEntry) {
    const next = [...localCrumb, { name: e.name, path: e.path }];
    setLocalCrumb(next);
    setLocalSelected(new Set());
    void loadLocalAt(next);
  }

  function goLocalRoot() {
    setLocalCrumb([]);
    setLocalSelected(new Set());
    void loadLocalAt([]);
  }

  function goLocalSeg(i: number) {
    const next = localCrumb.slice(0, i + 1);
    setLocalCrumb(next);
    setLocalSelected(new Set());
    void loadLocalAt(next);
  }

  /** 新建文件夹：建在当前浏览的目录里（"此电脑"根是虚拟的，按钮在那儿是禁用的） */
  async function doMkdir() {
    const name = mkdirName.trim();
    if (!name || localCrumb.length === 0) return;
    try {
      await invoke("local_mkdir", { parent: localCrumb[localCrumb.length - 1].path, name });
      setMkdir(false);
      setMkdirName("");
      void loadLocalAt(localCrumb);
    } catch (e) {
      setError(typeof e === "string" ? e : String(e));
    }
  }

  useEffect(() => {
    void loadLocalAt([]);
  }, []);

  // ── 远程栏 ──

  /** 进入一个目录（null 是回到根列表）；重进同一个目录就是重新列一遍 */
  async function go(path: string[] | null) {
    const seq = ++navSeq.current;
    setHere(path);
    setRemoteSelected(new Set());
    setLoadFailed(false);
    if (path == null) {
      setItems(panel?.roots ?? []);
      setLoading(false);
      return;
    }
    setItems([]);
    setLoading(true);
    try {
      const list = await s.panelList(path);
      if (seq !== navSeq.current) return;
      for (const e of list) {
        const full = [...path, ...e.path];
        entries.current.set(key(full), { ...e, path: full });
      }
      setItems(list);
    } catch {
      if (seq === navSeq.current) setLoadFailed(true);
    } finally {
      if (seq === navSeq.current) setLoading(false);
    }
  }

  // 对方的公告换了（比如重新开了面板）：回到根列表
  useEffect(() => {
    if (panel) void go(null);
  }, [panel]);

  // ── 发送 / 接收（demo 中间那两个方向按钮） ──

  /** 本机栏里勾中的文件（链接和文件夹发不了） */
  const sendFiles = localItems.filter((e) => localSelected.has(e.path) && e.kind === "file");

  /** 发送：本机勾选的文件逐个上传；目的地是远程栏正在浏览的目录 */
  async function runSend() {
    if (sendFiles.length === 0) return;
    const dir = here ?? panel?.roots[0]?.path ?? [];
    setError(null);
    for (const f of sendFiles) {
      const task = await s.startUpload(dir, f.path, f.name, false);
      if (task) origins.current.set(task.id, { dir, path: f.path, name: f.name });
    }
    setLocalSelected(new Set());
  }

  /** 接收的落点：本机栏正在浏览的目录；"此电脑"根是虚拟的，用家目录（~） */
  function localDestDir(): string | null {
    if (localCrumb.length) return localCrumb[localCrumb.length - 1].path;
    return localItems.find((e) => e.name === "~")?.path ?? null;
  }

  function patchDl(id: number, patch: Partial<DlTask>) {
    setDlTasks((cur) => cur.map((tk) => (tk.id === id ? { ...tk, ...patch } : tk)));
  }

  /** 下载进度：累计 sent；每 200 毫秒窗算一次速度（平滑）并刷新任务行，块来得再密也不每块都渲染 */
  function onDlProgress(id: number, n: number) {
    const now = performance.now();
    const m = dlMeter.current.get(id) ?? { t0: now, s0: 0, sent: 0 };
    m.sent += n;
    dlMeter.current.set(id, m);
    if (now - m.t0 < 200) return;
    const speed = ((m.sent - m.s0) * 1000) / (now - m.t0);
    m.t0 = now;
    m.s0 = m.sent;
    const sent = m.sent;
    setDlTasks((cur) =>
      cur.map((tk) =>
        tk.id === id
          ? { ...tk, sent, speed: speed > 0 ? (tk.speed > 0 ? tk.speed * 0.7 + speed * 0.3 : speed) : tk.speed }
          : tk,
      ),
    );
  }

  /** 跑一个下载任务（接收队列、单个重试都走这里） */
  async function runOne(task: DlTask) {
    patchDl(task.id, { state: "running", sent: 0, speed: 0, error: null });
    dlMeter.current.set(task.id, { t0: performance.now(), s0: 0, sent: 0 });
    try {
      const saved = await fetchAndSave(task, (n) => onDlProgress(task.id, n));
      patchDl(task.id, { state: saved ? "done" : "cancelled", sent: saved ? task.entry.size : 0, speed: 0 });
    } catch (e) {
      patchDl(task.id, { state: "failed", error: typeof e === "string" ? e : String(e), speed: 0 });
    } finally {
      cancelFlags.current.delete(task.id);
      dlMeter.current.delete(task.id);
    }
  }

  /** 取一个文件、写盘；重名时问用户。回 true 是存下了（覆盖与否都算），false 是用户取消、跳过了 */
  async function fetchAndSave(task: DlTask, onProgress: (n: number) => void): Promise<boolean> {
    const f = task.entry;
    const file = nextFile++;
    try {
      const parts: Uint8Array[] = [];
      let offset = 0;
      while (offset < f.size) {
        if (cancelFlags.current.has(task.id)) return false;
        const chunk = await s.panelRead(file, f.path, f.size, f.mtime, offset, Math.min(CHUNK, f.size - offset));
        if (chunk.length === 0) throw t("fileError.io");
        parts.push(chunk);
        offset += chunk.length;
        onProgress(chunk.length);
      }
      if (cancelFlags.current.has(task.id)) return false;
      try {
        await invoke("panel_download_save", envelope(task.target, parts, false));
      } catch (e) {
        if (String(e) !== "exists") throw e;
        if (!(await askOverwrite(task.name))) return false;
        await invoke("panel_download_save", envelope(task.target, parts, true));
      }
      return true;
    } finally {
      s.panelCloseFile(file);
    }
  }

  /** 接收：远程勾选的文件逐个下载；落点是本机栏正在浏览的目录（demo 的交互，不再开系统对话框） */
  async function runReceive() {
    if (busy) return;
    const files = [...remoteSelected]
      .map((k) => entries.current.get(k))
      .filter((f): f is FileEntry => f != null && f.kind === "file");
    const destDir = localDestDir();
    if (files.length === 0 || destDir == null) return;
    setError(null);
    const sep = OS === "win" ? "\\" : "/";
    const tasks: DlTask[] = files.map((f) => {
      const name = lastName(f.path);
      const tooLarge = f.size > MAX_BYTES;
      return {
        id: dlSeq.current++,
        name,
        entry: f,
        target: [destDir, name].join(sep),
        state: tooLarge ? ("failed" as TaskState) : ("queued" as TaskState),
        sent: 0,
        error: tooLarge ? t("filePanel.tooLarge") : null,
        speed: 0,
        startedAt: performance.now(),
      };
    });
    setDlTasks((cur) => [...cur, ...tasks]);
    setRemoteSelected(new Set());
    setBusy(true);
    try {
      for (const task of tasks) {
        if (cancelFlags.current.has(task.id)) continue;
        if (task.state === "failed") continue; // 太大：已经是失败行，用户可重试
        await runOne(task);
      }
    } finally {
      setBusy(false);
    }
  }

  /** 取消一个下载任务（排队的马上标掉；传输中的在下一块前停下） */
  function cancelDl(id: number) {
    cancelFlags.current.add(id);
    setDlTasks((cur) => cur.map((tk) => (tk.id === id && tk.state === "queued" ? { ...tk, state: "cancelled" } : tk)));
  }

  /** 重试一个上传：拿掉失败的那行，用原样的本机文件重起（重名了弹窗会再问） */
  async function retryUpload(id: number) {
    const o = origins.current.get(id);
    if (!o) return;
    s.removeUploadTask(id);
    const task = await s.startUpload(o.dir, o.path, o.name, false);
    if (task) origins.current.set(task.id, o);
  }

  // ── 任务行的操作（上传、下载统一分派） ──

  function cancelRow(row: Row) {
    const id = Number(row.id.slice(1));
    if (row.dir === "up") s.cancelUpload(id);
    else cancelDl(id);
  }

  function retryRow(row: Row) {
    const id = Number(row.id.slice(1));
    if (row.dir === "up") {
      void retryUpload(id);
      return;
    }
    const task = dlTasks.find((tk) => tk.id === id);
    if (task) void runOne(task);
  }

  function removeRow(row: Row) {
    const id = Number(row.id.slice(1));
    if (row.dir === "up") {
      const u = s.uploads.find((x) => x.id === id);
      if (u?.state === "uploading") s.cancelUpload(id);
      origins.current.delete(id);
      s.removeUploadTask(id);
    } else {
      cancelDl(id);
      setDlTasks((cur) => cur.filter((tk) => tk.id !== id));
      dlMeter.current.delete(id);
    }
  }

  /** 清除已完成（连同已取消的；都是停了的任务） */
  function clearDone() {
    for (const u of [...s.uploads]) {
      if (u.state === "done" || u.state === "cancelled") {
        origins.current.delete(u.id);
        s.removeUploadTask(u.id);
      }
    }
    setDlTasks((cur) => cur.filter((tk) => tk.state !== "done" && tk.state !== "cancelled"));
  }

  function retryAll() {
    for (const u of [...s.uploads]) if (u.state === "failed") void retryUpload(u.id);
    for (const d of [...dlTasks]) if (d.state === "failed") void runOne(d);
  }

  if (!panel) return null;

  // 任务面板的行：上传、下载合到一起，新的在前（demo 的做法）
  const rows: Row[] = [
    ...s.uploads.map(
      (u): Row => ({
        id: `u${u.id}`,
        dir: "up",
        name: u.name,
        size: u.size,
        sent: u.sent,
        state: u.state === "uploading" ? "running" : u.state,
        speed: u.speed,
        errorText: u.error ? t(`fileError.${u.error}`) : null,
        startedAt: u.startedAt,
      }),
    ),
    ...dlTasks.map(
      (d): Row => ({
        id: `d${d.id}`,
        dir: "down",
        name: d.name,
        size: d.entry.size,
        sent: d.sent,
        state: d.state,
        speed: d.speed,
        errorText: d.error,
        startedAt: d.startedAt,
      }),
    ),
  ].sort((a, b) => b.startedAt - a.startedAt);
  const doneCount = rows.filter((r) => r.state === "done").length;
  const runCount = rows.filter((r) => r.state === "running" || r.state === "queued").length;
  const failCount = rows.filter((r) => r.state === "failed").length;
  const clearCount = rows.filter((r) => r.state === "done" || r.state === "cancelled").length;
  // 总进度：已取消的不算（它们的内容没落地）
  const counted = rows.filter((r) => r.state !== "cancelled");
  const totalSize = counted.reduce((n, r) => n + r.size, 0);
  const doneSize = counted.reduce((n, r) => n + Math.min(r.sent, r.size), 0);
  const totalPct = totalSize > 0 ? Math.min(100, Math.floor((doneSize * 100) / totalSize)) : 0;

  const destDir = localDestDir();

  return (
    <dialog ref={dialog} className="dialog file-panel" aria-labelledby="file-panel-title" onClose={() => s.closeFilePanel()}>
      <header>
        <h1 className="card-title" id="file-panel-title">
          <IconFolder size={18} />{t("session.filePanel")}
        </h1>
        <button className="icon-btn" aria-label={t("session.close")} onClick={() => dialog.current?.close()}>
          <IconClose size={18} />
        </button>
      </header>
      <div className="fp-body">
        <div className="fp-main">
          {/* 本机栏 */}
          <section className="fp-pane" aria-label={t("filePanel.local")}>
            <div className="fp-pane-head">
              <span className="fp-pane-title">
                <IconMonitor size={15} />{t("filePanel.local")}
                <span className="fp-count">{t("filePanel.count", { n: localItems.length })}</span>
              </span>
              <span className="fp-tools">
                <button
                  className="icon-btn"
                  aria-label={t("filePanel.refresh")}
                  title={t("filePanel.refresh")}
                  onClick={() => void loadLocalAt(localCrumb)}
                >
                  <IconRefresh size={15} />
                </button>
                <button
                  className="icon-btn"
                  aria-label={t("filePanel.newFolder")}
                  title={t("filePanel.newFolder")}
                  disabled={localCrumb.length === 0}
                  onClick={() => setMkdir(true)}
                >
                  <IconFolderPlus size={15} />
                </button>
              </span>
            </div>
            <div className="fp-crumbs">
              <button className={`fp-crumb ${localCrumb.length === 0 ? "cur" : ""}`} onClick={goLocalRoot}>
                {t("filePanel.thisPc")}
              </button>
              {localCrumb.map((c, i) => (
                <span key={i} className="fp-crumb-part">
                  <span className="fp-crumb-sep">›</span>
                  <button
                    className={`fp-crumb ${i === localCrumb.length - 1 ? "cur" : ""}`}
                    onClick={() => goLocalSeg(i)}
                  >
                    {c.name}
                  </button>
                </span>
              ))}
            </div>
            {mkdir && (
              <div className="fp-mkdir">
                <IconFolderPlus size={15} />
                <input
                  autoFocus
                  value={mkdirName}
                  placeholder={t("filePanel.folderName")}
                  aria-label={t("filePanel.folderName")}
                  onChange={(e) => setMkdirName(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") void doMkdir();
                    if (e.key === "Escape") { setMkdir(false); setMkdirName(""); }
                  }}
                />
                <button className="primary-btn small" disabled={!mkdirName.trim()} onClick={() => void doMkdir()}>
                  {t("filePanel.newFolder")}
                </button>
                <button
                  className="icon-btn"
                  aria-label={t("filePanel.cancel")}
                  title={t("filePanel.cancel")}
                  onClick={() => { setMkdir(false); setMkdirName(""); }}
                >
                  <IconClose size={14} />
                </button>
              </div>
            )}
            <div className="fp-list">
              {localLoading ? (
                <div className="fp-note">{t("filePanel.loading")}</div>
              ) : localLoadFailed ? (
                <div className="fp-note">
                  {t("filePanel.loadFailed")}{" "}
                  <button className="ghost-btn small" onClick={() => void loadLocalAt(localCrumb)}>
                    {t("filePanel.retry")}
                  </button>
                </div>
              ) : localItems.length === 0 ? (
                <div className="fp-note">{t("filePanel.empty")}</div>
              ) : (
                localItems.map((e) => {
                  if (e.kind === "link") {
                    return (
                      <div key={e.path} className="fp-item link" title={e.path}>
                        <span className="fp-ficon"><IconFileKind kind="other" size={17} /></span>
                        <span className="fp-fmain">
                          <span className="fp-fname">{e.name}</span>
                          <span className="fp-fsub">{e.path}</span>
                        </span>
                      </div>
                    );
                  }
                  if (e.kind === "dir") {
                    return <FileItem key={e.path} name={e.name} kind="dir" onActivate={() => enterLocal(e)} />;
                  }
                  return (
                    <FileItem
                      key={e.path}
                      name={e.name}
                      kind="file"
                      size={e.size}
                      mtime={e.mtime}
                      selected={localSelected.has(e.path)}
                      onActivate={() =>
                        setLocalSelected((cur) => {
                          const next = new Set(cur);
                          if (next.has(e.path)) next.delete(e.path);
                          else next.add(e.path);
                          return next;
                        })
                      }
                    />
                  );
                })
              )}
            </div>
          </section>

          {/* 中间方向按钮 */}
          <div className="fp-mid">
            <button
              className="fp-dir-btn"
              disabled={sendFiles.length === 0}
              title={sendFiles.length > 0 ? t("filePanel.sendHint") : t("filePanel.needPick")}
              onClick={() => void runSend()}
            >
              <IconArrowUp size={20} />
              <span className="fp-dir-lbl">{t("filePanel.send")}</span>
            </button>
            <button
              className="fp-dir-btn dl"
              disabled={remoteSelected.size === 0 || destDir == null}
              title={remoteSelected.size > 0 ? t("filePanel.recvHint") : t("filePanel.needPick")}
              onClick={() => void runReceive()}
            >
              <IconArrowDown size={20} />
              <span className="fp-dir-lbl">{t("filePanel.receive")}</span>
            </button>
          </div>

          {/* 远程栏 */}
          <section className="fp-pane" aria-label={t("filePanel.remote")}>
            <div className="fp-pane-head">
              <span className="fp-pane-title">
                <IconServer size={15} />{t("filePanel.remote")}
                <span className="fp-count">{t("filePanel.count", { n: items.length })}</span>
              </span>
              <span className="fp-tools">
                <button
                  className="icon-btn"
                  aria-label={t("filePanel.refresh")}
                  title={t("filePanel.refresh")}
                  onClick={() => void go(here)}
                >
                  <IconRefresh size={15} />
                </button>
                <button
                  className="icon-btn"
                  aria-label={t("filePanel.newFolder")}
                  title={t("filePanel.remoteMkdirNo")}
                  disabled
                >
                  <IconFolderPlus size={15} />
                </button>
              </span>
            </div>
            <div className="fp-crumbs">
              <button className={`fp-crumb ${here == null ? "cur" : ""}`} onClick={() => void go(null)}>
                {t("filePanel.remote")}
              </button>
              {(here ?? []).map((seg, i) => (
                <span key={i} className="fp-crumb-part">
                  <span className="fp-crumb-sep">›</span>
                  <button
                    className={`fp-crumb ${i === here!.length - 1 ? "cur" : ""}`}
                    onClick={() => void go(here!.slice(0, i + 1))}
                  >
                    {seg}
                  </button>
                </span>
              ))}
            </div>
            <div className="fp-list">
              {loading ? (
                <div className="fp-note">{t("filePanel.loading")}</div>
              ) : loadFailed ? (
                <div className="fp-note">
                  {t("filePanel.loadFailed")}{" "}
                  <button className="ghost-btn small" onClick={() => void go(here)}>{t("filePanel.retry")}</button>
                </div>
              ) : items.length === 0 ? (
                <div className="fp-note">{t("filePanel.empty")}</div>
              ) : (
                items.map((entry) => {
                  const full = here ? [...here, ...entry.path] : entry.path;
                  const k = key(full);
                  const name = lastName(entry.path);
                  entries.current.set(k, { ...entry, path: full });
                  if (entry.kind === "link") {
                    return (
                      <div key={k} className="fp-item link" title={entry.target}>
                        <span className="fp-ficon"><IconFileKind kind="other" size={17} /></span>
                        <span className="fp-fmain">
                          <span className="fp-fname">{name}</span>
                          {entry.target && <span className="fp-fsub">{entry.target}</span>}
                        </span>
                      </div>
                    );
                  }
                  if (entry.kind === "dir") {
                    return <FileItem key={k} name={name} kind="dir" onActivate={() => void go(full)} />;
                  }
                  return (
                    <FileItem
                      key={k}
                      name={name}
                      kind="file"
                      size={entry.size}
                      mtime={entry.mtime}
                      selected={remoteSelected.has(k)}
                      onActivate={() =>
                        setRemoteSelected((cur) => {
                          const next = new Set(cur);
                          if (next.has(k)) next.delete(k);
                          else next.add(k);
                          return next;
                        })
                      }
                    />
                  );
                })
              )}
            </div>
          </section>
        </div>
        {error && <p className="field-error" role="alert">{error}</p>}
        <section className="fp-transfers" aria-label={t("filePanel.transfers")}>
          <div className="fp-task-head">
            <span className="fp-task-head-title">{t("filePanel.transfers")}</span>
            <span className="fp-task-count">{t("filePanel.taskCount", { n: rows.length })}</span>
            <span className="muted small fp-task-sums">
              {t("filePanel.sumDone", { n: doneCount })} · {t("filePanel.sumRunning", { n: runCount })} ·{" "}
              {t("filePanel.sumFailed", { n: failCount })}
            </span>
            <span className="fp-task-sumops">
              <button className="ghost-btn small" disabled={clearCount === 0} onClick={clearDone}>
                {t("filePanel.clearDone")}
              </button>
              <button className="ghost-btn small" disabled={failCount === 0} onClick={retryAll}>
                {t("filePanel.retryAll")}
              </button>
            </span>
          </div>
          {rows.length > 0 && (
            <div className="fp-total">
              <div className="fp-bar"><div style={{ width: `${totalPct}%` }} /></div>
              <span className="muted small">
                {fmtSize(doneSize)} / {fmtSize(totalSize)} · {totalPct}%
              </span>
            </div>
          )}
          <div className="fp-task-list">
            {rows.length === 0 ? (
              <div className="fp-note">{t("filePanel.noTasks")}</div>
            ) : (
              rows.map((r) => (
                <TaskRow
                  key={r.id}
                  row={r}
                  onCancel={() => cancelRow(r)}
                  onRetry={() => retryRow(r)}
                  onRemove={() => removeRow(r)}
                />
              ))
            )}
          </div>
        </section>
      </div>
      {conflict && (
        <div className="fp-conflict" role="alertdialog" aria-label={t("filePanel.existsTitle")}>
          <div className="fp-conflict-card">
            <h2 className="dialog-title">{t("filePanel.existsTitle")}</h2>
            <p className="dialog-body">{t("filePanel.existsBody", { name: conflict.name })}</p>
            <div className="dialog-actions">
              <button className="ghost-btn" autoFocus onClick={() => { conflict.resolve(false); setConflict(null); }}>
                {t("filePanel.skip")}
              </button>
              <button className="primary-btn" onClick={() => { conflict.resolve(true); setConflict(null); }}>
                {t("filePanel.overwrite")}
              </button>
            </div>
          </div>
        </div>
      )}
    </dialog>
  );
}

/** 文件列表里的一项（demo 的 file-item）：类型图标 / 名字 + 副行（文件夹或修改时间）/ 大小；点一下选中（目录是进去） */
function FileItem({
  name,
  kind,
  size,
  mtime,
  selected,
  onActivate,
}: {
  name: string;
  kind: "dir" | "file";
  size?: number | null;
  mtime?: number | null;
  selected?: boolean;
  onActivate: () => void;
}) {
  const t = useT();
  const icon: FileKind = kind === "dir" ? "folder" : fileKind(name);
  return (
    <div
      className={`fp-item${selected ? " selected" : ""}`}
      role="button"
      tabIndex={0}
      title={name}
      onClick={onActivate}
      onKeyDown={(e) => {
        if (e.key === "Enter" || e.key === " ") {
          e.preventDefault();
          onActivate();
        }
      }}
    >
      <span className="fp-ficon"><IconFileKind kind={icon} size={17} /></span>
      <span className="fp-fmain">
        <span className="fp-fname">{name}</span>
        <span className="fp-fsub">{kind === "dir" ? t("filePanel.folder") : fmtMtime(mtime ?? null)}</span>
      </span>
      <span className="fp-fsize">{kind === "dir" || size == null ? "—" : fmtSize(size)}</span>
    </div>
  );
}

/** 任务面板里的一行：方向、名字+方向标签、大小、进度、速度、剩余、状态 chip、操作 */
function TaskRow({ row, onCancel, onRetry, onRemove }: { row: Row; onCancel: () => void; onRetry: () => void; onRemove: () => void }) {
  const t = useT();
  const pct =
    row.size > 0 ? Math.min(100, Math.floor((row.sent * 100) / row.size)) : row.state === "done" ? 100 : 0;
  const eta =
    row.state === "running" && row.speed > 0 && row.size > row.sent ? fmtEta((row.size - row.sent) / row.speed) : "—";
  const chip =
    row.state === "running"
      ? t("filePanel.running")
      : row.state === "queued"
        ? t("filePanel.queued")
        : row.state === "done"
          ? t("filePanel.done")
          : row.state === "cancelled"
            ? t("filePanel.cancelled")
            : t("filePanel.failed");
  return (
    <div className="fp-task-row">
      <span className={`fp-task-dir ${row.dir}`} aria-hidden>
        {row.dir === "up" ? <IconArrowUp size={14} /> : <IconArrowDown size={14} />}
      </span>
      <span className="fp-task-name" title={row.errorText ?? row.name}>
        <span className="fp-task-title">{row.name}</span>
        <span className="fp-task-dirlabel">{row.dir === "up" ? t("filePanel.dirUp") : t("filePanel.dirDown")}</span>
      </span>
      <span className="muted small fp-task-size">{fmtSize(row.size)}</span>
      <span className="fp-task-prog">
        <span className="fp-bar"><span style={{ width: `${pct}%` }} /></span>
        <span className="muted small">{pct}%</span>
      </span>
      <span className="muted small fp-task-speed">
        {row.state === "running" && row.speed > 0 ? `${fmtSize(row.speed)}/s` : "—"}
      </span>
      <span className="muted small fp-task-eta">{eta}</span>
      <span className={`fp-chip st-${row.state}`} title={row.errorText ?? undefined}>{chip}</span>
      <span className="fp-task-btns">
        {(row.state === "running" || row.state === "queued") && (
          <button className="ghost-btn small" aria-label={t("filePanel.cancel")} title={t("filePanel.cancel")} onClick={onCancel}>
            <IconClose size={13} />
          </button>
        )}
        {(row.state === "failed" || row.state === "cancelled") && (
          <button className="ghost-btn small" aria-label={t("filePanel.retry")} title={t("filePanel.retry")} onClick={onRetry}>
            <IconRefresh size={13} />
          </button>
        )}
        <button className="ghost-btn small" aria-label={t("filePanel.remove")} title={t("filePanel.remove")} onClick={onRemove}>
          <IconTrash size={13} />
        </button>
      </span>
    </div>
  );
}