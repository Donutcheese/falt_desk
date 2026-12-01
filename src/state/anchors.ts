/**
 * T07-0 八态 + `data-region` / `data-state-reason` 常量表。
 * 58 region / reason 词表：`DESIGN-NEXT-six-pages.md` v1.0.3+（§7 **已签 @ cb4f334** 含 `migration_invalid`）。
 *
 * `STATE_REASONS` 顺序与 design §1.12 表不完全一致：v1.0.3 迁移 reason 与 §7 增项放在
 * v1.0.2 新增的 12 个 reason 之前（紧接 `service_degraded` 之后），以便 `anchors.test.ts`
 * 末 12 项 `slice(-12)` 断言仍与 `DESIGN_V102_EXTRA_REASONS` 一致。
 */

export const REGIONS = [
  "wave.list",
  "wave.raw",
  "wave.filter",
  "wave.import",
  "wave.download",
  "device.links",
  "device.link-form",
  "device.manual",
  "device.params",
  "fault.list",
  "fault.detail",
  "fault.review",
  "shell.health",
  "shell.events",
  "shell.toast",
  "result.form",
  "result.jobs",
  "result.detail",
  "result.candidates",
  "result.diagnosis",
  "result.self-check",
  "topology.tree",
  "topology.editor",
  "topology.devices",
  "topology.path",
  "topology.import",
  "user.login",
  "user.session",
  "user.list",
  "user.form",
  "user.roles",
  "user.backup",
  "user.migration",
  "review.list",
  "review.detail",
  "review.form",
  "review.audit",
  "review.export",
  "protocol.hex-input",
  "protocol.hex-log",
  "protocol.scenario",
  "protocol.monitor",
  "protocol.runlog",
  "protocol.outbox",
  "protocol.notify",
  "report.subject",
  "report.preview",
  "report.job",
  "report.history",
  "report.export",
  "report.download",
  "report.print",
  "fault.alarms",
  "fault.alarm-detail",
  "wave.realtime",
  "device.ledger",
  "device.status",
  "device.compat-db",
] as const;

export type Region = (typeof REGIONS)[number];

export const DATA_STATES = [
  "real",
  "empty",
  "loading",
  "error",
  "offline",
  "denied",
  "cancelled",
  "failed",
] as const;

export type DataState = (typeof DATA_STATES)[number];

export const STATE_REASONS = [
  "first_load",
  "no_selection",
  "library_empty",
  "filter_empty",
  "selection_gone",
  "network",
  "timeout",
  "http_error",
  "unauthorized",
  "forbidden",
  "link_busy",
  "idempotency_conflict",
  "revision_conflict",
  "link_unavailable",
  "not_found",
  "wave_file_missing",
  "wave_file_pack_failed",
  "storage_full",
  "wave_receiving",
  "incomplete",
  "corrupt",
  "quarantined",
  "job_failed",
  "command_failed",
  "timed_out",
  "command_pending",
  "user_cancelled",
  "rate_unknown",
  "single_channel",
  "calibration_missing",
  "too_many_downloads",
  "service_degraded",
  "migration_preview_stale",
  "migration_target_not_empty",
  "migration_invalid",
  "capability_unavailable",
  "out_of_range",
  "no_wavehead",
  "time_unsynchronized",
  "last_admin_protected",
  "invalid_credentials",
  "admin_not_initialized",
  "artifact_not_ready",
  "job_cancelled",
  "log_truncated",
  "save_failed",
  "param_mismatch",
  "invalid_old_password",
  "empty_new_password",
] as const;

export type StateReason = (typeof STATE_REASONS)[number];

export const TOAST_KINDS = ["info", "success", "warning", "danger"] as const;
export type ToastKind = (typeof TOAST_KINDS)[number];

export function stateAttrs(a: {
  region: Region;
  state: DataState;
  reasons?: readonly StateReason[];
  refreshing?: boolean;
  stale?: boolean;
  requestId?: string | null;
}): Record<string, string> {
  const out: Record<string, string> = { "data-region": a.region, "data-state": a.state };
  if (a.reasons?.length) out["data-state-reason"] = a.reasons.join(" ");
  if (a.refreshing) out["data-refreshing"] = "true";
  if (a.stale) out["data-stale"] = "true";
  if (a.requestId) out["data-request-id"] = a.requestId;
  return out;
}
