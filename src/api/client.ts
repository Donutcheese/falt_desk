import type { V2Operations, V2OperationKey } from "../../../contracts/types/v2.ts";
import type { Clock } from "../runtime/deps.ts";
import { systemClock } from "../runtime/deps.ts";
import { ApiError, isV2ErrorBody, v1DetailMessage } from "./errors.ts";
import { getMemorySessionToken, notifyMemorySessionUnauthorized } from "./memory-session.ts";

export const DEFAULT_REQUEST_TIMEOUT_MS = 15_000;

type Op<K extends V2OperationKey> = V2Operations[K];
type Ok<K extends V2OperationKey> = {
  [S in keyof Op<K>["responses"]]: S extends `2${string}` ? Op<K>["responses"][S] : never;
}[keyof Op<K>["responses"]];

type PathArg<K extends V2OperationKey> = Op<K> extends { path: infer P } ? { path: P } : { path?: never };
type QueryArg<K extends V2OperationKey> = Op<K> extends { query: infer Q } ? { query: Q } : { query?: never };
type BodyArg<K extends V2OperationKey> = Op<K> extends { requestBody: infer B } ? { body: B } : { body?: never };
type IdemArg<K extends V2OperationKey> = Op<K> extends { headers: { "Idempotency-Key": string } }
  ? { idempotencyKey: string }
  : Op<K> extends { headers: { "Idempotency-Key"?: string } }
    ? { idempotencyKey?: string }
    : { idempotencyKey?: never };

export type CallArgs<K extends V2OperationKey> = PathArg<K> &
  QueryArg<K> &
  BodyArg<K> &
  IdemArg<K> & { signal: AbortSignal; timeoutMs?: number };

export interface Client {
  call<K extends V2OperationKey>(key: K, args: CallArgs<K>): Promise<Ok<K>>;
  callBlob(key: "GET /api/v2/jobs/{id}/artifact" | "GET /api/v2/waves/{id}/files/{kind}", args: {
    path: Record<string, string>;
    signal: AbortSignal;
    timeoutMs?: number;
    headers?: Record<string, string>;
  }): Promise<Blob>;
}

function substitutePath(template: string, path: Record<string, string>): string {
  return template.replace(/\{([^}]+)\}/g, (_, name: string) => encodeURIComponent(path[name] ?? ""));
}

function buildQuery(query: Record<string, unknown> | undefined): string {
  if (!query) return "";
  const params = new URLSearchParams();
  for (const [k, v] of Object.entries(query)) {
    if (v === undefined || v === null) continue;
    params.set(k, String(v));
  }
  const s = params.toString();
  return s ? `?${s}` : "";
}

export function createClient(cfg: {
  baseUrl: string;
  getToken: () => string | null;
  getDatabaseId?: () => string | null;
  getGeneration?: () => number;
  fetch?: typeof fetch;
  clock?: Clock;
  onNetworkError?: (e: ApiError) => void;
}): Client {
  const fetchFn = cfg.fetch ?? fetch;
  const clock = cfg.clock ?? systemClock;

  async function runRequest(
    operation: string,
    method: string,
    urlPath: string,
    init: {
      signal: AbortSignal;
      timeoutMs?: number;
      body?: unknown;
      idempotencyKey?: string;
      json?: boolean;
    },
  ): Promise<{ response: Response; text: string; timedOut: boolean; aborted: boolean; token: string | null }> {
    const timeoutMs = init.timeoutMs ?? DEFAULT_REQUEST_TIMEOUT_MS;
    const timeoutCtrl = new AbortController();
    let timedOut = false;
    const timeoutHandle = clock.setTimeout(() => {
      timedOut = true;
      timeoutCtrl.abort();
    }, timeoutMs);

    const onAbort = () => timeoutCtrl.abort();
    if (init.signal.aborted) {
      clock.clearTimeout(timeoutHandle);
      throw new ApiError({ kind: "aborted", message: "已取消", operation });
    }
    init.signal.addEventListener("abort", onAbort);

    const headers = new Headers();
    const token = cfg.getToken() ?? getMemorySessionToken();
    if (token) headers.set("authorization", `Bearer ${token}`);
    if (init.body !== undefined && init.json !== false) {
      headers.set("content-type", "application/json");
    }
    if (init.idempotencyKey) headers.set("Idempotency-Key", init.idempotencyKey);
    const databaseId = cfg.getDatabaseId?.() ?? null;
    const generation = cfg.getGeneration?.() ?? 0;
    if (databaseId) headers.set("X-Database-Id", databaseId);

    const url = `${cfg.baseUrl.replace(/\/$/, "")}${urlPath}`;

    try {
      const response = await fetchFn(url, {
        method,
        headers,
        body: init.body !== undefined && init.json !== false ? JSON.stringify(init.body) : (init.body as BodyInit | undefined),
        signal: timeoutCtrl.signal,
      });
      const text = await response.text();
      if ((cfg.getGeneration?.() ?? 0) !== generation || (cfg.getDatabaseId?.() ?? null) !== databaseId) {
        throw new ApiError({ kind: "aborted", message: "地区已切换，丢弃迟到响应", operation });
      }
      return { response, text, timedOut: false, aborted: init.signal.aborted, token };
    } catch (err) {
      if (err instanceof ApiError) throw err;
      if (init.signal.aborted) {
        throw new ApiError({ kind: "aborted", message: "已取消", operation });
      }
      if (timedOut) {
        throw new ApiError({ kind: "timeout", message: "请求超时", operation });
      }
      const network = new ApiError({
        kind: "network",
        message: err instanceof Error ? err.message : String(err),
        operation,
      });
      cfg.onNetworkError?.(network);
      throw network;
    } finally {
      clock.clearTimeout(timeoutHandle);
      init.signal.removeEventListener("abort", onAbort);
    }
  }

  function parseHttpError(operation: string, response: Response, text: string): ApiError {
    let payload: unknown = null;
    if (text) {
      try {
        payload = JSON.parse(text);
      } catch {
        payload = null;
      }
    }
    if (isV2ErrorBody(payload)) {
      return new ApiError({
        kind: "http",
        status: response.status,
        code: payload.code,
        message: payload.message,
        requestId: payload.request_id,
        details: payload.details ?? null,
        operation,
      });
    }
    return new ApiError({
      kind: "http",
      status: response.status,
      code: null,
      message: v1DetailMessage(payload) || response.statusText || "服务未返回原因",
      requestId: null,
      operation,
    });
  }

  function handleAuth(e: ApiError, requestToken: string | null) {
    if (e.status !== 401) return;
    if (requestToken!==(cfg.getToken() ?? getMemorySessionToken())) return;
    if (e.operation === "POST /api/v2/auth/login" || e.operation === "POST /api/v2/auth/logout") {
      return;
    }
    notifyMemorySessionUnauthorized();
  }

  return {
    async call<K extends V2OperationKey>(key: K, args: CallArgs<K>): Promise<Ok<K>> {
      const [method, pathTemplate] = key.split(" ") as [string, string];
      const path = "path" in args && args.path ? (args.path as Record<string, string>) : {};
      const query = "query" in args ? (args.query as Record<string, unknown> | undefined) : undefined;
      const body = "body" in args ? args.body : undefined;
      const idempotencyKey = "idempotencyKey" in args ? args.idempotencyKey : undefined;
      const urlPath = substitutePath(pathTemplate, path) + buildQuery(query);

      const { response, text, token } = await runRequest(key, method, urlPath, {
        signal: args.signal,
        timeoutMs: args.timeoutMs,
        body,
        idempotencyKey,
      });

      if (!response.ok) {
        const err = parseHttpError(key, response, text);
        handleAuth(err, token);
        throw err;
      }

      if (response.status === 204 || text === "") {
        return null as Ok<K>;
      }
      const ct = response.headers.get("content-type") ?? "";
      if (!ct.includes("application/json")) {
        throw new ApiError({ kind: "parse", message: "响应非 JSON", operation: key, status: response.status });
      }
      try {
        return JSON.parse(text) as Ok<K>;
      } catch {
        throw new ApiError({ kind: "parse", message: "JSON 解析失败", operation: key, status: response.status });
      }
    },

    async callBlob(key, args) {
      const [method, pathTemplate] = key.split(" ") as [string, string];
      const urlPath = substitutePath(pathTemplate, args.path);
      const databaseId = cfg.getDatabaseId?.() ?? null;
      const generation = cfg.getGeneration?.() ?? 0;
      const headers = new Headers();
      const token = cfg.getToken() ?? getMemorySessionToken();
      if (token) headers.set("authorization", `Bearer ${token}`);
      if (databaseId) headers.set("X-Database-Id", databaseId);
      const response = await fetchFn(`${cfg.baseUrl.replace(/\/$/, "")}${urlPath}`, {
        method,
        headers,
        signal: args.signal,
      });
      if ((cfg.getGeneration?.() ?? 0) !== generation || (cfg.getDatabaseId?.() ?? null) !== databaseId) {
        throw new ApiError({ kind: "aborted", message: "地区已切换，丢弃迟到响应", operation: key });
      }
      if (!response.ok) {
        const text = await response.text();
        const err = parseHttpError(key, response, text);
        handleAuth(err, token);
        throw err;
      }
      const bytes = await response.arrayBuffer();
      if ((cfg.getGeneration?.() ?? 0) !== generation || (cfg.getDatabaseId?.() ?? null) !== databaseId) {
        throw new ApiError({ kind: "aborted", message: "地区已切换，丢弃迟到响应", operation: key });
      }
      return new Blob([bytes], { type: response.headers.get("content-type") ?? "application/octet-stream" });
    },
  };
}
