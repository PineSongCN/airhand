// 文件面板两个浏览栏的排序（纯函数，见 components/FilePanel.tsx）。
//
// 本机栏的 LocalEntry（src-tauri/src/local_browse.rs）和远程栏的 FileEntry（airhand-proto 的 files.rs）
// 字段形状一样：类型、大小、修改时间。只有名字不在字段里——远程的名字是路径的最后一段，
// 所以由调用的一方用 nameOf 给。
//
// 三条规矩：
// * 文件夹始终排在最前，不跟着升降序翻；
// * 值没有的（大小、修改时间读不出来，名字没有扩展名）始终排在最后，也不跟着翻；
// * 其余按选定的字段排，值一样的再按名字（不分大小写）定先后，这一步跟着升降序一起翻。

/** 按什么排 */
export type SortKey = "name" | "mtime" | "size" | "type";

/** 升序还是降序 */
export type SortDir = "asc" | "desc";

/** 排得了的项：本机栏的 LocalEntry、远程栏的 FileEntry 都满足 */
export interface Sortable {
  kind: "dir" | "file" | "link";
  size: number | null;
  mtime: number | null;
}

/** 名字比大小（不分大小写；中文等按码位比，和 Rust 端 local_browse.rs 的口径一致） */
function cmpName(a: string, b: string): number {
  const x = a.toLowerCase();
  const y = b.toLowerCase();
  return x === y ? 0 : x < y ? -1 : 1;
}

/** 类型：名字里最后一段扩展名（小写）。"." 开头的是隐藏文件、没有点的是没扩展名，都算没有类型 */
function extOf(name: string): string {
  const i = name.lastIndexOf(".");
  return i > 0 ? name.slice(i + 1).toLowerCase() : "";
}

/** 按 key 取一项用来排的值；null 是没有（见模块说明的第二条） */
function valueOf(item: Sortable, key: SortKey, name: string): number | string | null {
  switch (key) {
    case "name":
      return name.toLowerCase();
    case "type":
      return extOf(name) || null;
    case "size":
      return item.size;
    case "mtime":
      return item.mtime;
  }
}

function cmpValue(a: number | string, b: number | string): number {
  // 同一个 key 下两边的类型总是一样的：大小、修改时间是数字，名字、类型是字符串
  if (typeof a === "number" && typeof b === "number") return a === b ? 0 : a < b ? -1 : 1;
  const x = String(a);
  const y = String(b);
  return x === y ? 0 : x < y ? -1 : 1;
}

/** 排一栏（不改原数组）。`nameOf` 给一项的名字：本机栏是 `e.name`，远程栏是路径的最后一段 */
export function sortEntries<T extends Sortable>(
  items: readonly T[],
  key: SortKey,
  dir: SortDir,
  nameOf: (item: T) => string,
): T[] {
  const sign = dir === "asc" ? 1 : -1;
  return [...items].sort((a, b) => {
    const na = nameOf(a);
    const nb = nameOf(b);
    const group = (a.kind === "dir" ? 0 : 1) - (b.kind === "dir" ? 0 : 1);
    if (group !== 0) return group;
    const av = valueOf(a, key, na);
    const bv = valueOf(b, key, nb);
    // 一个有值一个没有：没有的始终排在最后（不跟着升降序翻）
    if ((av === null) !== (bv === null)) return av === null ? 1 : -1;
    if (av !== null && bv !== null) {
      const order = cmpValue(av, bv) * sign;
      if (order !== 0) return order;
    }
    // 值一样的（或者都没有）：按名字定先后，这一步跟着升降序一起翻
    return cmpName(na, nb) * sign;
  });
}