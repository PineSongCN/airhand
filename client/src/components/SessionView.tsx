import {
  type KeyboardEvent as ReactKeyboardEvent,
  type ReactNode,
  lazy,
  Suspense,
  useCallback,
  useEffect,
  useId,
  useLayoutEffect,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";
import { closeTab, fmtCode, openSession, toggleFullscreen } from "../lib/actions";
import { watchLocalScreen } from "../lib/local-screen";
import { ORIENTATIONS } from "../lib/connection-form";
import { api, MOUSE_MODES, type MouseMode } from "../lib/api";
import { type MsgKey, t, useT } from "../lib/i18n";
import { LocalFiles } from "../lib/files";
import { gamepads } from "../lib/gamepad";
import { OS } from "../lib/platform";
import { errorText, gamepadHint, noticeText, sessionStateText } from "../lib/messages";
import { CODEC_LABEL } from "../lib/presets";
import { SCROLL_STYLES } from "../lib/scroll-style";
import {
  isDefaultModifierMap,
  MODIFIER_KINDS,
  targetOf,
  type ModifierKind,
} from "../lib/modifier-map";
import { SCALE_MODES, ZOOM_LEVELS, type RemoteSession, type ScaleMode } from "../lib/session";
import { store, useSession, useSessionTitle, useStore, type Session } from "../lib/store";
import {
  IconAppWindow,
  IconArrowLeft,
  IconCamera,
  IconChevron,
  IconClipboard,
  IconClose,
  IconController,
  IconCpu,
  IconEye,
  IconFit,
  IconGamepad,
  IconGrid,
  IconKeyboard,
  IconLock,
  IconMic,
  IconMicOff,
  IconMonitor,
  IconExtension,
  IconFolder,
  IconMouse,
  IconPointer,
  IconPlus,
  IconPopIn,
  IconPopOut,
  IconPower,
  IconShield,
  IconShieldOff,
  IconSliders,
  IconVolume,
  IconVolumeOff,
  IconWarn,
} from "./Icons";
import { Popover } from "./Popover";
import { CustomShortcuts, KeyCaps } from "./CustomShortcuts";
import { presetComboTitle, presetPlatformFor } from "../lib/preset-combos";
import { DeviceUnlockDialog } from "./DeviceUnlockDialog";

import { RouteIndicator } from "./Route";
import { SessionOverlay } from "./SessionOverlay";
import { canPickShortcutModes, ShortcutPicker, SystemShortcuts } from "./SystemShortcuts";
import { SessionToolbar, ToolbarControls } from "./SessionToolbar";
import { QualityPanel, fmtKbps } from "./QualityPanel";
import { VirtualDisplayPanel } from "./VirtualDisplayPanel";
import { VirtualDisplayAddDialog } from "./VirtualDisplayAddDialog";
import { ExtensionPositionPicker } from "./ExtensionPositionPicker";

// 文件面板只有桌面版用得了（系统文件对话框是 Tauri 插件），网页控制台里没有入口
const FilePanel = lazy(() => import("./FilePanel"));
import { ApplicationPicker, ApplicationStatus, DetachedApplication } from "./ApplicationPanel";
import { AnnotationPanel, AnnotationToggle } from "./Annotation";

/** 把会话的 canvas 挂到当前位置（同一时刻只会挂在一个地方） */
export function CanvasHost({ s, interactive }: { s: RemoteSession; interactive: boolean }) {
  const ref = useRef<HTMLDivElement>(null);
  const scrollStyle = useStore((st) => st.scrollStyle);
  useLayoutEffect(() => {
    const el = ref.current!;
    s.attach(el);
    s.setInteractive(interactive);
    s.screen.tabIndex = interactive ? 0 : -1;
    if (interactive) s.focus();
    return () => {
      s.setInteractive(false);
      s.detach();
    };
  }, [s, interactive]);
  const native = interactive && s.scaleMode === "native";
  // 自动滚动、边缘滚动时不显示滚动条（见 scroll-style.ts）
  return <div ref={ref} className={`canvas-host ${native ? "native" : ""} ${native && !s.annotating && s.zoom === 1 && scrollStyle !== "bar" ? "auto-scroll" : ""}`} />;
}

/** 会话住在独立窗口里时主窗口里的占位：界面和画面都在那边，这里只给一个切过去的入口（见 lib/session.ts 的 hosted） */
export function HostedPlaceholder({ s }: { s: RemoteSession }) {
  const t = useT();
  return (
    <div className="session-view">
      <div className="stage-overlay">
        <div className="overlay-card">
          <h2 className="overlay-title">{t("session.hostedInWindow")}</h2>
          <div className="overlay-actions">
            <button type="button" className="primary-btn" onClick={() => s.focusHostWindow()}>{t("apps.focus")}</button>
          </div>
        </div>
      </div>
    </div>
  );
}

/** 修饰键映射面板里的名字（本机的和对方的都用这一套：Ctrl / Alt / ⌘ / Shift） */
const MODIFIER_LABEL: Record<ModifierKind, MsgKey> = {
  ctrl: "modifier.ctrl",
  alt: "modifier.alt",
  meta: "modifier.meta",
  shift: "modifier.shift",
};

type Menu =
  | null
  | "quality"
  | "mouse"
  | "scale"
  | "keys"
  | "display"
  | "virtualDisplay"
  | "clipboard"
  | "audio"
  | "mic"
  | "camera"
  | "privacy"
  | "gamepad"
  | "sessions";

/** 鼠标模式的图标（工具栏的鼠标按钮显示现在的） */
const MOUSE_ICONS: Record<MouseMode, typeof IconMouse> = { auto: IconMouse, desktop: IconPointer, game: IconGamepad };

export function SessionView({ s }: { s: RemoteSession }) {
  const hostMuteId = useId();
  // 订阅语言切换（文案直接用导入的 t）
  useT();
  useSession(s);
  const consoleImmersive = useStore((st) => st.immersive);
  // 住在独立窗口里时全屏的是那个窗口自己（见 lib/popout.ts 的 fullscreen）；主窗口的 immersive 只管主窗口
  const immersive = s.hostWindow?.fullscreen ?? consoleImmersive;
  const multi = useStore((st) => st.sessions.length > 1);
  const title = useSessionTitle(s);
  const [menu, setMenu] = useState<Menu>(null);
  // 锁屏横幅里的"解锁设置"对话框（凭据按设备存在控制端，见 DeviceUnlockDialog）
  const [unlockSettings, setUnlockSettings] = useState(false);
  // 加号的配置弹窗：点加号先在这里配好「即将新加的这一块」，确认才发命令（见 VirtualDisplayAddDialog）
  const [addDisplay, setAddDisplay] = useState(false);
  // 键盘面板分两页：快捷键（发送动作）和设置（接管模式、修饰键映射）
  const [keysTab, setKeysTab] = useState<"shortcuts" | "settings">("shortcuts");
  // 「快捷键」页那一列永远发往当前被控端：固定用主机平台那套预设（默认快捷键面板在主设置页里配置，见 PresetCombosPanel）
  const hostPresetPlatform = presetPlatformFor(s.hostPlatform, s.hostOs);
  const presets = useStore((st) => st.presetCombos)[hostPresetPlatform];
  // 标签条上左右方向键换页并移动焦点，Home / End 到首 / 末标签
  const onKeysTabKeyDown = (e: ReactKeyboardEvent<HTMLDivElement>) => {
    const next = e.key === "ArrowLeft" || e.key === "ArrowRight"
      ? (keysTab === "shortcuts" ? "settings" : "shortcuts")
      : e.key === "Home" ? "shortcuts" : e.key === "End" ? "settings" : null;
    if (!next) return;
    e.preventDefault();
    setKeysTab(next);
    // 界面可能 portal 在独立窗口里（见 components/PopoutView.tsx 的 HostView）：要用那一页的 document 找
    e.currentTarget.ownerDocument.getElementById(`keys-tab-${next}`)?.focus();
  };
  // 布局生效时对方停发单屏那条状态（见 VirtualDisplayPanel 的头注释），两样都没有了才收起菜单
  useEffect(() => {
    if (!s.virtualDisplay && !s.virtualLayout && menu === "virtualDisplay") setMenu(null);
  }, [s.virtualDisplay, s.virtualLayout, menu]);
  useEffect(() => {
    if (s.viewOnly) {
      setMenu(null);
      setDropping(false);
    }
  }, [s.viewOnly]);
  const [toast, setToast] = useState<string | null>(null);
  const wasAnnotating = useRef(false);
  useEffect(() => {
    // 被控端锁屏或无法显示标注：提示接下来的点击会恢复为操作。
    if (wasAnnotating.current && !s.annotationGeneration && s.state === "live" && !s.viewOnly && !s.privacyWanted) {
      setToast(t("annotation.unavailable"));
    }
    wasAnnotating.current = s.annotating;
  }, [s, s.annotating, s.annotationGeneration]);
  // 这里接着的手柄（接上、拔掉时刷新）
  useSyncExternalStore(gamepads.subscribe, gamepads.getVersion);
  const pads = gamepads.pads;
  /** 正在往画面上拖文件 */
  const [dropping, setDropping] = useState(false);
  // 菜单关掉后键盘回到远程画面（例如按 Esc 关掉画质面板后接着打字）
  const closeMenu = useCallback(() => {
    setMenu(null);
    s.focus();
  }, [s]);
  const toggleMenu = (m: Menu) => setMenu((cur) => (cur === m ? null : m));

  const followScreen = s.extension?.follow && s.extensionRotatable && s.extensionState === "on" && s.state === "live" && s.sid !== null;
  useEffect(() => {
    if (followScreen) return watchLocalScreen(({ width, height }) => {
      if (s.extension?.follow && width !== height) s.orientExtension(width > height);
    });
  }, [s, followScreen, s.extension?.width]);

  useEffect(() => {
    if (!toast) return;
    const t = window.setTimeout(() => setToast(null), 2400);
    return () => clearTimeout(t);
  }, [toast]);

  // 第一次锁定鼠标时（自动模式里被控端隐藏光标、进入游戏模式）提示怎么放开：
  // 全屏时 Esc 发给了对方，指针也碰不到屏幕边缘叫出工具栏
  const pointerLocked = s.pointerLocked;
  const lockHinted = useRef(false);
  useEffect(() => {
    if (!pointerLocked || lockHinted.current) return;
    lockHinted.current = true;
    setToast(t("session.mouseLocked"));
  }, [pointerLocked]);

  const fullscreen = async () => {
    setMenu(null);
    // 住在独立窗口里时全屏的是那个窗口（网页全屏、键盘锁定、窗口全屏都对着它），不是主窗口
    const win = s.hostWindow;
    if (win) await win.setFullscreen(!win.fullscreen);
    else await toggleFullscreen();
    s.focus();
  };

  const typeClipboard = async () => {
    try {
      const text = await api.localClipboardText();
      if (!text) return setToast(t("session.noClipboard"));
      s.sendText(text);
      setToast(t("session.typed", { n: text.length }));
    } catch (e) {
      setToast(errorText(e));
    }
    s.focus();
  };

  const st = s.stats;
  const live = s.state === "live";
  const fileMode = s.mode === "file";
  const canSendCamera = !s.viewOnly && s.cameraState !== null && s.cameraState !== "unsupported";
  const canOutputScreen = api.kind === "desktop" && OS !== "mac" && !s.application;
  const videoOn = s.cameraEnabled || s.screenEnabled;
  const videoProblem = s.cameraError || [s.cameraState, s.screenState].some(
    (state) => state && !["available", "ready", "streaming"].includes(state));
  const videoLabel = t(s.cameraEnabled ? "camera.sharing" : s.screenEnabled ? "camera.outputOn" : "camera.title");
  const notice = s.privacyWarning ? privacyHint(s) : s.notice && noticeText(s.notice, s.hostPlatform);
  const privacyLabel = s.privacyState === "screenOnly" ? t("privacy.screenOnly")
    : s.privacyState === "on" ? t("session.privacyOn") : t("session.privacy");
  const detachedApp = s.application && s.isPopped(0);
  useEffect(() => {
    if (s.appPopupBlocked) setToast(t("apps.blocked"));
  }, [s.appPopupBlocked]);
  // 独立窗口没开成（被拦住、空白页没就绪）：会话留在标签里，说一声（见 lib/session.ts 的 hostOpenFailed）
  useEffect(() => {
    if (s.hostOpenFailed) setToast(t("session.popOutFailed"));
  }, [s.hostOpenFailed]);
  const MouseIcon = MOUSE_ICONS[s.mouseMode];
  const rtt = st.rttMs != null ? Math.round(st.rttMs) : null;
  const rttClass = rtt == null ? "" : rtt < 60 ? "good" : rtt < 150 ? "ok" : "bad";
  // 加号点了会被对方静默拒绝的几种情况（失败通知 n(9) 已经删了，拒了是什么都收不到的）：
  // 多人共用、防窥（屏保或布局被推迟）、到上限。没能力（0）的连按钮都不显示
  const addBlocked = s.virtualLayout?.state === "shared" ? t("virtual.shared")
    : s.virtualLayout?.state === "deferred" ? t("session.virtualDisplayDeferredBlocked")
    : s.privacySaverBlocksAdd ? t("session.virtualDisplaySaverBlocked")
    : s.virtualDisplayCount >= s.virtualDisplayLimit ? t("session.virtualDisplayLimit")
    : null;

  return (
    <div className="session-view">
      <SessionToolbar fullscreen={immersive}>
        {/* 像浏览器的地址栏：连的是哪台、现在怎么样 */}
        <div className="addr">
          {immersive && multi ? (
            // 全屏时看不到标签栏：在这里切换到其它连接
            <div className="menu-anchor addr-switch">
              <button
                className={`addr-title switcher ${menu === "sessions" ? "on" : ""}`}
                title={t("session.switchSession")}
                aria-expanded={menu === "sessions"}
                onClick={() => toggleMenu("sessions")}
              >
                <span className={`dot ${s.state}`} />
                <span className="host" title={title}>{title}</span>
                <IconChevron size={14} />
              </button>
              {menu === "sessions" && <SessionSwitcher current={s} onClose={closeMenu} />}
            </div>
          ) : (
            <div className="addr-title">
              <span className={`dot ${s.state}`} />
              <h1 className="host" title={title}>{s.application ? `${s.appWindow?.title ?? t("connect.application")} · ${title}` : title}</h1>
            </div>
          )}
          <span
            className="addr-code"
            title={s.safety ? `${t("session.safety", { code: s.safety })} · ${t("session.safetyHint")}` : undefined}
          >
            {fmtCode(s.code)}
          </span>
          {/* 显示器标签在控制码右边常显：点哪个看哪个（放到单独窗口里的点它切过去）。
              文件传输模式没有画面，显示器一类的都不显示 */}
          {!fileMode && <>
            <DisplayTabs s={s} onToast={setToast} />
            {/* 新增虚拟显示器：显示器标签右边的加号按钮。对方能力为 0（补不了：手机 / macOS /
                没装驱动的旧版本，或装的是不支持布局的老驱动）就不显示，免得点了白等；
                点下去先弹配置窗、确认才发命令（见 VirtualDisplayAddDialog）。
                对方会静默拒绝的几种情况置灰按钮、点击说明原因（见上面的 addBlocked） */}
            {s.maxVirtualDisplays > 0 && (
            <button
              className={`display-add ${s.addingVirtualDisplay ? "busy" : ""} ${addBlocked ? "blocked" : ""}`}
              type="button"
              title={addBlocked ?? t("session.addVirtualDisplay")}
              aria-label={t("session.addVirtualDisplayShort")}
              aria-disabled={addBlocked ? true : undefined}
              disabled={s.addingVirtualDisplay}
              onClick={() => { if (addBlocked) setToast(addBlocked); else setAddDisplay(true); }}
            >
              <IconPlus size={16} />
            </button>
            )}
          </>}

          <div className="addr-stats">
            {fileMode ? (
              <span className={`rtt ${rttClass}`}>{rtt != null ? `${rtt} ms` : "— ms"}</span>
            ) : live && s.application && !s.appWindow ? null : live ? (
              <>
                <span title={s.metalFps == null ? undefined : `Metal: ${Math.round(s.metalFps)} fps`}>{Math.round(st.fps)} fps</span>
                <span>{fmtKbps(st.kbps)}</span>
                <span className={`rtt ${rttClass}`}>{rtt != null ? `${rtt} ms` : "— ms"}</span>
                {s.syncActive && s.syncStats.videoDelayMs >= 5 && (
                  <span className="muted" title={t("session.syncTitle")}>
                    {t("session.sync", { ms: Math.round(s.syncStats.videoDelayMs) })}
                  </span>
                )}
                {st.width > 0 && (
                  <span className="muted stat-res">
                    {st.width}×{st.height}
                  </span>
                )}
              </>
            ) : (
              <span className="muted">{sessionStateText(s)}</span>
            )}
          </div>
          {live && st.direct !== null && <RouteIndicator direct={st.direct} route={st.route} target={s} />}
          {!fileMode && s.encoder && live && (
            <span className={`tag ${s.encoder.hardware ? "hw" : ""}`} title={s.encoder.name}>
              <IconCpu size={13} />
              <span className="tag-text">
                {CODEC_LABEL[s.encoder.codec]} · {s.encoder.hardware ? t("session.hwEncoding") : t("session.swEncoding")}
              </span>
            </span>
          )}
        </div>

        <div className="tb-right">
          {!fileMode && <SystemShortcuts s={s} screen={s.screen} fullscreen={immersive} />}
          {/* 整台会话放进独立窗口（一台主机一个窗口，见 lib/session.ts 的 openHostWindow）。
              已经住在窗口里时不显示：那个窗口里的界面就是这棵 SessionView。
              正在开的时候置灰，免得连点开出两个窗口 */}
          {live && s.mode === "desktop" && !s.application && !s.extension && !s.hosted && (
            <button type="button" className="tb-btn icon" aria-label={t("session.hostWindow")}
              title={t("session.hostWindow")}
              disabled={!s.canHostWindow()}
              onClick={() => { if (!s.openHostWindow()) setToast(t("session.popOutFailed")); }}>
              <IconPopOut size={17} />
            </button>
          )}
          {/* 已经在独立窗口里：放回标签（用系统按钮关掉窗口也是放回，见 lib/session.ts 的 closeHostWindow） */}
          {s.hosted && (
            <button type="button" className="tb-btn icon" aria-label={t("session.dockWindow")}
              title={t("session.dockWindow")}
              onClick={() => {
                store.setView(s.id);
                s.closeHostWindow();
                window.focus();
              }}>
              <IconPopIn size={17} />
            </button>
          )}
          {live && s.viewOnlyLocked === false && !fileMode ? (
            <button type="button" className={`tb-btn ${s.viewOnly ? "" : "icon"}`}
              aria-pressed={s.viewOnly} aria-label={t("connect.viewOnly")} disabled={s.viewOnlyPending}
              title={t(s.viewOnly ? "session.resumeControl" : "session.watchOnly")}
              onClick={() => { s.setViewOnly(!s.viewOnly); closeMenu(); }}>
              <IconEye size={18} />
              {s.viewOnly && <span>{t("connect.viewOnly")}</span>}
            </button>
          ) : s.viewOnly && (
            <span className="badge" role="status"
              title={t(s.hostPlatform === "ios" ? "notice.iosViewOnly" : "connect.viewOnlyTip")}>
              <IconEye size={16} />{t(s.viewOnlyLocked ? "session.watchLocked" : "connect.viewOnly")}
            </span>
          )}
          {live && s.mode === "desktop" && s.hostPlatform === "windows" && (
            <button className="tb-btn icon" title={t("apps.alongside")} aria-label={t("apps.alongside")}
              onClick={() => void openSession(s.code, s.settings, { mode: "application", server: s.server })}>
              <IconAppWindow size={18} />
            </button>
          )}
          {live && s.appWindow && (
            <>
              <button className="tb-btn" title={t("apps.switch")} aria-label={t("apps.switch")} onClick={() => s.listApplications()}>
                <IconArrowLeft size={17} /><span>{t("apps.switch")}</span>
              </button>
              {!detachedApp && (
                <button className="tb-btn icon" title={t("session.popOut")} aria-label={t("session.popOut")}
                  onClick={() => { if (!s.popOut(0)) setToast(t("apps.blocked")); }}>
                  <IconPopOut size={17} />
                </button>
              )}
            </>
          )}
          {/* 布局生效时对方停发单屏那条状态（见 VirtualDisplayPanel 的头注释），
              所以两样有一个就得挂得住面板：只看 s.virtualDisplay 的话，加了屏面板就消失了 */}
          {!fileMode && (s.virtualDisplay || s.virtualLayout) && (
            <div className="menu-anchor">
              <button className="tb-btn" title={t("virtual.title")} aria-label={t("virtual.title")} aria-expanded={menu === "virtualDisplay"}
                disabled={!live} onClick={() => toggleMenu("virtualDisplay")}>
                <IconMonitor size={17} /><span className="tb-label">{t("virtual.title")}</span><IconChevron size={14} />
              </button>
              {menu === "virtualDisplay" && (
                <Dropdown onClose={closeMenu}>
                  {/* 目标态变了才重挂：重挂会把面板里的草稿恢复成对方报的样子 */}
                  <VirtualDisplayPanel s={s} key={JSON.stringify(s.virtualLayout?.monitors.length
                    ? s.virtualLayout.monitors : s.virtualDisplay?.settings)} />
                </Dropdown>
              )}
            </div>
          )}
          {s.extension && (
            <div className="menu-anchor">
              <button className="tb-btn" title={t("connect.extension")} aria-expanded={menu === "display"}
                disabled={!live || s.extensionState !== "on"}
                onClick={() => toggleMenu("display")}>
                <IconExtension size={16} /><span>{t("connect.extension")} · {s.extension.width}×{s.extension.height}</span>
                <IconChevron size={14} />
              </button>
              {menu === "display" && (
                <Dropdown onClose={closeMenu} className="display-menu">
                  {s.extensionPositionSupported && (
                    <ExtensionPositionPicker value={s.extension.position}
                      disabled={!live || s.extensionState !== "on" || s.extensionShared}
                      onChange={(position) => s.setExtensionPosition(position)} />
                  )}
                  {s.extensionRotatable && ORIENTATIONS.map((mode) => (
                    <button key={mode} className={`dd-item ${s.extensionOrientation === mode ? "active" : ""}`}
                      aria-pressed={s.extensionOrientation === mode}
                      onClick={() => { s.setExtensionOrientation(mode); closeMenu(); }}>
                      {t(`extension.${mode}`)}
                    </button>
                  ))}
                  {(s.extensionShared || !s.extensionPositionSupported) && (
                    <div className="dd-foot muted small">{t(s.extensionShared ? "extension.shared" : "extension.update")}</div>
                  )}
                  <div className="dd-foot muted small">{t("extension.on")}</div>
                </Dropdown>
              )}
            </div>
          )}
          {/* 文件传输模式不传画面，没有画质可调 */}
          {!fileMode && <div className="menu-anchor">
            <button className="tb-btn" title={t("quality.title")} aria-label={t("session.quality")}
              aria-expanded={menu === "quality"} onClick={() => toggleMenu("quality")}>
              <IconSliders size={17} />
              <span className="tb-label">{t("session.quality")}</span>
            </button>
            {menu === "quality" && <QualityPanel s={s} onClose={closeMenu} />}
          </div>}
          <AnnotationToggle s={s} screen={s.screen} />

          {s.mode === "desktop" && <div className="menu-anchor">
            <button className="tb-btn icon" aria-expanded={menu === "keys"} title={t("session.shortcuts")}
              aria-label={t("session.shortcuts")} onClick={() => toggleMenu("keys")}>
              <IconKeyboard size={17} />
            </button>
            {menu === "keys" && (
              <Dropdown onClose={closeMenu} className="keys-menu">
                {s.hostActions.length > 0
                  ? // 手机：系统操作（返回、主页……），对方列出了哪些就显示哪些
                    <div className="keys-plain">
                      {s.hostActions.map((a) => (
                        <button
                          key={a}
                          className="dd-item"
                          onClick={() => {
                            s.sendSystem(a);
                            closeMenu();
                            s.focus();
                          }}
                        >
                          {t(`action.${a}` as const)}
                        </button>
                      ))}
                      {canPickShortcutModes(s) && <div className="dd-sep" />}
                      <ShortcutPicker s={s} />
                    </div>
                  : <>
                      <div className="keys-tabs" role="tablist" aria-label={t("session.shortcuts")}
                        onKeyDown={onKeysTabKeyDown}>
                        <button
                          id="keys-tab-shortcuts" role="tab" aria-controls="keys-pane-shortcuts"
                          aria-selected={keysTab === "shortcuts"} tabIndex={keysTab === "shortcuts" ? 0 : -1}
                          className={`keys-tab${keysTab === "shortcuts" ? " active" : ""}`}
                          onClick={() => setKeysTab("shortcuts")}
                        >
                          <IconKeyboard size={15} />{t("keys.tabShortcuts")}
                        </button>
                        <button
                          id="keys-tab-settings" role="tab" aria-controls="keys-pane-settings"
                          aria-selected={keysTab === "settings"} tabIndex={keysTab === "settings" ? 0 : -1}
                          className={`keys-tab${keysTab === "settings" ? " active" : ""}`}
                          onClick={() => setKeysTab("settings")}
                        >
                          <IconSliders size={15} />{t("keys.tabSettings")}
                        </button>
                      </div>
                      <div className="keys-scroll">
                        {keysTab === "shortcuts" ? (
                          <div key="shortcuts" className="keys-pane" role="tabpanel" id="keys-pane-shortcuts"
                            aria-labelledby="keys-tab-shortcuts" tabIndex={0}>
                            <div className="dd-title">{t("session.presets")}</div>
                            {presets.map((c) => (
                              <button
                                key={c.id}
                                className="dd-item combo"
                                onClick={() => {
                                  s.sendCombo(c.keys);
                                  closeMenu();
                                  s.focus();
                                }}
                              >
                                <span>{presetComboTitle(c, s.hostPlatform)}</span>
                                <KeyCaps keys={c.keys} platform={s.hostPlatform} />
                              </button>
                            ))}
                            <CustomShortcuts s={s} onSend={() => { closeMenu(); s.focus(); }} />
                          </div>
                        ) : (
                          <div key="settings" className="keys-pane" role="tabpanel" id="keys-pane-settings"
                            aria-labelledby="keys-tab-settings" tabIndex={0}>
                            <ShortcutPicker s={s} />
                            <div className="dd-sep" />
                            <div className="dd-title">{t("session.modifiers")}</div>
                            <div className="dd-foot muted small">{t("session.modifierHint")}</div>
                            {MODIFIER_KINDS.map((kind) => (
                              <label key={kind} className="dd-item modifier">
                                <span>{t(MODIFIER_LABEL[kind])}</span>
                                <select
                                  className="dd-select"
                                  value={targetOf(s.modifierMap, kind)}
                                  onChange={(e) => s.setModifierKind(kind, e.target.value as ModifierKind)}
                                  // 方向键、Esc 不要传到画面上，也不要关掉菜单（选完接着选下一行）
                                  onKeyDown={(e) => e.stopPropagation()}
                                >
                                  {MODIFIER_KINDS.map((target) => (
                                    <option key={target} value={target}>
                                      {t(MODIFIER_LABEL[target])}
                            </option>
                                  ))}
                                </select>
                              </label>
                            ))}
                            {!isDefaultModifierMap(s.modifierMap) && (
                              <button
                                className="dd-item"
                                onClick={() => {
                                  s.resetModifierMap();
                                  s.focus();
                                  closeMenu();
                                }}
                              >
                                {t("session.modifierReset")}
                              </button>
                            )}
                          </div>
                        )}
                      </div>
                    </>}
              </Dropdown>
            )}
          </div>}

          {s.mode === "desktop" && <div className="menu-anchor">
            <button
              className="tb-btn icon" aria-expanded={menu === "clipboard"}
              title={t("session.clipboard")}
              aria-label={t("session.clipboard")}
              onClick={() => toggleMenu("clipboard")}
            >
              <IconClipboard size={17} />
              {s.clipboardSync && <span className="tb-dot" />}
            </button>
            {menu === "clipboard" && (
              <Dropdown onClose={closeMenu}>
                <label className="dd-item toggle">
                  <span>
                    {t("session.clipSync")}
                    <span className="muted small block">
                      {t(api.kind === "web" ? "session.clipSyncHintWeb" : "session.clipSyncHint")}
                    </span>
                    <span className="muted small block">
                      {t(api.kind === "web" ? "session.clipFilesHintWeb" : "session.clipFilesHint")}
                    </span>
                  </span>
                  <input
                    type="checkbox"
                    className="switch"
                    checked={s.clipboardSync}
                    onChange={(e) => s.setClipboardSync(e.target.checked)}
                  />
                </label>
                <button
                  className="dd-item"
                  onClick={() => {
                    closeMenu();
                    void typeClipboard();
                  }}
                >
                  <span>
                    {t("session.clipType")}
                    <span className="muted small block">{t("session.clipTypeHint")}</span>
                  </span>
                </button>
              </Dropdown>
            )}
          </div>}
          {/* 仅观看（openFilePanel 不发请求）和应用会话（被控端的应用窗口不接受面板请求）里没有文件面板；
              文件传输模式里面板是主界面，关了它从这里再开 */}
          {(s.mode === "desktop" || s.mode === "file") && api.kind !== "web" && !s.viewOnly && !s.application && <div className="menu-anchor">
            <button
              className="tb-btn icon"
              title={t("session.filePanel")}
              aria-label={t("session.filePanel")}
              disabled={s.filePanel !== null}
              onClick={() => s.openFilePanel()}
            >
              <IconFolder size={17} />
            </button>
          </div>}
          {!fileMode && !s.application && <div className="menu-anchor">
            <button
              className="tb-btn icon" aria-expanded={menu === "audio"}
              title={s.audioEnabled ? t("session.sound") : t("session.soundMuted")}
              aria-label={s.audioEnabled ? t("session.sound") : t("session.soundMuted")}
              onClick={() => toggleMenu("audio")}
            >
              {s.audioEnabled ? <IconVolume size={17} /> : <IconVolumeOff size={17} />}
              {(s.audioEnabled && s.audioError !== null) || s.hostMuteFailed ? (
                <span className="tb-dot warn" />
              ) : (
                s.audioEnabled && s.avSync && <span className="tb-dot" />
              )}
            </button>
            {menu === "audio" && (
              <Dropdown onClose={closeMenu} className="audio-menu">
                <label className="dd-item toggle">
                  <span>
                    {t("session.playSound")}
                    <span className="muted small block">{audioHint(s)}</span>
                  </span>
                  <input
                    type="checkbox"
                    className="switch"
                    checked={s.audioEnabled}
                    onChange={(e) => s.setAudioEnabled(e.target.checked)}
                  />
                </label>
                {s.hostMute !== null && (
                  <label className="dd-item toggle" htmlFor={hostMuteId}>
                    <span>
                      <span id={`${hostMuteId}-label`}>{t("session.hostMute")}</span>
                      <span id={`${hostMuteId}-hint`} className="muted small block" aria-live="polite">
                        {t(s.hostMuteFailed ? "audio.hostMuteFailed" : "audio.hostMuteHint")}
                      </span>
                    </span>
                    <input
                      id={hostMuteId}
                      aria-labelledby={`${hostMuteId}-label`}
                      aria-describedby={`${hostMuteId}-hint`}
                      type="checkbox"
                      className="switch"
                      checked={s.hostMute}
                      onChange={(e) => s.setHostMute(e.target.checked)}
                    />
                  </label>
                )}
                <label className={`dd-item toggle ${s.audioEnabled ? "" : "disabled"}`}>
                  <span>
                    {t("session.avSync")}
                    <span className="muted small block">{t("session.avSyncHint")}</span>
                    <span className="muted small block">{syncHint(s)}</span>
                  </span>
                  <input
                    type="checkbox"
                    className="switch"
                    checked={s.avSync}
                    disabled={!s.audioEnabled}
                    onChange={(e) => s.setAvSync(e.target.checked)}
                  />
                </label>
              </Dropdown>
            )}
          </div>}
          {live && !fileMode && (canSendCamera || canOutputScreen) && (
            <div className="menu-anchor">
              <button type="button" className={`tb-btn icon ${videoOn ? "on" : ""}`}
                aria-expanded={menu === "camera"} aria-label={videoLabel} title={videoLabel}
                onClick={() => toggleMenu("camera")}>
                <IconCamera size={17} />
                {videoProblem ? <span className="tb-dot warn" /> : videoOn && <span className="tb-dot" />}
              </button>
              {menu === "camera" && (
                <Dropdown onClose={closeMenu} className="audio-menu">
                  {canSendCamera && <CameraSwitch s={s} output={false} />}
                  {canOutputScreen && <CameraSwitch s={s} output />}
                </Dropdown>
              )}
            </div>
          )}
          {!fileMode && s.micState !== null && s.micState !== "unsupported" && (
            // 支持麦克风转发时才显示，Windows 缺驱动时也能打开开关触发安装
            <div className="menu-anchor">
              <button
                className="tb-btn icon" aria-expanded={menu === "mic"}
                title={s.micLive ? t("session.micOn") : t("session.mic")}
                aria-label={s.micLive ? t("session.micOn") : t("session.mic")}
                onClick={() => toggleMenu("mic")}
              >
                {s.micEnabled ? <IconMic size={17} /> : <IconMicOff size={17} />}
                {micProblem(s) ? <span className="tb-dot warn" /> : s.micLive && <span className="tb-dot" />}
              </button>
              {menu === "mic" && (
                <Dropdown onClose={closeMenu} className="audio-menu">
                  <label className="dd-item toggle">
                    <span>
                      {t("mic.send")}
                      <span className="muted small block">{micHint(s)}</span>
                    </span>
                    <input
                      type="checkbox"
                      className="switch"
                      checked={s.micEnabled}
                      onChange={(e) => s.setMicEnabled(e.target.checked)}
                    />
                  </label>
                </Dropdown>
              )}
            </div>
          )}
          {!fileMode && s.privacyState !== null && (
            // 防窥模式：对方说了它的状态才显示（Windows、macOS 被控端）；开不了的也显示，在菜单里说明为什么
            <div className="menu-anchor">
              <button
                className={`tb-btn icon ${s.privacyWanted ? "on" : ""}`} aria-expanded={menu === "privacy"}
                title={privacyLabel}
                aria-label={privacyLabel}
                onClick={() => toggleMenu("privacy")}
              >
                {s.privacyWanted ? <IconShield size={17} /> : <IconShieldOff size={17} />}
                {s.privacyState === "failed" || s.privacyState === "screenOnly" ? (
                  <span className="tb-dot warn" />
                ) : (
                  s.privacyState === "on" && <span className="tb-dot" />
                )}
              </button>
              {menu === "privacy" && (
                <Dropdown onClose={closeMenu} className="audio-menu">
                  <label className={`dd-item toggle ${privacyUsable(s) ? "" : "disabled"}`}>
                    <span>
                      {t("privacy.toggle")}
                      <span className="muted small block">{privacyHint(s)}</span>
                    </span>
                    <input
                      type="checkbox"
                      className="switch"
                      checked={s.privacyWanted}
                      disabled={!privacyUsable(s)}
                      onChange={(e) => s.setPrivacy(e.target.checked)}
                    />
                  </label>
                  {privacyUsable(s) && (
                    <>
                      <div className="dd-sep" />
                      <div className="dd-foot muted small">{t("privacy.note")}</div>
                    </>
                  )}
                </Dropdown>
              )}
            </div>
          )}
          {!fileMode && s.gamepadState !== null && pads.length > 0 && (
            // 手柄：对方说了它能不能接、这里也接着手柄（浏览器在手柄上按过键之后才说）时才显示
            <div className="menu-anchor">
              <button
                className="tb-btn icon" aria-expanded={menu === "gamepad"}
                title={s.gamepadSendable ? t("session.gamepadOn") : t("session.gamepad")}
                aria-label={s.gamepadSendable ? t("session.gamepadOn") : t("session.gamepad")}
                onClick={() => toggleMenu("gamepad")}
              >
                <IconController size={17} />
                {s.gamepadEnabled && s.gamepadState !== "ready" ? (
                  <span className="tb-dot warn" />
                ) : (
                  s.gamepadSendable && <span className="tb-dot" />
                )}
              </button>
              {menu === "gamepad" && (
                <Dropdown onClose={closeMenu} className="audio-menu">
                  <label className="dd-item toggle">
                    <span>
                      {t("gamepad.send")}
                      <span className="muted small block">
                        {gamepadHint(s.gamepadState, s.hostPlatform, s.gamepadDetail)}
                      </span>
                    </span>
                    <input
                      type="checkbox"
                      className="switch"
                      checked={s.gamepadEnabled}
                      onChange={(e) => s.setGamepadEnabled(e.target.checked)}
                    />
                  </label>
                  <div className="dd-sep" />
                  <div className="dd-foot muted small">{t("gamepad.pads")}</div>
                  {pads.map((p) => (
                    <div key={p.pad} className="dd-foot small">
                      {t("gamepad.pad", { n: p.pad + 1, name: p.name })}
                      {!p.rumble && <span className="muted"> {t("gamepad.noRumble")}</span>}
                    </div>
                  ))}
                  <div className="dd-sep" />
                  <div className="dd-foot muted small">{t("gamepad.note")}</div>
                </Dropdown>
              )}
            </div>
          )}
          {s.mode === "desktop" && s.hostPlatform !== "android" && s.hostPlatform !== "ios" && (
            // 鼠标：自动 / 桌面 / 游戏（见 input.ts），还有画面里有光标时显不显示本机光标。手机是点触屏的，没有这些
            <div className="menu-anchor">
              <button
                className={`tb-btn icon ${s.mouseMode === "game" ? "on" : ""}`} aria-expanded={menu === "mouse"}
                title={t("session.mouse", { mode: t(`mouse.${s.mouseMode}`) })}
                aria-label={t("session.mouse", { mode: t(`mouse.${s.mouseMode}`) })}
                onClick={() => toggleMenu("mouse")}
              >
                <MouseIcon size={17} />
              </button>
              {menu === "mouse" && <MouseMenu s={s} onClose={closeMenu} />}
            </div>
          )}
          {!fileMode && (!s.application || (s.appWindow && !detachedApp)) && <div className="menu-anchor">
            <button
              className={`tb-btn icon ${s.scaleMode !== "fit" ? "on" : ""}`} aria-expanded={menu === "scale"}
              title={t("scale.title")}
              aria-label={t("scale.title")}
              onClick={() => toggleMenu("scale")}
            >
              <IconFit size={17} />
            </button>
            {menu === "scale" && <ScaleMenu s={s} onClose={closeMenu} />}
          </div>}
        </div>
        <ToolbarControls fullscreen={immersive} target={s} onToggle={fullscreen}>
          <span className="tb-sep" />
          <button
            className="tb-btn icon danger"
            title={t("session.disconnect")}
            aria-label={t("session.disconnect")}
            onClick={() => closeTab(s.id)}
          >
            <IconPower size={17} />
          </button>
        </ToolbarControls>
      </SessionToolbar>

      <div
        className={`stage ${dropping ? "dropping" : ""}`}
        // 拖到画面上的文件（文件夹也行）：放进对方的剪贴板，在对方那里粘贴（见 files.ts）。桌面版的窗口里拖放由 Tauri 接管
        onDragOver={(e) => {
          if (api.kind !== "web" || !live || !e.dataTransfer.types.includes("Files")) return;
          e.preventDefault();
          if (!s.clipboardSync) {
            e.dataTransfer.dropEffect = "none";
            return;
          }
          e.dataTransfer.dropEffect = "copy";
          if (!dropping) setDropping(true);
        }}
        onDragLeave={(e) => {
          if (e.currentTarget === e.target) setDropping(false);
        }}
        onDrop={(e) => {
          if (api.kind !== "web" || !live) return;
          e.preventDefault();
          setDropping(false);
          if (!s.clipboardSync) return;
          const files = LocalFiles.fromDataTransfer(e.dataTransfer);
          if (files && s.offerFiles(files)) setToast(t("session.filesOffered"));
        }}
      >
        {live && s.extension && s.extensionState !== "on" ? <ExtensionStatus s={s} />
          // 文件传输模式：面板就是这个标签的主界面（见 FilePanel 的 embedded）
          : fileMode ? null
          : !s.application ? <CanvasHost s={s} interactive={live} /> : live && (
          !s.appWindow ? <ApplicationPicker s={s} /> : detachedApp ? <DetachedApplication s={s} /> : (
            <>
              <CanvasHost s={s} interactive={s.appInteractive} />
              <ApplicationStatus s={s} />
            </>
          )
        )}
        {live && s.annotating && <AnnotationPanel s={s} screen={s.screen} />}
        {dropping && <div className="drop-hint">{t("session.dropFiles")}</div>}

        {fileMode && live && !s.filePanel && (
          <div className="file-empty">
            <IconFolder size={22} />
            {/* 手机被控端没有文件面板：不给打不开的按钮，直接说明 */}
            <p>{s.filePanelSupported ? t("session.filePanelEmpty") : t("notice.filePanelUnsupported")}</p>
            {s.filePanelSupported && (
              <button type="button" className="primary-btn" disabled={s.panelOpening} onClick={() => s.openFilePanel()}>
                {t("session.filePanelOpen")}
              </button>
            )}
          </div>
        )}

        {!live && <SessionOverlay key={s.state} s={s} />}

        {notice && (
          <button className="notice" onClick={() => { s.dismissNotice(); s.focus(); }}>
            <IconWarn size={16} />
            <span role={s.privacyWarning ? "alert" : undefined}>{notice}</span>
          </button>
        )}
        {/* 被控端锁屏 / 登录界面（Windows 安全桌面）：自动解锁在跑就等着，否则给一个手动解锁的按钮。
            仅观看、应用、扩展屏会话里被控端不接解锁命令，不给按钮；解锁设置（凭据存在控制端）横幅里也能改 */}
        {live && !fileMode && s.locked && (
          <div className="lock-banner" role="alert">
            <IconLock size={16} />
            <span>{s.unlocking ? t("session.unlocking") : t("session.lockedBanner")}</span>
            {s.unlockFailed && <span className="unlock-failed">{t("session.unlockFailed")}</span>}
            {!s.unlocking && !s.viewOnly && !s.application && !s.extension && (
              <button type="button" className="primary-btn small" onClick={() => s.unlock()}>
                {t("session.unlock")}
              </button>
            )}
            {api.loadDeviceUnlocks && (
              <button type="button" className="ghost-btn small" onClick={() => setUnlockSettings(true)}>
                {t("session.unlockSettings")}
              </button>
            )}
          </div>
        )}
        {unlockSettings && (
          <DeviceUnlockDialog server={s.server} code={s.code} name={s.hostName || fmtCode(s.code)} os={s.hostOs}
            onClose={() => setUnlockSettings(false)} />
        )}
        {addDisplay && (
          <VirtualDisplayAddDialog s={s} onClose={() => setAddDisplay(false)} />
        )}
        {live && s.gamePaused && <div className="lock-hint">{t("session.clickToLock")}</div>}
        {s.remoteFiles && (
          <div className="files-bar">
            <span className="files-bar-text">
              {s.download
                ? t("session.downloading", {
                    pct: s.download.total > 0 ? Math.floor((s.download.done * 100) / s.download.total) : 0,
                  })
                : t("session.remoteFiles", {
                    n: s.remoteFiles.items.length,
                    names: s.remoteFiles.items
                      .slice(0, 3)
                      .map((i) => i.path[0])
                      .join("、")
                      .concat(s.remoteFiles.items.length > 3 ? "…" : ""),
                  })}
            </span>
            <button className="primary-btn small" disabled={s.download !== null} onClick={() => void s.downloadRemoteFiles()}>
              {t("session.download")}
            </button>
            <button className="ghost-btn small" disabled={s.download !== null} onClick={() => s.dismissRemoteFiles()}>
              ✕
            </button>
          </div>
        )}
        {toast && <div className="toast" role="status">{toast}</div>}
        {s.filePanel && (
          <Suspense fallback={null}>
            <FilePanel s={s} embedded={fileMode} />
          </Suspense>
        )}
      </div>
    </div>
  );
}

/** 鼠标菜单：三种模式、画面里有光标时是否也显示本机光标、怎么放开鼠标 */
function MouseMenu({ s, onClose }: { s: RemoteSession; onClose: () => void }) {
  const localCursor = useStore((st) => st.localCursor);
  const game = s.mouseMode === "game";
  return (
    <Dropdown onClose={onClose} className="mouse-menu">
      <div className="dd-title pop-title">{t("mouse.title")}</div>
      {MOUSE_MODES.map((m) => {
        const Icon = MOUSE_ICONS[m];
        return (
          <button
            key={m}
            className={`dd-item mode ${s.mouseMode === m ? "active" : ""}`}
            onClick={() => {
              // 在点击里换：游戏模式要马上锁定指针，浏览器只在用户操作里让锁定
              s.setMouseMode(m);
              onClose();
            }}
          >
            <Icon size={18} />
            <span>
              {t(`mouse.${m}`)}
              <span className="muted small block">{t(`mouse.${m}.hint`)}</span>
            </span>
          </button>
        );
      })}
      <div className="dd-sep" />
      <label className={`dd-item toggle ${game ? "disabled" : ""}`}>
        <span>
          {t("mouse.localCursor")}
          <span className="muted small block">{t(game ? "mouse.localCursor.game" : "mouse.localCursor.hint")}</span>
        </span>
        <input
          type="checkbox"
          className="switch"
          checked={localCursor}
          disabled={game}
          onChange={(e) => store.setLocalCursor(e.target.checked)}
        />
      </label>
      <div className="dd-sep" />
      <div className="dd-foot muted small">{t("mouse.footer")}</div>
    </Dropdown>
  );
}

/** 显示方式：两种适应窗口、原始大小、本地缩放，以及原始大小时的滚屏方式（见 scroll-style.ts） */
function ScaleMenu({ s, onClose }: { s: RemoteSession; onClose: () => void }) {
  const scrollStyle = useStore((st) => st.scrollStyle);
  // 按百分比缩放后仍超出窗口时只用滚动条，自动滚动、边缘滚动只用在 1:1。
  const fixedZoom = s.scaleMode === "native" && s.zoom !== 1;
  const option = (mode: ScaleMode, zoom = 1) => {
    const active = s.scaleMode === mode && s.zoom === zoom;
    return (
      <button
        key={`${mode}-${zoom}`}
        type="button"
        className={`dd-item ${active ? "active" : ""}`}
        aria-pressed={active}
        onClick={() => {
          s.setScaleMode(mode, zoom);
          onClose();
        }}
      >
        {zoom === 1 ? t(`scale.${mode}`) : t("scale.zoomPercent", { percent: zoom * 100 })}
      </button>
    );
  };
  return (
    <Dropdown onClose={onClose} className="scale-menu">
      {/* 扩展屏本来就不按窗口限制分辨率，两种适应窗口一样。 */}
      {SCALE_MODES.map((m) => m === "localFit" && s.extension ? null : option(m))}
      <div className="dd-sep" />
      <div className="scale-levels">
        {ZOOM_LEVELS.map((zoom) => option("native", zoom))}
      </div>
      <div className="dd-sep" />
      <div className="dd-title pop-title">{t("scale.scrollStyle")}</div>
      {SCROLL_STYLES.map((m) => (
        <button
          key={m}
          className={`dd-item ${scrollStyle === m ? "active" : ""}`}
          disabled={fixedZoom}
          title={fixedZoom ? t("scale.zoomScrollbar") : undefined}
          onClick={() => {
            store.setScrollStyle(m);
            onClose();
          }}
        >
          {t(`scroll.${m}`)}
        </button>
      ))}
    </Dropdown>
  );
}

function audioHint(s: RemoteSession): string {
  if (!s.audioEnabled) return t("audio.muted");
  if (s.audioError !== null) return t("notice.audioFailed", { detail: s.audioError });
  const st = s.audio.stats;
  return st ? t("audio.jitter", { ms: Math.round(st.targetMs) }) : t("audio.remote");
}

/** 麦克风打开了、但声音没发过去（本机采集不了，或者对方现在接不了） */
function CameraSwitch({ s, output }: { s: RemoteSession; output: boolean }) {
  const id = useId();
  const state = output ? s.screenState : s.cameraState;
  const on = output ? s.screenEnabled : s.cameraEnabled;
  const hint = () => {
    if (!output && s.cameraError) return t(`camera.local.${s.cameraError}` as const);
    switch (state) {
      case "ready": return t(output ? "camera.screenReady" : "camera.ready");
      case "streaming": return t(output ? "camera.screenLive" : "camera.live");
      case "noDriver": return t(output ? "camera.driverHere" : "camera.driverThere");
      case "noPermission": return t(output ? "camera.permissionHere" : "camera.permissionThere");
      case "busy": return t("camera.busy");
      case "failed": return t("camera.failed");
      default: return t(on ? "camera.starting" : output ? "camera.screenHint" : "camera.hint");
    }
  };
  return (
    <label className="dd-item toggle" htmlFor={id}>
      <span>
        <span id={`${id}-label`}>{t(output ? "camera.screen" : "camera.send")}</span>
        <span id={`${id}-hint`} className="muted small block" aria-live="polite">{hint()}</span>
      </span>
      <input id={id} type="checkbox" className="switch" checked={on}
        aria-labelledby={`${id}-label`} aria-describedby={`${id}-hint`}
        onChange={(e) => output ? s.setScreenEnabled(e.target.checked) : s.setCameraEnabled(e.target.checked)} />
    </label>
  );
}

function micProblem(s: RemoteSession): boolean {
  return s.micError !== null || (s.micEnabled && s.micState !== "ready");
}

function micHint(s: RemoteSession): string {
  if (s.micError !== null) return t(`mic.local.${s.micError}` as const);
  const device = "Airhand Microphone";
  switch (s.micState) {
    case "noDriver":
      return t("mic.noDriver");
    case "preparing":
      return t("mic.preparing");
    // 旧版本的 Windows 被控端（用 Steam Streaming Microphone）才会说的
    case "noDevice":
      return t("mic.noDevice");
    case "steamMissing":
      return t("mic.steamMissing");
    case "setupFailed":
      return t("mic.setupFailed", { detail: s.micDetail ?? "—" });
    case "busy":
      return t("mic.busy");
    case "failed":
      return t("mic.failed", { device, detail: s.micDetail ?? "—" });
    default: {
      const hint = t(s.micLive ? "mic.live" : "mic.ready", { device });
      return s.hostPlatform === "mac" ? `${hint} ${t("mic.macPermission")}` : hint;
    }
  }
}

function ExtensionStatus({ s }: { s: RemoteSession }) {
  const state = s.extensionState;
  const waiting = state === null || state === "starting";
  const hint = waiting ? t("extension.starting") : state === "unavailable" ? t("problem.extensionUnavailable")
    : state === "privacy" ? t("extension.privacy") : t("extension.failed");
  return (
    <div className="stage-overlay">
      <div className="overlay-card" role="status">
        {waiting ? <span className="spinner" /> : <IconWarn size={22} />}
        <p>{hint}</p>
        <button className="ghost-btn" onClick={() => closeTab(s.id)}>{t("common.disconnect")}</button>
      </div>
    </div>
  );
}

/** 对方能用选定的防窥方式，设置也允许 */
function privacyUsable(s: RemoteSession): boolean {
  return s.privacyState !== "unavailable" && s.privacyState !== "notAllowed";
}

/** 防窥模式现在怎么样。对方是 Mac 时不换虚拟显示器，开不了的原因也不一样 */
function privacyHint(s: RemoteSession): string {
  const mac = s.hostPlatform === "mac";
  switch (s.privacyState) {
    case "unavailable":
      return t(mac ? "privacy.unavailableMac" : "privacy.unavailable");
    case "notAllowed":
      return t("privacy.notAllowed");
    case "starting":
      return t(mac ? "privacy.startingMac" : "privacy.starting");
    case "on":
      return t("privacy.on");
    case "screenOnly":
      return t("privacy.screenOnly");
    case "failed":
      return t("privacy.failed", { detail: s.privacyDetail ?? "—" });
    default:
      if (s.privacyWarning) return t("privacy.notStarted");
      return t(mac ? "privacy.offMac" : "privacy.off");
  }
}

function syncHint(s: RemoteSession): string {
  if (!s.audioEnabled) return t("sync.needSound");
  const { skewMs, videoDelayMs, extraMs } = s.syncStats;
  if (skewMs === null) return t("sync.waiting");
  const skew = Math.round(skewMs);
  if (!s.avSync) return skew >= 0 ? t("sync.audioLate", { ms: skew }) : t("sync.videoLate", { ms: -skew });
  const before = skew >= 0 ? t("sync.wasAudioLate", { ms: skew }) : t("sync.wasVideoLate", { ms: -skew });
  if (extraMs > 0) return t("sync.audioDelayed", { ms: Math.round(extraMs), before });
  return t("sync.videoDelayed", { ms: Math.round(videoDelayMs), before });
}

/** 全屏时切换到其它连接（标签栏藏起来了），仍然保持全屏 */
function SessionSwitcher({ current, onClose }: { current: RemoteSession; onClose: () => void }) {
  const sessions = useStore((st) => st.sessions);
  return (
    <Dropdown onClose={onClose} className="left session-menu">
      {sessions.map((x) => (
        <SwitcherItem
          key={x.id}
          s={x}
          active={x === current}
          onPick={() => {
            onClose();
            store.setView(x.id);
          }}
        />
      ))}
    </Dropdown>
  );
}

function SwitcherItem({ s, active, onPick }: { s: Session; active: boolean; onPick: () => void }) {
  useSession(s);
  const title = useSessionTitle(s);
  return (
    <button className={`dd-item ${active ? "active" : ""}`} onClick={onPick}>
      <span className="dd-main">
        <span className={`dot ${s.state}`} />
        <span className="ellipsis">{title}</span>
        {s.kind === "desktop" && s.viewOnly && <span className="badge">{t("connect.viewOnly")}</span>}
        {s.kind === "desktop" && s.extension && <span className="badge">{t("connect.extension")}</span>}
      </span>
      <span className="muted small">{s.state === "live" ? fmtCode(s.code) : sessionStateText(s)}</span>
    </button>
  );
}

function Dropdown({ children, onClose, className = "" }: { children: ReactNode; onClose: () => void; className?: string }) {
  return (
    <Popover className={`dropdown ${className}`} onClose={onClose}>
      {children}
    </Popover>
  );
}

/**
 * 对方有好几个显示器时，工具栏左边平铺的显示器标签：点一下就换成那个显示器的画面。
 *
 * 每个标签右边带一个小按钮，把这一路画面放到单独的窗口里（或者放回主窗口）——不是主显示器也能放出去，
 * 本机也有好几个显示器时一个窗口占一块屏幕、各自全屏（见 popout.ts）。放在单独窗口里的显示器，
 * 标签是虚线的，点标签切到那个窗口，按钮变成"放回主窗口"。
 */
function DisplayTabs({ s, onToast }: { s: RemoteSession; onToast: (msg: string) => void }) {
  // 本机没有物理屏、虚拟屏又只有这一块时不给关闭按钮：目标态摘到空列表，对方就回到自动模式、
  // 立刻自己补一块回来（用户看着像关不掉），见 lib/session.ts 的 removeVirtualDisplay
  const virtualCount = s.displays.filter((d) => d.virtual).length;
  const canCloseVirtual = s.displays.some((d) => !d.virtual) || virtualCount > 1;
  return (
    <div className="display-tabs" role="tablist" aria-label={t("session.switchDisplay")}>
      {s.displays.map((d) => {
        const popped = s.isPopped(d.index);
        const canPop = s.canPopOut(d.index);
        // 同时看所有显示器时由最后那个标签表示（每个显示器都亮着反而看不清现在是什么状态）
        const active = !s.allDisplays && d.index === s.currentDisplay;
        const label = t("session.display", { n: d.index + 1 });
        return (
          <div
            key={d.index}
            role="presentation"
            className={`dtab ${active ? "active" : ""} ${popped ? "popped" : ""}`}
          >
            <button
              role="tab"
              aria-selected={active}
              className="dtab-main"
              title={`${label}${d.primary ? t("session.primary") : ""} · ${d.width}×${d.height}${
                popped ? ` · ${t("session.inWindow")}` : ""
              }`}
              onClick={() => {
                // 在单独的窗口里：点标签就切到那个窗口（不把它放回来）
                if (popped) s.focusPopout(d.index);
                else s.selectDisplay(d.index);
                s.focus();
              }}
            >
              <IconMonitor size={15} />
              <span className="dtab-label">{label}</span>
              {/* 工具栏窄了只显示图标 + 号（见 styles.css 的 @container） */}
              <span className="dtab-num">{d.index + 1}</span>
              {d.primary && <span className="dtab-primary" aria-hidden="true" />}
            </button>
            {d.virtual && canCloseVirtual && (
              <button
                className="dtab-act dtab-close"
                title={t("session.removeVirtualDisplay")}
                aria-label={t("session.removeVirtualDisplay")}
                disabled={s.removingVirtualDisplay}
                // 发不出去时说一句理由（还没收到布局报告、序号对不上布局、对方正在忙）：
                // 失败通知 n(9) 已经删了，不 toast 的话点了就是没反应
                onClick={() => {
                  const why = s.removeVirtualDisplay(d.index);
                  if (why) onToast(t(why));
                }}
              >
                <IconClose size={14} />
              </button>
            )}
            {(popped || canPop) && (
              <button
                className="dtab-act"
                title={popped ? t("session.popIn") : t("session.popOut")}
                aria-label={popped ? t("session.popIn") : t("session.popOut")}
                onClick={() => {
                  if (popped) {
                    s.dockDisplay(d.index);
                    s.focus();
                  } else if (!s.popOut(d.index)) {
                    // 打不开（网页版拦了弹出窗口）：这一路还在主窗口里
                    onToast(t("session.popOutFailed"));
                  }
                }}
              >
                {popped ? <IconPopIn size={14} /> : <IconPopOut size={14} />}
              </button>
            )}
          </div>
        );
      })}
      {s.canShowAll && (
        <div role="presentation" className={`dtab ${s.allDisplays ? "active" : ""}`}>
          <button
            role="tab"
            aria-selected={s.allDisplays}
            className="dtab-main"
            title={`${t("session.showAllHint")}${
              s.displays.length > s.maxStreams ? ` · ${t("session.showAllLimit", { n: s.maxStreams })}` : ""
            }`}
            onClick={() => {
              s.setAllDisplays(true);
              s.focus();
            }}
          >
            <IconGrid size={15} />
            <span className="dtab-label">{t("session.allDisplays")}</span>
          </button>
        </div>
      )}
    </div>
  );
}
