import type { Tone } from "../state/operational.ts";

/**
 * 需求①「采集数据质量」的前端读法：`/api/v1/health` 的 `ingest` 段。
 *
 * 口径（与后端一致，不放大）：
 * - 只算窗口内平台**收到**的记录：入库波形条数、被隔离报文条数、最集中的隔离原因；
 * - 装置侧丢包没有计数器，本平台测不了，界面里也不写「丢包率」；
 * - 没有波形不等于质量好（可能现场无故障、装置没接入），样本不足时按「待确认」而不是绿灯。
 */
export type IngestQuality = {
  windowHours: number;
  waves: number;
  quarantined: number;
  lastWaveAt: string | null;
  reasons: { reason: string; count: number }[];
  caliber: string;
};

/** 隔离率超过 5% 视为需要关注（与后端第 12 条告警规则同阈值）。 */
export const INGEST_QUALITY_WARN_RATIO = 0.05;
/** 窗口内样本少于 20 条不判定质量（与后端同门槛）。 */
export const INGEST_QUALITY_MIN_SAMPLES = 20;

function finiteNumber(value: unknown): number | undefined {
  return typeof value === "number" && Number.isFinite(value) ? value : undefined;
}

/** 从健康检查响应里读 `ingest` 段；结构不合法返回 undefined，界面按「未知」展示。 */
export function readIngestQuality(body: unknown): IngestQuality | undefined {
  if (!body || typeof body !== "object" || Array.isArray(body)) return undefined;
  const raw = (body as { ingest?: unknown }).ingest;
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return undefined;
  const record = raw as Record<string, unknown>;
  // 后端读不到数据库时会写 available:false + reason：这不是 0，也不能当质量好。
  if (record.available !== true) return undefined;
  const windowHours = finiteNumber(record.window_hours);
  const waves = finiteNumber(record.waves_in_window);
  const quarantined = finiteNumber(record.quarantine_in_window);
  if (windowHours === undefined || waves === undefined || quarantined === undefined) return undefined;
  const reasons: { reason: string; count: number }[] = [];
  if (Array.isArray(record.reasons)) {
    for (const item of record.reasons) {
      if (!item || typeof item !== "object") continue;
      const row = item as Record<string, unknown>;
      const reason = typeof row.reason === "string" ? row.reason : "";
      const count = finiteNumber(row.count);
      if (reason && count !== undefined) reasons.push({ reason, count });
    }
  }
  return {
    windowHours,
    waves,
    quarantined,
    lastWaveAt: typeof record.last_wave_at === "string" ? record.last_wave_at : null,
    reasons,
    caliber: typeof record.caliber === "string" ? record.caliber : "",
  };
}

/** 隔离率（0..1）；样本为 0 时返回 null，避免 0/0 被读成 0%。 */
export function ingestQualityRate(quality: IngestQuality): number | null {
  const samples = quality.waves + quality.quarantined;
  if (samples <= 0) return null;
  return quality.quarantined / samples;
}

function percent(rate: number): string {
  return `${(rate * 100).toFixed(1)}%`;
}

function lastWaveText(value: string | null): string {
  if (!value) return "还没有入库记录";
  return `最近入库 ${value.replace("T", " ").replace("Z", " UTC")}`;
}

/** 采集数据质量 → 状态条语气与说明。 */
export function ingestQualityCheck(quality: IngestQuality | undefined): { tone: Tone; detail: string } {
  if (!quality) {
    return { tone: "unknown", detail: "尚无采集质量统计（health 未返回可用的 ingest 段）" };
  }
  const samples = quality.waves + quality.quarantined;
  const window = `${quality.windowHours} 小时`;
  if (samples < INGEST_QUALITY_MIN_SAMPLES) {
    return {
      tone: "unknown",
      detail: `${window}内入库 ${quality.waves} 条、隔离 ${quality.quarantined} 条：样本不足 ${INGEST_QUALITY_MIN_SAMPLES} 条，暂不判定（不空口宣称质量好）；${lastWaveText(quality.lastWaveAt)}`,
    };
  }
  const rate = ingestQualityRate(quality) ?? 0;
  const reasons = quality.reasons
    .slice(0, 2)
    .map((row) => `${row.reason} ${row.count} 条`)
    .join("、");
  if (rate >= INGEST_QUALITY_WARN_RATIO) {
    return {
      tone: "warning",
      detail: `${window}内入库 ${quality.waves} 条、隔离 ${quality.quarantined} 条（${percent(rate)}，阈值 ${percent(INGEST_QUALITY_WARN_RATIO)}）：先看隔离原因（${reasons || "未返回原因"}）`,
    };
  }
  return {
    tone: "normal",
    detail: `${window}内入库 ${quality.waves} 条、隔离 ${quality.quarantined} 条（${percent(rate)}），低于 ${percent(INGEST_QUALITY_WARN_RATIO)} 阈值；只算平台已收到的记录，装置侧丢包测不了`,
  };
}
