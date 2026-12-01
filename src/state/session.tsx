import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react";
import type { Principal } from "../../../contracts/types/v2.ts";
import { createClient } from "../api/client.ts";
import { createAuthStore } from "../api/auth.ts";
import { createChangePassword } from "../api/change-password.ts";
import { createHealthMonitor, type HealthShellState } from "../api/health.ts";
import { createLegacyFetch } from "../api/legacy-fetch.ts";
import { createSupplementApi } from "../api/supplement-api.ts";
import { createEventStream } from "../api/events.ts";
import { notifyStreamResync, publishStreamItem } from "./events-bus.ts";
import { createPageSessionRegistry } from "./pageSessionStore.ts";
import { createAccountCache } from "./store.ts";
import { createJobHistoryStore } from "./jobHistory.ts";
import { createToastQueue, type ToastKind } from "./toast.ts";
import { ToastHost } from "./ToastHost.tsx";
import { systemClock, documentVisibility } from "../runtime/deps.ts";
import { databaseGeneration } from "../runtime/databaseContext.ts";
import { installDesktopExitHook } from "../runtime/desktop-exit.ts";
import { registerSessionRuntime } from "../runtime/session.ts";
import { getMemorySessionToken } from "../api/memory-session.ts";
import { BOOTSTRAP_ADMIN_USERNAME, formatSessionExpiresAt } from "./session-display.ts";

export type HealthSnapshot = {
  online: boolean;
  lastOkAt: number | null;
  message: string;
  shell: HealthShellState;
};

export type SessionValue = {
  token: string | null;
  setToken: (value: string | null) => void;
  principal: Principal | null;
  /** §14：`session_expires_at === null` 时为「—」，供 front-code 展示（勿再读 storage）。 */
  sessionExpiresAtDisplay: string;
  bootstrapAdminUsername: typeof BOOTSTRAP_ADMIN_USERNAME;
  refreshPrincipal: () => Promise<void>;
  can: (permission: string) => boolean;
  health: HealthSnapshot;
  pushToast: (kind: ToastKind, text: string) => void;
  apiBaseUrl: string;
  /** 替代 features/shared/fetch.ts */
  fetchJson: ReturnType<typeof createLegacyFetch>;
  pageSessions: ReturnType<typeof createPageSessionRegistry>;
  accountCache: ReturnType<typeof createAccountCache>;
  jobHistory: ReturnType<typeof createJobHistoryStore>;
  supplement: ReturnType<typeof createSupplementApi>;
  /** CTO 10:31：`POST /api/v2/auth/password`；当前 session 保持。 */
  changePassword: ReturnType<typeof createChangePassword>;
};

const SessionContext = createContext<SessionValue | null>(null);

export type LinkerSessionProviderProps = {
  children: ReactNode;
  apiBaseUrl: string;
};

/** 完整覆盖 AppSession + fetch + 全局 health/events/toast（T07-0）。 */
export function LinkerSessionProvider({ children, apiBaseUrl }: LinkerSessionProviderProps) {
  const toastQueue = useMemo(() => createToastQueue({ clock: systemClock }), []);
  const pageSessions = useMemo(() => createPageSessionRegistry(), []);
  const accountCache = useMemo(() => createAccountCache(), []);
  const jobHistory = useMemo(() => createJobHistoryStore(), []);
  const accountKeyRef = useRef("");

  const client = useMemo(
    () =>
      createClient({
        baseUrl: apiBaseUrl,
        getToken: () => getMemorySessionToken(),
        getDatabaseId: () => sessionStorage.getItem("fl-view-database-id"),
        getGeneration: () => databaseGeneration(),
        clock: systemClock,
        onNetworkError: () => healthRef.current?.notifyBusinessNetworkFailure(),
      }),
    [apiBaseUrl],
  );

  const authRef = useRef<ReturnType<typeof createAuthStore> | null>(null);
  const healthRef = useRef<ReturnType<typeof createHealthMonitor> | null>(null);

  const auth = useMemo(
    () =>
      createAuthStore({
        client,
        onTokenChange: (t) => {
          const subject = authRef.current?.getState().principal?.subject ?? "";
          const nextKey = t ? subject || `token:${t.slice(0, 8)}` : "";
          if (nextKey !== accountKeyRef.current) {
            jobHistory.clear();
            accountKeyRef.current = nextKey;
          }
          pageSessions.resetForAccount(nextKey);
          if (!t) {
            accountCache.clearAll();
            pageSessions.clearAll();
          }
        },
      }),
    [client, pageSessions, accountCache, jobHistory],
  );
  authRef.current = auth;

  const supplement = useMemo(
    () => createSupplementApi({ baseUrl: apiBaseUrl, getToken: () => getMemorySessionToken(), client }),
    [apiBaseUrl, client],
  );

  const fetchJson = useMemo(
    () =>
      createLegacyFetch({
        baseUrl: apiBaseUrl,
        client,
        getToken: () => getMemorySessionToken(),
      }),
    [apiBaseUrl, client],
  );

  const changePassword = useMemo(
    () =>
      createChangePassword({
        baseUrl: apiBaseUrl,
        getToken: () => getMemorySessionToken(),
        clock: systemClock,
        onNetworkError: () => healthRef.current?.notifyBusinessNetworkFailure(),
      }),
    [apiBaseUrl],
  );

  const [authState, setAuthState] = useState(auth.getState());
  const [healthShell, setHealthShell] = useState<HealthShellState>(() => ({
    state: "real",
    reasons: [],
    message: "",
    lastOkMs: null,
  }));

  useEffect(() => {
    const unsubState = auth.subscribe(setAuthState);
    const detach401 = auth.attach();
    return () => {
      unsubState();
      detach401();
    };
  }, [auth]);

  useEffect(() => {
    registerSessionRuntime({
      logout: (signal) => auth.logout(signal),
      clearSession: () => auth.clearSession(),
    });
    installDesktopExitHook();
    return () => registerSessionRuntime(null);
  }, [auth]);

  useEffect(() => {
    const monitor = createHealthMonitor({
      baseUrl: apiBaseUrl,
      clock: systemClock,
      visibility: documentVisibility,
      timeZone: Intl.DateTimeFormat().resolvedOptions().timeZone,
      onRecovered: () => {
        /* 各页按 pageSessions + generation 自行重拉 */
      },
    });
    healthRef.current = monitor;
    monitor.start();
    const off = monitor.subscribe(setHealthShell);
    return () => {
      off();
      monitor.stop();
    };
  }, [apiBaseUrl]);

  // 首屏一定是未登录状态（令牌只存在内存里），此时还没有 events.read；
  // 直接开流会被判 forbidden 并静默，登录成功后也不会重连，页面的实时刷新全部失效。
  // 因此把「能否读事件」作为依赖：登录后重建事件流，退出时销毁（轮 41 修复）。
  const canReadEvents = authState.principal !== null && auth.can("events.read");

  useEffect(() => {
    if (!canReadEvents) return;
    const events = createEventStream({
      baseUrl: apiBaseUrl,
      getToken: () => getMemorySessionToken(),
      getDatabaseId: () => sessionStorage.getItem("fl-view-database-id"),
      getGeneration: () => databaseGeneration(),
      canReadEvents: () => auth.can("events.read"),
      clock: systemClock,
      // 事件必须有人消费：转发到进程内总线，页面据此重拉；resync 时全量重拉。
      handlers: {
        onItem: (item) => publishStreamItem(item),
        onResyncRequired: () => notifyStreamResync(),
      },
    });
    events.start();
    return () => events.stop();
  }, [apiBaseUrl, auth, canReadEvents]);

  const refreshPrincipal = useCallback(async () => {
    const ctrl = new AbortController();
    await auth.refreshMe(ctrl.signal);
  }, [auth]);

  const setToken = useCallback(
    (value: string | null) => {
      if (!value) {
        auth.clearSession();
        return;
      }
      auth.setToken(value);
    },
    [auth],
  );

  const can = useCallback((permission: string) => auth.can(permission as never), [auth]);

  const pushToast = useCallback((kind: ToastKind, text: string) => toastQueue.push(kind, text), [toastQueue]);

  const health: HealthSnapshot = useMemo(
    () => ({
      online: healthShell.state === "real" && healthShell.tone !== "error",
      lastOkAt: healthShell.lastOkMs,
      message: healthShell.message || (healthShell.state === "real" ? "服务在线" : "离线"),
      shell: healthShell,
    }),
    [healthShell],
  );

  const sessionExpiresAtDisplay = formatSessionExpiresAt(authState.principal?.session_expires_at);

  const value = useMemo<SessionValue>(
    () => ({
      token: authState.token,
      setToken,
      principal: authState.principal,
      sessionExpiresAtDisplay,
      bootstrapAdminUsername: BOOTSTRAP_ADMIN_USERNAME,
      refreshPrincipal,
      can,
      health,
      pushToast,
      apiBaseUrl,
      fetchJson,
      pageSessions,
      accountCache,
      jobHistory,
      supplement,
      changePassword,
    }),
    [
      authState,
      sessionExpiresAtDisplay,
      setToken,
      refreshPrincipal,
      can,
      health,
      pushToast,
      apiBaseUrl,
      fetchJson,
      pageSessions,
      accountCache,
      jobHistory,
      supplement,
      changePassword,
    ],
  );

  return (
    <SessionContext.Provider value={value}>
      {children}
      <ToastHost queue={toastQueue} />
    </SessionContext.Provider>
  );
}

export function useLinkerSession(): SessionValue {
  const ctx = useContext(SessionContext);
  if (!ctx) throw new Error("LinkerSessionProvider 缺失");
  return ctx;
}

/** 迁移别名：front-code 删除 AppSession 后改用此 hook。 */
export const useAppSession = useLinkerSession;
