import { useCallback, useEffect, useRef, useState } from "react";
import {
  useFormDraftString,
  useSessionActiveTab,
  useSessionFilters,
  useSessionScroll,
  useSessionSelectedId,
} from "../shell/pageSessionHelpers.ts";
import { PageState } from "../shared/PageState";
import { formatTimestamp } from "../shared/format";
import type { FaultRecord, PageResult } from "../shared/types";
import { useAppSession } from "../../state/index.ts";
import { ColdArchivePanel } from "./ColdArchivePanel";
import { readPermissionHint, writePermissionHint } from "../shared/permissionUi.ts";

/** docx §4.5 审计条目（`GET /api/v2/audit-logs`）。 */
type AuditEntry = {
  id: number;
  occurred_at: string;
  subject: string;
  display_actor?: string | null;
  action: string;
  resource_type?: string | null;
  resource_id?: string | null;
  outcome: string;
  detail?: string | null;
  /** docx 段 101：操作来源 IP（代理头取第一跳），缺失表示后台任务或未带代理头。 */
  client_ip?: string | null;
};

type AuditAggregate = { key: string | null; count: number };

type AuditStats = {
  total: number;
  by_action: AuditAggregate[];
  by_outcome: AuditAggregate[];
  by_resource_type: AuditAggregate[];
  daily: { day: string; count: number }[];
  retention: string;
};

/** 审计筛选条件；空串表示不过滤。 */
/** docx §4.5 日志固化链校验结果（`GET /api/v2/audit-logs/integrity`）。 */
type IntegrityReport = {
  verified: boolean;
  checked: number;
  missing_chain: number;
  first_bad_entry: number | null;
  archive_anchor: string | null;
  head_hash: string;
  caliber?: string;
  /** docx §4.5 段 108 日志异常自动预警：后台巡检状态。 */
  watchdog?: {
    enabled: boolean;
    interval_s: number;
    last_checked_at: string | null;
    last_ok: boolean | null;
    checks: number;
    failures: number;
    alarm_title: string;
  };
};

/** docx §4.5 日志归档头（`GET /api/v2/audit-logs/archives`）。 */
type AuditArchive = {
  archive_id: string;
  before_at: string;
  from_id: number;
  to_id: number;
  row_count: number;
  checksum: string;
  created_at: string;
  created_by: string;
};

type AuditFilters = {
  subject: string;
  action: string;
  resource_type: string;
  outcome: string;
  start_at: string;
  end_at: string;
};

const EMPTY_AUDIT_FILTERS: AuditFilters = {
  subject: "",
  action: "",
  resource_type: "",
  outcome: "",
  start_at: "",
  end_at: "",
};

const AUDIT_PAGE_SIZE = 20;

function buildAuditParams(filters: AuditFilters, offset: number): URLSearchParams {
  const params = new URLSearchParams({ offset: String(offset), limit: String(AUDIT_PAGE_SIZE) });
  for (const [key, value] of Object.entries(filters)) {
    const text = value.trim();
    if (text) params.set(key, text);
  }
  return params;
}

/** `datetime-local` 的值没有时区，补 `Z` 交给后端按 UTC 归一化。 */
function normalizeTimeInput(value: string): string {
  const text = value.trim();
  if (!text) return "";
  return /Z$|[+-]\d{2}:\d{2}$/.test(text) ? text : `${text}Z`;
}

function outcomeLabel(outcome: string): string {
  if (outcome === "success") return "成功";
  if (outcome === "failure") return "失败";
  return outcome || "—";
}

export function ReviewPage() {
  const { token, can, pushToast, fetchJson, pageSessions, apiBaseUrl } = useAppSession();
  const adminStore = pageSessions.storeFor("admin");
  const authToken = token ?? "";
  const [tabRaw, setTabRaw] = useSessionActiveTab("admin", "queue");
  const tab = tabRaw === "audit" ? "audit" : "queue";
  const setTab = (next: "queue" | "audit") => setTabRaw(next);
  const [records, setRecords] = useState<FaultRecord[]>([]);
  const [selected, setSelected] = useSessionSelectedId("admin", "");
  const [note, setNote] = useFormDraftString("admin", "reviewNote", "");
  const queueScrollRef = useRef<HTMLDivElement>(null);
  const onQueueScroll = useSessionScroll("admin", queueScrollRef);
  const [audit, setAudit] = useState<AuditEntry[]>([]);
  const [auditTotal, setAuditTotal] = useState(0);
  const [auditOffset, setAuditOffset] = useState(0);
  const [auditStats, setAuditStats] = useState<AuditStats | null>(null);
  const [auditFilters, setAuditFilters] = useState<AuditFilters>(EMPTY_AUDIT_FILTERS);
  const [appliedAudit, setAppliedAudit] = useState<AuditFilters>(EMPTY_AUDIT_FILTERS);
  const [integrity, setIntegrity] = useState<IntegrityReport | null>(null);
  const [archives, setArchives] = useState<AuditArchive[]>([]);
  const [archiveBeforeAt, setArchiveBeforeAt] = useState("");
  const [archiving, setArchiving] = useState(false);
  const [checkingWatchdog, setCheckingWatchdog] = useState(false);
  const [reviewFilters, setReviewFilter] = useSessionFilters("admin", { line_id: "" });
  const lineIdFilter = String(reviewFilters.line_id || "");
  const [appliedLineId, setAppliedLineId] = useState("");

  const loadQueue = useCallback(async (lineOverride?: string) => {
    const line = lineOverride !== undefined ? lineOverride : appliedLineId;
    const params = new URLSearchParams({ status: "pending", limit: "50" });
    if (line.trim()) params.set("line_id", line.trim());
    const result = await fetchJson<PageResult<FaultRecord>>(
      `/api/v1/operations/fault-records?${params}`,
      authToken,
    );
    if (result.ok) {
      setRecords(result.data.records);
      const ids = result.data.records.map((row) => row.record_id);
      const preserved = adminStore.get().selectedId ?? "";
      if (ids.length && (!preserved || !ids.includes(preserved))) {
        setSelected(ids[0]);
      }
    }
  }, [adminStore, appliedLineId, authToken, setSelected, fetchJson]);

  const loadAudit = useCallback(async (filters: AuditFilters, offset: number) => {
    if (!can("audit.read")) {
      setAudit([]);
      setAuditTotal(0);
      return;
    }
    const normalized: AuditFilters = {
      ...filters,
      start_at: normalizeTimeInput(filters.start_at),
      end_at: normalizeTimeInput(filters.end_at),
    };
    const params = buildAuditParams(normalized, offset);
    const result = await fetchJson<{ records: AuditEntry[]; total: number }>(
      `/api/v2/audit-logs?${params}`,
      authToken,
    );
    if (result.ok) {
      setAudit(result.data.records);
      setAuditTotal(result.data.total);
      setAuditOffset(offset);
    } else {
      pushToast("danger", result.failure.message);
    }
  }, [authToken, can, fetchJson, pushToast]);

  const loadAuditStats = useCallback(async () => {
    if (!can("audit.read")) {
      setAuditStats(null);
      return;
    }
    const result = await fetchJson<AuditStats>("/api/v2/audit-logs/stats", authToken);
    if (result.ok) setAuditStats(result.data);
  }, [authToken, can, fetchJson]);

  useEffect(() => {
    void loadQueue();
  }, [loadQueue]);

  const loadIntegrity = useCallback(async () => {
    if (!can("audit.read")) {
      setIntegrity(null);
      return;
    }
    const result = await fetchJson<IntegrityReport>("/api/v2/audit-logs/integrity", authToken);
    if (result.ok) setIntegrity(result.data);
    else pushToast("danger", result.failure.message);
  }, [authToken, can, pushToast]);

  const loadArchives = useCallback(async () => {
    if (!can("audit.read")) {
      setArchives([]);
      return;
    }
    const result = await fetchJson<{ archives: AuditArchive[]; total: number }>(
      "/api/v2/audit-logs/archives",
      authToken,
    );
    if (result.ok) setArchives(result.data.archives);
    else pushToast("danger", result.failure.message);
  }, [authToken, can, pushToast]);

  useEffect(() => {
    if (tab !== "audit") return;
    void loadAudit(appliedAudit, 0);
    void loadAuditStats();
    void loadIntegrity();
    void loadArchives();
  }, [tab, appliedAudit, loadAudit, loadAuditStats, loadIntegrity, loadArchives]);

  async function submitReview(event: React.FormEvent) {
    event.preventDefault();
    const row = records.find((r) => r.record_id === selected);
    if (!row || !can("faults.review")) return;
    if (note.length > 2000) {
      pushToast("warning", "备注太长了：最多 2000 个字。");
      return;
    }
    const result = await fetchJson(`/api/v2/faults/${encodeURIComponent(row.record_id)}/reviews`, authToken, {
      method: "POST",
      body: JSON.stringify({ status: "confirmed", note, expected_revision: row.review_revision }),
    });
    if (result.ok) {
      pushToast("success", "复核已提交。");
      setNote("");
      void loadQueue();
    } else pushToast("danger", result.failure.message);
  }

  async function exportAudit() {
    if (!can("audit.read")) return;
    const filters: AuditFilters = {
      ...appliedAudit,
      start_at: normalizeTimeInput(appliedAudit.start_at),
      end_at: normalizeTimeInput(appliedAudit.end_at),
    };
    const params = buildAuditParams(filters, 0);
    params.set("format", "csv");
    try {
      const response = await fetch(`${apiBaseUrl}/api/v2/audit-logs/export?${params}`, {
        headers: { authorization: `Bearer ${authToken}` },
      });
      if (!response.ok) {
        pushToast("danger", `导出失败：平台返回 ${response.status}，请稍后重试。`);
        return;
      }
      const blob = await response.blob();
      const url = URL.createObjectURL(blob);
      const link = document.createElement("a");
      link.href = url;
      link.download = "审计日志.csv";
      link.click();
      URL.revokeObjectURL(url);
      pushToast("success", "审计日志已导出（CSV）。");
    } catch (error) {
      pushToast("danger", `导出失败：${error instanceof Error ? error.message : String(error)}`);
    }
  }

  /** 立即巡检固化链；发现异常时后端会写「日志完整性」预警告警。 */
  async function runWatchdogCheck() {
    if (!can("admin.backups.write")) {
      pushToast("warning", writePermissionHint("admin.backups.write"));
      return;
    }
    setCheckingWatchdog(true);
    const result = await fetchJson<{
      verified: boolean;
      checked_at: string;
      alarm_id: number | null;
      report?: { checked: number; first_bad_entry: number | null };
    }>("/api/v2/audit-logs/integrity/check", authToken, { method: "POST" });
    setCheckingWatchdog(false);
    if (!result.ok) {
      pushToast("danger", result.failure.message);
      return;
    }
    if (result.data.verified) {
      pushToast("success", `巡检通过：${result.data.report?.checked ?? 0} 条日志的校验都对得上。`);
    } else {
      pushToast(
        "danger",
        `巡检发现异常：第 ${result.data.report?.first_bad_entry ?? "未知"} 条对不上，平台已自动生成「日志完整性」预警。`,
      );
    }
    void loadIntegrity();
  }

  async function archiveAudit() {
    if (!can("admin.backups.write")) {
      pushToast("warning", writePermissionHint("admin.backups.write"));
      return;
    }
    const before = normalizeTimeInput(archiveBeforeAt);
    if (!before) {
      pushToast("warning", "请先选一个归档截止时间（按世界标准时间 UTC 填）。");
      return;
    }
    setArchiving(true);
    const result = await fetchJson<{ archived: number; row_count: number; checksum: string }>(
      "/api/v2/audit-logs/archive",
      authToken,
      { method: "POST", body: JSON.stringify({ before_at: before }) },
    );
    setArchiving(false);
    if (!result.ok) {
      pushToast("danger", result.failure.message);
      return;
    }
    const archived = result.data.archived ?? 0;
    pushToast(
      archived > 0 ? "success" : "info",
      archived > 0
        ? `已归档 ${archived} 条日志，这批日志的校验码是 ${result.data.checksum.slice(0, 12)}…`
        : "该时间点之前没有可归档的日志。",
    );
    void loadAudit(appliedAudit, 0);
    void loadAuditStats();
    void loadIntegrity();
    void loadArchives();
  }

  async function exportArchive(archiveId: string) {
    try {
      const response = await fetch(
        `${apiBaseUrl}/api/v2/audit-logs/archives/${encodeURIComponent(archiveId)}/export`,
        { headers: { authorization: `Bearer ${authToken}` } },
      );
      if (!response.ok) {
        pushToast("danger", `归档导出失败：平台返回 ${response.status}，请稍后重试。`);
        return;
      }
      const blob = await response.blob();
      const url = URL.createObjectURL(blob);
      const link = document.createElement("a");
      link.href = url;
      link.download = `审计归档-${archiveId.slice(0, 8)}.csv`;
      link.click();
      URL.revokeObjectURL(url);
      pushToast("success", "归档日志已导出（CSV）。");
    } catch (error) {
      pushToast("danger", `归档导出失败：${error instanceof Error ? error.message : String(error)}`);
    }
  }

  const auditPages = Math.max(1, Math.ceil(auditTotal / AUDIT_PAGE_SIZE));
  const auditPage = Math.floor(auditOffset / AUDIT_PAGE_SIZE) + 1;
  const successCount =
    auditStats?.by_outcome.find((entry) => entry.key === "success")?.count ?? 0;
  const failureCount =
    auditStats?.by_outcome.find((entry) => entry.key === "failure")?.count ?? 0;
  const topAction = auditStats?.by_action[0];

  return (
    <div>
      <div className="page-tabs">
        <button type="button" className={tab === "queue" ? "selected" : ""} onClick={() => setTab("queue")}>
          复核队列
        </button>
        <button type="button" className={tab === "audit" ? "selected" : ""} onClick={() => setTab("audit")}>
          审计
        </button>
      </div>

      {tab === "queue" ? (
        <PageState region="fault.review" state={records.length ? "real" : "empty"} reason={records.length ? undefined : "filter_empty"}>
          <div className="filters">
            <label>
              线路（line_id）
              <input
                className="mono"
                value={lineIdFilter}
                onChange={(e) => setReviewFilter("line_id", e.target.value)}
              />
            </label>
            <button
              type="button"
              onClick={() => {
                const next = lineIdFilter.trim();
                setAppliedLineId(next);
                void loadQueue(next);
              }}
            >
              刷新队列
            </button>
          </div>
          <div className="table-scroll" ref={queueScrollRef} onScroll={onQueueScroll}>
            <table aria-label="复核队列">
              <thead>
                <tr>
                  <th>ID</th>
                  <th>时间</th>
                  <th>状态</th>
                </tr>
              </thead>
              <tbody>
                {records.map((row) => (
                  <tr key={row.record_id} className={row.record_id === selected ? "selected" : ""} onClick={() => setSelected(row.record_id)}>
                    <td className="mono">{row.record_id}</td>
                    <td>{formatTimestamp(row.occurred_at)}</td>
                    <td>{row.status}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
          <form className="filters" onSubmit={(e) => void submitReview(e)}>
            <label>
              备注
              <input value={note} onChange={(e) => setNote(e.target.value)} disabled={!can("faults.review")} />
            </label>
            <button type="submit" className="primary" disabled={!can("faults.review")}>
              提交复核
            </button>
            {!can("faults.review") ? <p className="small-label">{writePermissionHint("faults.review")}</p> : null}
          </form>
        </PageState>
      ) : null}

      {tab === "audit" ? (
        <PageState
          region="fault.list"
          state={!can("audit.read") ? "denied" : audit.length ? "real" : "empty"}
          reason={!can("audit.read") ? "forbidden" : audit.length ? undefined : "filter_empty"}
        >
          {!can("audit.read") ? <p className="small-label">{readPermissionHint("audit.read")}</p> : null}
          {can("audit.read") ? (
            <div className="audit-center">
              <div className="audit-stats">
                <div className="alarm-stat">
                  <strong>{auditStats?.total ?? 0}</strong>
                  <span className="alarm-stat-hint">审计总数</span>
                </div>
                <div className="alarm-stat">
                  <strong>{successCount}</strong>
                  <span className="alarm-stat-hint">成功</span>
                </div>
                <div className="alarm-stat">
                  <strong>{failureCount}</strong>
                  <span className="alarm-stat-hint">失败</span>
                </div>
                <div className="alarm-stat">
                  <strong className="audit-top-action">{topAction ? topAction.key ?? "未标注" : "—"}</strong>
                  <span className="alarm-stat-hint">最高频动作{topAction ? ` · ${topAction.count} 次` : ""}</span>
                </div>
              </div>

              <div className="filters">
                <label>
                  账号
                  <input
                    value={auditFilters.subject}
                    onChange={(e) => setAuditFilters({ ...auditFilters, subject: e.target.value })}
                    placeholder="如 admin"
                  />
                </label>
                <label>
                  动作
                  <input
                    className="mono"
                    value={auditFilters.action}
                    onChange={(e) => setAuditFilters({ ...auditFilters, action: e.target.value })}
                    placeholder="如 alarm.transition"
                  />
                </label>
                <label>
                  资源类型
                  <input
                    className="mono"
                    value={auditFilters.resource_type}
                    onChange={(e) => setAuditFilters({ ...auditFilters, resource_type: e.target.value })}
                    placeholder="如 alarm"
                  />
                </label>
                <label>
                  结果
                  <select
                    value={auditFilters.outcome}
                    onChange={(e) => setAuditFilters({ ...auditFilters, outcome: e.target.value })}
                  >
                    <option value="">全部</option>
                    <option value="success">成功</option>
                    <option value="failure">失败</option>
                  </select>
                </label>
                <label>
                  开始时间（UTC）
                  <input
                    type="datetime-local"
                    value={auditFilters.start_at}
                    onChange={(e) => setAuditFilters({ ...auditFilters, start_at: e.target.value })}
                  />
                </label>
                <label>
                  结束时间（UTC）
                  <input
                    type="datetime-local"
                    value={auditFilters.end_at}
                    onChange={(e) => setAuditFilters({ ...auditFilters, end_at: e.target.value })}
                  />
                </label>
                <button type="button" className="primary" onClick={() => setAppliedAudit({ ...auditFilters })}>
                  查询
                </button>
                <button
                  type="button"
                  onClick={() => {
                    setAuditFilters(EMPTY_AUDIT_FILTERS);
                    setAppliedAudit(EMPTY_AUDIT_FILTERS);
                  }}
                >
                  重置
                </button>
                <div className="alarm-toolbar-end">
                  <button type="button" onClick={() => void exportAudit()}>
                    导出 CSV
                  </button>
                  <button
                    type="button"
                    onClick={() => {
                      void loadAudit(appliedAudit, auditOffset);
                      void loadAuditStats();
                    }}
                  >
                    刷新
                  </button>
                </div>
              </div>

              <p className="small-label">
                共 {auditTotal} 条 · 第 {audit.length ? auditOffset + 1 : 0}–{auditOffset + audit.length} 条 ·{" "}
                {auditStats?.retention ?? "永久保留"}
              </p>

              <div className="table-scroll">
                <table aria-label="审计日志">
                  <thead>
                    <tr>
                      <th>时间</th>
                      <th>账号</th>
                      <th>来源 IP</th>
                      <th>动作</th>
                      <th>资源</th>
                      <th>结果</th>
                      <th>详情</th>
                    </tr>
                  </thead>
                  <tbody>
                    {audit.map((row) => (
                      <tr key={row.id}>
                        <td className="mono">{formatTimestamp(row.occurred_at)}</td>
                        <td>
                          {row.display_actor || row.subject}
                          {row.display_actor && row.display_actor !== row.subject ? (
                            <span className="small-label"> / {row.subject}</span>
                          ) : null}
                        </td>
                        <td className="mono">{row.client_ip || "—"}</td>
                        <td className="mono">{row.action}</td>
                        <td className="mono">
                          {row.resource_type || "—"}
                          {row.resource_id ? <span className="small-label"> / {row.resource_id}</span> : null}
                        </td>
                        <td>
                          <span className={`badge ${row.outcome === "success" ? "success" : "danger"}`}>
                            {outcomeLabel(row.outcome)}
                          </span>
                        </td>
                        <td className="audit-detail-cell">{row.detail || "—"}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>

              <div className="pagination">
                <span className="small-label">
                  第 {auditPage} / {auditPages} 页
                </span>
                <button
                  type="button"
                  disabled={auditOffset <= 0}
                  onClick={() => void loadAudit(appliedAudit, Math.max(0, auditOffset - AUDIT_PAGE_SIZE))}
                >
                  上一页
                </button>
                <button
                  type="button"
                  disabled={auditOffset + AUDIT_PAGE_SIZE >= auditTotal}
                  onClick={() => void loadAudit(appliedAudit, auditOffset + AUDIT_PAGE_SIZE)}
                >
                  下一页
                </button>
              </div>

              <section className="audit-integrity">
                <h3>日志固化与归档</h3>
                <details className="operator-help"><summary>操作说明</summary><p className="small-label">
                  这里回答两件事：日志有没有被人动过，以及旧日志搬去哪儿了。每条日志一写进来就带一段校验码，串成一条链；界面上没有修改和删除入口，只能查。归档是把一整段旧日志搬进归档台账、连同校验码一起留底，供长期留存和事后核对。
                  怀疑日志被改过时点「校验固化链」；日志太多、在线查询变慢时，填一个截止时间把这段搬走。
                </p></details>
                <div className="audit-stats">
                  <div className="alarm-stat">
                    <strong className={integrity && !integrity.verified ? "danger-text" : ""}>
                      {integrity ? (integrity.verified ? "已固化" : "校验失败") : "—"}
                    </strong>
                    <span className="alarm-stat-hint">
                      {integrity ? `已校验 ${integrity.checked} 条` : "点「校验固化链」查看"}
                    </span>
                  </div>
                  <div className="alarm-stat">
                    <strong>{integrity?.first_bad_entry ?? "—"}</strong>
                    <span className="alarm-stat-hint">
                      {integrity?.first_bad_entry ? "首个异常条目" : "未发现异常条目"}
                    </span>
                  </div>
                  <div className="alarm-stat">
                    <strong className="audit-top-action">
                      {integrity?.archive_anchor ? integrity.archive_anchor.slice(0, 10) + "…" : "—"}
                    </strong>
                    <span className="alarm-stat-hint">归档接续锚点</span>
                  </div>
                  <div className="alarm-stat">
                    <strong>{archives.length}</strong>
                    <span className="alarm-stat-hint">归档批次</span>
                  </div>
                </div>
                <div className="audit-watchdog">
                  <strong
                    className={
                      integrity?.watchdog?.last_ok === false ? "danger-text" : ""
                    }
                  >
                    自动预警：
                    {!integrity?.watchdog?.enabled
                      ? "已关闭"
                      : integrity.watchdog.last_ok === false
                        ? "发现异常"
                        : integrity.watchdog.last_ok === true
                          ? "巡检正常"
                          : "待首次巡检"}
                  </strong>
                  <span className="small-label">
                    {integrity?.watchdog?.enabled
                      ? `每 ${integrity.watchdog.interval_s} 秒自动巡检，最近 ${
                          integrity.watchdog.last_checked_at
                            ? formatTimestamp(integrity.watchdog.last_checked_at)
                            : "尚未执行"
                        }；累计 ${integrity.watchdog.checks} 次、异常 ${integrity.watchdog.failures} 次`
                      : "设置 FAULT_PLATFORM_AUDIT_CHECK_SECONDS 环境变量后重启平台服务即可开启自动巡检"}
                  </span>
                  <button
                    type="button"
                    disabled={checkingWatchdog || !can("admin.backups.write")}
                    onClick={() => void runWatchdogCheck()}
                  >
                    {checkingWatchdog ? "巡检中…" : "立即巡检"}
                  </button>
                </div>
                <div className="filters">
                  <button type="button" onClick={() => void loadIntegrity()}>
                    校验固化链
                  </button>
                  <label>
                    归档截止时间（世界标准时间 UTC）
                    <input
                      type="datetime-local"
                      value={archiveBeforeAt}
                      onChange={(e) => setArchiveBeforeAt(e.target.value)}
                    />
                  </label>
                  <button
                    type="button"
                    className="primary"
                    disabled={archiving || !can("admin.backups.write")}
                    onClick={() => void archiveAudit()}
                  >
                    {archiving ? "归档中…" : "归档到此时间之前"}
                  </button>
                  {!can("admin.backups.write") ? (
                    <p className="small-label">{writePermissionHint("admin.backups.write")}</p>
                  ) : null}
                </div>
                <div className="table-scroll">
                  <table aria-label="日志归档">
                    <thead>
                      <tr>
                        <th>归档 ID</th>
                        <th>截止时间</th>
                        <th>日志条数</th>
                        <th>校验码</th>
                        <th>归档人</th>
                        <th>归档时间</th>
                        <th>操作</th>
                      </tr>
                    </thead>
                    <tbody>
                      {archives.length === 0 ? (
                        <tr>
                          <td colSpan={7} className="small-label">
                            暂无归档。归档后在线日志保持轻量，历史仍在归档表中可导出。
                          </td>
                        </tr>
                      ) : (
                        archives.map((row) => (
                          <tr key={row.archive_id}>
                            <td className="mono">{row.archive_id.slice(0, 8)}…</td>
                            <td>{formatTimestamp(row.before_at)}</td>
                            <td>{row.row_count}</td>
                            <td className="mono">{row.checksum.slice(0, 12)}…</td>
                            <td>{row.created_by || "—"}</td>
                            <td className="mono">{formatTimestamp(row.created_at)}</td>
                            <td>
                              <button type="button" onClick={() => void exportArchive(row.archive_id)}>
                                导出
                              </button>
                            </td>
                          </tr>
                        ))
                      )}
                    </tbody>
                  </table>
                </div>
              </section>

              <ColdArchivePanel />
            </div>
          ) : null}
        </PageState>
      ) : null}
    </div>
  );
}
