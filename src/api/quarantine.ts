import type { Tone } from "../state/operational.ts";

/**
 * docx 817 段 228「数据入库容错」的前端读法。
 *
 * `/api/v1/health` 的 `quarantine.pending` 是「异常数据单独留存标记」后待人工核查的条数：
 * 留存的报文没有进正式波形表，不影响同批其它数据，但需要有人确认是补录还是丢弃。
 */
export type QuarantineStatus = {
  pending: number | null;
  available: boolean;
};

/** 从健康检查响应里读残留数；字段不合法时返回 undefined，界面按「未知」展示。 */
export function readQuarantine(body: unknown): QuarantineStatus | undefined {
  if (!body || typeof body !== "object" || Array.isArray(body)) return undefined;
  const raw = (body as { quarantine?: unknown }).quarantine;
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return undefined;
  const record = raw as Record<string, unknown>;
  // 统计不可用或条数不是数字时按「未知」处理，避免把 null 当成 0 报正常。
  if (record.available !== true) return undefined;
  if (typeof record.pending !== "number" || !Number.isFinite(record.pending)) return undefined;
  return { pending: record.pending, available: true };
}

/** 留存数 → 状态条语气与说明。 */
export function quarantineCheck(status: QuarantineStatus | undefined): { tone: Tone; detail: string } {
  if (!status) {
    return { tone: "unknown", detail: "尚无异常数据留存信息（接口未返回 quarantine 字段）" };
  }
  if (!status.available || status.pending === null) {
    return { tone: "unknown", detail: "留存统计暂不可用" };
  }
  if (status.pending === 0) {
    return { tone: "normal", detail: "暂无待核查的异常报文" };
  }
  return {
    tone: "warning",
    detail: `${status.pending} 条异常报文已单独留存待核查（未进正式波形表，不影响其它线路入库）`,
  };
}

/** 异常留存的一条记录（`GET /api/v2/ingest/quarantine`）。 */
export type QuarantineRecord = {
  quarantine_id: string;
  device_id: string;
  packet_type: number;
  reason: string;
  detail: string;
  sample_count: number;
  sample_rate_hz: number | null;
  idempotency_key: string | null;
  created_at: string;
  status: string;
  resolved_action: string | null;
  resolved_by: string | null;
  resolution_note: string | null;
  replay_wave_id: string | null;
  resolved_at: string | null;
};

export type QuarantineList = {
  records: QuarantineRecord[];
  total: number;
  limit?: number;
  offset?: number;
  caliber?: string;
};

/** 处置接口的响应（`POST /api/v2/ingest/quarantine/{id}/resolve`）。 */
export type QuarantineResolveResult = {
  quarantine_id: string;
  action: string;
  status: string;
  wave_id?: string | null;
  actor?: string;
  note?: string | null;
  recorded_at?: string;
  caliber?: string;
};

export const QUARANTINE_STATUSES = ["pending", "replayed", "discarded"] as const;

/** 状态 → 中文标签与语气。 */
export function quarantineStatusLabel(status: string): { text: string; tone: Tone } {
  if (status === "pending") return { text: "待处置", tone: "warning" };
  if (status === "replayed") return { text: "已补录", tone: "normal" };
  if (status === "discarded") return { text: "已丢弃", tone: "unknown" };
  return { text: `未知状态（${status}）`, tone: "unknown" };
}

/** 留存原因 → 可直接展示的中文说明。 */
export function quarantineReasonLabel(reason: string): string {
  if (reason === "empty_samples") return "样点为空";
  if (reason === "invalid_sample_rate") return "采样率非法";
  return `其它原因（${reason}）`;
}

/** 只有待处置、且原始报文确实带样点的留存可以补录。 */
export function canReplayQuarantine(record: QuarantineRecord): boolean {
  return record.status === "pending" && record.reason !== "empty_samples";
}

/** 清单接口的查询串；状态为空表示不过滤。 */
export function quarantineQueryPath(filters: { status?: string }, limit = 20): string {
  const params = new URLSearchParams();
  params.set("limit", String(limit));
  const status = filters.status?.trim();
  if (status) params.set("status", status);
  return `/api/v2/ingest/quarantine?${params.toString()}`;
}

/** 处置后的中文结果说明。 */
export function resolveQuarantineSummary(result: QuarantineResolveResult): string {
  if (result.action === "replay") {
    return `已补录为波形 ${result.wave_id ?? "（未返回 ID）"}（状态 ${result.status}）`;
  }
  return `已确认丢弃（状态 ${result.status}）`;
}

/** 清单抬头：总数、当前待处置数与最近一条时间。 */
export function quarantineListHeadline(list: QuarantineList | null): string {
  if (!list) return "正在读取异常留存…";
  if (list.total === 0) return "暂无异常留存记录";
  const pending = list.records.filter((record) => record.status === "pending").length;
  const latest = list.records[0]?.created_at ?? "—";
  return `共 ${list.total} 条留存，当前页待处置 ${pending} 条；最近 ${latest}`;
}
