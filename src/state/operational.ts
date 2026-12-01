export type Tone = "normal" | "warning" | "error" | "unknown";
export type OperationalCheck = { id?: string; label?: string; tone: Tone; required: boolean; expiresAt?: number; detail?: string };
export const TONE_LABELS: Record<Tone, string> = { normal: "正常", warning: "需关注", error: "异常", unknown: "待确认" };

export function inspectHealth(value: unknown): { database: Tone; message: string } {
  if (!value || typeof value !== "object") return { database: "unknown", message: "健康响应缺少有效数据" };
  const body = value as Record<string, unknown>;
  if (body.migration_status === "mismatch") return { database: "error", message: "数据库版本不兼容，必要读写暂不可用" };
  if (body.db && body.db !== "ok") return { database: "error", message: "数据库暂不可用" };
  if (body.db === "ok" && body.migration_status === "current") return { database: "normal", message: "数据库基础检查正常" };
  return { database: "unknown", message: "尚无完整数据库健康证据" };
}

export function aggregateChecks(checks: OperationalCheck[], now = Date.now()): Tone {
  const resolved = checks.map(check => ({ ...check, tone: check.expiresAt !== undefined && check.expiresAt < now ? "unknown" as Tone : check.tone }));
  if (resolved.some(check => check.required && check.tone === "error")) return "error";
  if (resolved.some(check => check.tone === "warning" || (!check.required && check.tone === "error"))) return "warning";
  const required = resolved.filter(check => check.required);
  return required.length && required.every(check => check.tone === "normal") ? "normal" : "unknown";
}

/** 仅判断传输层，不代表现场装置、授时和数据质量。 */
export function linkTone(phase: string): Tone {
  if (phase === "transport_open") return "normal";
  if (phase === "opening") return "warning";
  if (phase === "fault" || phase === "disconnected") return "error";
  return "unknown";
}
