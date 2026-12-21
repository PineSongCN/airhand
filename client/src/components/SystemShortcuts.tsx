import { useLayoutEffect, useState } from "react";
import { api } from "../lib/api";
import { useT } from "../lib/i18n";
import { pageFullscreen, SHORTCUT_MODES, type ShortcutMode, type ShortcutStatus } from "../lib/keyboard-lock";
import { OS } from "../lib/platform";
import type { RemoteSession } from "../lib/session";
import { IconCheck, IconKeyboard, IconWarn } from "./Icons";

// 只有 Windows 桌面版的 WebView2 能在保持原窗口大小的同时进入网页全屏并锁定键盘。
const WINDOWED = api.kind === "desktop" && OS === "win";
// Windows 桌面版另有原生低级键盘钩子（见 keygrab.rs）：在网页锁三模式之外多一个“悬停即接管”。
// 其它平台 / 网页版没有 KeyGrab 后端，不显示该项。
const PICK_MODES: readonly ShortcutMode[] = api.keyGrab ? [...SHORTCUT_MODES, "hover"] : SHORTCUT_MODES;

/** 只有能锁定键盘的画面才提供接管模式选择；菜单里靠它决定要不要画分隔线 */
export function canPickShortcutModes(s: { hostPlatform: string | null }): boolean {
  return WINDOWED && s.hostPlatform !== "ios";
}

export function ShortcutPicker({ s }: { s: RemoteSession }) {
  const t = useT();
  if (!canPickShortcutModes(s)) return null;
  return (
    <>
      <fieldset className="shortcut-modes" aria-describedby="shortcut-hint">
        <legend className="dd-title">{t("shortcuts.title")}</legend>
        {PICK_MODES.map((mode) => (
          <label key={mode} className="dd-item toggle">
            {t(`shortcuts.${mode}`)}
            <input type="radio" className="visually-hidden" name="shortcuts" value={mode} checked={s.shortcutMode === mode}
              onChange={() => s.setShortcutMode(mode)} />
            <IconCheck className="choice-check" />
          </label>
        ))}
        <div id="shortcut-hint" className="dd-foot muted small">{t("shortcuts.hint")}</div>
      </fieldset>
    </>
  );
}

/** 主窗口和每个独立窗口只管自己的画面。仅观看、等首帧、重连时不占用快捷键。 */
export function SystemShortcuts({ s, screen, fullscreen }: {
  s: RemoteSession; screen: HTMLElement; fullscreen: boolean;
}) {
  const t = useT();
  const [status, setStatus] = useState<ShortcutStatus>("off");
  const mode = !s.canCaptureKeyboard ? "local" : WINDOWED ? s.shortcutMode : "fullscreen";
  useLayoutEffect(() => {
    setStatus("off");
    return pageFullscreen(screen.ownerDocument).bind(screen, mode, setStatus);
  }, [screen, mode]);

  if (fullscreen || mode !== "focus" || status === "off") return null;
  return status === "locked" ? (
    <span className="badge" role="status" title={t("shortcuts.hint")}><IconKeyboard size={15} />{t("shortcuts.locked")}</span>
  ) : (
    <span className="badge warn" role="status"><IconWarn size={15} />{t("shortcuts.failed")}</span>
  );
}
