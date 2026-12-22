// 「默认快捷键面板」编辑器（主设置页 → 快捷键）：改的是会话键盘面板「快捷键」页那一列预设显示什么、按什么顺序显示。
// 按被控端的平台各一套（Windows / macOS / Linux），存在本机（store.presetCombos → localStorage），
// 可以新增、删除、拖拽或用上移下移按钮改顺序、恢复默认。只影响控制端这边显示，发送走的是原来的按键协议。
import { useEffect, useRef, useState, type KeyboardEvent as ReactKeyboardEvent } from "react";
import { useT } from "../lib/i18n";
import {
  defaultPresetCombos, isPresetMsgKey, MAX_PRESET_ITEMS, moveItem, presetComboTitle,
  PRESET_PLATFORMS, type PresetCombo, type PresetPlatform,
} from "../lib/preset-combos";
import { newId } from "../lib/custom-combos";
import { store, useStore } from "../lib/store";
import { IconArrowDown, IconArrowUp, IconPencil, IconPlus, IconTrash } from "./Icons";
import { KeyCaps, Recorder, type Recording } from "./CustomShortcuts";

type Drag = { id: string; over: string | null };

export function PresetCombosPanel({ platform, keyPlatform }: { platform: PresetPlatform; keyPlatform: string | null }) {
  const t = useT();
  const combos = useStore((st) => st.presetCombos);
  const list = combos[platform];
  const [rec, setRec] = useState<Recording | null>(null);
  const [drag, setDrag] = useState<Drag | null>(null);
  // 删除分两步：第一次点进入"待确认"，几秒内再点一次才真删，防误触丢掉排好的顺序
  const [pendingDelete, setPendingDelete] = useState<string | null>(null);
  const addRef = useRef<HTMLButtonElement>(null);
  const rowsRef = useRef<HTMLDivElement>(null);
  // 拖拽挪动时列表会重排，正在拖的那一行随之换了位置，焦点得跟着它走
  const focusId = useRef<string | null>(null);
  useEffect(() => {
    if (!pendingDelete) return;
    const timer = setTimeout(() => setPendingDelete(null), 2500);
    return () => clearTimeout(timer);
  }, [pendingDelete]);
  useEffect(() => {
    const id = focusId.current;
    if (!id) return;
    focusId.current = null;
    // id 可能来自脏 localStorage（cleanPresetList 原样保留字符串 id），含引号/反斜杠会让选择器抛错，转义一下
    rowsRef.current?.querySelector<HTMLElement>(`[data-row-id="${CSS.escape(id)}"]`)?.focus();
  }, [list]);
  // 切换平台标签时关掉录入框：否则录到一半换了平台，保存会按新列表判断 exists、把键存进另一套（见 onSave）
  useEffect(() => { setRec(null); }, [platform]);

  const write = (next: PresetCombo[]) => store.setPresetCombos({ ...combos, [platform]: next });
  const move = (from: number, to: number) => {
    if (to < 0 || to >= list.length) return;
    focusId.current = list[from].id;
    write(moveItem(list, from, to));
  };
  const close = () => {
    setRec(null);
    // "添加"按钮要在 setRec 生效后才重新挂载，下一拍才能把焦点还给它
    setTimeout(() => addRef.current?.focus(), 0);
  };
  const drop = (over: string | null) => {
    const from = drag ? list.findIndex((c) => c.id === drag.id) : -1;
    // over 是某行 id 就插到那行前面；为 null（拖到末尾空白、或最后一行的下半边）就挪到最后
    const to = over ? list.findIndex((c) => c.id === over) : list.length - 1;
    setDrag(null);
    if (from >= 0 && to >= 0 && from !== to) move(from, to);
  };

  return (
    <>
      <div className="dd-title">{t("session.presetPanel")}</div>
      <div className="dd-foot muted small">{t("session.presetPanelHint", { platform: t(`settings.platform.${platform}`) })}</div>
      <div className="preset-editor" ref={rowsRef}>
        {list.map((c, i) => (
          <div
            key={c.id}
            className={`preset-row${drag?.id === c.id ? " dragging" : ""}${drag && drag.over === c.id ? " drop-before" : ""}`}
            data-row-id={c.id}
            tabIndex={0}
            draggable
            onDragStart={(e) => {
              e.dataTransfer.effectAllowed = "move";
              e.dataTransfer.setData("text/plain", c.id);
              setDrag({ id: c.id, over: null });
            }}
            onDragOver={(e) => {
              if (!drag) return;
              // 不 preventDefault 就drop不了；顺手算出落点在哪一行上面
              e.preventDefault();
              e.dataTransfer.dropEffect = "move";
              const box = e.currentTarget.getBoundingClientRect();
              // 上半边=插到本行前；下半边=插到本行后（下一行前，最后一行则是末尾）
              const over = e.clientY < box.top + box.height / 2 ? c.id : (list[i + 1]?.id ?? null);
              // over 没变就别造新对象，免得拖拽时每次 dragover 都重渲染整个面板
              setDrag((d) => (d && d.over !== over ? { ...d, over } : d));
            }}
            onDrop={(e) => {
              e.preventDefault();
              // 落点和上面 dragover 的指示一致：上半边插到本行前，下半边插到本行后（最后一行下半边=挪到末尾）
              const box = e.currentTarget.getBoundingClientRect();
              const topHalf = e.clientY < box.top + box.height / 2;
              drop(topHalf ? c.id : (list[i + 1]?.id ?? null));
            }}
            // 键盘也能挪：Alt + ↑ / ↓（面板打开时不抢全局快捷键，这里只在本行有焦点时生效）
            onKeyDown={(e) => {
              if (!e.altKey || (e.key !== "ArrowUp" && e.key !== "ArrowDown")) return;
              e.preventDefault();
              e.stopPropagation();
              move(i, e.key === "ArrowUp" ? i - 1 : i + 1);
            }}
          >
            <span className="preset-name">{presetComboTitle(c, keyPlatform)}</span>
            <KeyCaps keys={c.keys} platform={keyPlatform} />
            <span className="combo-actions">
              <button
                className="combo-act" disabled={i === 0}
                aria-label={t("combo.up")} title={t("combo.up")}
                onClick={() => move(i, i - 1)}
              >
                <IconArrowUp size={14} />
              </button>
              <button
                className="combo-act" disabled={i === list.length - 1}
                aria-label={t("combo.down")} title={t("combo.down")}
                onClick={() => move(i, i + 1)}
              >
                <IconArrowDown size={14} />
              </button>
              <button
                className="combo-act" aria-label={t("shortcuts.edit")} title={t("shortcuts.edit")}
                onClick={() => setRec({ editingId: c.id, keys: [...c.keys], name: isPresetMsgKey(c.name) ? "" : c.name })}
              >
                <IconPencil size={14} />
              </button>
              <button
                className={`combo-act danger${pendingDelete === c.id ? " armed" : ""}`}
                aria-label={t(pendingDelete === c.id ? "shortcuts.deleteConfirm" : "shortcuts.delete")}
                title={t(pendingDelete === c.id ? "shortcuts.deleteConfirm" : "shortcuts.delete")}
                onClick={() => {
                  if (pendingDelete === c.id) {
                    setPendingDelete(null);
                    write(list.filter((x) => x.id !== c.id));
                  } else {
                    setPendingDelete(c.id);
                  }
                }}
              >
                <IconTrash size={14} />
              </button>
            </span>
          </div>
        ))}
        {/* 列表末尾的空白也算落点：拖到最后一行下面就是挪到最后 */}
        {drag && (
          <div
            className={`preset-drop-tail${drag.over === null ? " over" : ""}`}
            onDragOver={(e) => {
              e.preventDefault();
              setDrag((d) => (d && d.over !== null ? { ...d, over: null } : d));
            }}
            onDrop={(e) => {
              e.preventDefault();
              drop(null);
            }}
          />
        )}
      </div>
      {rec ? (
        <Recorder
          // key 跟着编辑目标走：切换到另一条必须重挂载，否则录入框还留着上一条的状态，会把键存进错的组合
          key={rec.editingId ?? "new"}
          rec={rec}
          platform={keyPlatform}
          label={t("session.presetPanel")}
          namePlaceholder={t("combo.namePlaceholder")}
          // 和这套面板里已有的组合比：预设和自定义快捷键各存一份，跨列表的重名不管
          others={list.filter((c) => c.id !== rec.editingId)}
          onCancel={close}
          onSave={(name, keys) => {
            const id = rec.editingId;
            // 目标可能在录入期间被删掉了：当作新增保存，别把录好的键静默丢掉
            const exists = id !== null && list.some((c) => c.id === id);
            write(exists
              ? list.map((c) => (c.id === id ? { ...c, name, keys } : c))
              : [...list, { id: newId(), name, keys }]);
            close();
          }}
        />
      ) : (
        <button
          ref={addRef}
          className="dd-item combo-add"
          disabled={list.length >= MAX_PRESET_ITEMS}
          title={list.length >= MAX_PRESET_ITEMS ? t("shortcuts.limit", { max: MAX_PRESET_ITEMS }) : undefined}
          onClick={() => setRec({ editingId: null, keys: [], name: "" })}
        >
          <IconPlus size={15} />
          {t("shortcuts.add")}
        </button>
      )}
      {/* 恢复默认一直显示：哪怕把一套删空了（这次会话内），也还能一键找回内置的 */}
      <button
        className="dd-item preset-reset"
        title={t("session.presetResetTitle", { platform: t(`settings.platform.${platform}`) })}
        onClick={() => {
          store.setPresetCombos({ ...combos, [platform]: defaultPresetCombos()[platform] });
          setRec(null);
          setPendingDelete(null);
          setDrag(null);
        }}
      >
        {t("session.presetReset", { platform: t(`settings.platform.${platform}`) })}
      </button>
    </>
  );
}

/** 编辑器上面的平台标签：三个平台各一套，点一个切一套。默认停在当前被控端那套上 */
export function PresetPlatformTabs({ value, onChange }: { value: PresetPlatform; onChange: (p: PresetPlatform) => void }) {
  const t = useT();
  // 和键盘面板的「快捷键/设置」标签一致：方向键换标签并移动焦点，Home / End 到首 / 末
  const onKeyDown = (e: ReactKeyboardEvent<HTMLDivElement>) => {
    const i = PRESET_PLATFORMS.indexOf(value);
    const next = e.key === "ArrowRight" ? (i + 1) % PRESET_PLATFORMS.length
      : e.key === "ArrowLeft" ? (i - 1 + PRESET_PLATFORMS.length) % PRESET_PLATFORMS.length
      : e.key === "Home" ? 0
      : e.key === "End" ? PRESET_PLATFORMS.length - 1
      : null;
    if (next === null) return;
    e.preventDefault();
    const p = PRESET_PLATFORMS[next];
    onChange(p);
    document.getElementById(`preset-tab-${p}`)?.focus();
  };
  return (
    <div className="preset-tabs" role="tablist" aria-label={t("session.presetPanel")} onKeyDown={onKeyDown}>
      {PRESET_PLATFORMS.map((p) => (
        <button
          key={p}
          id={`preset-tab-${p}`}
          role="tab"
          aria-selected={p === value}
          tabIndex={p === value ? 0 : -1}
          className={`preset-tab${p === value ? " active" : ""}`}
          onClick={() => onChange(p)}
        >
          {t(`settings.platform.${p}`)}
        </button>
      ))}
    </div>
  );
}