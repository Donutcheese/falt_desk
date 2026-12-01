/**
 * 接口地址解析（docx 段 10「WEB 发布」）。
 *
 * 生产由 `fault-platform-api` 托管前端产物，页面与接口同源，因此默认取当前页面的 origin：
 * 现场用哪台机器的域名或 IP 打开，接口就打到哪台机器，不会指向浏览器自己的 127.0.0.1。
 * 纯函数形式便于单测覆盖三条分支。
 */
export type ApiBaseLocation = {
  protocol: string;
  hostname: string;
  origin: string;
};

/** Tauri 自定义协议下的回环端口：桌面壳里没有 HTTP origin 可用。 */
export const DESKTOP_FALLBACK_BASE = "http://127.0.0.1:18443";

export function resolveApiBase(
  location: ApiBaseLocation,
  explicit?: string,
  dev?: boolean,
): string {
  const trimmed = (explicit || "").trim();
  if (trimmed) return trimmed.replace(/\/$/, "");
  if (location.protocol === "tauri:" || location.hostname === "tauri.localhost") {
    return DESKTOP_FALLBACK_BASE;
  }
  // Vite 开发服务器没有 /api 反代，回落到本机后端端口。
  if (dev) return DESKTOP_FALLBACK_BASE;
  return location.origin.replace(/\/$/, "");
}
