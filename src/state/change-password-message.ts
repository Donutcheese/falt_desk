import { ApiError } from "../api/errors.ts";

/**
 * N-93（#123 @ a055f00，CTO 2026-10-18 11:43/11:44 · S14-FE-MSG）：
 * 改密失败 UI 仅当错误携带服务端 V2 `message` 时可展示「修改失败：{message}」；
 * 其余情况由 features 展示「修改失败，请稍后重试。」
 */
export function changePasswordFailureMessage(e: unknown): string | null {
  if (!(e instanceof ApiError)) return null;
  if (e.kind !== "http") return null;
  if (e.status === 401) return null;
  if (e.serverMessage !== true) return null;
  const trimmed = e.message.trim();
  if (!trimmed) return null;
  return e.message;
}
