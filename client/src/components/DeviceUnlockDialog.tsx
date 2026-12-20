// 一台设备的解锁设置（控制端这边按设备存）："我的设备"的展开操作和会话锁屏横幅打开的是同一个对话框。
//
// 凭据只用当前用户的 DPAPI 加密存在控制端的 config.toml（[[device_unlock]]，见 Rust 端 devices.rs），
// 发解锁请求时才随端到端加密的会话送到被控端（见 lib/session.ts 的 unlock()）——被控端不存。
// 改动都是即时保存的：顺序、自动解锁点了就发，凭据失焦或回车才发、关闭前把没发的补上
// （CredRow 的口径：没动保持、"移除"清空、文字替换）。
import { useEffect, useId, useRef, useState } from "react";
import { api, type DeviceUnlockItem, type UnlockMethodPref } from "../lib/api";
import { type MsgKey, useT } from "../lib/i18n";
import { IconLock } from "./Icons";
import { CredRow, ToggleRow } from "./SettingsView";

const METHODS: Array<{ key: UnlockMethodPref; label: MsgKey }> = [
  { key: "auto", label: "unlock.auto.method" },
  { key: "pinFirst", label: "unlock.pinFirst" },
  { key: "passwordOnly", label: "unlock.passwordOnly" },
  { key: "pinOnly", label: "unlock.pinOnly" },
];

export function DeviceUnlockDialog({ server, code, name, onClose }: {
  /** 设备的控制码所属中转（与"我的设备"、会话里的 server 同一个口径） */
  server: string;
  /** 6 位控制码 */
  code: string;
  /** 显示用的设备名（对话框标题里） */
  name: string;
  onClose: () => void;
}) {
  const t = useT();
  const ref = useRef<HTMLDialogElement>(null);
  const methodHint = useId();
  const [method, setMethod] = useState<UnlockMethodPref>("auto");
  const [auto, setAuto] = useState(false);
  const [hasPassword, setHasPassword] = useState(false);
  const [hasPin, setHasPin] = useState(false);
  // 读已存的设置：读之前控件都禁用（免得拿默认值把存了的覆盖掉）；读失败就什么都不能改
  const [phase, setPhase] = useState<"loading" | "ready" | "failed">("loading");
  const [saveFailed, setSaveFailed] = useState(false);
  // 两条凭据输入各自的"把没发的补上"（CredRow 挂着）
  const pwFlush = useRef<(() => void) | null>(null);
  const pinFlush = useRef<(() => void) | null>(null);

  useEffect(() => {
    const d = ref.current;
    if (d && !d.open) d.showModal();
  }, []);

  useEffect(() => {
    let cancelled = false;
    void api.loadDeviceUnlocks?.().then((list) => {
      if (cancelled) return;
      const match = list.find((u) => u.server === server && u.code === code)
        ?? list.find((u) => u.code === code);
      if (match) {
        setMethod(match.method);
        setAuto(match.auto);
        setHasPassword(match.hasPassword);
        setHasPin(match.hasPin);
      }
      setPhase("ready");
    }).catch(() => {
      if (!cancelled) setPhase("failed");
    });
    return () => { cancelled = true; };
  }, [server, code]);

  const send = (patch: Omit<DeviceUnlockItem, "server" | "code">) => {
    setSaveFailed(false);
    void api.saveDeviceUnlock?.({ server, code, ...patch }).then(
      () => {
        // 存好了才更新"存没存"（CredRow 看着它清输入框）；失败输入留着、报错
        if (patch.password != null) setHasPassword(patch.password.trim() !== "");
        if (patch.pin != null) setHasPin(patch.pin.trim() !== "");
      },
      () => setSaveFailed(true),
    );
  };

  // 关闭前把输入框里没赶失焦的内容发出去：Esc（和点到对话框外）关闭时输入框随对话框
  // 卸载，blur 不触发，只打了字没来得及失焦就关了会丢数据
  const close = () => {
    pwFlush.current?.();
    pinFlush.current?.();
    onClose();
  };

  const ready = phase === "ready";
  return (
    <dialog
      ref={ref}
      className="dialog device-unlock"
      aria-labelledby="device-unlock-title"
      // 读取已存设置期间控件都禁用，告诉读屏软件先别念内容
      aria-busy={phase === "loading"}
      // 点对话框外面也关掉（还不支持 closedby 的浏览器里 Esc 照样能关）
      {...({ closedby: "any" } as object)}
      onClose={close}
      data-tauri-drag-region="false"
    >
      <div className="dialog-icon"><IconLock size={20} /></div>
      <h1 id="device-unlock-title" className="dialog-title">{t("unlock.dialogTitle", { name })}</h1>
      <div className="group">
        <div className="rows">
          <ToggleRow
            title={t("unlock.auto")}
            desc={t("unlock.autoHint")}
            checked={auto}
            disabled={!ready}
            onChange={(on) => { setAuto(on); send({ method, auto: on }); }}
          />
          <div className="row stack">
            <div className="row-text">
              <div className="row-title">{t("unlock.method")}</div>
              <div className="row-desc" id={methodHint}>{t("unlock.methodHint")}</div>
            </div>
            <div className="segmented wrap" role="group" aria-label={t("unlock.method")} aria-describedby={methodHint}>
              {METHODS.map(({ key, label }) => (
                <button
                  key={key}
                  type="button"
                  disabled={!ready}
                  className={method === key ? "active" : ""}
                  aria-pressed={method === key}
                  onClick={() => { setMethod(key); send({ method: key, auto }); }}
                >
                  {t(label)}
                </button>
              ))}
            </div>
          </div>
          <CredRow
            title={t("unlock.password")}
            hint={t("unlock.passwordHint")}
            stored={hasPassword}
            placeholderStored={t("unlock.passwordStored")}
            placeholderNew={t("unlock.placeholder")}
            emptyLabel={t("unlock.passwordEmpty")}
            clearLabel={t("unlock.clear")}
            disabled={!ready}
            onText={(text) => send({ method, auto, password: text })}
            flushRef={pwFlush}
          />
          <CredRow
            title={t("unlock.pin")}
            hint={t("unlock.pinHint")}
            stored={hasPin}
            placeholderStored={t("unlock.pinStored")}
            placeholderNew={t("unlock.placeholder")}
            emptyLabel={t("unlock.pinEmpty")}
            clearLabel={t("unlock.clear")}
            numeric
            disabled={!ready}
            onText={(text) => send({ method, auto, pin: text })}
            flushRef={pinFlush}
          />
        </div>
        <div className="group-foot">{t("unlock.hint")}</div>
      </div>
      {phase === "failed" && <p className="field-error" role="alert">{t("unlock.loadFailed")}</p>}
      {saveFailed && <p className="field-error" role="alert">{t("unlock.saveFailed")}</p>}
      <div className="dialog-actions">
        {/* 不抢焦点：showModal 后焦点在对话框上，打开就直接按回车不至于误关；Esc 照常能关 */}
        <button className="primary-btn" onClick={close}>{t("unlock.done")}</button>
      </div>
    </dialog>
  );
}