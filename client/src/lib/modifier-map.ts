// 修饰键映射：按本机的修饰键选择发给对方的修饰键（Windows 控 Mac、Mac 控 Windows 时沿用熟悉的快捷键）。
//
// 以"种类"为单位：Ctrl、Alt / ⌥、Win / ⌘、Shift，左右两侧跟着一起换（本机 Ctrl 发出去是 ⌘，
// 那么左 Ctrl 和右 Ctrl 都是）。映射在控制端发送之前生效（见 input.ts 的 outgoingCode），
// 被控端收到的一直是它自己的键码，所以两个方向、任何平台都用同一套逻辑。
//
// 映射始终保持"一一对应"：不让两个本机键发成同一个远端键（按住两个修饰键时会重复按下同一个键，
// 松开其中一个就把另一个也松了）。改一行时撞上了就地和那一行交换。

/** 能映射的修饰键种类（顺序就是界面里的顺序） */
export const MODIFIER_KINDS = ["ctrl", "alt", "meta", "shift"] as const;

export type ModifierKind = (typeof MODIFIER_KINDS)[number];

/** 本机的修饰键 → 发出去的修饰键。没写的原样发送（空对象就是默认） */
export type ModifierMap = Partial<Record<ModifierKind, ModifierKind>>;

/** 种类 → `KeyboardEvent.code` 的前缀（左右两侧拼上 Left / Right） */
const MODIFIER_PREFIX: Record<ModifierKind, string> = {
  ctrl: "Control",
  alt: "Alt",
  meta: "Meta",
  shift: "Shift",
};

/** `KeyboardEvent.code` → 种类（只认修饰键，左右两侧算同一种） */
const KIND_OF_CODE = new Map<string, ModifierKind>(
  MODIFIER_KINDS.flatMap((kind) => [
    [`${MODIFIER_PREFIX[kind]}Left`, kind] as [string, ModifierKind],
    [`${MODIFIER_PREFIX[kind]}Right`, kind] as [string, ModifierKind],
  ]),
);

export const isModifierKind = (v: unknown): v is ModifierKind =>
  MODIFIER_KINDS.includes(v as ModifierKind);

/** 这一行现在发出去的是哪个种类 */
export const targetOf = (map: ModifierMap, kind: ModifierKind): ModifierKind => map[kind] ?? kind;

/** 去掉没变的、不认识的，只留下真的映射（`{}` 就是默认） */
export function cleanModifierMap(map: ModifierMap | null | undefined): ModifierMap {
  const out: ModifierMap = {};
  if (!map) return out;
  for (const kind of MODIFIER_KINDS) {
    const target = map[kind];
    if (target && isModifierKind(target) && target !== kind) out[kind] = target;
  }
  return out;
}

export const isDefaultModifierMap = (map: ModifierMap | null | undefined) =>
  MODIFIER_KINDS.every((kind) => targetOf(map ?? {}, kind) === kind);

/** 两个映射一样（用来判断改了没有、要不要提示保存） */
export function sameModifierMap(a: ModifierMap | null | undefined, b: ModifierMap | null | undefined) {
  return MODIFIER_KINDS.every((kind) => targetOf(a ?? {}, kind) === targetOf(b ?? {}, kind));
}

/**
 * 改一行：本机的 `kind` 发成 `target`。`target` 已经被另一行占着时，和那一行交换，
 * 保持一一对应（例：Alt 改成 ⌘，而 ⌘ 本来是 ⌘，结果是 Alt ↔ ⌘ 互换）。
 */
export function setModifierKind(map: ModifierMap, kind: ModifierKind, target: ModifierKind): ModifierMap {
  const current = targetOf(map, kind);
  if (!isModifierKind(target) || target === current) return cleanModifierMap(map);
  const next: ModifierMap = { ...map };
  const holder = MODIFIER_KINDS.find((other) => other !== kind && targetOf(map, other) === target);
  if (holder) next[holder] = current;
  next[kind] = target;
  return cleanModifierMap(next);
}

/** 恢复默认：每个键都发成它自己 */
export const defaultModifierMap = (): ModifierMap => ({});

/** 原来的"互换 Ctrl 和 ⌘ Command"（旧配置里的 swapCtrlCommand）/ 界面上的快捷预设 */
export const swapCtrlCommandMap = (): ModifierMap => ({ ctrl: "meta", meta: "ctrl" });

/**
 * 把一个键码按映射换成要发出去的键码（不是修饰键、没有映射时原样返回）。
 * 左右两侧跟着同一种：本机左 Ctrl 映射成 ⌘，发出去就是左 ⌘。
 */
export function mapModifierCode(code: string, map: ModifierMap | null | undefined): string {
  const kind = KIND_OF_CODE.get(code);
  if (!kind || !map) return code;
  const target = map[kind];
  if (!target || target === kind) return code;
  return MODIFIER_PREFIX[target] + (code.endsWith("Right") ? "Right" : "Left");
}
