// 一台设备的解锁设置（控制端这边按设备存）："我的设备"的展开操作和会话锁屏横幅打开的是同一个对话框。
//
// 凭据只用当前用户的 DPAPI 加密存在控制端的 config.toml（[[device_unlock]]，见 Rust 端 devices.rs），
// 发解锁请求时才随端到端加密的会话送到被控端（见 lib/session.ts 的 unlock()）——被控端不存。
// 对话框是草稿态：顺序、自动解锁、凭据的改动都按"完成"才一次保存请求生效；"取消"恢复成上次保存的，
// 关闭按钮 / Esc 直接关（草稿随卸载丢掉）。存了的凭据打码显示，按眼睛图标按需取明文
// （deviceUnlockCreds，与解锁流程同源）展示。
import { Fragment, useCallback, useEffect, useRef, useState } from "react";
import { OverlayScrollbarsComponent } from "overlayscrollbars-react";
import "overlayscrollbars/styles/overlayscrollbars.css";
import { api, type DeviceUnlockItem, type UnlockMethodPref } from "../lib/api";
import { type MsgKey, useT } from "../lib/i18n";
import {
  IconArrowRight, IconClose, IconEye, IconEyeOff, IconInfo, IconKey, IconKeypad,
  IconLock, IconPencil, IconPlus, IconRefresh, IconTrash,
} from "./Icons";
import { ToggleRow } from "./SettingsView";

// 模块级常量：引用稳定，免得每次渲染都触发组件里的 options 重设
const osOptions = { scrollbars: { theme: "os-theme-light", autoHide: "leave", autoHideDelay: 100 } } as const;

const METHODS: Array<{ key: UnlockMethodPref; label: MsgKey; icon: typeof IconKey; order: MsgKey }> = [
  { key: "auto", label: "unlock.auto.method", icon: IconRefresh, order: "unlock.order.auto" },
  { key: "pinFirst", label: "unlock.pinFirst", icon: IconKeypad, order: "unlock.order.pinFirst" },
  { key: "passwordOnly", label: "unlock.passwordOnly", icon: IconKey, order: "unlock.order.passwordOnly" },
  { key: "pinOnly", label: "unlock.pinOnly", icon: IconKeypad, order: "unlock.order.pinOnly" },
];

type CredKind = "password" | "pin";
/** 一条凭据的草稿：存没存 + 等着保存的明文（undefined = 这次草稿没动它；清空用 saved=false 表示） */
type CredDraft = { saved: boolean; pending?: string };
type Baseline = { method: UnlockMethodPref; auto: boolean; pw: boolean; pin: boolean };

export function DeviceUnlockDialog({ server, code, name, os, onClose }: {
  /** 设备的控制码所属中转（与"我的设备"、会话里的 server 同一个口径） */
  server: string;
  /** 6 位控制码 */
  code: string;
  /** 显示用的设备名（对话框副标题里） */
  name: string;
  /** 被控端的系统（副标题里）；空字符串表示不知道，这时只显示设备名 */
  os?: string;
  onClose: () => void;
}) {
  const t = useT();
  // dialog 挂载时同步 showModal：用 callback ref 在 DOM 插入的同一时刻打开，比放到父组件 effect 更早、
  // 少一帧"已挂载但未 open"的中间态。内容区高度另由 .dialog.device-unlock 的 height 规则保证
  // （见 styles.css，早期把高度塌缩误判成 showModal 时序问题，实测证明与此无关）。
  const ref = useCallback((node: HTMLDialogElement | null) => {
    if (node && !node.open) node.showModal();
  }, []);
  const inputRef = useRef<HTMLInputElement>(null);
  const toastTimer = useRef(0);
  const [method, setMethod] = useState<UnlockMethodPref>("auto");
  const [auto, setAuto] = useState(false);
  const [pw, setPw] = useState<CredDraft>({ saved: false });
  const [pin, setPin] = useState<CredDraft>({ saved: false });
  // 打开时读回来的样子：判断"有没有没保存的改动"的基线
  const [base, setBase] = useState<Baseline | null>(null);
  // 读已存的设置：读之前控件都禁用（免得拿默认值把存了的覆盖掉）；读失败就什么都不能改
  const [phase, setPhase] = useState<"loading" | "ready" | "failed">("loading");
  // 凭据块的界面状态：在编辑 / 在确认移除 / 明文显示中
  const [editing, setEditing] = useState<CredKind | null>(null);
  const [input, setInput] = useState("");
  const [showInput, setShowInput] = useState(false);
  const [confirming, setConfirming] = useState<CredKind | null>(null);
  const [revealed, setRevealed] = useState<CredKind | null>(null);
  const [plain, setPlain] = useState<{ password: string; pin: string } | null>(null);
  const [saving, setSaving] = useState(false);
  const [toast, setToast] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void api.loadDeviceUnlocks?.().then((list) => {
      if (cancelled) return;
      // 先按（中转，控制码）精确匹配；匹配不到再只按控制码兜底——早期条目没存 server，
      // Rust 端加载时会拿主中转回填，设备挂在别的转机上时只能靠控制码认回来
      const match = list.find((u) => u.server === server && u.code === code)
        ?? list.find((u) => u.code === code);
      const b: Baseline = match
        ? { method: match.method, auto: match.auto, pw: match.hasPassword, pin: match.hasPin }
        : { method: "auto", auto: false, pw: false, pin: false };
      setBase(b);
      if (match) {
        setMethod(match.method);
        setAuto(match.auto);
        setPw({ saved: match.hasPassword });
        setPin({ saved: match.hasPin });
      }
      setPhase("ready");
    }).catch(() => {
      if (!cancelled) setPhase("failed");
    });
    return () => { cancelled = true; };
  }, [server, code]);

  useEffect(() => () => window.clearTimeout(toastTimer.current), []);
  const showToast = (msg: string) => {
    setToast(msg);
    window.clearTimeout(toastTimer.current);
    toastTimer.current = window.setTimeout(() => setToast(null), 2400);
  };

  const ready = phase === "ready";
  const credOf = (kind: CredKind) => (kind === "password" ? pw : pin);
  const credDirty = (d: CredDraft, was: boolean) => d.saved !== was || d.pending !== undefined;
  const isDirty = (pwD: CredDraft, pinD: CredDraft) => base !== null && (
    method !== base.method || auto !== base.auto ||
    credDirty(pwD, base.pw) || credDirty(pinD, base.pin)
  );
  const dirty = isDirty(pw, pin);

  const setCred = (kind: CredKind, next: CredDraft) => {
    if (kind === "password") setPw(next); else setPin(next);
  };

  const startEdit = (kind: CredKind) => {
    setEditing(kind); setInput(""); setShowInput(false); setConfirming(null);
  };
  // 编辑里按"保存"只是改草稿；真正存是等"完成"
  const saveEdit = (kind: CredKind) => {
    if (!input.trim()) {
      showToast(t("unlock.emptyError"));
      inputRef.current?.focus();
      return;
    }
    setCred(kind, { saved: true, pending: input.trim() });
    setEditing(null);
  };
  const cancelEdit = () => { setEditing(null); setInput(""); setShowInput(false); };
  const askRemove = (kind: CredKind) => { setConfirming(kind); setEditing(null); };
  const doRemove = (kind: CredKind) => { setCred(kind, { saved: false }); setConfirming(null); };

  // 明文按需取（与解锁流程同一个来源）；取过就缓存到对话框关闭
  const toggleReveal = (kind: CredKind) => {
    if (revealed === kind) { setRevealed(null); return; }
    void api.deviceUnlockCreds?.(server, code).then((c) => {
      if (!c) { showToast(t("unlock.loadFailed")); return; }
      setPlain({ password: c.password ?? "", pin: c.pin ?? "" });
      setRevealed(kind);
    }, () => showToast(t("unlock.loadFailed")));
  };

  // 恢复成上次保存的样子（"取消"）
  const revert = () => {
    if (!base) return;
    setMethod(base.method);
    setAuto(base.auto);
    setPw({ saved: base.pw });
    setPin({ saved: base.pin });
    setEditing(null); setInput(""); setShowInput(false); setConfirming(null); setRevealed(null);
    showToast(t("unlock.cancelToast"));
  };

  // 一条凭据要发给保存接口的值：没动 / 存了没换都不传；清空传 ""；换了传新值
  const credPatch = (d: CredDraft, was: boolean): string | undefined => {
    if (d.pending !== undefined) return d.pending;
    return !d.saved && was ? "" : undefined;
  };

  const done = () => {
    if (!ready || saving || !base) return;
    // 编辑行开着时，「完成」先把输入的内容当作已存进草稿（等同于行内按了"保存"）再照常走：
    // 打了字没来得及点行内"保存"就按完成，不该把输入悄悄丢掉
    const commitEdit = (kind: CredKind): CredDraft =>
      editing === kind && input.trim() ? { saved: true, pending: input.trim() } : credOf(kind);
    const effPw = commitEdit("password");
    const effPin = commitEdit("pin");
    // 没有改动就直接关；有改动保存成功后留在原地（底脚变"设置已同步"），再按一次完成才关
    if (!isDirty(effPw, effPin)) { onClose(); return; }
    setSaving(true);
    const item: DeviceUnlockItem = { server, code, method, auto };
    const pwPatch = credPatch(effPw, base.pw);
    const pinPatch = credPatch(effPin, base.pin);
    if (pwPatch !== undefined) item.password = pwPatch;
    if (pinPatch !== undefined) item.pin = pinPatch;
    void api.saveDeviceUnlock?.(item).then(() => {
      setSaving(false);
      // 草稿落定：pending 清掉（不然底脚一直显示"有未保存的更改"），明文缓存也作废（存的是新值）
      setPw({ saved: effPw.saved });
      setPin({ saved: effPin.saved });
      setBase({ method, auto, pw: effPw.saved, pin: effPin.saved });
      setEditing(null); setInput(""); setShowInput(false);
      setConfirming(null); setRevealed(null); setPlain(null);
      showToast(t("unlock.savedToast"));
    }, () => {
      setSaving(false);
      showToast(t("unlock.saveFailed"));
    });
  };

  const flow = method === "auto" ? ["password", "pin"] as const
    : method === "pinFirst" ? ["pin", "password"] as const
    : method === "passwordOnly" ? ["password"] as const
    : ["pin"] as const;
  const arrowLabel = method === "auto" ? t("unlock.fallbackAuto")
    : method === "pinFirst" ? t("unlock.fallback") : null;

  // 一条凭据的整块：存了（打码 + 眼睛 + 更新 / 移除）、编辑中、没存（虚线框 + 添加）、确认移除，四种样子
  const renderCred = (kind: CredKind) => {
    const d = credOf(kind);
    const label = t(kind === "password" ? "unlock.password" : "unlock.pin");
    const hint = t(kind === "password" ? "unlock.passwordHint" : "unlock.pinHint");
    const Icon = kind === "password" ? IconKey : IconKeypad;
    const isEditing = editing === kind;
    const isRevealed = revealed === kind;
    const revealLabel = isRevealed ? t("unlock.hide", { name: label }) : t("unlock.show", { name: label });
    return (
      <div className={`unlock-cred${confirming === kind ? " confirming" : ""}`}>
        <div className="unlock-cred-head">
          <span className={`unlock-cred-icon ${kind}`}><Icon size={16} /></span>
          <div className="unlock-cred-names">
            <span className="unlock-cred-name">
              {label}
              {!isEditing && (
                <em className={`unlock-cred-badge${d.saved ? " ok" : ""}`}>
                  {d.saved ? t("unlock.saved") : t("unlock.unset")}
                </em>
              )}
            </span>
            <span className="unlock-cred-hint">{hint}</span>
          </div>
        </div>
        {confirming === kind ? (
          <div className="unlock-confirm">
            <p className="unlock-confirm-text">{t("unlock.confirmRemove", { name: label })}</p>
            <div className="unlock-confirm-actions">
              <button type="button" className="unlock-mini ghost" disabled={saving} onClick={() => setConfirming(null)}>
                {t("unlock.cancel")}
              </button>
              <button type="button" className="unlock-mini solid" disabled={saving} onClick={() => doRemove(kind)}>
                {t("unlock.confirmRemoveBtn")}
              </button>
            </div>
          </div>
        ) : isEditing ? (
          <div className="unlock-cred-edit">
            <div className="unlock-field">
              <span className="unlock-input-wrap">
                <input
                  ref={inputRef}
                  className="text-input"
                  type={showInput ? "text" : "password"}
                  autoComplete="new-password"
                  inputMode={kind === "pin" ? "numeric" : undefined}
                  disabled={saving}
                  aria-label={t("unlock.editPlaceholder", { name: label })}
                  placeholder={t("unlock.editPlaceholder", { name: label })}
                  value={input}
                  autoFocus
                  onChange={(e) => setInput(e.target.value)}
                  // 按回车就当"存进草稿"：输入法组字中的回车不算
                  onKeyDown={(e) => {
                    if (e.key !== "Enter" || e.nativeEvent.isComposing || e.nativeEvent.keyCode === 229) return;
                    saveEdit(kind);
                  }}
                />
                <button type="button" className="icon-btn unlock-eye" aria-label={revealLabel}
                  onClick={() => setShowInput(!showInput)}>
                  {showInput ? <IconEyeOff size={16} /> : <IconEye size={16} />}
                </button>
              </span>
              <button type="button" className="unlock-mini primary" disabled={saving} onClick={() => saveEdit(kind)}>
                {t("unlock.save")}
              </button>
              <button type="button" className="unlock-mini" disabled={saving} onClick={cancelEdit}>
                {t("unlock.cancel")}
              </button>
            </div>
            <p className="unlock-cred-note">{t("unlock.editHint")}</p>
          </div>
        ) : d.saved ? (
          <div className="unlock-cred-saved">
            <span className="unlock-mask">
              <span className="unlock-mask-value">
                {isRevealed ? (kind === "password" ? plain?.password : plain?.pin) : "••••••••••"}
              </span>
              {/* 草稿里换过凭据（还没存）：明文接口给的是旧值，不给眼睛 */}
              {d.pending === undefined && (
                <button type="button" className="icon-btn unlock-eye" aria-label={revealLabel}
                  disabled={saving} onClick={() => toggleReveal(kind)}>
                  {isRevealed ? <IconEyeOff size={16} /> : <IconEye size={16} />}
                </button>
              )}
            </span>
            <button type="button" className="unlock-mini" disabled={saving} onClick={() => startEdit(kind)}>
              <IconPencil size={14} />{t("unlock.update")}
            </button>
            <button type="button" className="unlock-mini danger" disabled={saving} onClick={() => askRemove(kind)}>
              <IconTrash size={14} />{t("unlock.clear")}
            </button>
          </div>
        ) : (
          <div className="unlock-cred-empty">
            <p className="unlock-empty-text">{t("unlock.emptyHint", { name: label })}</p>
            <button type="button" className="unlock-mini primary" disabled={saving} onClick={() => startEdit(kind)}>
              <IconPlus size={14} />{t("unlock.add", { name: label })}
            </button>
          </div>
        )}
      </div>
    );
  };

  return (
    <dialog
      ref={ref}
      className={`dialog device-unlock${phase === "failed" ? " failed" : ""}`}
      aria-labelledby="device-unlock-title"
      // 读取已存设置期间控件都禁用，告诉读屏软件先别念内容
      aria-busy={phase === "loading"}
      // 点对话框外面也关掉（还不支持 closedby 的浏览器里 Esc 照样能关）
      {...({ closedby: "any" } as object)}
      onClose={onClose}
      data-tauri-drag-region="false"
    >
      <header className="unlock-head">
        <span className="unlock-head-icon"><IconLock size={20} /></span>
        <div className="unlock-head-text">
          <h1 id="device-unlock-title" className="unlock-head-title">{t("unlock.dialogTitle")}</h1>
          <p className="unlock-head-sub">
            {os ? t("unlock.subtitle", { name, os }) : t("unlock.subtitleName", { name })}
          </p>
        </div>
        {/* 未保存状态放标题栏（关闭按钮旁），底脚左侧让给还原文字链接 */}
        <span className={`unlock-dirty${dirty ? "" : " clean"}`} role="status">
          <i className="unlock-dirty-dot" />
          {dirty ? t("unlock.dirty") : t("unlock.clean")}
        </span>
        <button type="button" className="icon-btn unlock-close" aria-label={t("session.close")} onClick={onClose}>
          <IconClose size={18} />
        </button>
      </header>
      <OverlayScrollbarsComponent className="unlock-body" options={osOptions}>
        {/* OS 会把内边距/宽度写死在它的滚动视口上（内联样式），列布局和内边距放在自己包的这层里 */}
        <div className="unlock-body-inner">
          {phase === "failed" ? (
            <p className="field-error" role="alert">{t("unlock.loadFailed")}</p>
          ) : (
            <>
              <section className="unlock-card">
                <ToggleRow
                  title={t("unlock.auto")}
                  desc={t("unlock.autoHint")}
                  checked={auto}
                  disabled={!ready}
                  onChange={(on) => setAuto(on)}
                />
                {auto && (
                  <div className="unlock-auto-detail">
                    <div className="unlock-chips">
                      <span className="unlock-chip">{t("unlock.autoChipConnect")}</span>
                      <span className="unlock-chip">{t("unlock.autoChipLock")}</span>
                    </div>
                    <p className="unlock-state-banner">{t("unlock.autoStateOn")}</p>
                  </div>
                )}
              </section>
              <section className="unlock-card">
                <h2 className="unlock-card-title">{t("unlock.method")}</h2>
                <p className="unlock-card-desc">{t("unlock.orderDesc")}</p>
                <div className="unlock-seg" role="group" aria-label={t("unlock.method")}>
                  <span
                    className="unlock-seg-thumb"
                    style={{ transform: `translateX(${METHODS.findIndex((m) => m.key === method) * 100}%)` }}
                  />
                  {METHODS.map((m) => (
                    <button
                      key={m.key}
                      type="button"
                      disabled={!ready}
                      className={method === m.key ? "active" : ""}
                      aria-pressed={method === m.key}
                      onClick={() => setMethod(m.key)}
                    >
                      <m.icon size={15} />
                      {t(m.label)}
                    </button>
                  ))}
                </div>
                <div className="unlock-order-box">
                  <p className="unlock-order-explain">
                    {t(METHODS.find((m) => m.key === method)?.order ?? "unlock.order.auto")}
                  </p>
                  <div className="unlock-flow" aria-hidden="true">
                    {flow.map((k, i) => (
                      <Fragment key={k}>
                        {i > 0 && arrowLabel && (
                          <span className="unlock-flow-arrow">
                            <span className="unlock-flow-line" />
                            <em>{arrowLabel}</em>
                            <IconArrowRight size={13} />
                          </span>
                        )}
                        <span className={`unlock-node ${k}`}>
                          <i className="unlock-node-dot" />
                          {k === "password" ? t("unlock.password") : t("unlock.pin")}
                        </span>
                      </Fragment>
                    ))}
                  </div>
                </div>
              </section>
              <section className="unlock-card">
                <div className="unlock-card-head">
                  <h2 className="unlock-card-title">{t("unlock.creds")}</h2>
                  <span className="unlock-badge">{t("unlock.credsBadge")}</span>
                </div>
                {renderCred("password")}
                {renderCred("pin")}
              </section>
              <section className="unlock-notice">
                <h2 className="unlock-notice-title"><IconInfo size={14} />{t("unlock.noticeTitle")}</h2>
                <ul className="unlock-notice-list">
                  <li>{t("unlock.notice1")}</li>
                  <li>{t("unlock.notice2")}</li>
                  <li>{t("unlock.notice3")}</li>
                </ul>
              </section>
            </>
          )}
        </div>
      </OverlayScrollbarsComponent>
      <footer className="unlock-foot">
        {/* 还原弱化成纯文字链接放左下角：把草稿恢复到上次保存的样子、留在对话框里；
            右侧取消 / 完成是主操作组（取消：关闭对话框、丢弃草稿，同右上角 × / Esc） */}
        <button type="button" className="unlock-revert-link" disabled={!ready || saving || !dirty} onClick={revert}>
          <IconRefresh size={13} />
          {t("unlock.revert")}
        </button>
        <span className="unlock-foot-actions">
          <button type="button" className="unlock-foot-btn ghost" disabled={saving} onClick={onClose}>
            {t("unlock.cancel")}
          </button>
          <button type="button" className="unlock-foot-btn unlock-done" disabled={!ready || saving} onClick={done}>
            {saving && <span className="spinner" />}
            {t("unlock.done")}
          </button>
        </span>
      </footer>
      {toast && <div className="toast" role="status">{toast}</div>}
    </dialog>
  );
}