// 工具栏的「虚拟屏」面板：逐块列表。每块虚拟屏各有一份分辨率与缩放（逐屏独立），
// 改完一次把整份布局提交回去。加减交给标签条上的加号与关闭按钮（见拍板 3），
// 所以这里没有增删按钮——加号那个配置弹窗只配「即将新加的这一块」。
//
// 读取源是 s.virtualLayout：布局生效时对方停发单屏那条 n(23) 通道（host 的 controls.rs
// 里 status() 见到 controls.layout 就回 None），面板不能只挂 status，否则加了屏就没的调了
import { useEffect, useState } from "react";
import type { VirtualDisplaySettings, VirtualLayoutStatus, VirtualMonitor } from "../lib/api";
import { extensionResolution, screenResolution, validVirtualLayout } from "../lib/connection-form";
import { type MsgKey, t } from "../lib/i18n";
import { watchLocalScreen } from "../lib/local-screen";
import type { RemoteSession } from "../lib/session";
import { ExtensionPositionPicker } from "./ExtensionPositionPicker";
import { VirtualDisplayFields, type VirtualSizeDraft } from "./VirtualDisplayFields";

/** 一块的目标态草稿：控件里宽高是字符串，位置是四个方向之一 */
type Draft = VirtualSizeDraft & { position: VirtualMonitor["position"] };

const draft = (settings: VirtualDisplaySettings, position: VirtualMonitor["position"]): Draft => ({
  mode: "custom", width: String(settings.width), height: String(settings.height), scale: settings.scale, position,
});

/** 布局的整体状态怎么跟用户说：推迟与失败各有专词，其余按状态取词 */
function layoutHint(state: VirtualLayoutStatus["state"]): MsgKey {
  switch (state) {
    case "deferred": return "virtual.layoutDeferred";
    case "failed": return "virtual.layoutFailed";
    case "prepared":
    case "ready": return "virtual.layoutHint";
    default: return `virtual.${state}`;
  }
}

export function VirtualDisplayPanel({ s }: { s: RemoteSession }) {
  const [screen, setScreen] = useState(screenResolution);
  useEffect(() => watchLocalScreen(setScreen), []);
  const status = s.virtualDisplay;
  const layout = s.virtualLayout;
  const initial = status?.settings;
  // 单屏那条通道（还没有任何布局时）：分辨率可以跟随对方主屏或本机屏幕
  const [single, setSingle] = useState<VirtualSizeDraft>(() => ({
    mode: initial?.follow ? "local" : initial?.width ? "custom" : "host",
    width: String(initial?.width || status?.width || screen.width),
    height: String(initial?.height || status?.height || screen.height),
    scale: initial?.scale ?? 0,
  }));
  const [list, setList] = useState<Draft[]>(() => layout?.monitors.map((m) => draft(m.settings, m.position)) ?? []);
  const [index, setIndex] = useState(0);
  const [error, setError] = useState<MsgKey | null>(null);
  const manual = list.length > 0;
  const state = manual || !status ? layout?.state : status.state;
  const busy = !state || state === "applying" || state === "shared" || layout?.state === "shared";
  const actual = manual ? layout?.actual[index] : status;
  const update = (patch: Partial<VirtualSizeDraft>) => {
    setError(null);
    if (manual) setList(list.map((d, i) => (i === index ? { ...d, ...patch } : d)));
    else setSingle({ ...single, ...patch });
  };
  const submit = (event: React.FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (busy) return;
    if (manual) {
      const monitors: VirtualMonitor[] = [];
      for (const [i, d] of list.entries()) {
        const size = extensionResolution({ local: false, width: d.width, height: d.height }, screen);
        if (!size) {
          setIndex(i);
          setError("extension.invalid");
          return;
        }
        monitors.push({ position: d.position, settings: { ...size, scale: d.scale, follow: false } });
      }
      // 整组共享一块 8K 的像素预算：超了就提交不上去，先在这儿指出来是哪一块
      if (!validVirtualLayout(monitors)) {
        setError("virtual.limit");
        return;
      }
      s.configureVirtualLayout(monitors);
      return;
    }
    const size = single.mode === "host" ? { width: 0, height: 0 }
      : extensionResolution({ local: single.mode === "local", width: single.width, height: single.height }, screen);
    if (!size) {
      setError("extension.invalid");
      return;
    }
    s.configureVirtualDisplay({ ...size, scale: single.scale, follow: single.mode === "local" });
  };
  return (
    <form className="virtual-panel" aria-label={t("virtual.title")} onChange={() => setError(null)} onSubmit={submit}>
      <strong>{t("virtual.title")}</strong>
      {manual && <div className="virtual-list">
        {list.map((d, i) => (
          <button type="button" key={i} className={`dd-item${index === i ? " active" : ""}`} aria-pressed={index === i}
            onClick={() => { setIndex(i); setError(null); }}>
            <span>{t("virtual.number", { n: i + 1 })} · {t(`extension.${d.position}`)}</span>
            <span>{d.width} × {d.height}</span>
          </button>
        ))}
      </div>}
      {manual && <ExtensionPositionPicker value={list[index]?.position ?? "right"} disabled={busy}
        onChange={(position) => setList(list.map((d, i) => (i === index ? { ...d, position } : d)))} />}
      {(manual || status) && <VirtualDisplayFields screen={screen} value={manual ? list[index] ?? single : single}
        busy={busy} error={error} allowFollow={!manual} showResolution={!s.extension}
        onChange={update} />}
      <div className="field-hint" role="status">
        {actual && actual.width > 0 && <div>{actual.width} × {actual.height}{actual.scale ? ` · ${actual.scale}%` : ""}</div>}
        {status && !manual ? t(`virtual.${status.state}`) : state && t(layoutHint(state))}
      </div>
      {(manual || status) && <div className="virtual-actions">
        <button type="submit" className="primary-btn" disabled={busy}>
          {t(manual ? "virtual.applyLayout" : "virtual.apply")}
        </button>
      </div>}
    </form>
  );
}