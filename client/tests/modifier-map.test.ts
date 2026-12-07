// 修饰键映射（本机的修饰键发成对方的哪个键）
import assert from "node:assert/strict";
import { test } from "node:test";
import {
  MODIFIER_KINDS,
  cleanModifierMap,
  isDefaultModifierMap,
  mapModifierCode,
  sameModifierMap,
  setModifierKind,
  swapCtrlCommandMap,
  targetOf,
  type ModifierMap,
} from "../src/lib/modifier-map.ts";

test("默认什么都不换：每个键发成它自己", () => {
  assert.deepEqual(cleanModifierMap(null), {});
  assert.equal(isDefaultModifierMap({}), true);
  assert.equal(isDefaultModifierMap({ ctrl: "ctrl" }), true);
  for (const code of [
    "ControlLeft", "ControlRight", "AltLeft", "AltRight",
    "MetaLeft", "MetaRight", "ShiftLeft", "ShiftRight",
    "KeyA", "Digit1", "F4", "Tab", "Escape",
  ]) {
    assert.equal(mapModifierCode(code, {}), code);
  }
});

test("按种类换，左右两侧跟着走；不是修饰键的不动", () => {
  // Windows 控制 Mac：本机 Alt（⌥ 的位置）发成 ⌘
  const winToMac: ModifierMap = { alt: "meta" };
  assert.equal(mapModifierCode("AltLeft", winToMac), "MetaLeft");
  assert.equal(mapModifierCode("AltRight", winToMac), "MetaRight");
  assert.equal(mapModifierCode("KeyC", winToMac), "KeyC");
  assert.equal(mapModifierCode("ControlLeft", winToMac), "ControlLeft");
  // Mac 控制 Windows：本机 ⌘ 发成 Alt
  const macToWin: ModifierMap = { meta: "alt" };
  assert.equal(mapModifierCode("MetaLeft", macToWin), "AltLeft");
  assert.equal(mapModifierCode("ControlRight", macToWin), "ControlRight");
  assert.equal(mapModifierCode("Tab", macToWin), "Tab");
});

test("改一行时撞上了就交换，始终是一一对应", () => {
  // 老开关的效果：Ctrl ↔ ⌘
  let map: ModifierMap = {};
  map = setModifierKind(map, "ctrl", "meta");
  assert.deepEqual(map, swapCtrlCommandMap());
  // 再改 Alt → ⌘：⌘ 那一行（原来的 Ctrl）换回 Alt，Ctrl 那一行不动
  map = setModifierKind(map, "alt", "meta");
  assert.deepEqual(map, { alt: "meta", meta: "ctrl", ctrl: "alt" });
  // 三行两两不同，没有两个本机键发成同一个远端键
  const targets = MODIFIER_KINDS.map((k) => targetOf(map, k));
  assert.equal(new Set(targets).size, MODIFIER_KINDS.length);
});

test("改回自己就是删掉这一项；恢复默认是空映射", () => {
  // 把互换里的 Ctrl 改回 Ctrl：⌘ 那一行也跟着回到 ⌘，整张表就空了
  assert.deepEqual(setModifierKind(swapCtrlCommandMap(), "ctrl", "ctrl"), {});
  // 从互换改成 Ctrl → Alt：Alt 那一行接住原来的 ⌘，还是三行各不相同的轮换
  assert.deepEqual(setModifierKind(swapCtrlCommandMap(), "ctrl", "alt"), {
    ctrl: "alt",
    alt: "meta",
    meta: "ctrl",
  });
  let map = setModifierKind({}, "shift", "shift");
  assert.deepEqual(map, {});
  // 不认识的种类不认
  assert.deepEqual(setModifierKind({}, "ctrl", "hyper" as never), {});
});

test("不认识的、没变的都清掉（文件里手写的、别的版本写的）", () => {
  assert.deepEqual(
    cleanModifierMap({ ctrl: "meta", alt: "alt", hyper: "meta", meta: "cmd" } as ModifierMap),
    { ctrl: "meta" },
  );
});

test("比较两个映射（判断界面上要不要显示恢复默认）", () => {
  assert.equal(sameModifierMap({}, { ctrl: "ctrl" }), true);
  assert.equal(sameModifierMap({ ctrl: "meta" }, { ctrl: "meta" }), true);
  assert.equal(sameModifierMap({ ctrl: "meta" }, { ctrl: "alt" }), false);
  assert.equal(sameModifierMap({ ctrl: "alt", alt: "ctrl" }, { ctrl: "meta", meta: "ctrl" }), false);
});
