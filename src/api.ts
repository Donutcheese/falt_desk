import { resolveApiBase } from "./apiBase.ts";

const base = () =>
  resolveApiBase(
    { protocol: window.location.protocol, hostname: window.location.hostname, origin: window.location.origin },
    import.meta.env.VITE_API_BASE,
    import.meta.env.DEV,
  );

export function apiBase(): string {
  return base();
}

/** 遗留入口：token 须来自内存会话（§14），不得从 localStorage / sessionStorage / cookie 读取。 */
export async function api<T>(path: string, token: string, init: RequestInit = {}): Promise<T> {
  const headers = new Headers(init.headers);
  if (token) headers.set("authorization", `Bearer ${token}`);
  if (init.body && !headers.has("content-type")) headers.set("content-type", "application/json");
  const response = await fetch(`${base()}${path}`, { ...init, headers });
  const text = await response.text();
  const payload = text ? JSON.parse(text) : null;
  if (!response.ok) {
    const message = payload?.detail || payload?.message || response.statusText;
    throw new Error(String(message));
  }
  return payload as T;
}
