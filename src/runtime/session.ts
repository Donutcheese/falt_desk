/**
 * 桌面壳退出时 best-effort 吊销 session（§14）；不写 desktop 代码，仅导出供壳层调用。
 */

import { clearMemorySession, getMemorySessionToken } from "../api/memory-session.ts";

/** 须短于桌面壳 before-exit 2500ms（S14-DESK / CTO 终值）。 */
const DEFAULT_LOGOUT_ON_EXIT_TIMEOUT_MS = 1000;

type LogoutFn = (signal: AbortSignal) => Promise<void>;

let registeredLogout: LogoutFn | null = null;
let registeredClear: () => void = clearMemorySession;
let exitPromise: Promise<void> | null = null;

export function registerSessionRuntime(hooks: {
  logout: LogoutFn;
  clearSession?: () => void;
} | null): void {
  if (!hooks) {
    registeredLogout = null;
    registeredClear = clearMemorySession;
    return;
  }
  registeredLogout = hooks.logout;
  registeredClear = hooks.clearSession ?? clearMemorySession;
}

/**
 * 客户端退出时调用：带超时请求 logout，超时或失败均 resolve；随后清空内存会话。幂等。
 */
export function logoutOnExit(opts?: { timeoutMs?: number }): Promise<void> {
  if (exitPromise) return exitPromise;
  exitPromise = runLogoutOnExit(opts).finally(() => {
    exitPromise = null;
  });
  return exitPromise;
}

async function runLogoutOnExit(opts?: { timeoutMs?: number }): Promise<void> {
  const timeoutMs = opts?.timeoutMs ?? DEFAULT_LOGOUT_ON_EXIT_TIMEOUT_MS;
  const logout = registeredLogout;
  const hadToken = getMemorySessionToken() != null;
  try {
    if (logout && hadToken) {
      const ctrl = new AbortController();
      let handle: ReturnType<typeof globalThis.setTimeout> | undefined;
      // 请求适配器可能忽略 AbortSignal，退出必须由独立计时器收口。
      const timeout = new Promise<void>((resolve) => {
        handle = globalThis.setTimeout(() => {
          ctrl.abort();
          resolve();
        }, timeoutMs);
      });
      try {
        await Promise.race([Promise.resolve().then(() => logout(ctrl.signal)), timeout]);
      } catch {
        // §14：不 throw，由 finally 清本地
      } finally {
        globalThis.clearTimeout(handle);
      }
    }
  } finally {
    registeredClear();
  }
}

export { DEFAULT_LOGOUT_ON_EXIT_TIMEOUT_MS };
