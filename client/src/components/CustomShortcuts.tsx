// 键盘面板里的"自定义快捷键"：用户录一组键存下来，之后点一下就发给对方（sendCombo）。
// 存本机（store.customCombos → localStorage），录入时的按键在录制框里捕获，不会漏给远程画面。
import { useEffect, useRef, useState } from "react";
import { useT } from "../lib/i18n";
import {
  comboTitle, formatCombo, isKeyCode, isModifierCode, keyLabel, MAX_CUSTOM_COMBOS, MAX_NAME, newId, sameComboKeys, withKey,
} from "../lib/custom-combos";
import type { RemoteSession } from "../lib/session";
import { store, useStore } from "../lib/store";
import { IconPencil, IconPlus, IconTrash } from "./Icons";

/** 一组键显示成键帽（预设列表和自定义列表共用） */
export function KeyCaps({ keys, platform }: { keys: string[]; platform?: string | null }) {
  return (
    <span className="kbd-row">
      {keys.map((code, i) => (
        <kbd key={`${code}-${i}`} className="kbd">{keyLabel(code, platform)}</kbd>
      ))}
    </span>
  );
}

export type Recording = { editingId: string | null; keys: string[]; name: string };

export function CustomShortcuts({ s, onSend }: { s: RemoteSession; onSend: () => void }) {
  const t = useT();
  const combos = useStore((st) => st.customCombos);
  const [rec, setRec] = useState<Recording | null>(null);
  // 删除分两步：第一次点进入"待确认"，几秒内再点一次才真删，防误触丢掉手录的组合
  const [pendingDelete, setPendingDelete] = useState<string | null>(null);
  const addRef = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    if (!pendingDelete) return;
    const timer = setTimeout(() => setPendingDelete(null), 2500);
    return () => clearTimeout(timer);
  }, [pendingDelete]);
  const close = () => {
    setRec(null);
    // "添加"按钮要在 setRec 生效后才重新挂载，下一拍才能把焦点还给它
    setTimeout(() => addRef.current?.focus(), 0);
  };

  return (
    <>
      <div className="dd-title">{t("session.customShortcuts")}</div>
      {combos.map((c) => (
        <div key={c.id} className="combo-row">
          <button
            className="combo-send"
            onClick={() => { s.sendCombo(c.keys); onSend(); }}
          >
            <span className="combo-name">{comboTitle(c, s.hostPlatform)}</span>
            <KeyCaps keys={c.keys} platform={s.hostPlatform} />
          </button>
          <span className="combo-actions">
            <button
              className="combo-act" aria-label={t("shortcuts.edit")} title={t("shortcuts.edit")}
              onClick={() => setRec({ editingId: c.id, keys: [...c.keys], name: c.name })}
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
                  store.setCustomCombos(combos.filter((x) => x.id !== c.id));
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
      {rec ? (
        <Recorder
          // key 跟着编辑目标走：切换到另一条必须重挂载，否则录入框还留着上一条的状态，会把键存进错的组合
          key={rec.editingId ?? "new"}
          rec={rec}
          platform={s.hostPlatform}
          others={combos.filter((c) => c.id !== rec.editingId)}
          onCancel={close}
          onSave={(name, keys) => {
            const id = rec.editingId;
            // 目标组合可能在录入期间被删掉了：当作新增保存，别把录好的键静默丢掉
            const exists = id !== null && combos.some((c) => c.id === id);
            store.setCustomCombos(exists
              ? combos.map((c) => (c.id === id ? { ...c, name, keys } : c))
              : [...combos, { id: newId(), name, keys }]);
            close();
          }}
        />
      ) : (
        <button
          ref={addRef}
          className="dd-item combo-add"
          disabled={combos.length >= MAX_CUSTOM_COMBOS}
          title={combos.length >= MAX_CUSTOM_COMBOS ? t("shortcuts.limit", { max: MAX_CUSTOM_COMBOS }) : undefined}
          onClick={() => setRec({ editingId: null, keys: [], name: "" })}
        >
          <IconPlus size={15} />
          {t("shortcuts.add")}
        </button>
      )}
    </>
  );
}

/**
 * 录入框：按下的键都记在这里（不进远程画面、不触发浏览器和全局快捷键）。
 * Enter 保存、Esc 取消；Tab 和其它键一样被录进组合。自定义快捷键和预设面板的编辑器都用它。
 */
export function Recorder({ rec, platform, others, label, namePlaceholder, onSave, onCancel }: {
  rec: Recording;
  /** 对方平台：键帽上的修饰键名字跟着它（Mac 上 Meta 显示 ⌘） */
  platform: string | null;
  /** 查重时和这些组合比（不含正在编辑的那条） */
  others: { keys: string[] }[];
  /** 录入框的无障碍名字，默认是"自定义快捷键" */
  label?: string;
  /** 名字输入框的占位符，默认是"名称（可选）" */
  namePlaceholder?: string;
  onSave: (name: string, keys: string[]) => void;
  onCancel: () => void;
}) {
  const t = useT();
  const [keys, setKeys] = useState(rec.keys);
  const [name, setName] = useState(rec.name);
  const [error, setError] = useState<string | null>(null);
  const boxRef = useRef<HTMLDivElement>(null);
  useEffect(() => { boxRef.current?.focus(); }, []);

  const valid = keys.length > 0 && !keys.every(isModifierCode);
  const duplicate = valid && others.some((c) => sameComboKeys(c.keys, keys));
  const save = () => {
    if (!valid) return setError(t("shortcuts.needKey"));
    if (duplicate) return setError(t("shortcuts.duplicate"));
    onSave(name.trim(), keys);
  };

  const onKeyDown = (e: React.KeyboardEvent) => {
    // Esc 在录入框任何位置（包括按钮上）都只取消录制：不能传给菜单，否则整个面板关掉、录好的键丢了
    if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      return onCancel();
    }
    // 焦点在按钮或名字输入框上时交给它们自己（Enter 激活按钮、输入名字）
    if (e.target !== e.currentTarget) return;
    // 录入期间的按键都属于这组快捷键：不让浏览器和全局快捷键抢走，也不发给远程画面
    e.preventDefault();
    e.stopPropagation();
    if (e.key === "Enter") return save();
    if (e.repeat || !e.code || !isKeyCode(e.code)) return;
    setError(null);
    setKeys((prev) => withKey(prev, e.code));
  };

  return (
    <div
      className="recorder" ref={boxRef} tabIndex={0} role="group" aria-label={label ?? t("session.customShortcuts")}
      onKeyDown={onKeyDown}
      // 点录制框的空白处（键帽、提示）回到录入状态；点在按钮、输入框上不算
      onPointerDown={(e) => {
        if (!(e.target as HTMLElement).closest("button, input")) boxRef.current?.focus();
      }}
    >
      <div className="recorder-keys">
        {keys.length > 0
          ? <KeyCaps keys={keys} platform={platform} />
          : <span className="rec-prompt"><span className="rec-dot" />{t("shortcuts.recording")}</span>}
      </div>
      <div className="recorder-hint muted small">{t("shortcuts.recordHint")}</div>
      {(error ?? (duplicate ? t("shortcuts.duplicate") : null)) && (
        <div className="recorder-error" role="alert">{error ?? t("shortcuts.duplicate")}</div>
      )}
      <input
        className="text-input recorder-name"
        value={name}
        maxLength={MAX_NAME}
        placeholder={formatCombo(keys, platform) || namePlaceholder || t("shortcuts.namePlaceholder")}
        onChange={(e) => setName(e.target.value)}
        // 名字里的按键不算快捷键；Enter 保存、Esc 取消（和录制区一致）
        onKeyDown={(e) => {
          e.stopPropagation();
          if (e.key === "Escape") onCancel();
          else if (e.key === "Enter") save();
        }}
      />
      <div className="recorder-actions">
        <button className="ghost-btn small" disabled={keys.length === 0}
          onClick={() => { setKeys([]); setError(null); boxRef.current?.focus(); }}>
          {t("shortcuts.clearKeys")}
        </button>
        <span className="spacer" />
        <button className="ghost-btn small" onClick={onCancel}>{t("shortcuts.cancel")}</button>
        <button className="primary-btn small" disabled={!valid || duplicate} onClick={save}>
          {t("shortcuts.save")}
        </button>
      </div>
    </div>
  );
}