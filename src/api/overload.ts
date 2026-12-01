import type { Tone } from "../state/operational.ts";

/**
 * docx 817 段 231「系统过载保护」的前端读法。
 *
 * `/api/v1/health` 的 `overload` 是采集端入库路径的实时水位：
 * - `normal`：并发低于 75%，正常；
 * - `busy`：并发达到 75%，接近上限；
 * - `saturated`：并发已打满，新请求会被 429 拒绝并让采集端退避重传。
 */
export type OverloadState = {
  state: "normal" | "busy" | "saturated";
  limit: number;
  queue_limit: number;
  wait_ms: number | null;
  active: number;
  queued: number;
  accepted: number;
  rejected: number;
  last_rejected_at: string | null;
};

function num(value: unknown): number {
  return typeof value === "number" && Number.isFinite(value) ? value : 0;
}

function text(value: unknown): string | null {
  return typeof value === "string" && value.trim() !== "" ? value : null;
}

/** 从健康检查响应里读水位；字段不合法时返回 undefined，界面按「未知」展示。 */
export function readOverload(body: unknown): OverloadState | undefined {
  if (!body || typeof body !== "object" || Array.isArray(body)) return undefined;
  const raw = (body as { overload?: unknown }).overload;
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return undefined;
  const record = raw as Record<string, unknown>;
  const state = record.state;
  if (state !== "normal" && state !== "busy" && state !== "saturated") return undefined;
  return {
    state,
    limit: num(record.limit),
    queue_limit: num(record.queue_limit),
    wait_ms: typeof record.wait_ms === "number" ? record.wait_ms : null,
    active: num(record.active),
    queued: num(record.queued),
    accepted: num(record.accepted),
    rejected: num(record.rejected),
    last_rejected_at: text(record.last_rejected_at),
  };
}

const STATE_LABELS: Record<OverloadState["state"], string> = {
  normal: "正常",
  busy: "接近上限",
  saturated: "已限流",
};

/** 水位 → 状态条语气与说明。 */
export function overloadCheck(overload: OverloadState | undefined): { tone: Tone; detail: string } {
  if (!overload) {
    return { tone: "unknown", detail: "尚无过载保护水位（接口未返回 overload 字段）" };
  }
  // 当前水位不高但曾经拒绝过，也算「需关注」：说明采集端确实撞上过限流。
  const tone: Tone =
    overload.state === "saturated"
      ? "error"
      : overload.state === "busy" || overload.rejected > 0
        ? "warning"
        : "normal";
  const stateLabel =
    overload.state === "normal" && overload.rejected > 0
      ? "当前正常（曾触发限流）"
      : STATE_LABELS[overload.state];
  const parts = [
    `${stateLabel} · 并发 ${overload.active}/${overload.limit}`,
    `排队 ${overload.queued}/${overload.queue_limit}`,
    `累计拒绝 ${overload.rejected}`,
  ];
  if (overload.rejected > 0 && overload.last_rejected_at) {
    parts.push(`最近 ${overload.last_rejected_at}`);
  }
  return { tone, detail: parts.join(" · ") };
}
