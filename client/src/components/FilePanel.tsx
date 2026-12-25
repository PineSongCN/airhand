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
//
// 列表里的项悬浮时在右侧给重命名、删除（本机走 local_rename / local_remove 命令，远程
// 走会话的 panelRename / panelRemove；"此电脑"根和远程根列表是虚拟的/公告的根，不给）。
// 任务行的方向标签后面跟着接收方的路径（上传 = 远程目录 + 文件名，下载 = 本机落点）。
//
// 重命名、删除旁边还有一个传输按钮（本机栏朝上=发送、远程栏朝下=接收，和中间那两个方向
// 按钮一个意思）：点下去只传这一行，不用先去中间勾了再点方向按钮。文件夹也传——本机那侧
// 先 local_walk 走一棵树、被控端那侧先 panelListTree 整棵列出来，里面一个文件一个任务行，
// 它所在的子目录跟着一起建（本机落点由 panel_download_save 建，被控端那边由
// airhand-link 的 LocalFs::create 建）。中间那两个按钮还是按勾选型走。
//
// 两栏各自能排序（名称 / 修改时间 / 大小 / 类型，升序降序），规矩在 lib/file-sort.ts：
// 文件夹始终在前，值读不出来的排在最后。默认修改时间降序（DEFAULT_SORT），只记在组件状态里，关掉面板就回到它。
import { invoke } from "@tauri-apps/api/core";
import { memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import type { FileEntry, Problem } from "../lib/api";
import { FILE_ERRORS } from "../lib/files";
import { sortEntries, type SortDir, type SortKey } from "../lib/file-sort";
import { useT, type MsgKey } from "../lib/i18n";
import { problemText } from "../lib/messages";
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
  IconPencil,
  IconRefresh,
  IconServer,
  IconSortAsc,
  IconSortDesc,
  IconTrash,
  fileKind,
  type FileKind,
} from "./Icons";

/** 一次取多少（和 files.ts 的 download 一致） */
const CHUNK = 1 << 20;
/** 单个文件最多这么多字节（panel_download_save 的上限） */
const MAX_BYTES = 1 << 30;

/** 一栏的排序选择（两栏各一份，只本次面板） */
type SortState = { key: SortKey; dir: SortDir };

/** 打开面板时的排序：修改时间降序，新的在前 */
const DEFAULT_SORT: SortState = { key: "mtime", dir: "desc" };

/** 排序方式的下拉选项（标签在 locales 里） */
const SORT_KEYS: { key: SortKey; label: MsgKey }[] = [
  { key: "name", label: "filePanel.sort.name" },
  { key: "mtime", label: "filePanel.sort.mtime" },
  { key: "size", label: "filePanel.sort.size" },
  { key: "type", label: "filePanel.sort.type" },
];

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

/** 本机目录树里的一项（local_walk 命令的回答，见 src-tauri/src/local_browse.rs）：传文件夹时先走一棵树 */
interface WalkEntry {
  name: string;
  size: number;
  /** 绝对路径 */
  path: string;
  /** 相对走的那棵根的子目录几段（根下面直接的文件是空的）；被控端按这几段把目录建出来 */
  rel: string[];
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

/** 排进下载队列的一项：对方那项的完整路径（第一段是根名）+ 它相对落点还要建的子目录几段。
 * 不叫 `Pick`：TS 内置的同名工具类型会被这个文件遮掉 */
interface RecvPick {
  entry: FileEntry;
  rel: string[];
}

/** 任务面板里渲染的一行（上传、下载统一成这个） */
interface Row {
  id: string;
  dir: "up" | "down";
  name: string;
  /** 接收方的路径：上传是远程目录 + 文件名，下载是本机落点（方向标签后面显示） */
  dest: string;
  size: number;
  sent: number;
  state: TaskState;
  speed: number;
  errorText: string | null;
  startedAt: number;
}

/** 任务行的操作只认这两样：编号（`u`/`d` 前缀 + 序号）和方向。行内按钮手里就这些，不用整行 */
type RowRef = { id: string; dir: "up" | "down" };

/** 悬浮"重命名 / 删除"对着的那一项：本机是父目录的绝对路径 + 名字，远程是完整路径（最后一段就是名字） */
type EditTarget =
  | { where: "local"; dir: string; name: string }
  | { where: "remote"; full: string[]; name: string };

export default function FilePanel({ s, embedded = false }: { s: RemoteSession; embedded?: boolean }) {
  const t = useT();
  const panel = s.filePanel;
  const dialog = useRef<HTMLDialogElement>(null);
  useLayoutEffect(() => {
    // 嵌在会话视图里（文件传输模式）：不模态，工具栏还要能用
    if (embedded) {
      // 非模态的 dialog 不抢焦点：把焦点放进去，Esc 才有落点（见下面的 onKeyDown）
      dialog.current?.focus();
      return;
    }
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
  /** 这一栏的排序 */
  const [remoteSort, setRemoteSort] = useState<SortState>(DEFAULT_SORT);

  // 本机栏浏览状态：面包屑（空数组是"此电脑"）、当前目录的项、勾选的文件（绝对路径做键）
  const [localCrumb, setLocalCrumb] = useState<Crumb[]>([]);
  const [localItems, setLocalItems] = useState<LocalEntry[]>([]);
  const [localLoading, setLocalLoading] = useState(false);
  const [localLoadFailed, setLocalLoadFailed] = useState(false);
  const [localSelected, setLocalSelected] = useState<ReadonlySet<string>>(new Set());
  const localNavSeq = useRef(0);
  /** 这一栏的排序 */
  const [localSort, setLocalSort] = useState<SortState>(DEFAULT_SORT);
  /** 新建文件夹：输入条开没开、名字 */
  const [mkdir, setMkdir] = useState(false);
  const [mkdirName, setMkdirName] = useState("");
  /** 悬浮"重命名"：对着哪一项、输入框里的新名字、失败的原因 */
  const [renaming, setRenaming] = useState<(EditTarget & { input: string; error: string | null }) | null>(null);
  /** 悬浮"删除"的确认：对着哪一项 */
  const [deleting, setDeleting] = useState<EditTarget | null>(null);

  // 任务面板：下载任务（本地的）、下载队列的忙闲、出错、重名询问
  const [dlTasks, setDlTasks] = useState<DlTask[]>([]);
  /** 下载任务到现在都有哪些（卸载清理要读；渲染期赋值，entries 的既有风格） */
  const dlTasksRef = useRef<DlTask[]>([]);
  dlTasksRef.current = dlTasks;
  const [busy, setBusy] = useState(false);
  /** 发送中（双击方向按钮不会把同一批文件传两遍） */
  const [sending, setSending] = useState(false);
  const [error, setError] = useState<string | null>(null);
  /** 提示行（不是错）：传一整个文件夹之前先报一句这一趟要传多少。和 error 分开走，
   * 别拿 `role="alert"` 把一句好消息念成警报 */
  const [note, setNote] = useState<string | null>(null);
  const [conflict, setConflict] = useState<{ path: string; resolve: (overwrite: boolean) => void } | null>(null);
  /** 上传任务编号 → 本机文件（重试、重名覆盖重试用） */
  const origins = useRef(new Map<number, { dir: string[]; path: string; name: string }>());
  const asked = useRef(new Set<number>());
  const dlSeq = useRef(1);
  /** 下载任务的取消标记（读一块、写盘之前都看一眼） */
  const cancelFlags = useRef(new Set<number>());
  /** 下载任务的速度计（时间窗）：{ 窗口起点, 窗口起点时的 sent, 累计 sent } */
  const dlMeter = useRef(new Map<number, { t0: number; s0: number; sent: number }>());

  /** 等用户决定重名怎么办的（下载、上传同时撞上会排成队列，只弹队首）；
   * 面板关了（组件卸载）时都当作跳过，别让任务一直挂着 */
  const pendingConflicts = useRef<{ path: string; resolve: (overwrite: boolean) => void }[]>([]);
  useEffect(
    () => () => {
      for (const c of pendingConflicts.current.splice(0)) c.resolve(false);
      // 在途、排队的下载都停下（循环每轮和写盘前都查标记）：用户关了面板，文件不该再落盘
      for (const d of dlTasksRef.current) cancelFlags.current.add(d.id);
    },
    [],
  );

  /** 重名了问用户跳过还是覆盖。报的是**落点全路径**不是光文件名：文件夹下载时
   * docs/a.txt 和 pics/a.txt 撞在一起，只看名字分不清在问哪一个 */
  function askOverwrite(path: string): Promise<boolean> {
    return new Promise((resolve) => {
      pendingConflicts.current.push({ path, resolve });
      setConflict((cur) => cur ?? pendingConflicts.current[0]);
    });
  }

  /** 用户决定了队首的重名询问：弹出它，队列里还有下一个就接着弹 */
  function resolveConflict(overwrite: boolean) {
    pendingConflicts.current.shift()?.resolve(overwrite);
    setConflict(pendingConflicts.current[0] ?? null);
  }

  // 对方说重名（alreadyExists）：问一次跳过还是覆盖（同一个任务只问一次）；
  // 覆盖就把失败的那行拿掉、带 overwrite 重起
  useEffect(() => {
    for (const u of s.uploads) {
      if (u.state !== "failed" || u.error !== "alreadyExists" || asked.current.has(u.id)) continue;
      asked.current.add(u.id);
      const o = origins.current.get(u.id);
      void askOverwrite(o ? [...o.dir, o.name].join("/") : u.name).then((overwrite) => {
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

  /** 悬浮"重命名"：本机走 local_rename 命令、远程走会话；成了刷新所在栏的列表，败了原因显示在对话框里 */
  async function doRename() {
    if (!renaming) return;
    const newName = renaming.input.trim();
    if (!newName || newName === renaming.name) {
      setRenaming(null);
      return;
    }
    const target = renaming;
    try {
      if (target.where === "local") {
        await invoke("local_rename", { parent: target.dir, name: target.name, new_name: newName });
      } else {
        await s.panelRename(target.full, newName);
      }
      setRenaming(null);
      setError(null);
      if (target.where === "local") void loadLocalAt(localCrumb);
      else void go(here);
    } catch (e) {
      setRenaming((cur) => (cur ? { ...cur, error: describeError(e) } : cur));
    }
  }

  /** 悬浮"删除"：本机走 local_remove 命令、远程走会话；确认框马上收掉，败了原因进提示黄条 */
  async function doDelete() {
    if (!deleting) return;
    const target = deleting;
    setDeleting(null);
    try {
      if (target.where === "local") {
        await invoke("local_remove", { parent: target.dir, name: target.name });
      } else {
        await s.panelRemove(target.full);
      }
      setError(null);
      if (target.where === "local") void loadLocalAt(localCrumb);
      else void go(here);
    } catch (e) {
      setError(describeError(e));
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

  // ── 排序 ──

  /** 两栏显示出来的顺序（规矩见 lib/file-sort.ts）：列表换了或者换了排序方式时重算 */
  const shownLocal = useMemo(
    () => sortEntries(localItems, localSort.key, localSort.dir, (e) => e.name),
    [localItems, localSort],
  );
  const shownRemote = useMemo(
    () => sortEntries(items, remoteSort.key, remoteSort.dir, (e) => lastName(e.path)),
    [items, remoteSort],
  );

  // ── 发送 / 接收（demo 中间那两个方向按钮） ──

  /** 本机栏里勾中的文件（点目录行是进去、勾不上，所以这里只有文件） */
  const sendFiles = localItems.filter((e) => localSelected.has(e.path) && e.kind === "file");

  /** 发送的目的地：远程栏正在浏览的目录（还在根列表就是公告里的第一项） */
  function remoteDestDir(): string[] {
    return here ?? panel?.roots[0]?.path ?? [];
  }

  /** 发送：本机勾选的文件逐个上传；目的地是远程栏正在浏览的目录 */
  async function runSend() {
    if (sending || sendFiles.length === 0) return;
    setSending(true);
    try {
      const dir = remoteDestDir();
      setError(null);
      setNote(null);
      for (const f of sendFiles) {
        const task = await s.startUpload(dir, f.path, f.name, false);
        if (task) origins.current.set(task.id, { dir, path: f.path, name: f.name });
      }
      setLocalSelected(new Set());
    } finally {
      setSending(false);
    }
  }

  /**
   * 行内的"传输"（本机栏）：只传这一行，不看勾中了什么。文件直接传；文件夹先走一棵树
   * （local_walk），里面每个文件一个上传任务，它所在的子目录跟着 `dir` 一起报过去
   * （被控端那边按这几段把目录建出来，见 airhand-link 的 LocalFs::create）。
   * 空文件夹没什么可传、走树失败、有几个没起起来，都写进提示；走成了的总量写进提示行
   */
  async function sendRow(e: LocalEntry) {
    if (sending) return;
    setSending(true);
    setError(null);
    setNote(null);
    try {
      const dir = remoteDestDir();
      if (e.kind === "dir") {
        const tree = await invoke<WalkEntry[]>("local_walk", { path: e.path });
        if (tree.length === 0) {
          setError(t("filePanel.noFiles"));
          return;
        }
        // 走完了才报得出总量：大盘符点下去要转一阵，先让用户知道这一趟要传多少
        const total = tree.reduce((n, f) => n + f.size, 0);
        setNote(t("filePanel.folderTotal", { n: tree.length, size: fmtSize(total) }));
        // 一个起不来不带走整批：被控端是逐个拒的（macOS 上合法、Windows 上非法的名字就是这么
        // 来的），为它停下后面的等于悄悄少传。只有连接没了才真没法治，那就 break；
        // 单个被拒的原因在会话提示里，结尾再报一句有几个没成
        let failed = 0;
        for (const f of tree) {
          if (s.sid === null) break;
          const to = [...dir, ...f.rel];
          const task = await s.startUpload(to, f.path, f.name, false);
          if (!task) {
            failed++;
            continue;
          }
          origins.current.set(task.id, { dir: to, path: f.path, name: f.name });
        }
        if (failed > 0) setError(t("filePanel.someFailed", { n: failed }));
      } else {
        const task = await s.startUpload(dir, e.path, e.name, false);
        if (task) origins.current.set(task.id, { dir, path: e.path, name: e.name });
      }
    } catch (err) {
      setError(describeError(err));
    } finally {
      setSending(false);
    }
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
    // 清掉"排队时取消"留下的标记：不然重试一进来就撞上它，永远直接变回"已取消"
    cancelFlags.current.delete(task.id);
    patchDl(task.id, { state: "running", sent: 0, speed: 0, error: null });
    dlMeter.current.set(task.id, { t0: performance.now(), s0: 0, sent: 0 });
    try {
      const saved = await fetchAndSave(task, (n) => onDlProgress(task.id, n));
      patchDl(task.id, { state: saved ? "done" : "cancelled", sent: saved ? task.entry.size : 0, speed: 0 });
    } catch (e) {
      patchDl(task.id, { state: "failed", error: describeError(e), speed: 0 });
    } finally {
      cancelFlags.current.delete(task.id);
      dlMeter.current.delete(task.id);
    }
  }

  /** 下载失败的原因：FileError 编号串本地化（和上传行一个口径）；写盘那类的英文原话照显 */
  function describeError(e: unknown): string {
    if (typeof e === "string") {
      const code = FILE_ERRORS.find((c) => c === e);
      return code ? t(`fileError.${code}`) : e;
    }
    if (typeof e === "object" && e !== null && "kind" in e) return problemText(e as Problem);
    return String(e);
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
        if (!(await askOverwrite(task.target))) return false;
        await invoke("panel_download_save", envelope(task.target, parts, true));
      }
      return true;
    } finally {
      s.panelCloseFile(file);
    }
  }

  /** 把一批排进下载队列并逐个跑：落点是 `destDir`，后面再接各项自己的 `rel` 那几段子目录。
   * 单个超过上限的（1 GiB，内存里拼不下）直接是失败行，用户可重试。
   * `busy` 不归这里管：调用方一进来就得置上（列树那一趟网络往返期间按钮要消失，连点第二下才进不来） */
  async function queueReceive(picked: RecvPick[], destDir: string) {
    const sep = OS === "win" ? "\\" : "/";
    const tasks: DlTask[] = picked.map(({ entry: f, rel }) => {
      const name = lastName(f.path);
      const tooLarge = f.size > MAX_BYTES;
      return {
        id: dlSeq.current++,
        name,
        entry: f,
        target: [destDir, ...rel, name].join(sep),
        state: tooLarge ? ("failed" as TaskState) : ("queued" as TaskState),
        sent: 0,
        error: tooLarge ? t("filePanel.tooLarge") : null,
        speed: 0,
        startedAt: performance.now(),
      };
    });
    setDlTasks((cur) => [...cur, ...tasks]);
    for (const task of tasks) {
      if (cancelFlags.current.has(task.id)) continue;
      if (task.state === "failed") continue; // 太大：已经是失败行，用户可重试
      await runOne(task);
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
    setNote(null);
    setRemoteSelected(new Set());
    setBusy(true);
    try {
      await queueReceive(files.map((entry) => ({ entry, rel: [] })), destDir);
    } finally {
      setBusy(false);
    }
  }

  /**
   * 行内的"传输"（远程栏）：只收这一行，不看勾中了什么。文件直接收；文件夹先把整棵树列出来
   * （panelListTree，回答里的路径相对这一行），里面每个文件一个下载任务，它所在的子目录跟着
   * 落点一起拼。空文件夹、列树失败，都把原因写进提示
   */
  async function recvRow(full: string[], entry: FileEntry) {
    if (busy) return;
    const destDir = localDestDir();
    if (destDir == null) return;
    setError(null);
    setNote(null);
    // busy 一进来就置上，不等排队：列树要一个网络往返，那期间按钮还在的话，
    // 连点第二下会把同一批文件完整排两遍（发送那侧的 sending 本来就是同步置的）
    setBusy(true);
    try {
      let picked: RecvPick[];
      if (entry.kind === "dir") {
        const files = (await s.panelListTree(full)).filter((f) => f.kind === "file");
        if (files.length === 0) {
          setError(t("filePanel.noFiles"));
          return;
        }
        // 树里每一项的 path 是相对这一行的；下载要的是完整路径（第一段是根名），落点要的是相对的那几段
        picked = files.map((f) => ({ entry: { ...f, path: [...full, ...f.path] }, rel: f.path.slice(0, -1) }));
      } else {
        picked = [{ entry: { ...entry, path: full }, rel: [] }];
      }
      await queueReceive(picked, destDir);
    } catch (e) {
      setError(describeError(e));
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
  // 三个都包成 useCallback 的恒定引用：TaskRow 是 memo 的，进度每 200 毫秒刷一次，回调每回
  // 都换引用就等于整列表重渲染。里面因此只读 ref 和会话对象（下载队列走 dlTasksRef），
  // 别在这儿读组件作用域里的 state

  const cancelRow = useCallback((row: RowRef) => {
    const id = Number(row.id.slice(1));
    if (row.dir === "up") s.cancelUpload(id);
    else cancelDl(id);
  }, [s]);

  const retryRow = useCallback((row: RowRef) => {
    const id = Number(row.id.slice(1));
    if (row.dir === "up") {
      void retryUpload(id);
      return;
    }
    const task = dlTasksRef.current.find((tk) => tk.id === id);
    if (task) void runOne(task);
  }, [s]);

  const removeRow = useCallback((row: RowRef) => {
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
  }, [s]);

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
      (u): Row => {
        // 接收方：远程栏发任务时正在浏览的目录 + 文件名（origins 里记着）
        const o = origins.current.get(u.id);
        return {
          id: `u${u.id}`,
          dir: "up",
          name: u.name,
          dest: o ? [...o.dir, o.name].join("/") : "",
          size: u.size,
          sent: u.sent,
          state: u.state === "uploading" ? "running" : u.state,
          speed: u.speed,
          errorText: u.error ? t(`fileError.${u.error}`) : null,
          startedAt: u.startedAt,
        };
      },
    ),
    ...dlTasks.map(
      (d): Row => ({
        id: `d${d.id}`,
        dir: "down",
        name: d.name,
        dest: d.target,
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
  // 悬浮的重命名/删除只给真正浏览着的目录里的项："此电脑"根是虚拟的（和新建文件夹按钮一个口径）
  const localParent = localCrumb.length ? localCrumb[localCrumb.length - 1].path : null;

  return (
    <dialog
      ref={dialog}
      className={`dialog file-panel${embedded ? " embedded" : ""}`}
      aria-labelledby="file-panel-title"
      open={embedded ? true : undefined}
      onClose={() => s.closeFilePanel()}
      onCancel={(e) => {
        // 新建文件夹的输入条、重命名、删除的对话框开着时，Esc 只收这一层，
        // 不把整个面板（连带在途上传）关掉
        if (renaming || deleting || mkdir) {
          e.preventDefault();
          setRenaming(null);
          setDeleting(null);
          setMkdir(false);
          setMkdirName("");
        }
      }}
      // 非模态的 dialog 收不到 cancel 事件：嵌入时的 Esc 在这里处理（同样的先后次序）
      onKeyDown={
        embedded
          ? (e) => {
              if (e.key !== "Escape") return;
              if (renaming || deleting || mkdir) {
                setRenaming(null);
                setDeleting(null);
                setMkdir(false);
                setMkdirName("");
              } else s.closeFilePanel();
            }
          : undefined
      }
    >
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
                <SortControls value={localSort} onChange={setLocalSort} />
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
                  // Esc 收起输入条交给 dialog 的 onCancel（这里不处理：先改了状态，
                  // cancel 事件到达时闭包里还是旧值，面板会被连带关掉）
                  onKeyDown={(e) => {
                    if (e.key === "Enter") void doMkdir();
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
                shownLocal.map((e) => {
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
                    return (
                      <FileItem
                        key={e.path}
                        name={e.name}
                        kind="dir"
                        onActivate={() => enterLocal(e)}
                        transfer={sending ? undefined : { dir: "up", run: () => void sendRow(e) }}
                        onRename={localParent ? () => setRenaming({ where: "local", dir: localParent, name: e.name, input: e.name, error: null }) : undefined}
                        onDelete={localParent ? () => setDeleting({ where: "local", dir: localParent, name: e.name }) : undefined}
                      />
                    );
                  }
                  return (
                    <FileItem
                      key={e.path}
                      name={e.name}
                      kind="file"
                      size={e.size}
                      mtime={e.mtime}
                      transfer={sending ? undefined : { dir: "up", run: () => void sendRow(e) }}
                      selected={localSelected.has(e.path)}
                      onActivate={() =>
                        setLocalSelected((cur) => {
                          const next = new Set(cur);
                          if (next.has(e.path)) next.delete(e.path);
                          else next.add(e.path);
                          return next;
                        })
                      }
                      onRename={localParent ? () => setRenaming({ where: "local", dir: localParent, name: e.name, input: e.name, error: null }) : undefined}
                      onDelete={localParent ? () => setDeleting({ where: "local", dir: localParent, name: e.name }) : undefined}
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
              disabled={sending || sendFiles.length === 0}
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
                <SortControls value={remoteSort} onChange={setRemoteSort} />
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
                shownRemote.map((entry) => {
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
                    return (
                      <FileItem
                        key={k}
                        name={name}
                        kind="dir"
                        onActivate={() => void go(full)}
                        transfer={busy ? undefined : { dir: "down", run: () => void recvRow(full, entry) }}
                        onRename={here ? () => setRenaming({ where: "remote", full, name, input: name, error: null }) : undefined}
                        onDelete={here ? () => setDeleting({ where: "remote", full, name }) : undefined}
                      />
                    );
                  }
                  return (
                    <FileItem
                      key={k}
                      name={name}
                      kind="file"
                      size={entry.size}
                      mtime={entry.mtime}
                      transfer={busy ? undefined : { dir: "down", run: () => void recvRow(full, entry) }}
                      selected={remoteSelected.has(k)}
                      onActivate={() =>
                        setRemoteSelected((cur) => {
                          const next = new Set(cur);
                          if (next.has(k)) next.delete(k);
                          else next.add(k);
                          return next;
                        })
                      }
                      onRename={here ? () => setRenaming({ where: "remote", full, name, input: name, error: null }) : undefined}
                      onDelete={here ? () => setDeleting({ where: "remote", full, name }) : undefined}
                    />
                  );
                })
              )}
            </div>
          </section>
        </div>
        {error && <p className="field-error" role="alert">{error}</p>}
        {note && <p className="fp-note">{note}</p>}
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
                  {...r}
                  onCancel={cancelRow}
                  onRetry={retryRow}
                  onRemove={removeRow}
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
            <p className="dialog-body">{t("filePanel.existsBody", { path: conflict.path })}</p>
            <div className="dialog-actions">
              <button className="ghost-btn" autoFocus onClick={() => resolveConflict(false)}>
                {t("filePanel.skip")}
              </button>
              <button className="primary-btn" onClick={() => resolveConflict(true)}>
                {t("filePanel.overwrite")}
              </button>
            </div>
          </div>
        </div>
      )}
      {renaming && (
        <div className="fp-conflict" role="dialog" aria-label={t("filePanel.renameTitle")}>
          <div className="fp-conflict-card">
            <h2 className="dialog-title">{t("filePanel.renameTitle")}</h2>
            <input
              autoFocus
              className="fp-rename-input"
              value={renaming.input}
              placeholder={renaming.name}
              aria-label={t("filePanel.renameTo")}
              onChange={(e) => setRenaming((cur) => (cur ? { ...cur, input: e.target.value, error: null } : cur))}
              // Esc 收起交给 dialog（和新文件夹输入条一个口径：先改了状态，cancel 到达时闭包里还是旧值）
              onKeyDown={(e) => {
                if (e.key === "Enter") void doRename();
              }}
            />
            {renaming.error && <p className="field-error" role="alert">{renaming.error}</p>}
            <div className="dialog-actions">
              <button className="ghost-btn" onClick={() => setRenaming(null)}>
                {t("filePanel.cancel")}
              </button>
              <button
                className="primary-btn"
                disabled={!renaming.input.trim() || renaming.input.trim() === renaming.name}
                onClick={() => void doRename()}
              >
                {t("filePanel.rename")}
              </button>
            </div>
          </div>
        </div>
      )}
      {deleting && (
        <div className="fp-conflict" role="alertdialog" aria-label={t("filePanel.deleteTitle")}>
          <div className="fp-conflict-card">
            <h2 className="dialog-title">{t("filePanel.deleteTitle")}</h2>
            <p className="dialog-body">{t("filePanel.deleteConfirm", { name: deleting.name })}</p>
            <div className="dialog-actions">
              <button className="ghost-btn" autoFocus onClick={() => setDeleting(null)}>
                {t("filePanel.cancel")}
              </button>
              <button className="danger-btn" onClick={() => void doDelete()}>
                {t("filePanel.delete")}
              </button>
            </div>
          </div>
        </div>
      )}
    </dialog>
  );
}

/** 一栏的排序控件：下拉选排什么，旁边一个按钮翻升序还是降序（图标是现在这个方向，
 * 标签说的是点一下会变成什么）。两栏各一个，排序的规矩见 lib/file-sort.ts */
function SortControls({ value, onChange }: { value: SortState; onChange: (next: SortState) => void }) {
  const t = useT();
  const asc = value.dir === "asc";
  return (
    <>
      <select
        className="fp-sort"
        value={value.key}
        aria-label={t("filePanel.sortBy")}
        title={t("filePanel.sortBy")}
        onChange={(e) => onChange({ ...value, key: e.target.value as SortKey })}
      >
        {SORT_KEYS.map((o) => (
          <option key={o.key} value={o.key}>
            {t(o.label)}
          </option>
        ))}
      </select>
      <button
        className="icon-btn"
        aria-label={asc ? t("filePanel.sortDesc") : t("filePanel.sortAsc")}
        title={asc ? t("filePanel.sortDesc") : t("filePanel.sortAsc")}
        onClick={() => onChange({ ...value, dir: asc ? "desc" : "asc" })}
      >
        {asc ? <IconSortAsc size={14} /> : <IconSortDesc size={14} />}
      </button>
    </>
  );
}

/** 文件列表里的一项：类型图标 / 名字 + 副行（文件夹或修改时间）/ 大小；点一下选中（目录是进去）。
 * 悬浮时右侧出现传输、重命名、删除按钮（没给的那个不出现：链接不给重命名删除，正在传别的时不给传输） */
function FileItem({
  name,
  kind,
  size,
  mtime,
  selected,
  onActivate,
  transfer,
  onRename,
  onDelete,
}: {
  name: string;
  kind: "dir" | "file";
  size?: number | null;
  mtime?: number | null;
  selected?: boolean;
  onActivate: () => void;
  /**
   * 行内的传输按钮（只传这一行，不看勾中了什么）：`dir` 是方向——朝上=发送到被控端、
   * 朝下=下载到本机，和中间那两个方向按钮一个意思。不给就没有这个按钮
   */
  transfer?: { dir: "up" | "down"; run: () => void };
  onRename?: () => void;
  onDelete?: () => void;
}) {
  const t = useT();
  const icon: FileKind = kind === "dir" ? "folder" : fileKind(name);
  const transferLabel = transfer?.dir === "up" ? t("filePanel.sendRow") : t("filePanel.recvRow");
  return (
    <div
      className={`fp-item${selected ? " selected" : ""}`}
      role="button"
      tabIndex={0}
      title={name}
      onClick={onActivate}
      onKeyDown={(e) => {
        // 里面的按钮（传输、重命名、删除）自己处理按键，别让整行的"选中/进去"跟着触发
        if (e.target !== e.currentTarget) return;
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
      {(transfer || onRename || onDelete) && (
        <span className="fp-fops">
          {transfer && (
            <button
              className="icon-btn"
              aria-label={transferLabel}
              title={transferLabel}
              onClick={(e) => {
                e.stopPropagation();
                transfer.run();
              }}
            >
              {transfer.dir === "up" ? <IconArrowUp size={13} /> : <IconArrowDown size={13} />}
            </button>
          )}
          {onRename && (
            <button
              className="icon-btn"
              aria-label={t("filePanel.rename")}
              title={t("filePanel.rename")}
              onClick={(e) => {
                e.stopPropagation();
                onRename();
              }}
            >
              <IconPencil size={13} />
            </button>
          )}
          {onDelete && (
            <button
              className="icon-btn"
              aria-label={t("filePanel.delete")}
              title={t("filePanel.delete")}
              onClick={(e) => {
                e.stopPropagation();
                onDelete();
              }}
            >
              <IconTrash size={13} />
            </button>
          )}
        </span>
      )}
    </div>
  );
}

/** 任务行要的字段：`Row` 去掉 `startedAt`——那个只用来排序（新的在前），行里不显示，
 * 展开进去只是白占一份 memo 的浅比较 */
type TaskRowProps = Omit<Row, "startedAt"> & {
  onCancel: (row: RowRef) => void;
  onRetry: (row: RowRef) => void;
  onRemove: (row: RowRef) => void;
};

/** 任务面板里的一行：方向、名字+方向标签、大小、进度、速度、剩余、状态 chip、操作。
 *
 * 字段一个个拆开传（调用方 `{...r}` 展开），不给整个 Row 对象：memo 的默认浅比较认原始值，
 * 进度每 200 毫秒刷一次时只有真在跑的那一行重渲染。任务列表最多能到两万行（local_walk 的封顶），
 * 整列表跟着每一下重排会卡住界面。三个回调是调用方 useCallback 给的恒定引用，一起才省得下来 */
const TaskRow = memo(function TaskRow({
  id,
  dir,
  name,
  dest,
  size,
  sent,
  state,
  speed,
  errorText,
  onCancel,
  onRetry,
  onRemove,
}: TaskRowProps) {
  const t = useT();
  const pct = size > 0 ? Math.min(100, Math.floor((sent * 100) / size)) : state === "done" ? 100 : 0;
  const eta = state === "running" && speed > 0 && size > sent ? fmtEta((size - sent) / speed) : "—";
  const chip =
    state === "running"
      ? t("filePanel.running")
      : state === "queued"
        ? t("filePanel.queued")
        : state === "done"
          ? t("filePanel.done")
          : state === "cancelled"
            ? t("filePanel.cancelled")
            : t("filePanel.failed");
  return (
    <div className="fp-task-row">
      <span className={`fp-task-dir ${dir}`} aria-hidden>
        {dir === "up" ? <IconArrowUp size={14} /> : <IconArrowDown size={14} />}
      </span>
      <span className="fp-task-name" title={errorText ?? name}>
        <span className="fp-task-title">{name}</span>
        <span className="fp-task-dirlabel">{dir === "up" ? t("filePanel.dirUp") : t("filePanel.dirDown")}</span>
        {dest && <span className="fp-task-dest" title={dest}>{dest}</span>}
      </span>
      <span className="muted small fp-task-size">{fmtSize(size)}</span>
      <span className="fp-task-prog">
        <span className="fp-bar"><span style={{ width: `${pct}%` }} /></span>
        <span className="muted small">{pct}%</span>
      </span>
      <span className="muted small fp-task-speed">
        {state === "running" && speed > 0 ? `${fmtSize(speed)}/s` : "—"}
      </span>
      <span className="muted small fp-task-eta">{eta}</span>
      <span className={`fp-chip st-${state}`} title={errorText ?? undefined}>{chip}</span>
      <span className="fp-task-btns">
        {(state === "running" || state === "queued") && (
          <button className="ghost-btn small" aria-label={t("filePanel.cancel")} title={t("filePanel.cancel")} onClick={() => onCancel({ id, dir })}>
            <IconClose size={13} />
          </button>
        )}
        {(state === "failed" || state === "cancelled") && (
          <button className="ghost-btn small" aria-label={t("filePanel.retry")} title={t("filePanel.retry")} onClick={() => onRetry({ id, dir })}>
            <IconRefresh size={13} />
          </button>
        )}
        <button className="ghost-btn small" aria-label={t("filePanel.remove")} title={t("filePanel.remove")} onClick={() => onRemove({ id, dir })}>
          <IconTrash size={13} />
        </button>
      </span>
    </div>
  );
});