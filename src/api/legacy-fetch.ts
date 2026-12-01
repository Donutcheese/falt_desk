import type { V2OperationKey } from "../../../contracts/types/v2.ts";
import type { Client } from "./client.ts";
import { createCallV1 } from "./client-v1.ts";
import { ApiError } from "./errors.ts";
import { classifyError } from "./codes.ts";
import { notifyMemorySessionUnauthorized } from "./memory-session.ts";
import { databaseGeneration, sameView, viewDatabaseId } from "../runtime/databaseContext.ts";

/** 与 front-code `fetch.ts` 同形，供迁移期对照。 */
export type ApiFailure = {
  message: string;
  status: number;
  code?: string;
  requestId?: string | null;
  /** 契约错误体里的 details；机器码细节（如 COMTRADE 的 details.reason）从这里取。 */
  details?: Record<string, unknown> | null;
};

export type FetchResult<T> =
  | { ok: true; data: T; status: number }
  | { ok: false; failure: ApiFailure; aborted?: boolean };

export function downloadBlob(blob: Blob, filename: string) {
  const url = URL.createObjectURL(blob);
  const link = document.createElement("a");
  link.href = url;
  link.download = filename;
  link.click();
  URL.revokeObjectURL(url);
}

function apiErrorToFailure(e: ApiError): ApiFailure {
  return {
    message: e.message,
    status: e.status ?? 0,
    code: e.code ?? undefined,
    requestId: e.requestId,
  };
}

/** 将 path+method 映射到冻结 V2 operation（无法映射时走原始 fetch）。 */
function resolveV2Key(method: string, path: string): V2OperationKey | null {
  const clean = path.split("?")[0];
  const table: Array<[RegExp, V2OperationKey, string]> = [
    [/^\/api\/v2\/waves$/, "GET /api/v2/waves", "GET"],
    [/^\/api\/v2\/waves\/[^/]+$/, "GET /api/v2/waves/{id}", "GET"],
    [/^\/api\/v2\/waves\/[^/]+\/window$/, "GET /api/v2/waves/{id}/window", "GET"],
    [/^\/api\/v2\/waves\/[^/]+\/samples$/, "GET /api/v2/waves/{id}/samples", "GET"],
    [/^\/api\/v2\/auth\/me$/, "GET /api/v2/auth/me", "GET"],
    [/^\/api\/v2\/auth\/login$/, "POST /api/v2/auth/login", "POST"],
    [/^\/api\/v2\/auth\/logout$/, "POST /api/v2/auth/logout", "POST"],
    [/^\/api\/v2\/faults\/[^/]+$/, "GET /api/v2/faults/{id}", "GET"],
    [/^\/api\/v2\/faults\/[^/]+\/reviews$/, "POST /api/v2/faults/{id}/reviews", "POST"],
    [/^\/api\/v2\/topology$/, "GET /api/v2/topology", "GET"],
    [/^\/api\/v2\/topology$/, "PUT /api/v2/topology", "PUT"],
    [/^\/api\/v2\/location\/jobs$/, "POST /api/v2/location/jobs", "POST"],
    [/^\/api\/v2\/filters\/jobs$/, "POST /api/v2/filters/jobs", "POST"],
    [/^\/api\/v2\/jobs\/[^/]+$/, "GET /api/v2/jobs/{id}", "GET"],
  ];
  for (const [re, key, m] of table) {
    if (m === method && re.test(clean)) return key;
  }
  return null;
}

export function createLegacyFetch(deps: {
  baseUrl: string;
  client: Client;
  getToken: () => string | null;
  fetch?: typeof fetch;
}) {
  const callV1 = createCallV1({ baseUrl: deps.baseUrl, fetch: deps.fetch, getToken: deps.getToken, getDatabaseId: viewDatabaseId, getGeneration: databaseGeneration });
  const rawFetch = deps.fetch ?? fetch;

  return async function fetchJson<T>(
    path: string,
    _token: string,
    init: RequestInit = {},
  ): Promise<FetchResult<T>> {
    const method = (init.method ?? "GET").toUpperCase();
    const signal = init.signal ?? new AbortController().signal;
    const requestToken=deps.getToken();
    const viewGeneration = databaseGeneration();
    const databaseId = viewDatabaseId();
    const currentView = () => sameView(viewGeneration, databaseId);

    try {
      if (path.startsWith("/api/v1/health")) {
        const res = await rawFetch(`${deps.baseUrl.replace(/\/$/, "")}${path}`, { ...init, signal });
        const text = await res.text();
        const data = text ? JSON.parse(text) : null;
        if (!res.ok) {
          return { ok: false, failure: { message: String(data?.detail ?? res.statusText), status: res.status } };
        }
        return { ok: true, data: data as T, status: res.status };
      }

      if (path.startsWith("/api/v1/")) {
        const v1Key = path.includes("/operations/fault-records")
          ? "GET /api/v1/operations/fault-records"
          : path.includes("/parameters/") && method === "POST"
            ? "POST /api/v1/parameters/{table_id}"
            : null;
        if (v1Key === "GET /api/v1/operations/fault-records") {
          const q = path.includes("?") ? Object.fromEntries(new URLSearchParams(path.split("?")[1])) : {};
          const data = await callV1(v1Key, { query: q as never, signal });
          return { ok: true, data: data as T, status: 200 };
        }
        if (v1Key === "POST /api/v1/parameters/{table_id}") {
          const tableId = path.split("/parameters/")[1]?.split("/")[0] ?? "device_settings";
          const operatorToken = (init.headers as Headers | undefined)?.get?.("X-Operator-Token") ?? undefined;
          const body = init.body ? JSON.parse(String(init.body)) : {};
          const data = await callV1(v1Key, {
            path: { table_id: tableId },
            body,
            ...(operatorToken ? { operatorToken } : {}),
            signal,
          } as never);
          return { ok: true, data: data as T, status: 201 };
        }
        const res = await rawFetch(`${deps.baseUrl.replace(/\/$/, "")}${path}`, {
          ...init,
          signal,
          headers: authHeaders(init.headers, deps.getToken),
        });
        return parseRawResponse<T>(res, path, () => requestToken===deps.getToken(), currentView);
      }

      const v2Key = resolveV2Key(method, path);
      if (v2Key && method === "GET") {
        const data = await deps.client.call(v2Key, { signal, ...pathToArgs(v2Key, path) } as never);
        return { ok: true, data: data as T, status: 200 };
      }

      const res = await rawFetch(`${deps.baseUrl.replace(/\/$/, "")}${path}`, {
        ...init,
        signal,
        headers: authHeaders(init.headers, deps.getToken),
      });
      return parseRawResponse<T>(res, path, () => requestToken===deps.getToken(), currentView);
    } catch (e) {
      if (e instanceof ApiError) {
        if (e.status === 401 && requestToken===deps.getToken() && shouldNotifyUnauthorizedFromOperation(e.operation)) {
          notifyMemorySessionUnauthorized();
        }
        if (e.kind === "aborted") {
          return { ok: false, failure: apiErrorToFailure(e), aborted: true };
        }
        const outcome = classifyError(e);
        if (outcome.kind === "ignore") {
          return { ok: false, failure: apiErrorToFailure(e), aborted: true };
        }
        return { ok: false, failure: apiErrorToFailure(e) };
      }
      const message = e instanceof Error ? e.message : String(e);
      return { ok: false, failure: { message, status: 0 } };
    }
  };
}

function authHeaders(init: HeadersInit | undefined, getToken: () => string | null): Headers {
  const headers = new Headers(init);
  const token = getToken();
  if (token && !headers.has("authorization")) headers.set("authorization", `Bearer ${token}`);
  if (!headers.has("content-type")) headers.set("content-type", "application/json");
  const databaseId = viewDatabaseId();
  if (databaseId && !headers.has("X-Database-Id")) headers.set("X-Database-Id", databaseId);
  return headers;
}

function shouldNotifyUnauthorized(path: string): boolean {
  const clean = path.split("?")[0];
  return clean !== "/api/v2/auth/login" && clean !== "/api/v2/auth/logout";
}

function shouldNotifyUnauthorizedFromOperation(operation: string | undefined): boolean {
  if (!operation) return true;
  return operation !== "POST /api/v2/auth/login" && operation !== "POST /api/v2/auth/logout";
}

async function parseRawResponse<T>(res: Response, path: string, isCurrentSession: () => boolean, isCurrentView: () => boolean = () => true): Promise<FetchResult<T>> {
  const text = await res.text();
  if (!isCurrentView()) return { ok: false, aborted: true, failure: {status: 0, message: "地区已切换，丢弃迟到响应"} };
  let payload: unknown = null;
  try {
    payload = text ? JSON.parse(text) : null;
  } catch {
    payload = { message: text };
  }
  if (!res.ok) {
    if (res.status === 401 && isCurrentSession() && shouldNotifyUnauthorized(path)) {
      notifyMemorySessionUnauthorized();
    }
    const p = payload as Record<string, unknown> | null;
    const details = p && typeof p.details === "object" && p.details !== null ? (p.details as Record<string, unknown>) : null;
    return {
      ok: false,
      failure: {
        message: String(p?.message ?? p?.detail ?? res.statusText ?? "服务未返回原因"),
        status: res.status,
        code: typeof p?.code === "string" ? p.code : undefined,
        requestId: typeof p?.request_id === "string" ? p.request_id : undefined,
        details,
      },
    };
  }
  return { ok: true, data: payload as T, status: res.status };
}

function pathToArgs(key: V2OperationKey, path: string): Record<string, unknown> {
  const clean = path.split("?")[0];
  const qs = path.includes("?") ? Object.fromEntries(new URLSearchParams(path.split("?")[1])) : {};
  if (key === "GET /api/v2/waves/{id}/window" || key === "GET /api/v2/waves/{id}/samples") {
    const id = clean.split("/")[4];
    return { path: { id }, query: qs };
  }
  if (key === "GET /api/v2/waves/{id}") {
    return { path: { id: clean.split("/")[4] } };
  }
  if (key === "GET /api/v2/waves") {
    return { query: qs };
  }
  if (key === "GET /api/v2/faults/{id}") {
    return { path: { id: clean.split("/")[4] } };
  }
  if (key === "GET /api/v2/jobs/{id}") {
    return { path: { id: clean.split("/")[4] } };
  }
  return { query: qs };
}
