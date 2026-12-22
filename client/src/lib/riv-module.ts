// 桌面版由 Rust 直接解 RIV，不加载 Wasm。只有浏览器需要 riv-web。
import { isTauri } from "@tauri-apps/api/core";

export type RivBackend = "native" | WebAssembly.Module;

async function backend(): Promise<RivBackend | null> {
  try {
    if (isTauri()) return "native";
    if (typeof document === "undefined" || typeof WebAssembly === "undefined") return null;
    if (import.meta.env.AIRHAND_DESKTOP) return null;
    // 桌面开发时文件可以不存在；即使本机有网页构建缓存，桌面打包也能移除这条动态导入。
    const assets = import.meta.glob<string>("./riv_web.wasm", { import: "default", query: "?url" });
    const load = assets["./riv_web.wasm"];
    if (!load) throw new Error("missing RIV browser decoder");
    const res = await fetch(await load(), { signal: AbortSignal.timeout(5000) });
    if (!res.ok) throw new Error(`HTTP ${res.status}`);
    return await WebAssembly.compile(await res.arrayBuffer());
  } catch (error) {
    console.warn("RIV decoder unavailable", error);
    return null;
  }
}

// 顶层 promise，调用方（console.ts、codec.ts）都直接 await 它，没有一个负责接拒绝。
// 探测失败不是异常，是「这台机器没有 RIV」：这里保证这条 promise 永远不拒绝。
export const rivBackend = backend().catch(() => null);
