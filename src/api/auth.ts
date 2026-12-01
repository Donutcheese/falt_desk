import type { PermissionCode, Principal, SessionCreated, V2Operations, V2OperationKey } from "../../../contracts/types/v2.ts";
import { V2_PERMISSION_OF } from "../../../contracts/types/v2-permissions.ts";
import type { Client } from "./client.ts";
import { LOGIN_INVALID_CREDENTIALS_MESSAGE } from "./codes.ts";
import { ApiError } from "./errors.ts";
import {
  clearMemorySession,
  getMemorySessionToken,
  setMemorySessionToken,
  subscribeMemorySessionUnauthorized,
} from "./memory-session.ts";

/** L-01：login 401 `invalid_credentials` 用固定文案，不按会话失效处理。 */
export function normalizeLoginApiError(e: ApiError): ApiError {
  if (e.operation !== "POST /api/v2/auth/login" || e.status !== 401) return e;
  if (e.code === "invalid_credentials") {
    return new ApiError({
      kind: e.kind,
      status: e.status,
      code: e.code,
      message: LOGIN_INVALID_CREDENTIALS_MESSAGE,
      requestId: e.requestId,
      details: e.details,
      operation: e.operation,
    });
  }
  return e;
}

/** 操作 → 权限的全量映射：由契约生成，`generate_types.py --verify` 保证与 openapi-v2.yaml 同步。 */
export const PERMISSION_OF = V2_PERMISSION_OF satisfies {
  [K in V2OperationKey]: V2Operations[K]["permission"];
};

export type PermissionMap = typeof PERMISSION_OF;

export type AuthState = {
  token: string | null;
  principal: Principal | null;
  permissions: readonly PermissionCode[];
  writeSuspended: boolean;
  writeSuspendMessage: string | null;
};

export function createAuthStore(deps: {
  client: Client;
  onTokenChange?: (token: string | null) => void;
}) {
  let state: AuthState = {
    token: null,
    principal: null,
    permissions: [],
    writeSuspended: false,
    writeSuspendMessage: null,
  };

  const listeners = new Set<(s: AuthState) => void>();

  let memory401ModuleUnsub: (() => void) | null = null;
  let memory401AttachRefs = 0;

  function onMemorySessionUnauthorized() {
    if (getMemorySessionToken() != null || state.principal != null) {
      clearSession();
    }
  }

  /** 挂载 UI 时注册全局 401 监听（StrictMode 下与 effect cleanup 对称 attach/detach）。 */
  function attach(): () => void {
    if (memory401AttachRefs === 0) {
      memory401ModuleUnsub = subscribeMemorySessionUnauthorized(onMemorySessionUnauthorized);
    }
    memory401AttachRefs += 1;
    let detached = false;
    return () => {
      if (detached) return;
      detached = true;
      memory401AttachRefs = Math.max(0, memory401AttachRefs - 1);
      if (memory401AttachRefs === 0 && memory401ModuleUnsub) {
        memory401ModuleUnsub();
        memory401ModuleUnsub = null;
      }
    };
  }

  function emit() {
    for (const l of listeners) l(state);
  }

  function setToken(token: string | null) {
    setMemorySessionToken(token);
    state = { ...state, token };
    deps.onTokenChange?.(token);
    emit();
  }

  function setPrincipal(principal: Principal | null, writeSuspended = false, msg: string | null = null) {
    state = {
      ...state,
      principal,
      permissions: principal?.permissions ?? [],
      writeSuspended,
      writeSuspendMessage: msg,
    };
    emit();
  }

  /** 仅按 `GET /api/v2/auth/me` 的 `principal.permissions` 逐项精确匹配；不认 `*` 通配（CTO 12:16，admin 非 `*`）。 */
  function can(perm: PermissionCode): boolean {
    if (isWritePermission(perm) && state.writeSuspended) return false;
    return state.permissions.includes(perm);
  }

  function clearSession() {
    clearMemorySession();
    state = {
      ...state,
      token: null,
      principal: null,
      permissions: [],
      writeSuspended: false,
      writeSuspendMessage: null,
    };
    deps.onTokenChange?.(null);
    emit();
  }

  async function login(body: { username: string; password: string }, signal: AbortSignal) {
    let session: SessionCreated;
    try {
      session = (await deps.client.call("POST /api/v2/auth/login", { body, signal })) as SessionCreated;
    } catch (e) {
      if (e instanceof ApiError) throw normalizeLoginApiError(e);
      throw e;
    }
    // #118：oas 201+SessionCreated(session_token) 与 Rust 200+{token,principal} 均兼容（client 用 response.ok）。
    const created = session as SessionCreated & { token?: string };
    const sessionToken = created.session_token ?? created.token ?? null;
    if (!sessionToken) {
      throw new ApiError({ kind: "parse", message: "登录响应缺少 session_token", operation: "POST /api/v2/auth/login" });
    }
    setToken(sessionToken);
    setPrincipal(created.principal);
    await refreshMe(signal);
  }

  async function refreshMe(signal: AbortSignal) {
    try {
      const me = await deps.client.call("GET /api/v2/auth/me", { signal });
      setPrincipal(me as Principal);
    } catch (e) {
      if (e instanceof ApiError && e.status === 401) {
        clearSession();
        return;
      }
      setPrincipal(state.principal, true, "无法确认当前账号权限，写操作已暂停");
    }
  }

  async function logout(signal: AbortSignal) {
    try {
      await deps.client.call("POST /api/v2/auth/logout", { signal });
    } catch {
      // 无论网络/401 均清本地（T07-0）
    } finally {
      clearSession();
    }
  }

  function handleUnauthorized() {
    if (getMemorySessionToken() == null && state.principal == null) return;
    clearSession();
  }

  /** 销毁 auth 实例时强制退订（勿在 StrictMode effect cleanup 调用，以免摘掉仍活跃的 401 监听）。 */
  function dispose() {
    if (memory401ModuleUnsub) {
      memory401ModuleUnsub();
      memory401ModuleUnsub = null;
    }
    memory401AttachRefs = 0;
  }

  return {
    subscribe(fn: (s: AuthState) => void) {
      listeners.add(fn);
      fn({ ...state, token: getMemorySessionToken() });
      return () => {
        listeners.delete(fn);
      };
    },
    getState: () => ({ ...state, token: getMemorySessionToken() }),
    can,
    login,
    logout,
    refreshMe,
    handleUnauthorized,
    clearSession,
    setToken,
    attach,
    dispose,
  };
}

/** 写权限判定：events.read 等读权限在 writeSuspended 时仍可用。 */
export function isWritePermission(perm: PermissionCode): boolean {
  return (
    perm.endsWith(".write") ||
    perm.endsWith(".manage") ||
    perm.includes("commands.submit") ||
    perm === "jobs.cancel" ||
    perm === "exports.create" ||
    perm === "reports.create" ||
    perm === "analysis.run" ||
    perm === "waves.import" ||
    perm === "ingestion.write"
  );
}
