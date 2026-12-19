// 自定义快捷键：用户自己定义的组合键（KeyboardEvent.code 列表），点一下原样发给对方（见 session.ts 的 sendCombo）。
// 存在这台电脑的 localStorage 里（和 scrollStyle 等本机偏好一样，见 store.ts），跟对方无关、也不随设备走。

/** 最多保存几个自定义快捷键 */
export const MAX_CUSTOM_COMBOS = 12;
/** 一个组合最多几个键 */
const MAX_KEYS = 8;
/** 名字最长几个字符 */
export const MAX_NAME = 40;

export interface CustomCombo {
  id: string;
  /** 用户起的名字；空着显示 formatCombo 自动生成的（键帽名跟着对方平台走，所以不存进配置） */
  name: string;
  /** KeyboardEvent.code，按按下的顺序 */
  keys: string[];
}

const COMBOS_KEY = "airhand.customCombos";

const MODIFIER_CODES = new Set([
  "ControlLeft", "ControlRight", "AltLeft", "AltRight", "MetaLeft", "MetaRight",
  "ShiftLeft", "ShiftRight",
]);

export const isModifierCode = (code: string) => MODIFIER_CODES.has(code);

/** 认识的键盘码长相（KeyA、Digit1、F4、ArrowUp……）：录入和校验共用 */
export const isKeyCode = (code: string) => /^[A-Za-z][A-Za-z0-9]*$/.test(code);

/** 同一种修饰键的左右算一种：录入时原位替换，查重时算同一组组合 */
function modifierKind(code: string): string | null {
  if (!isModifierCode(code)) return null;
  if (code.startsWith("Control")) return "Control";
  if (code.startsWith("Alt")) return "Alt";
  if (code.startsWith("Meta")) return "Meta";
  return "Shift";
}
const canonicalCode = (code: string) => modifierKind(code) ?? code;

/** 键帽上显示的名字。`platform` 是对方平台：Mac 上 Meta 键显示 ⌘，其它显示 Win */
export function keyLabel(code: string, platform?: string | null): string {
  switch (code) {
    case "ControlLeft": case "ControlRight": return "Ctrl";
    case "AltLeft": case "AltRight": return "Alt";
    case "MetaLeft": case "MetaRight": return platform === "mac" ? "⌘" : platform === "linux" ? "Super" : "Win";
    case "ShiftLeft": case "ShiftRight": return "Shift";
    case "Escape": return "Esc";
    case "Enter": return "Enter";
    case "NumpadEnter": return "Num Enter";
    case "NumpadAdd": return "+";
    case "NumpadSubtract": return "-";
    case "NumpadMultiply": return "*";
    case "NumpadDivide": return "/";
    case "NumpadDecimal": return ".";
    case "NumpadComma": return ",";
    case "Space": return "Space";
    case "Tab": return "Tab";
    case "Backspace": return "Backspace";
    case "Delete": return "Delete";
    case "Insert": return "Insert";
    case "Home": return "Home";
    case "End": return "End";
    case "PageUp": return "PageUp";
    case "PageDown": return "PageDown";
    case "ArrowUp": return "↑";
    case "ArrowDown": return "↓";
    case "ArrowLeft": return "←";
    case "ArrowRight": return "→";
    case "PrintScreen": return "PrtSc";
    case "CapsLock": return "CapsLock";
    case "NumLock": return "NumLock";
    case "ScrollLock": return "ScrollLock";
    case "ContextMenu": return "Menu";
    case "Minus": return "-";
    case "Equal": return "=";
    case "BracketLeft": return "[";
    case "BracketRight": return "]";
    case "Backslash": case "IntlBackslash": return "\\";
    case "Semicolon": return ";";
    case "Quote": return "'";
    case "Comma": return ",";
    case "Period": return ".";
    case "Slash": return "/";
    case "Backquote": return "`";
  }
  const m = /^(?:Key|Digit)(.)$/.exec(code);
  if (m) return m[1];
  const n = /^Numpad(\d)$/.exec(code);
  if (n) return n[1];
  const f = /^F([1-9]|1[0-9]|2[0-4])$/.exec(code);
  if (f) return `F${f[1]}`;
  return code;
}

/** 自动名字："Ctrl + Shift + N" */
export function formatCombo(keys: string[], platform?: string | null): string {
  return keys.map((code) => keyLabel(code, platform)).join(" + ");
}

/** 列表里显示的名字：用户起的 > 自动的 */
export const comboTitle = (combo: CustomCombo, platform?: string | null) =>
  combo.name.trim() || formatCombo(combo.keys, platform);

/** 判断两个组合是不是同一组键（顺序无关、重复算一个；左右修饰键算同一种） */
export function sameComboKeys(a: string[], b: string[]): boolean {
  if (a.length !== b.length) return false;
  const set = new Set(a.map(canonicalCode));
  return set.size === new Set(b.map(canonicalCode)).size && b.every((code) => set.has(canonicalCode(code)));
}

/** 录组合键时加一个键：同一种修饰键（左右 Ctrl 算一种）原位替换，普通键不重复加 */
export function withKey(keys: string[], code: string): string[] {
  const kind = modifierKind(code);
  if (kind) {
    const i = keys.findIndex((k) => modifierKind(k) === kind);
    if (i >= 0) {
      const next = [...keys];
      next[i] = code;
      return next;
    }
    return [...keys, code];
  }
  if (keys.includes(code) || keys.length >= MAX_KEYS) return keys;
  return [...keys, code];
}

/** 是不是一个能发出去的组合：非空、每个都是认识的键码、不能只按修饰键 */
export function isValidKeys(keys: string[]): boolean {
  if (keys.length === 0 || keys.length > MAX_KEYS) return false;
  if (keys.every(isModifierCode)) return false;
  return keys.every(isKeyCode);
}

export const newId = () =>
  globalThis.crypto?.randomUUID?.() ?? `c${Date.now().toString(36)}${Math.random().toString(36).slice(2, 8)}`;

/** 清理一份存回来的数据：去掉非法和重复的组合，名字截到上限 */
export function cleanCustomCombos(list: unknown): CustomCombo[] {
  if (!Array.isArray(list)) return [];
  const out: CustomCombo[] = [];
  const seen = new Set<string>();
  for (const item of list) {
    if (!item || typeof item !== "object") continue;
    const { id, name, keys } = item as Record<string, unknown>;
    if (!Array.isArray(keys)) continue;
    // 先去重再校验、再算签名：脏数据里的重复键（如 ["KeyA","KeyA"]）不能绕过按组合的查重
    const codes = [...new Set(keys.filter((k): k is string => typeof k === "string"))];
    if (!isValidKeys(codes)) continue;
    const signature = codes.map(canonicalCode).sort().join("+");
    if (seen.has(signature)) continue;
    seen.add(signature);
    out.push({
      id: typeof id === "string" && id ? id : newId(),
      name: (typeof name === "string" ? name.trim() : "").slice(0, MAX_NAME),
      keys: codes,
    });
    if (out.length >= MAX_CUSTOM_COMBOS) break;
  }
  return out;
}

/** 读回上次保存的（读不到、格式不对都当作没有） */
export function loadCustomCombos(): CustomCombo[] {
  try {
    const raw = globalThis.localStorage?.getItem(COMBOS_KEY);
    return raw ? cleanCustomCombos(JSON.parse(raw)) : [];
  } catch {
    return [];
  }
}

export function saveCustomCombos(list: CustomCombo[]) {
  try {
    globalThis.localStorage?.setItem(COMBOS_KEY, JSON.stringify(list));
  } catch {
    // 存不了（例如浏览器禁用了存储）：只在这次有效
  }
}