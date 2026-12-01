/**
 * §14（CTO 2026-10-18 10:08）：会话 token 仅进程内存；不读写 localStorage / sessionStorage / cookie / 文件。
 */

let memorySessionToken: string | null = null;

const unauthorizedListeners = new Set<() => void>();

export function getMemorySessionToken(): string | null {
  return memorySessionToken;
}

export function setMemorySessionToken(token: string | null): void {
  memorySessionToken = token;
}

export function clearMemorySession(): void {
  memorySessionToken = null;
}

/** 任意 API 401（除 login/logout 自身）时通知 auth/state 清空会话。 */
export function subscribeMemorySessionUnauthorized(listener: () => void): () => void {
  unauthorizedListeners.add(listener);
  return () => {
    unauthorizedListeners.delete(listener);
  };
}

export function notifyMemorySessionUnauthorized(): void {
  for (const listener of unauthorizedListeners) {
    listener();
  }
}

/** 测试或壳层重置；生产路径用 auth.clearSession / logoutOnExit。 */
export function resetMemorySessionModuleForTests(): void {
  memorySessionToken = null;
  unauthorizedListeners.clear();
}
