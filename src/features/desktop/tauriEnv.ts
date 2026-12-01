/** 仅用于 UI 展示：是否在 Tauri WebView 内运行（不发起 IPC）。 */

export type DesktopRuntime = "browser" | "tauri";

export function detectDesktopRuntime(): DesktopRuntime {
  if (typeof window === "undefined") return "browser";
  const w = window as Window & { __TAURI_INTERNALS__?: unknown; __TAURI__?: { core?: unknown } };
  if (w.__TAURI_INTERNALS__ != null || w.__TAURI__?.core != null) return "tauri";
  return "browser";
}

export function isTauriRuntime(): boolean {
  return detectDesktopRuntime() === "tauri";
}
