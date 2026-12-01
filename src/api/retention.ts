import type { Tone } from "../state/operational.ts";

/**
 * docx 817 段 236「历史数据自动归档，分离冷热数据」的前端读法。
 *
 * 契约：`/api/v2/retention/policies`（策略与可归档行数）、`/api/v2/retention/run`（预演/执行）、
 * `/api/v2/retention/archives`（冷归档列表）与 `/api/v1/health` 的 `retention` 摘要。
 */
export type RetentionPolicy = {
  table_name: string;
  hot_days: number;
  enabled: boolean;
  updated_at?: string;
  updated_by?: string;
  cutoff_at?: string;
  total_rows?: number;
  archivable_rows?: number;
};

export type RetentionPolicyList = {
  policies: RetentionPolicy[];
  tables: string[];
  batch_limit?: number;
  interval_seconds?: number;
  caliber?: string;
};

export type RetentionRunTable = {
  table_name: string;
  candidates: number;
  archived: number;
  dry_run: boolean;
  handler: string;
  hot_days?: number;
  cutoff_at?: string;
  archive_id?: string | null;
  checksum?: string | null;
};

export type RetentionRun = {
  dry_run: boolean;
  tables: RetentionRunTable[];
  archived_total: number;
  batch_limit?: number;
  caliber?: string;
};

export type ColdArchive = {
  archive_id: string;
  table_name: string;
  cutoff_at: string;
  row_count: number;
  checksum: string;
  created_at: string;
  created_by?: string;
  restored_at?: string | null;
  restored_by?: string | null;
  restored_rows?: number | null;
};

export type ColdArchiveList = {
  records: ColdArchive[];
  total: number;
  limit?: number;
  offset?: number;
  caliber?: string;
};

export type ColdArchiveRestore = {
  restore_id: string;
  archive_id: string;
  table_name: string;
  row_count: number;
  snapshot_rows?: number;
  restored: number;
  skipped: number;
  checksum?: string;
  created_at: string;
  created_by: string;
  caliber?: string;
};

export type ColdArchiveRestoreList = {
  records: ColdArchiveRestore[];
  total: number;
  limit?: number;
  offset?: number;
  caliber?: string;
};

export type RetentionStatus = {
  cold_archives: number | null;
  last_archived_at: string | null;
  enabled_tables: number | null;
  available: boolean;
};

const TABLE_LABELS: Record<string, string> = {
  link_comm_logs: "通讯日志",
  ingest_quarantine: "异常留存",
  param_versions: "参数版本",
  wave_packets: "波形包",
  audit_logs: "审计日志",
};

export function tableLabel(table: string): string {
  return TABLE_LABELS[table] ?? `未知表（${table || "—"}）`;
}

export function handlerLabel(handler: string): string {
  if (handler === "cold_archive") return "冷归档";
  if (handler === "audit_chain") return "审计链归档";
  if (handler === "unsupported") return "不支持";
  return handler || "—";
}

/** 从健康检查响应里读冷归档摘要；字段不合法时返回 undefined，界面按「未知」展示。 */
export function readRetention(body: unknown): RetentionStatus | undefined {
  if (!body || typeof body !== "object" || Array.isArray(body)) return undefined;
  const raw = (body as { retention?: unknown }).retention;
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return undefined;
  const record = raw as Record<string, unknown>;
  if (record.available !== true) return undefined;
  const count = record.cold_archives;
  const enabled = record.enabled_tables;
  return {
    cold_archives: typeof count === "number" && Number.isFinite(count) ? count : null,
    last_archived_at: typeof record.last_archived_at === "string" ? record.last_archived_at : null,
    enabled_tables: typeof enabled === "number" && Number.isFinite(enabled) ? enabled : null,
    available: true,
  };
}

/** 冷归档摘要 → 状态条语气与说明。 */
export function retentionCheck(status: RetentionStatus | undefined): { tone: Tone; detail: string } {
  if (!status) {
    return { tone: "unknown", detail: "尚无冷热分离信息（平台没有返回冷热分离摘要）" };
  }
  if (!status.available || status.cold_archives === null) {
    return { tone: "unknown", detail: "冷归档统计暂不可用" };
  }
  const enabled = status.enabled_tables ?? 0;
  if (status.cold_archives === 0) {
    return { tone: "normal", detail: `冷归档 0 批；${enabled} 张表参与冷热分离，热数据未超保留期` };
  }
  const latest = status.last_archived_at ? `，最近 ${status.last_archived_at}` : "";
  return { tone: "normal", detail: `已归档 ${status.cold_archives} 批冷数据${latest}；${enabled} 张表参与冷热分离` };
}

/** 归档执行结果 → 一句话结论。 */
export function runHeadline(run: RetentionRun): string {
  const mode = run.dry_run ? "预演" : "已归档";
  const candidates = run.tables.reduce((sum, row) => sum + (row.candidates || 0), 0);
  const archived = run.archived_total || 0;
  if (run.dry_run) {
    return `预演：${candidates} 行超过热保留期${candidates > 0 ? "，可执行归档" : "，暂不需要归档"}`;
  }
  if (archived === 0) return "已归档：本次没有需要搬走的数据";
  return `${mode} ${archived} 行冷数据（候选 ${candidates} 行，单批上限 ${run.batch_limit ?? 500} 行）`;
}

/** 冷归档列表 → 列表上方口径。 */
export function archiveHeadline(list: ColdArchiveList | null): string {
  if (!list) return "正在读取冷归档…";
  if (list.total === 0) return "暂无冷归档；超过热保留期的数据会在这里一批一批留存";
  return `共 ${list.total} 批冷归档，当前页 ${list.records.length} 批；每批导出快照都留了校验值，回灌前能核对`;
}

/** 归档记录的回灌摘要：没回灌过就明确说「未回灌」，回灌过给次数与行数。 */
export function archiveRestoreLabel(archive: ColdArchive): { text: string; tone: Tone } {
  const rows = typeof archive.restored_rows === "number" ? archive.restored_rows : 0;
  if (!archive.restored_at) return { text: "未回灌", tone: "unknown" };
  if (rows <= 0) return { text: "回灌未新增行", tone: "warning" };
  return { text: `已回灌 ${rows} 行`, tone: "normal" };
}

/** 回灌接口结果 → 一句话结论（含跳过行数的诚实说明）。 */
export function restoreHeadline(restore: ColdArchiveRestore): string {
  const table = tableLabel(restore.table_name);
  if (restore.restored === 0) {
    return `回灌 ${table}：${restore.skipped} 行都已在当前在用的数据里，本次没有插入新行`;
  }
  const skipped = restore.skipped > 0 ? `，跳过已存在的 ${restore.skipped} 行` : "";
  return `已把 ${restore.restored} 行${table}搬回当前在用的数据${skipped}`;
}

/** 回灌记录列表 → 列表上方口径。 */
export function restoreListHeadline(list: ColdArchiveRestoreList | null): string {
  if (!list) return "正在读取回灌记录…";
  if (list.total === 0) return "暂无回灌记录；需要追溯冷数据时会在这里留下记录";
  const restored = list.records.reduce((sum, row) => sum + (row.restored || 0), 0);
  return `共 ${list.total} 次回灌，当前页插入 ${restored} 行；每次回灌都记录操作人与插入/跳过行数`;
}
