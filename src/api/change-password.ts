import type { Clock } from "../runtime/deps.ts";
import { systemClock } from "../runtime/deps.ts";
import {
  EMPTY_NEW_PASSWORD_MESSAGE,
  INVALID_OLD_PASSWORD_MESSAGE,
} from "../state/reason-labels.ts";
import { DEFAULT_REQUEST_TIMEOUT_MS } from "./client.ts";
import { getMemorySessionToken, notifyMemorySessionUnauthorized } from "./memory-session.ts";
import { ApiError, isV2ErrorBody } from "./errors.ts";

export const CHANGE_PASSWORD_OPERATION = "POST /api/v2/auth/password" as const;

/** 改密：当前密码错误（400 `invalid_old_password`，CTO 10:32）。 */
export class InvalidOldPasswordError extends Error {
  readonly name = "InvalidOldPasswordError";
  readonly code = "invalid_old_password" as const;
  readonly status = 400;
  readonly requestId: string | null;

  constructor(message: string, requestId: string | null = null) {
    super(message);
    this.requestId = requestId;
  }
}

/** 新密码为空（400 `empty_new_password`，CTO 10:32）。 */
export class EmptyNewPasswordError extends Error {
  readonly name = "EmptyNewPasswordError";
  readonly code = "empty_new_password" as const;
  readonly status = 400;
  readonly requestId: string | null;

  constructor(message = EMPTY_NEW_PASSWORD_MESSAGE, requestId: string | null = null) {
    super(message);
    this.requestId = requestId;
  }
}

export function isInvalidOldPasswordError(e: unknown): e is InvalidOldPasswordError {
  return e instanceof InvalidOldPasswordError;
}

export function isEmptyNewPasswordError(e: unknown): e is EmptyNewPasswordError {
  return e instanceof EmptyNewPasswordError;
}

export type ChangePasswordInput = {
  oldPassword: string;
  newPassword: string;
  signal: AbortSignal;
};

/** 未知 400 `code` 回落 `ApiError`（测试工程师断言）。 */
export function mapChangePassword400(payload: unknown): Error {
  const message = isV2ErrorBody(payload) ? payload.message : "请求无效";
  const requestId = isV2ErrorBody(payload) ? payload.request_id : null;
  const code = isV2ErrorBody(payload) ? payload.code : null;
  if (code === "invalid_old_password") {
    return new InvalidOldPasswordError(message || INVALID_OLD_PASSWORD_MESSAGE, requestId);
  }
  if (code === "empty_new_password") {
    return new EmptyNewPasswordError(message || EMPTY_NEW_PASSWORD_MESSAGE, requestId);
  }
  return new ApiError({
    kind: "http",
    status: 400,
    code,
    message,
    requestId,
    operation: CHANGE_PASSWORD_OPERATION,
    ...(isV2ErrorBody(payload) ? { serverMessage: true as const } : {}),
  });
}

async function postChangePassword(
  deps: {
    baseUrl: string;
    getToken?: () => string | null;
    fetch?: typeof fetch;
    clock?: Clock;
    timeoutMs?: number;
    onNetworkError?: (e: ApiError) => void;
  },
  body: { old_password: string; new_password: string },
  signal: AbortSignal,
): Promise<{ response: Response; text: string }> {
  const fetchFn = deps.fetch ?? fetch;
  const clock = deps.clock ?? systemClock;
  const timeoutMs = deps.timeoutMs ?? DEFAULT_REQUEST_TIMEOUT_MS;
  const operation = CHANGE_PASSWORD_OPERATION;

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

  const headers = new Headers({ "content-type": "application/json" });
  const token = (deps.getToken ?? getMemorySessionToken)();
  if (token) headers.set("authorization", `Bearer ${token}`);

  const url = `${deps.baseUrl.replace(/\/$/, "")}/api/v2/auth/password`;

  try {
    const response = await fetchFn(url, {
      method: "POST",
      headers,
      body: JSON.stringify(body),
      signal: timeoutCtrl.signal,
    });
    const text = await response.text();
    return { response, text };
  } catch (err) {
    if (signal.aborted) {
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
    deps.onNetworkError?.(network);
    throw network;
  } finally {
    clock.clearTimeout(timeoutHandle);
    signal.removeEventListener("abort", onAbort);
  }
}

export function createChangePassword(deps: {
  baseUrl: string;
  getToken?: () => string | null;
  fetch?: typeof fetch;
  clock?: Clock;
  timeoutMs?: number;
  onNetworkError?: (e: ApiError) => void;
}) {
  return async function changePassword(input: ChangePasswordInput): Promise<void> {
    const { oldPassword, newPassword, signal } = input;
    if (newPassword.length === 0) {
      throw new EmptyNewPasswordError();
    }

    const { response, text } = await postChangePassword(
      deps,
      { old_password: oldPassword, new_password: newPassword },
      signal,
    );

    if (response.status === 204) {
      return;
    }

    let payload: unknown = null;
    if (text) {
      try {
        payload = JSON.parse(text);
      } catch {
        payload = null;
      }
    }

    if (response.status === 400) {
      throw mapChangePassword400(payload);
    }

    if (response.status === 401) {
      notifyMemorySessionUnauthorized();
      if (isV2ErrorBody(payload)) {
        throw new ApiError({
          kind: "http",
          status: 401,
          code: payload.code,
          message: payload.message,
          requestId: payload.request_id,
          operation: CHANGE_PASSWORD_OPERATION,
          serverMessage: true,
        });
      }
      throw new ApiError({
        kind: "http",
        status: 401,
        code: null,
        message: response.statusText,
        requestId: null,
        operation: CHANGE_PASSWORD_OPERATION,
      });
    }

    if (!response.ok) {
      if (isV2ErrorBody(payload)) {
        throw new ApiError({
          kind: "http",
          status: response.status,
          code: payload.code,
          message: payload.message,
          requestId: payload.request_id,
          operation: CHANGE_PASSWORD_OPERATION,
          serverMessage: true,
        });
      }
      throw new ApiError({
        kind: "http",
        status: response.status,
        code: null,
        message: response.statusText || "改密失败",
        requestId: null,
        operation: CHANGE_PASSWORD_OPERATION,
      });
    }
  };
}
