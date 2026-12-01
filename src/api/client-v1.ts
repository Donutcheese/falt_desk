import type { V1Operations } from "../../../contracts/types/v1.ts";
import type { Clock } from "../runtime/deps.ts";
import { systemClock } from "../runtime/deps.ts";
import { DEFAULT_REQUEST_TIMEOUT_MS } from "./client.ts";
import { ApiError, v1DetailMessage } from "./errors.ts";

type V1Key = keyof V1Operations;

type V1PathArg<K extends V1Key> = V1Operations[K] extends { path: infer P } ? { path: P } : { path?: never };
type V1QueryArg<K extends V1Key> = V1Operations[K] extends { query: infer Q } ? { query: Q } : { query?: never };
type V1BodyArg<K extends V1Key> = V1Operations[K] extends { requestBody: infer B } ? { body: B } : { body?: never };
type V1HeaderArg<K extends V1Key> = V1Operations[K] extends { headers: { "X-Operator-Token"?: string | null } }
  ? { operatorToken: string }
  : { operatorToken?: never };

export type CallV1Args<K extends V1Key> = V1PathArg<K> &
  V1QueryArg<K> &
  V1BodyArg<K> &
  V1HeaderArg<K> & { signal: AbortSignal; timeoutMs?: number };

export function createCallV1(cfg: {
  baseUrl: string;
  getToken?: () => string | null;
  getDatabaseId?: () => string | null;
  getGeneration?: () => number;
  fetch?: typeof fetch;
  clock?: Clock;
}) {
  const fetchFn = cfg.fetch ?? fetch;
  const clock = cfg.clock ?? systemClock;

  return async function callV1<K extends V1Key>(key: K, args: CallV1Args<K>): Promise<unknown> {
    const timeoutMs = args.timeoutMs ?? DEFAULT_REQUEST_TIMEOUT_MS;
    const timeoutCtrl = new AbortController();
    let timedOut = false;
    const handle = clock.setTimeout(() => {
      timedOut = true;
      timeoutCtrl.abort();
    }, timeoutMs);
    const onAbort = () => timeoutCtrl.abort();
    args.signal.addEventListener("abort", onAbort);

    const [method, pathTemplate] = key.split(" ") as [string, string];
    const path = "path" in args && args.path ? (args.path as Record<string, string>) : {};
    let urlPath = pathTemplate.replace(/\{([^}]+)\}/g, (_, n: string) => encodeURIComponent(path[n] ?? ""));
    if ("query" in args && args.query) {
      const params = new URLSearchParams();
      for (const [k, v] of Object.entries(args.query as Record<string, unknown>)) {
        if (v !== undefined && v !== null) params.set(k, String(v));
      }
      const q = params.toString();
      if (q) urlPath += `?${q}`;
    }

    const headers = new Headers();
    const databaseId = cfg.getDatabaseId?.() ?? null;
    const generation = cfg.getGeneration?.() ?? 0;
    if (databaseId) headers.set("X-Database-Id", databaseId);
    const sessionToken=cfg.getToken?.();
    if (sessionToken) headers.set("authorization", `Bearer ${sessionToken}`);
    if ("operatorToken" in args && args.operatorToken) {
      headers.set("X-Operator-Token", args.operatorToken);
    }
    if ("body" in args && args.body !== undefined) {
      headers.set("content-type", "application/json");
    }

    const url = `${cfg.baseUrl.replace(/\/$/, "")}${urlPath}`;

    try {
      const response = await fetchFn(url, {
        method,
        headers,
        body: "body" in args && args.body !== undefined ? JSON.stringify(args.body) : undefined,
        signal: timeoutCtrl.signal,
      });
      const text = await response.text();
      if ((cfg.getDatabaseId?.() ?? null) !== databaseId || (cfg.getGeneration?.() ?? 0) !== generation) {
        throw new ApiError({kind: "aborted", message: "地区已切换，丢弃迟到响应", operation: key});
      }
      if (!response.ok) {
        let payload: unknown = null;
        try {
          payload = text ? JSON.parse(text) : null;
        } catch {
          payload = null;
        }
        throw new ApiError({
          kind: "http",
          status: response.status,
          code: null,
          message: v1DetailMessage(payload),
          requestId: null,
          operation: key,
        });
      }
      if (response.status === 204 || !text) return null;
      return JSON.parse(text) as unknown;
    } catch (err) {
      if (args.signal.aborted) {
        throw new ApiError({ kind: "aborted", message: "已取消", operation: key });
      }
      if (timedOut) {
        throw new ApiError({ kind: "timeout", message: "请求超时", operation: key });
      }
      if (err instanceof ApiError) throw err;
      throw new ApiError({
        kind: "network",
        message: err instanceof Error ? err.message : String(err),
        operation: key,
      });
    } finally {
      clock.clearTimeout(handle);
      args.signal.removeEventListener("abort", onAbort);
    }
  };
}

/** 便捷：health 不带鉴权（v1.ts 未声明头）。 */
export async function fetchV1Health(
  baseUrl: string,
  signal: AbortSignal,
  fetchFn: typeof fetch = fetch,
  timeoutMs = 5_000,
): Promise<{ status: number; body: unknown }> {
  const ctrl = new AbortController();
  const t = setTimeout(() => ctrl.abort(), timeoutMs);
  signal.addEventListener("abort", () => ctrl.abort());
  try {
    const res = await fetchFn(`${baseUrl.replace(/\/$/, "")}/api/v1/health`, { signal: ctrl.signal });
    const text = await res.text();
    let body: unknown = null;
    try {
      body = text ? JSON.parse(text) : null;
    } catch {
      body = null;
    }
    return { status: res.status, body };
  } finally {
    clearTimeout(t);
    signal.removeEventListener("abort", () => ctrl.abort());
  }
}
