// 虚拟屏的分辨率与缩放控件。加号配置弹窗（VirtualDisplayAddDialog）和工具栏的逐块面板
// （VirtualDisplayPanel）用的是同一套选项：自定义 + 等比预设、同一组缩放枚举。
// 抽在一起，免得两处各写一份慢慢漂移
import { useId } from "react";
import type { ExtensionResolution } from "../lib/api";
import { resolutionPresets } from "../lib/connection-form";
import { type MsgKey, t } from "../lib/i18n";
import { GlassSelect } from "./LiquidGlass";

/** 分辨率下拉的三种来源：跟随对方主屏、跟随本机屏幕、自定义。等比预设只是把数字填进宽高的捷径，不是一种模式 */
export type VirtualSizeMode = "host" | "local" | "custom";
export type VirtualSizeDraft = { mode: VirtualSizeMode; width: string; height: string; scale: number };

export function VirtualDisplayFields({ screen, value, busy, error, allowFollow, showResolution = true, onChange }: {
  screen: ExtensionResolution;
  value: VirtualSizeDraft;
  busy: boolean;
  /** 哪一项没填好（null = 没有）：两种文案的处置办法不一样，由调用方决定 */
  error: MsgKey | null;
  /**
   * 能不能选「跟随对方主屏 / 跟随本机屏幕」。逐块布局里每块都得是具体尺寸
   * （`valid_virtual_layout` 要求宽高非 0 且 follow 为 false），只有单屏那条通道能跟随
   */
  allowFollow: boolean;
  /** 扩展屏会话里分辨率由对方协商决定，这一段整个不给（缩放照常能改） */
  showResolution?: boolean;
  onChange: (patch: Partial<VirtualSizeDraft>) => void;
}) {
  const id = useId();
  const sizes = resolutionPresets(screen);
  const { mode, width, height, scale } = value;
  const custom = !allowFollow || mode === "custom";
  return (
    <>
      {showResolution && <>
        <label htmlFor={`${id}-size`}>{t("virtual.resolution")}</label>
        <GlassSelect id={`${id}-size`} name="resolution" disabled={busy} value={allowFollow ? mode : "custom"}
          onChange={(e) => {
            const next = e.currentTarget.value;
            const preset = sizes[Number(next)];
            // 选预设就是把它填进宽高、下拉回到「自定义」：预设只是填数字的捷径，不是一种模式
            if (preset) onChange({ mode: "custom", width: String(preset.width), height: String(preset.height) });
            else onChange({ mode: next === "host" || next === "local" ? next : "custom" });
          }}>
          {allowFollow && <>
            <option value="host">{t("virtual.primary")}</option>
            <option value="local">{t("virtual.follow")} · {screen.width} × {screen.height}</option>
          </>}
          <option value="custom">{t("extension.custom")}</option>
          <optgroup label={t("extension.presets")}>
            {sizes.map((p, i) => <option key={i} value={i}>{p.width} × {p.height}</option>)}
          </optgroup>
        </GlassSelect>
        {custom && <div className="virtual-size">
          {(["width", "height"] as const).map((axis) => (
            <div key={axis}>
              <label htmlFor={`${id}-${axis}`}>{t(`extension.${axis}`)}</label>
              <input type="number" className="text-input" min={320} max={8192} inputMode="numeric"
                required id={`${id}-${axis}`} name={axis} disabled={busy} aria-invalid={!!error}
                aria-describedby={error ? `${id}-error` : undefined}
                value={axis === "width" ? width : height}
                onChange={(e) => (axis === "width"
                  ? onChange({ width: e.currentTarget.value })
                  : onChange({ height: e.currentTarget.value }))} />
            </div>
          ))}
        </div>}
      </>}
      {error && <span role="alert" className="field-error" id={`${id}-error`}>{t(error)}</span>}
      <label htmlFor={`${id}-scale`}>{t("virtual.scale")}</label>
      <GlassSelect id={`${id}-scale`} name="scale" disabled={busy} value={scale}
        onChange={(e) => onChange({ scale: Number(e.currentTarget.value) })}>
        <option value={0}>{t("virtual.primary")}</option>
        <option value={1}>{t("virtual.recommended")}</option>
        {[100, 125, 150, 175, 200].map((n) => <option key={n} value={n}>{n}%</option>)}
      </GlassSelect>
    </>
  );
}