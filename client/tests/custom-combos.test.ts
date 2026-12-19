import assert from "node:assert/strict";
import { test } from "node:test";
import {
  cleanCustomCombos, comboTitle, formatCombo, isKeyCode, isModifierCode, isValidKeys, keyLabel,
  loadCustomCombos, saveCustomCombos, sameComboKeys, withKey, type CustomCombo,
} from "../src/lib/custom-combos.ts";

test("键帽名字：修饰键按对方平台显示，普通键取字母 / 数字", () => {
  assert.equal(keyLabel("ControlLeft"), "Ctrl");
  assert.equal(keyLabel("MetaLeft"), "Win");
  assert.equal(keyLabel("MetaLeft", "mac"), "⌘");
  assert.equal(keyLabel("MetaRight", "linux"), "Super");
  assert.equal(keyLabel("KeyD"), "D");
  assert.equal(keyLabel("Digit5"), "5");
  assert.equal(keyLabel("Numpad7"), "7");
  assert.equal(keyLabel("F4"), "F4");
  assert.equal(keyLabel("ArrowUp"), "↑");
  assert.equal(keyLabel("Escape"), "Esc");
  assert.equal(keyLabel("PrintScreen"), "PrtSc");
  assert.equal(keyLabel("Slash"), "/");
  assert.equal(keyLabel("NumpadAdd"), "+");
  assert.equal(keyLabel("NumpadDecimal"), ".");
  // 不认识的键码原样显示（总比空白好）
  assert.equal(keyLabel("BrowserHome"), "BrowserHome");
});

test("自动名字用 + 连接", () => {
  assert.equal(formatCombo(["ControlLeft", "ShiftLeft", "KeyN"]), "Ctrl + Shift + N");
  assert.equal(formatCombo(["MetaLeft", "Tab"], "mac"), "⌘ + Tab");
});

test("组合名：用户起的优先，空着显示自动的", () => {
  const combo = { id: "x", name: "  打开终端  ", keys: ["ControlLeft", "AltLeft", "KeyT"] };
  assert.equal(comboTitle(combo), "打开终端");
  assert.equal(comboTitle({ ...combo, name: "" }), "Ctrl + Alt + T");
});

test("同一组键：顺序无关、重复算一个", () => {
  assert.ok(sameComboKeys(["KeyA", "ControlLeft"], ["ControlLeft", "KeyA"]));
  assert.ok(!sameComboKeys(["KeyA"], ["KeyA", "ShiftLeft"]));
  assert.ok(!sameComboKeys(["KeyA"], ["KeyB"]));
});

test("左右修饰键算同一种：查重时视为同一组组合", () => {
  assert.ok(sameComboKeys(["ControlLeft", "KeyA"], ["ControlRight", "KeyA"]));
  assert.ok(sameComboKeys(["AltLeft", "MetaLeft", "ShiftLeft"], ["AltRight", "MetaRight", "ShiftRight"]));
  assert.ok(!sameComboKeys(["ControlLeft", "KeyA"], ["AltLeft", "KeyA"]));
  assert.ok(!sameComboKeys(["ControlLeft", "ShiftLeft"], ["ControlLeft", "AltLeft"]));
});

test("键码长相判定：录入和校验共用", () => {
  assert.ok(isKeyCode("KeyA"));
  assert.ok(isKeyCode("Digit5"));
  assert.ok(isKeyCode("ArrowUp"));
  assert.ok(!isKeyCode("Key A"));
  assert.ok(!isKeyCode(""));
});

test("合法的组合：有非修饰键、键码认识、不超过 8 个", () => {
  assert.ok(isValidKeys(["KeyA"]));
  assert.ok(isValidKeys(["ControlLeft", "KeyA"]));
  assert.ok(!isValidKeys([]));
  assert.ok(!isValidKeys(["ControlLeft", "ShiftLeft"])); // 只有修饰键
  assert.ok(!isValidKeys(Array(9).fill("KeyA"))); // 超过 8 个
  assert.ok(!isValidKeys([""])); // 空键码
  assert.ok(!isValidKeys(["Key A"])); // 不认识的键码
});

test("录入加键：同一种修饰键原位替换，普通键不重复", () => {
  assert.deepEqual(withKey(["ControlLeft"], "ControlRight"), ["ControlRight"]);
  assert.deepEqual(withKey(["AltLeft", "KeyA"], "MetaLeft"), ["AltLeft", "KeyA", "MetaLeft"]);
  assert.deepEqual(withKey(["AltLeft", "KeyA"], "AltRight"), ["AltRight", "KeyA"]);
  assert.deepEqual(withKey(["KeyA"], "KeyA"), ["KeyA"]);
});

test("存回来的数据：非法的丢掉、重复的只留一个、名字截断", () => {
  const cleaned = cleanCustomCombos([
    { id: "a", name: " x ", keys: ["KeyA"] },
    { id: "b", name: "", keys: ["ControlLeft", "KeyB"] },
    { id: "c", name: "dup", keys: ["KeyB", "ControlLeft"] }, // 和 b 同一组
    { id: "d", name: "bad", keys: [] },
    { id: "e", name: "mods", keys: ["ShiftLeft"] },
    { id: "f", name: "junk", keys: ["<script>"] },
    "not-an-object",
    { id: "g", name: "长".repeat(60), keys: ["KeyC"] },
  ]);
  assert.deepEqual(cleaned.map((c) => c.id), ["a", "b", "g"]);
  assert.equal(cleaned[0].name, "x");
  assert.equal(cleaned[1].name, "");
  assert.equal(cleaned[2].name.length, 40);
  assert.deepEqual(cleaned[1].keys, ["ControlLeft", "KeyB"]);
});

test("修饰键判定", () => {
  assert.ok(isModifierCode("ShiftRight"));
  assert.ok(!isModifierCode("KeyShift"));
});

test("小键盘回车和主回车显示成不同的键帽", () => {
  assert.equal(keyLabel("Enter"), "Enter");
  assert.equal(keyLabel("NumpadEnter"), "Num Enter");
});

test("清洗时左右修饰键算重复：只留先来的", () => {
  const cleaned = cleanCustomCombos([
    { id: "a", name: "", keys: ["ControlLeft", "KeyB"] },
    { id: "b", name: "dup", keys: ["ControlRight", "KeyB"] },
  ]);
  assert.deepEqual(cleaned.map((c) => c.id), ["a"]);
});

test("清洗时同一组合里的重复键先去重再比对", () => {
  const cleaned = cleanCustomCombos([
    { id: "a", name: "", keys: ["KeyA"] },
    { id: "b", name: "dup", keys: ["KeyA", "KeyA"] },
  ]);
  assert.deepEqual(cleaned.map((c) => c.id), ["a"]);
});

test("读写往返：存进去的能读回来，坏数据当没有", () => {
  const mem = new Map<string, string>();
  const original = Object.getOwnPropertyDescriptor(globalThis, "localStorage");
  Object.defineProperty(globalThis, "localStorage", {
    configurable: true,
    value: { getItem: (k: string) => mem.get(k) ?? null, setItem: (k: string, v: string) => void mem.set(k, v) },
  });
  try {
    const list: CustomCombo[] = [{ id: "a", name: " x ", keys: ["KeyA"] }];
    saveCustomCombos(list);
    assert.deepEqual(loadCustomCombos(), [{ id: "a", name: "x", keys: ["KeyA"] }]);
    mem.set("airhand.customCombos", "{not json");
    assert.deepEqual(loadCustomCombos(), []);
  } finally {
    if (original) Object.defineProperty(globalThis, "localStorage", original);
    else delete (globalThis as Record<string, unknown>).localStorage;
  }
});