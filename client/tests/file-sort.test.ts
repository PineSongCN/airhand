// 文件面板两个浏览栏的排序（src/lib/file-sort.ts）
import assert from "node:assert/strict";
import { test } from "node:test";
import { sortEntries, type SortDir, type SortKey, type Sortable } from "../src/lib/file-sort.ts";

/** 一项（本机栏的 LocalEntry、远程栏的 FileEntry 都是这个形状加上名字） */
interface Item extends Sortable {
  name: string;
}

const item = (name: string, over: Partial<Item> = {}): Item => ({ name, kind: "file", size: 0, mtime: null, ...over });
const dir = (name: string, over: Partial<Item> = {}): Item => item(name, { kind: "dir", ...over });
const names = (list: Item[]) => list.map((e) => e.name);
const sort = (list: Item[], key: SortKey, direction: SortDir) =>
  sortEntries(list, key, direction, (e) => e.name);

test("文件夹始终排在最前，升降序都不翻", () => {
  const list = [item("b.txt"), dir("A"), item("a.txt"), dir("z")];
  assert.deepEqual(names(sort(list, "name", "asc")), ["A", "z", "a.txt", "b.txt"]);
  assert.deepEqual(names(sort(list, "name", "desc")), ["z", "A", "b.txt", "a.txt"]);
});

test("名称不分大小写，降序就是升序反过来", () => {
  const list = [item("Zed.txt"), item("alpha.txt"), item("Beta.txt")];
  assert.deepEqual(names(sort(list, "name", "asc")), ["alpha.txt", "Beta.txt", "Zed.txt"]);
  assert.deepEqual(names(sort(list, "name", "desc")), ["Zed.txt", "Beta.txt", "alpha.txt"]);
});

test("修改时间：降序是新的在前，读不出来的始终在最后", () => {
  const list = [
    item("old.txt", { mtime: 100 }),
    item("new.txt", { mtime: 300 }),
    item("unknown.txt"),
    item("mid.txt", { mtime: 200 }),
  ];
  assert.deepEqual(names(sort(list, "mtime", "asc")), ["old.txt", "mid.txt", "new.txt", "unknown.txt"]);
  assert.deepEqual(names(sort(list, "mtime", "desc")), ["new.txt", "mid.txt", "old.txt", "unknown.txt"]);
});

test("大小：降序是大的在前，链接（大小是 null）排在最后", () => {
  const list = [
    item("a", { size: 10 }),
    item("link", { kind: "link", size: null }),
    item("b", { size: 3000 }),
    item("c", { size: 20 }),
  ];
  assert.deepEqual(names(sort(list, "size", "asc")), ["a", "c", "b", "link"]);
  assert.deepEqual(names(sort(list, "size", "desc")), ["b", "c", "a", "link"]);
});

test("类型：按扩展名排（不分大小写），没有扩展名的始终在最后", () => {
  const list = [item("notes.txt"), item("photo.JPG"), item("README"), item("data.csv"), item(".gitignore")];
  // README 和 .gitignore 都没有类型，排在最后；它们之间按名字（升降序跟着翻）
  assert.deepEqual(names(sort(list, "type", "asc")), ["data.csv", "photo.JPG", "notes.txt", ".gitignore", "README"]);
  assert.deepEqual(names(sort(list, "type", "desc")), ["notes.txt", "photo.JPG", "data.csv", "README", ".gitignore"]);
});

test("排出来的值一样时按名字定先后，这一步跟着升降序一起翻", () => {
  // 都没有扩展名（按类型排）、修改时间相同
  const same = [item("b.txt"), item("A.txt"), item("c.txt")];
  assert.deepEqual(names(sort(same, "type", "asc")), ["A.txt", "b.txt", "c.txt"]);
  assert.deepEqual(names(sort(same, "type", "desc")), ["c.txt", "b.txt", "A.txt"]);
  const equal = [item("b", { mtime: 7 }), item("a", { mtime: 7 })];
  assert.deepEqual(names(sort(equal, "mtime", "asc")), ["a", "b"]);
  assert.deepEqual(names(sort(equal, "mtime", "desc")), ["b", "a"]);
  // 都没有大小
  const none = [item("b", { size: null }), item("a", { size: null })];
  assert.deepEqual(names(sort(none, "size", "asc")), ["a", "b"]);
});

test("不改原数组，空列表照排", () => {
  const list = [item("b"), item("a")];
  const out = sort(list, "name", "asc");
  assert.deepEqual(names(list), ["b", "a"]);
  assert.deepEqual(names(out), ["a", "b"]);
  assert.deepEqual(names(sort([], "name", "asc")), []);
});

test("远程栏：名字是路径的最后一段，文件夹照样排在最前", () => {
  // 远程栏的 FileEntry：size 是 number（目录、链接是 0），名字不在字段里
  const entries = [
    { path: ["photos", "b.jpg"], kind: "file" as const, size: 5, mtime: 10 },
    { path: ["docs", "notes"], kind: "dir" as const, size: 0, mtime: 5 },
    { path: ["photos", "a.jpg"], kind: "file" as const, size: 9, mtime: 20 },
  ];
  const byName = sortEntries(entries, "name", "asc", (e) => e.path.at(-1) ?? "");
  assert.deepEqual(
    byName.map((e) => e.path.join("/")),
    ["docs/notes", "photos/a.jpg", "photos/b.jpg"],
  );
  // 降序按修改时间：目录的 mtime 最小，但照样在最前
  const byMtime = sortEntries(entries, "mtime", "desc", (e) => e.path.at(-1) ?? "");
  assert.deepEqual(
    byMtime.map((e) => e.path.join("/")),
    ["docs/notes", "photos/a.jpg", "photos/b.jpg"],
  );
});