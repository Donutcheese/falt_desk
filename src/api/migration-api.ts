import type { Clock } from "../runtime/deps.ts";
import { systemClock } from "../runtime/deps.ts";
import type { MigrationExecuteRequest } from "./supplement-contract.ts";
import { DEFAULT_REQUEST_TIMEOUT_MS } from "./client.ts";
import { ApiError, isV2ErrorBody } from "./errors.ts";
import { notifyMemorySessionUnauthorized } from "./memory-session.ts";

/** 契约 0.9.3 §7 L554：`POST /api/v2/admin/migrations/execute`（不新增 V1 路由，L589）。 */
export const LEGACY_MIGRATION_EXECUTE_OPERATION = "POST /api/v2/admin/migrations/execute" as const;

const EXECUTE_PATH = "/api/v2/admin/migrations/execute";

/** openapi-v2.yaml L2411–L2419：1–128 位可见 ASCII（0x21–0x7E）。 */
const IDEMPOTENCY_KEY_PATTERN = /^[\x21-\x7E]{1,128}$/;

/**
 * CONTRACT-SUPPLEMENT §7（`CONTRACT-SUPPLEMENT.md` L578）：`MigrationExecuteResult` 为 **202** + `{ job_id }`。
 * CTO 2026-10-18 12:17：linker 成功体收窄为 `{ job_id: string }`（不含完整 JobSnapshot）。
 */
export type LegacyMigrationExecuteResult = { job_id: string };

export type ExecuteLegacyMigrationCall = {
  signal: AbortSignal;
  /**
   * §7 L554 / L573 `Idempotency-Key`：由调用方在用户每次确认执行时生成一次；
   * 用户手动重试时沿用同一个 key（迁移 execute 不幂等，禁止客户端自动重放）。
   */
  idempotencyKey: string;
};

function parseExecuteSuccessBody(text: string, status: number): LegacyMigrationExecuteResult {
  const operation = LEGACY_MIGRATION_EXECUTE_OPERATION;
  if (text === "") {
    throw new ApiError({ kind: "parse", message: "迁移执行响应为空", operation, status });
  }
  let parsed: unknown;
  try {
    parsed = JSON.parse(text);
  } catch {
    throw new ApiError({ kind: "parse", message: "JSON 解析失败", operation, status });
  }
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
    throw new ApiError({ kind: "parse", message: "迁移执行响应格式无效", operation, status });
  }
  const jobId = (parsed as { job_id?: unknown }).job_id;
  if (typeof jobId !== "string" || jobId.trim() === "") {
    throw new ApiError({ kind: "parse", message: "迁移执行响应缺少 job_id", operation, status });
  }
  return { job_id: jobId };
}

function parseHttpError(status: number, payload: unknown, fallbackMessage: string): ApiError {
  if (isV2ErrorBody(payload)) {
    return new ApiError({
      kind: "http",
      status,
      code: payload.code,
      message: payload.message,
      requestId: payload.request_id,
      details: payload.details ?? null,
      operation: LEGACY_MIGRATION_EXECUTE_OPERATION,
      serverMessage: true,
    });
  }
  return new ApiError({
    kind: "http",
    status,
    code: null,
    message: fallbackMessage,
    requestId: null,
    operation: LEGACY_MIGRATION_EXECUTE_OPERATION,
  });
}

/**
 * 执行旧表迁移（§7 L554）。`idempotencyKey` 见 {@link ExecuteLegacyMigrationCall}。
 */
export async function executeLegacyMigration(
  deps: {
    baseUrl: string;
    getToken: () => string | null;
    fetch?: typeof fetch;
    clock?: Clock;
    timeoutMs?: number;
  },
  body: MigrationExecuteRequest,
  call: ExecuteLegacyMigrationCall,
): Promise<LegacyMigrationExecuteResult> {
  const idempotencyKey = call.idempotencyKey.trim();
  if (idempotencyKey === "") {
    throw new TypeError("Idempotency-Key 不能为空");
  }
  if (!IDEMPOTENCY_KEY_PATTERN.test(idempotencyKey)) {
    throw new TypeError("Idempotency-Key 必须为 1–128 位可见 ASCII 字符");
  }

  const fetchFn = deps.fetch ?? fetch;
  const clock = deps.clock ?? systemClock;
  const timeoutMs = deps.timeoutMs ?? DEFAULT_REQUEST_TIMEOUT_MS;
  const operation = LEGACY_MIGRATION_EXECUTE_OPERATION;
  const { signal } = call;

  const headers = new Headers({ "content-type": "application/json" });
  headers.set("Idempotency-Key", idempotencyKey);
  const token = deps.getToken();
  if (token) headers.set("authorization", `Bearer ${token}`);

  const url = `${deps.baseUrl.replace(/\/$/, "")}${EXECUTE_PATH}`;
  const bodyText = JSON.stringify(body);

  const timeoutCtrl = new AbortController();
  let timedOut = false;
  const timeoutHandle = clock.setTimeout(() => {
    timedOut = true;
    timeoutCtrl.abort();
  }, timeoutMs);

  const onAbort = () => timeoutCtrl.abort();
  if (signal.aborted) {
    clock.clearTimeout(timeoutHandle);
    throw new ApiError({ kind: "aborted", message: "已取消", operation });
  }
  signal.addEventListener("abort", onAbort);

  try {
    const response = await fetchFn(url, {
      method: "POST",
      headers,
      body: bodyText,
      signal: timeoutCtrl.signal,
    });
    const text = await response.text();

    if (response.status === 401) {
      notifyMemorySessionUnauthorized();
      let payload: unknown = null;
      if (text) {
        try {
          payload = JSON.parse(text);
        } catch {
          payload = null;
        }
      }
      throw parseHttpError(401, payload, response.statusText);
    }

    if (!response.ok) {
      let payload: unknown = null;
      if (text) {
        try {
          payload = JSON.parse(text);
        } catch {
          payload = null;
        }
      }
      const fallback =
        response.statusText ||
        (response.status === 404 ? "未找到" : response.status === 501 ? "未实现" : "迁移执行失败");
      throw parseHttpError(response.status, payload, fallback);
    }

    if (response.status !== 202) {
      throw new ApiError({
        kind: "parse",
        message: `迁移执行响应状态须为 202，实际 ${response.status}`,
        operation,
        status: response.status,
      });
    }

    return parseExecuteSuccessBody(text, response.status);
  } catch (err) {
    if (signal.aborted) {
      throw new ApiError({ kind: "aborted", message: "已取消", operation });
    }
    if (timedOut) {
      throw new ApiError({ kind: "timeout", message: "请求超时", operation });
    }
    if (err instanceof ApiError) throw err;
    throw new ApiError({
      kind: "network",
      message: err instanceof Error ? err.message : String(err),
      operation,
    });
  } finally {
    clock.clearTimeout(timeoutHandle);
    signal.removeEventListener("abort", onAbort);
  }
}
