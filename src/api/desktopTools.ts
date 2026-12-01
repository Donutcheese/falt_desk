/**
 * 需求⑥：进程管理的「独立工具窗口」桥接。
 *
 * 两条约束写在前面，避免以后有人“顺手”改坏：
 * - token 只经壳层进程内存转交（§14：不写 localStorage / sessionStorage / cookie / 文件）；
 *   工具窗口取到后同样只放内存，关闭窗口或注销即失效。
 * - 浏览器里没有壳层命令：`openProcessToolWindow` 返回明确错误，页面按钮置灰，
 *   不假装“已弹出窗口”。
 */

export const TOOL_WINDOW_ROUTE = "#/processes";

export const TOOL_WINDOW_HINT =
  "「独立窗口」只在桌面客户端里能用：它打开的是同一套界面里的「进程管理」页（#/processes 直链），登录状态由桌面客户端在内存里转交（不写浏览器存储），关掉窗口即失效；用浏览器打开时没有这个能力，按钮是灰的。";

export const TOOL_WINDOW_FALLBACK_DETAIL =
  "已请求桌面客户端打开独立窗口；窗口打开的是同一套界面，关掉它不会退出程序（只有关闭主窗口才会退出）。";

type ToolInvoke = (command: string, args?: Record<string, unknown>) => Promise<unknown>;

type ToolBridge = { invoke: ToolInvoke };

function toolBridge(): ToolBridge | null {
  const tauri = (globalThis as { __TAURI__?: { core?: { invoke?: unknown } } }).__TAURI__;
  const invoke = tauri?.core?.invoke;
  return typeof invoke === "function" ? { invoke: invoke as ToolInvoke } : null;
}

export function desktopToolWindowAvailable(): boolean {
  return toolBridge() !== null;
}

/** 当前窗口是不是「工具窗口」直链（壳层用 `index.html#/processes` 打开）。 */
export function isToolWindowRoute(hash: string = typeof window === "undefined" ? "" : window.location.hash): boolean {
  return hash === TOOL_WINDOW_ROUTE;
}

/** 壳层加载工具窗口时用的相对地址（纯函数，给单测用）。 */
export function toolWindowLocation(route: string = TOOL_WINDOW_ROUTE): string {
  const trimmed = route.trim();
  return trimmed ? `index.html${trimmed}` : "index.html";
}

export type ToolWindowResult =
  | { ok: true; label: string }
  | { ok: false; code: "desktop_tools_unavailable" | "desktop_tool_window_failed"; message: string };

export async function openProcessToolWindow(): Promise<ToolWindowResult> {
  const bridge = toolBridge();
  if (!bridge) {
    return {
      ok: false,
      code: "desktop_tools_unavailable",
      message: "浏览器里没有这个能力：请从桌面客户端打开，独立窗口才能共用登录状态。",
    };
  }
  try {
    const label = await bridge.invoke("desktop_open_tool_window", { kind: "processes" });
    if (typeof label !== "string" || !label) {
      return { ok: false, code: "desktop_tool_window_failed", message: "桌面客户端没有返回窗口标识。" };
    }
    return { ok: true, label };
  } catch (error) {
    const message = typeof error === "string" ? error : "桌面客户端打开独立窗口失败。";
    return { ok: false, code: "desktop_tool_window_failed", message };
  }
}

/** 主窗口登录成功后把 token 交给壳层暂存；浏览器里直接返回 false。 */
export async function shareDesktopSession(token: string | null): Promise<boolean> {
  const bridge = toolBridge();
  if (!bridge) return false;
  try {
    if (token) {
      await bridge.invoke("desktop_share_session", { token });
    } else {
      await bridge.invoke("desktop_clear_session");
    }
    return true;
  } catch {
    return false;
  }
}

/** 工具窗口挂载时取一次 token；没有则返回 null（页面按未登录处理）。 */
export async function takeDesktopToolSession(): Promise<string | null> {
  const bridge = toolBridge();
  if (!bridge) return null;
  try {
    const token = await bridge.invoke("desktop_tool_session");
    return typeof token === "string" && token ? token : null;
  } catch {
    return null;
  }
}
