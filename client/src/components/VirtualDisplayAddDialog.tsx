// 加号配置弹窗：点标签条右边的加号，先在这里把「即将新加的这一块」配好，确认才发命令。
// 这份配置只作用于新加的那一块——每块虚拟屏各有一份设置（逐屏独立），既有那几块原样保留。
// 位置不在这里选：新的一块跟着最后一块接在桌面最外侧，同一条边上依次往外接
// （见 lib/session.ts 的 addVirtualDisplay 与 host 的 ExtensionLayout::origin）。
//
// 原生 <dialog>（showModal）：Esc 与点外面关掉、焦点留在对话框里、关掉后焦点回到加号按钮。
// 默认焦点落在分辨率下拉上（浏览器给第一个可聚焦元素），回车不会误加一块屏
import { useCallback, useEffect, useState } from "react";
import { extensionResolution, screenResolution, validVirtualLayout } from "../lib/connection-form";
import { type MsgKey, t } from "../lib/i18n";
import { watchLocalScreen } from "../lib/local-screen";
import type { RemoteSession } from "../lib/session";
import { VirtualDisplayFields, type VirtualSizeDraft } from "./VirtualDisplayFields";

export function VirtualDisplayAddDialog({ s, onClose }: { s: RemoteSession; onClose: () => void }) {
  const [screen, setScreen] = useState(screenResolution);
  useEffect(() => watchLocalScreen(setScreen), []);
  const monitors = s.virtualLayout?.monitors ?? [];
  const last = monitors[monitors.length - 1];
  // 默认跟着最后一块（依次往外接时尺寸一致看着最整齐），一块都没有时用被控端原来的默认
  const [draft, setDraft] = useState<VirtualSizeDraft>({
    mode: "custom",
    width: String(last?.settings.width ?? 1920),
    height: String(last?.settings.height ?? 1080),
    scale: last?.settings.scale ?? 0,
  });
  const [error, setError] = useState<MsgKey | null>(null);
  // dialog 挂载时同步 showModal：用 callback ref 在 DOM 插入的同一时刻打开，少一帧"已挂载但未 open"
  const ref = useCallback((node: HTMLDialogElement | null) => {
    if (node && !node.open) node.showModal();
  }, []);
  const update = (patch: Partial<VirtualSizeDraft>) => {
    setError(null);
    setDraft({ ...draft, ...patch });
  };
  const submit = (event: React.FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const size = extensionResolution({ local: false, width: draft.width, height: draft.height }, screen);
    if (!size) {
      setError("extension.invalid");
      return;
    }
    const settings = { ...size, scale: draft.scale, follow: false };
    // 整组共享一块 8K 的像素预算：新加的这块可能把总量顶爆。先在这儿拦下来，
    // 别发出去被对方静默拒绝（失败通知 n(9) 已经删了，拒了是什么都收不到的）
    if (!validVirtualLayout([...monitors, { settings, position: last?.position ?? "right" }])) {
      setError("virtual.limit");
      return;
    }
    // 发不出去（到上限、正在加 / 关、节流）就把弹窗留着并说出理由，别让用户以为加上了
    const blocked = s.addVirtualDisplay(settings);
    if (blocked === null) onClose();
    else setError(blocked);
  };
  return (
    <dialog ref={ref} className="dialog virtual-add" aria-labelledby="virtual-add-title"
      // 点对话框外面也关掉（还不支持 closedby 的浏览器里 Esc 照样能关）
      {...({ closedby: "any" } as object)}
      onClose={onClose}
      data-tauri-drag-region="false">
      <form onSubmit={submit}>
        <h1 id="virtual-add-title" className="dialog-title">{t("virtual.add")}</h1>
        <VirtualDisplayFields screen={screen} value={draft} busy={false} error={error}
          allowFollow={false} onChange={update} />
        <div className="dialog-actions">
          <button type="button" className="ghost-btn" onClick={onClose}>{t("confirm.cancel")}</button>
          <button type="submit" className="primary-btn">{t("virtual.addOk")}</button>
        </div>
      </form>
    </dialog>
  );
}