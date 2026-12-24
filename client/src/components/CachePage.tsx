// 设置页「缓存」：查看和清除本机的日志文件（后端见 src-tauri/src/cache.rs）。
// 前端只传目录标识（"user"/"system"）和文件名，路径由 Rust 解析、文件名过白名单。
// 清除分两步确认（和 PresetCombosPanel 一个套路）：第一次点进入"待确认"，2.5 秒内再点一次才真删。
import { useEffect, useState } from "react";
import type { CacheClearReport, CacheLogDir, CacheLogs } from "../lib/api";
import { useT } from "../lib/i18n";
import { formatBytes, formatTime } from "../lib/log-cache";
import { IconRefresh, IconTrash } from "./Icons";

export function CachePage({ cache }: { cache: CacheLogs }) {
  const t = useT();
  const [dirs, setDirs] = useState<CacheLogDir[]>([]);
  const [loading, setLoading] = useState(true);
  const [loadFailed, setLoadFailed] = useState(false);
  // 尾部查看：同一时间只展开一个文件
  const [tailOf, setTailOf] = useState<{ dir: string; name: string } | null>(null);
  const [tailText, setTailText] = useState<string | null>(null);
  const [pendingClear, setPendingClear] = useState<string | null>(null);
  const [report, setReport] = useState<CacheClearReport | null>(null);

  useEffect(() => {
    if (!pendingClear) return;
    const timer = setTimeout(() => setPendingClear(null), 2500);
    return () => clearTimeout(timer);
  }, [pendingClear]);

  async function reload() {
    setLoading(true);
    try {
      setDirs(await cache.list());
      setLoadFailed(false);
    } catch {
      setLoadFailed(true);
    } finally {
      setLoading(false);
    }
  }

  // 打开页面就列一次；cache 是模块级常量，不会变
  useEffect(() => {
    void reload();
  }, []);

  async function viewTail(dir: string, name: string) {
    if (tailOf?.dir === dir && tailOf.name === name) {
      setTailOf(null);
      return;
    }
    setTailOf({ dir, name });
    setTailText(null);
    try {
      setTailText(await cache.tail(dir, name));
    } catch {
      setTailText("");
    }
  }

  async function clearDir(dir: string) {
    if (pendingClear !== dir) {
      setPendingClear(dir);
      return;
    }
    setPendingClear(null);
    try {
      setReport(await cache.clear(dir));
    } catch (e) {
      setReport({ deleted: [], failed: [e instanceof Error ? e.message : String(e)] });
    }
    await reload();
  }

  return (
    <>
      <h1 className="page-title">{t("settings.cache")}</h1>
      <div className="cache-toolbar">
        <button className="ghost-btn small" onClick={() => void reload()} disabled={loading}>
          <IconRefresh size={14} />
          <span>{t("cache.refresh")}</span>
        </button>
      </div>
      {loadFailed && <p className="cache-error">{t("cache.loadFailed")}</p>}
      {report && (
        <div className="cache-result">
          <div className="row-title">{t("cache.cleared", { n: report.deleted.length })}</div>
          {report.failed.length > 0 && (
            <div className="row-desc">
              {t("cache.clearFailed", { n: report.failed.length })}：{report.failed.join("；")}
            </div>
          )}
        </div>
      )}
      {dirs.map((d) => (
        <section className="group" key={d.id}>
          <h2 className="group-title">{t(d.id === "system" ? "cache.dir.system" : "cache.dir.user")}</h2>
          <div className="rows">
            <div className="row">
              <div className="row-text">
                <div className="path">{d.path}</div>
                <div className="row-desc">
                  {t("cache.total")} {formatBytes(d.bytes)}
                </div>
              </div>
              <div className="row-control">
                <button
                  className={`danger-ghost small${pendingClear === d.id ? " armed" : ""}`}
                  disabled={loading || d.files.length === 0}
                  aria-label={t(pendingClear === d.id ? "cache.clearConfirm" : "cache.clear")}
                  onClick={() => void clearDir(d.id)}
                >
                  <IconTrash size={14} />
                  <span>{t(pendingClear === d.id ? "cache.clearConfirm" : "cache.clear")}</span>
                </button>
              </div>
            </div>
            {d.files.length === 0 ? (
              <div className="row">
                <div className="row-text">
                  <div className="row-desc">{t("cache.empty")}</div>
                </div>
              </div>
            ) : (
              d.files.map((f) => {
                const open = tailOf?.dir === d.id && tailOf.name === f.name;
                return (
                  <div className="row stack cache-file" key={f.name}>
                    <div className="row-text">
                      <div className="row-title">{f.name}</div>
                      <div className="row-desc">
                        {formatBytes(f.bytes)}
                        {f.modifiedMs > 0 ? ` · ${formatTime(f.modifiedMs)}` : ""}
                      </div>
                    </div>
                    <div className="row-control">
                      <button className="text-btn" onClick={() => void viewTail(d.id, f.name)}>
                        {t(open ? "cache.hide" : "cache.view")}
                      </button>
                    </div>
                    {open && <pre className="cache-tail">{tailText ?? t("cache.loading")}</pre>}
                  </div>
                );
              })
            )}
          </div>
          <div className="group-foot">{t("cache.note")}</div>
        </section>
      ))}
    </>
  );
}