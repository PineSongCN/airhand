// 「常用快捷键」面板里那一列预设：按被控端的平台各一套（Windows / macOS / Linux），点一下原样发给对方
// （见 session.ts 的 sendCombo）。以前是写死在 SessionView 里的常量，现在按平台存本机（localStorage，见 store.ts），
// 用户能在主设置页的「快捷键」里增删、改顺序、恢复默认——改的是这一列显示什么，跟对方无关、也不随设备走。

import { formatCombo, isKeyCode, newId, sameComboKeys, type CustomCombo } from "./custom-combos.ts";
import type { Platform } from "./api";
import { t, type MsgKey } from "./i18n.ts";

export type PresetPlatform = "windows" | "mac" | "linux";

export const PRESET_PLATFORMS: PresetPlatform[] = ["windows", "mac", "linux"];

/** 和自定义快捷键同一种形状：keys 是 KeyboardEvent.code；name 是 i18n 键（内置条目，见 isPresetMsgKey）或用户填的文字，一律按 string 处理 */
export type PresetCombo = Omit<CustomCombo, "name"> & { name: string };

/** 一套面板最多几条 */
export const MAX_PRESET_ITEMS = 16;
/** 预设名字最长几个字符 */
export const MAX_PRESET_NAME = 40;

/**
 * 一组键能不能发出去。预设里"开始菜单 Win""活动菜单 Super"这类就是单个修饰键，
 * 所以比 custom-combos 的 isValidKeys 宽一档：只要不是空、不超限、每个都是认识的键码就行
 * （只发一个修饰键对方收不到，是内置那两条本来就这样的行为，这里不改变它）
 */
const isSendable = (keys: string[]) => keys.length > 0 && keys.length <= 8 && keys.every(isKeyCode);

const WINDOWS: PresetCombo[] = [
  { id: "win.ctrlAltDel", name: "combo.ctrlAltDel", keys: ["ControlLeft", "AltLeft", "Delete"] },
  { id: "win.start", name: "combo.winStart", keys: ["MetaLeft"] },
  { id: "win.altTab", name: "combo.altTab", keys: ["AltLeft", "Tab"] },
  { id: "win.showDesktop", name: "combo.winD", keys: ["MetaLeft", "KeyD"] },
  { id: "win.explorer", name: "combo.winE", keys: ["MetaLeft", "KeyE"] },
  { id: "win.run", name: "combo.winR", keys: ["MetaLeft", "KeyR"] },
  { id: "win.lock", name: "combo.winL", keys: ["MetaLeft", "KeyL"] },
  { id: "win.taskManager", name: "combo.taskManager", keys: ["ControlLeft", "ShiftLeft", "Escape"] },
  { id: "win.closeWindow", name: "combo.altF4", keys: ["AltLeft", "F4"] },
  { id: "win.screenshot", name: "combo.printScreen", keys: ["PrintScreen"] },
];

// Linux 桌面（GNOME / KDE 等）的常用快捷键
const LINUX: PresetCombo[] = [
  { id: "linux.start", name: "combo.super", keys: ["MetaLeft"] },
  { id: "linux.altTab", name: "combo.altTab", keys: ["AltLeft", "Tab"] },
  { id: "linux.showDesktop", name: "combo.superD", keys: ["MetaLeft", "KeyD"] },
  { id: "linux.terminal", name: "combo.terminal", keys: ["ControlLeft", "AltLeft", "KeyT"] },
  { id: "linux.run", name: "combo.altF2", keys: ["AltLeft", "F2"] },
  { id: "linux.lock", name: "combo.superL", keys: ["MetaLeft", "KeyL"] },
  { id: "linux.closeWindow", name: "combo.altF4", keys: ["AltLeft", "F4"] },
  { id: "linux.screenshot", name: "combo.printScreen", keys: ["PrintScreen"] },
];

// macOS 的常用快捷键（Command 键在对方那边就是 MetaLeft）
const MAC: PresetCombo[] = [
  { id: "mac.switchApp", name: "combo.cmdTab", keys: ["MetaLeft", "Tab"] },
  { id: "mac.spotlight", name: "combo.spotlight", keys: ["MetaLeft", "Space"] },
  { id: "mac.missionControl", name: "combo.missionControl", keys: ["ControlLeft", "ArrowUp"] },
  { id: "mac.forceQuit", name: "combo.forceQuit", keys: ["MetaLeft", "AltLeft", "Escape"] },
  { id: "mac.quit", name: "combo.cmdQ", keys: ["MetaLeft", "KeyQ"] },
  { id: "mac.lock", name: "combo.lockMac", keys: ["ControlLeft", "MetaLeft", "KeyQ"] },
  { id: "mac.screenshot", name: "combo.screenshotMac", keys: ["MetaLeft", "ShiftLeft", "Digit5"] },
];

export const DEFAULT_PRESET_COMBOS: Record<PresetPlatform, PresetCombo[]> = {
  windows: WINDOWS,
  mac: MAC,
  linux: LINUX,
};

/** 面板上每个平台一套，各自可增删改序 */
export type PresetCombos = Record<PresetPlatform, PresetCombo[]>;

const KEY = "airhand.presetCombos";

/**
 * 用哪套预设：hello 之前还不知道对方平台，按系统名称猜
 * （Windows 报告 "Windows 11 ..."，macOS 报告 "macOS 15.3"）
 */
export function presetPlatformFor(platform: Platform | null, os: string): PresetPlatform {
  if (platform === "mac") return "mac";
  if (platform === "linux") return "linux";
  if (platform === "windows") return "windows";
  return os === "" || /windows/i.test(os) ? "windows" : /^macos/i.test(os) ? "mac" : "linux";
}

/** 显示的名字：combo.* 是内置条目的 i18n 键，自己加的按原样显示 */
export const isPresetMsgKey = (name: string): name is MsgKey => name.startsWith("combo.");

/** 面板上显示的名字：内置条目的名字是 i18n 键；自己加的有名字就原样显示，空名字回退到自动组合名（和自定义快捷键一致） */
export function presetComboTitle(combo: PresetCombo, platform: string | null): string {
  if (isPresetMsgKey(combo.name)) return t(combo.name);
  return combo.name.trim() || formatCombo(combo.keys, platform);
}

/** 清理一套：去掉非法和重复的组合（同一组键算重复），名字截到上限，超出的丢掉 */
export function cleanPresetList(list: unknown, max: number): PresetCombo[] {
  if (!Array.isArray(list)) return [];
  const out: PresetCombo[] = [];
  for (const item of list) {
    if (!item || typeof item !== "object") continue;
    const { id, name, keys } = item as Record<string, unknown>;
    if (!Array.isArray(keys)) continue;
    const codes = [...new Set(keys.filter((k): k is string => typeof k === "string"))];
    if (!isSendable(codes)) continue;
    // 同一组键算重复：左右修饰键算同一种、顺序无关（和自定义快捷键的查重一致）
    if (out.some((c) => sameComboKeys(c.keys, codes))) continue;
    out.push({
      id: typeof id === "string" && id ? id : newId(),
      name: typeof name === "string" && name.trim() ? name.trim().slice(0, MAX_PRESET_NAME) : "",
      keys: codes,
    });
    if (out.length >= max) break;
  }
  return out;
}

/** 三个平台都有的完整一份，缺的、脏的补回默认 */
function normalize(raw: Partial<Record<PresetPlatform, unknown>> | null): PresetCombos {
  const out = {} as PresetCombos;
  for (const platform of PRESET_PLATFORMS) {
    const list = cleanPresetList(raw?.[platform], MAX_PRESET_ITEMS);
    // 回退内置时拷一份：模块级常量数组不能按引用进 store（原地改动会污染整个进程的默认值）
    out[platform] = list.length > 0 ? list : [...DEFAULT_PRESET_COMBOS[platform]];
  }
  return out;
}

/** 存储的形状：只有 getItem 这一个方法用得上，测试里换成一份 Map 就能读 */
type Storage = { getItem(key: string): string | null | undefined };

/** 三个平台各一份内置的（恢复默认用它） */
export const defaultPresetCombos = (): PresetCombos => normalize(null);

/** 读回上次改过的（读不到、格式不对都当作没改过，用内置的）。`storage` 不传就读浏览器的 localStorage */
export function loadPresetCombos(storage?: Storage): PresetCombos {
  try {
    const raw = (storage ?? globalThis.localStorage)?.getItem(KEY);
    return normalize(raw ? (JSON.parse(raw) as Partial<Record<PresetPlatform, unknown>>) : null);
  } catch {
    return defaultPresetCombos();
  }
}

export function savePresetCombos(combos: PresetCombos) {
  try {
    globalThis.localStorage?.setItem(KEY, JSON.stringify(combos));
  } catch {
    // 存不了（例如浏览器禁用了存储）：只在这次有效
  }
}

/** 把一组键挪到另一个位置 */
export function moveItem<T>(list: T[], from: number, to: number): T[] {
  if (from === to || from < 0 || from >= list.length) return list;
  const next = [...list];
  const [item] = next.splice(from, 1);
  next.splice(Math.max(0, Math.min(to, next.length)), 0, item);
  return next;
}