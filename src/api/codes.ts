import type { DataState, StateReason } from "../state/anchors.ts";
import { ApiError } from "./errors.ts";

/**
 * CONTRACT-SUPPLEMENT §2.2 L-01 — **已签 @ b22bca2**（`origin/grok-ui/backend-p0gap`）：
 * login 401 `invalid_credentials`；其余鉴权 401 `unauthorized`。归类见 `classifyError`（T07-0 D2 + login 例外）。
 */
export const AUTH_ERROR_CODES = [
  { status: 401, code: "invalid_credentials", state: "error", reason: "http_error" },
  { status: 401, code: "unauthorized", state: "denied", reason: "unauthorized" },
  { status: 403, code: "forbidden", state: "denied", reason: "forbidden" },
] as const satisfies ReadonlyArray<{ status: number; code: string; state: DataState; reason: StateReason }>;

/** N-01（DESIGN-NEXT-six-pages @ 39f197f）：不提账号停用。 */
export const LOGIN_INVALID_CREDENTIALS_MESSAGE = "用户名或密码不正确";

/**
 * §1 — **已签 @ f51add5**（0.8）。
 * HTTP `last_admin` 映射既有 `data-state-reason` **`last_admin_protected`**，不新增 reason。
 */
export const SUPPLEMENT_S1_ERROR_CODES = [
  { status: 409, code: "last_admin", state: "error", reason: "last_admin_protected" },
] as const satisfies ReadonlyArray<{ status: number; code: string; state: DataState; reason: StateReason }>;

/**
 * §7 — **已签 @ cb4f334**（CTO 群内签字）。
 * 422 `migration_invalid`（target 校验）；409 迁移冲突；**需要修订 oas**（不复用 `import_invalid`）。
 */
export const SUPPLEMENT_S7_ERROR_CODES = [
  { status: 409, code: "migration_preview_stale", state: "error", reason: "migration_preview_stale" },
  { status: 409, code: "migration_target_not_empty", state: "error", reason: "migration_target_not_empty" },
  { status: 422, code: "migration_invalid", state: "error", reason: "migration_invalid" },
] as const satisfies ReadonlyArray<{ status: number; code: string; state: DataState; reason: StateReason }>;

/** @deprecated 别名；请用 `SUPPLEMENT_S7_ERROR_CODES`。 */
export const PENDING_07_ERROR_CODES = SUPPLEMENT_S7_ERROR_CODES;

export const KNOWN_ERROR_CODES = [
  ...SUPPLEMENT_S7_ERROR_CODES,
  ...SUPPLEMENT_S1_ERROR_CODES,
  { status: 404, code: "wave_not_found", state: "error", reason: "not_found" },
  { status: 404, code: "fault_not_found", state: "error", reason: "not_found" },
  { status: 404, code: "job_not_found", state: "error", reason: "not_found" },
  { status: 404, code: "command_not_found", state: "error", reason: "not_found" },
  { status: 404, code: "wave_file_missing", state: "error", reason: "wave_file_missing" },
  { status: 409, code: "link_busy", state: "error", reason: "link_busy" },
  { status: 409, code: "idempotency_conflict", state: "error", reason: "idempotency_conflict" },
  { status: 409, code: "revision_conflict", state: "error", reason: "revision_conflict" },
  { status: 409, code: "wave_file_pack_failed", state: "failed", reason: "wave_file_pack_failed" },
  { status: 503, code: "link_unavailable", state: "failed", reason: "link_unavailable" },
  { status: 429, code: "too_many_downloads", state: "error", reason: "too_many_downloads" },
  { status: 400, code: "invalid_old_password", state: "error", reason: "invalid_old_password" },
  { status: 400, code: "empty_new_password", state: "error", reason: "empty_new_password" },
] as const satisfies ReadonlyArray<{ status: number; code: string; state: DataState; reason: StateReason }>;

export const TERMINAL_CODES = [
  { status: 409, code: "job_terminal" },
  { status: 409, code: "command_terminal" },
] as const;

export type ErrorOutcome =
  | { kind: "state"; state: DataState; reason: StateReason; requestId: string | null }
  | { kind: "toast_then_refresh"; requestId: string | null }
  | { kind: "form_error"; requestId: string | null; message: string }
  | { kind: "ignore" };

function st(state: DataState, reason: StateReason, e: ApiError): ErrorOutcome {
  return { kind: "state", state, reason, requestId: e.requestId };
}

export function classifyError(e: ApiError): ErrorOutcome {
  if (e.kind === "aborted") return { kind: "ignore" };
  if (e.kind === "network") return st("error", "network", e);
  if (e.kind === "timeout") return st("error", "timeout", e);
  if (e.kind === "parse") return st("error", "http_error", e);
  if (e.status === 401 && e.operation === "POST /api/v2/auth/login") {
    const message =
      e.code === "invalid_credentials" ? LOGIN_INVALID_CREDENTIALS_MESSAGE : e.message || "登录失败";
    return { kind: "form_error", requestId: e.requestId, message };
  }
  if (e.status === 401) return st("denied", "unauthorized", e);
  if (e.status === 403) return st("denied", "forbidden", e);
  if (TERMINAL_CODES.some((t) => t.status === e.status && t.code === e.code)) {
    return { kind: "toast_then_refresh", requestId: e.requestId };
  }
  const hit = KNOWN_ERROR_CODES.find((k) => k.status === e.status && k.code === e.code);
  return hit ? st(hit.state, hit.reason, e) : st("error", "http_error", e);
}
