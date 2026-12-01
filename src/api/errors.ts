import type { V2OperationKey } from "../../../contracts/types/v2.ts";

export type ApiErrorKind =
  | "http"
  | "network"
  | "timeout"
  | "aborted"
  | "parse";

export class ApiError extends Error {
  readonly kind: ApiErrorKind;
  readonly status: number | null;
  readonly code: string | null;
  readonly requestId: string | null;
  readonly details: Record<string, unknown> | null;
  readonly operation: V2OperationKey | "GET /api/v1/health" | string;
  /** 为 true 时表示 `message` 来自服务端 V2 错误体，可供 UI 展示（N-93 / S14-FE-MSG）。 */
  readonly serverMessage?: boolean;

  constructor(init: {
    kind: ApiErrorKind;
    status?: number | null;
    code?: string | null;
    message: string;
    requestId?: string | null;
    details?: Record<string, unknown> | null;
    operation: string;
    serverMessage?: boolean;
  }) {
    const serverMessageFromInit = init.serverMessage === true && init.message.trim() !== "";
    super(init.message || "服务未返回原因");
    this.name = "ApiError";
    this.kind = init.kind;
    this.status = init.status ?? null;
    this.code = init.code ?? null;
    this.requestId = init.requestId ?? null;
    this.details = init.details ?? null;
    this.operation = init.operation;
    if (serverMessageFromInit) {
      this.serverMessage = true;
    }
  }
}

export function isV2ErrorBody(
  x: unknown,
): x is { code: string; message: string; request_id: string; details?: Record<string, unknown> | null } {
  return (
    !!x &&
    typeof x === "object" &&
    typeof (x as { code?: unknown }).code === "string" &&
    (x as { code: string }).code.length > 0 &&
    typeof (x as { message?: unknown }).message === "string" &&
    typeof (x as { request_id?: unknown }).request_id === "string" &&
    (x as { request_id: string }).request_id.length > 0
  );
}

export function v1DetailMessage(payload: unknown): string {
  if (payload && typeof payload === "object" && typeof (payload as { detail?: unknown }).detail === "string") {
    return (payload as { detail: string }).detail;
  }
  if (payload && typeof payload === "object" && typeof (payload as { message?: unknown }).message === "string") {
    return (payload as { message: string }).message;
  }
  return "服务未返回原因";
}
