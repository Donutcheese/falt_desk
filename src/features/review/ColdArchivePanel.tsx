import { useCallback, useEffect, useState } from "react";

import { useAppSession } from "../../state/index.ts";
import { formatTimestamp } from "../shared/format";
import { writePermissionHint } from "../shared/permissionUi.ts";
import {
  archiveHeadline,
  archiveRestoreLabel,
  handlerLabel,
  restoreHeadline,
  restoreListHeadline,
  runHeadline,
  tableLabel,
  type ColdArchiveList,
  type ColdArchiveRestore,
  type ColdArchiveRestoreList,
  type RetentionPolicy,
  type RetentionPolicyList,
  type RetentionRun,
} from "../../api/retention.ts";

/**
 * docx 817 段 236「历史数据自动归档，分离冷热数据」。
 *
 * 这里只搬运超过热数据保留期的行：先预演看候选量，再执行真实归档；每批归档把快照与校验和
 * 一起写进 `cold_archives`，界面提供导出与回灌，不提供删除。回灌按主键幂等，
 * 在线表已存在的行会被跳过，回灌记录单独留痕。
 */
export function ColdArchivePanel() {
  const { token, can, pushToast, fetchJson, apiBaseUrl } = useAppSession();
  const authToken = token ?? "";
  const canWrite = can("admin.backups.write");
  const [policies, setPolicies] = useState<RetentionPolicy[]>([]);
  const [tables, setTables] = useState<string[]>([]);
  const [batchLimit, setBatchLimit] = useState<number | null>(null);
  const [intervalSeconds, setIntervalSeconds] = useState<number | null>(null);
  const [caliber, setCaliber] = useState("");
  const [drafts, setDrafts] = useState<Record<string, { hotDays: string; enabled: boolean }>>({});
  const [list, setList] = useState<ColdArchiveList | null>(null);
  const [restores, setRestores] = useState<ColdArchiveRestoreList | null>(null);
  const [lastRun, setLastRun] = useState<RetentionRun | null>(null);
  const [running, setRunning] = useState(false);
  const [restoring, setRestoring] = useState("");
  const [saving, setSaving] = useState("");
  const [loading, setLoading] = useState(false);

  const loadPolicies = useCallback(async () => {
    if (!can("audit.read")) {
      setPolicies([]);
      return;
    }
    const result = await fetchJson<RetentionPolicyList>("/api/v2/retention/policies", authToken);
    if (!result.ok) {
      pushToast("danger", result.failure.message);
      return;
    }
    const rows = result.data.policies ?? [];
    setPolicies(rows);
    setTables(result.data.tables ?? []);
    setBatchLimit(typeof result.data.batch_limit === "number" ? result.data.batch_limit : null);
    setIntervalSeconds(
      typeof result.data.interval_seconds === "number" ? result.data.interval_seconds : null,
    );
    setCaliber(result.data.caliber ?? "");
    setDrafts(
      Object.fromEntries(
        rows.map((row) => [
          row.table_name,
          { hotDays: String(row.hot_days), enabled: Boolean(row.enabled) },
        ]),
      ),
    );
  }, [authToken, can, fetchJson, pushToast]);

  const loadArchives = useCallback(async () => {
    if (!can("audit.read")) {
      setList(null);
      return;
    }
    setLoading(true);
    const result = await fetchJson<ColdArchiveList>("/api/v2/retention/archives?limit=20", authToken);
    setLoading(false);
    if (!result.ok) {
      pushToast("danger", result.failure.message);
      return;
    }
    setList(result.data);
  }, [authToken, can, fetchJson, pushToast]);

  const loadRestores = useCallback(async () => {
    if (!can("audit.read")) {
      setRestores(null);
      return;
    }
    const result = await fetchJson<ColdArchiveRestoreList>("/api/v2/retention/restores?limit=20", authToken);
    if (!result.ok) {
      pushToast("danger", result.failure.message);
      return;
    }
    setRestores(result.data);
  }, [authToken, can, fetchJson, pushToast]);

  useEffect(() => {
    void loadPolicies();
    void loadArchives();
    void loadRestores();
  }, [loadPolicies, loadArchives, loadRestores]);

  async function savePolicy(table: string) {
    if (!canWrite) {
      pushToast("warning", writePermissionHint("admin.backups.write"));
      return;
    }
    const draft = drafts[table];
    const hotDays = Number(draft?.hotDays ?? "");
    if (!Number.isInteger(hotDays) || hotDays < 0 || hotDays > 3650) {
      pushToast("warning", "保留天数要填 0 到 3650 之间的整数。");
      return;
    }
    setSaving(table);
    const result = await fetchJson<{ table_name: string; hot_days: number; enabled: boolean }>(
      `/api/v2/retention/policies/${encodeURIComponent(table)}`,
      authToken,
      { method: "PUT", body: JSON.stringify({ hot_days: hotDays, enabled: Boolean(draft?.enabled) }) },
    );
    setSaving("");
    if (!result.ok) {
      pushToast("danger", result.failure.message);
      return;
    }
    pushToast(
      "success",
      `已保存「${tableLabel(table)}」：在线只留最近 ${result.data.hot_days} 天，${
        result.data.enabled ? "参与归档" : "暂停归档"
      }。`,
    );
    void loadPolicies();
  }

  async function runArchive(dryRun: boolean) {
    if (!canWrite) {
      pushToast("warning", writePermissionHint("admin.backups.write"));
      return;
    }
    setRunning(true);
    const result = await fetchJson<RetentionRun>("/api/v2/retention/run", authToken, {
      method: "POST",
      body: JSON.stringify({ dry_run: dryRun }),
    });
    setRunning(false);
    if (!result.ok) {
      pushToast("danger", result.failure.message);
      return;
    }
    setLastRun(result.data);
    const archived = result.data.archived_total ?? 0;
    pushToast(dryRun ? "info" : archived > 0 ? "success" : "info", runHeadline(result.data));
    void loadPolicies();
    void loadArchives();
  }

  async function exportArchive(archiveId: string) {
    try {
      const response = await fetch(
        `${apiBaseUrl}/api/v2/retention/archives/${encodeURIComponent(archiveId)}/export`,
        { headers: { authorization: `Bearer ${authToken}` } },
      );
      if (!response.ok) {
        pushToast("danger", `冷归档导出失败：平台返回 ${response.status}，请稍后重试。`);
        return;
      }
      const blob = await response.blob();
      const url = URL.createObjectURL(blob);
      const link = document.createElement("a");
      link.href = url;
      link.download = `冷归档-${archiveId.slice(0, 8)}.json`;
      link.click();
      URL.revokeObjectURL(url);
      pushToast("success", "这批归档已导出成文件（JSON：带花括号的纯文本数据文件）。");
    } catch (error) {
      pushToast("danger", `冷归档导出失败：${String(error)}，请稍后重试。`);
    }
  }

  async function restoreArchive(archiveId: string) {
    if (!canWrite) {
      pushToast("warning", writePermissionHint("admin.backups.write"));
      return;
    }
    setRestoring(archiveId);
    const result = await fetchJson<ColdArchiveRestore>(
      `/api/v2/retention/archives/${encodeURIComponent(archiveId)}/restore`,
      authToken,
      { method: "POST", body: JSON.stringify({}) },
    );
    setRestoring("");
    if (!result.ok) {
      pushToast("danger", result.failure.message);
      return;
    }
    pushToast(result.data.restored > 0 ? "success" : "info", restoreHeadline(result.data));
    void loadArchives();
    void loadRestores();
    void loadPolicies();
  }

  const enabledCount = policies.filter((row) => row.enabled).length;
  const archivable = policies.reduce((sum, row) => sum + (row.archivable_rows ?? 0), 0);

  return (
    <section className="audit-integrity">
      <h3>历史数据归档（冷热分离）</h3>
      <p className="small-label">
        {caliber ||
          "这里回答「历史数据会不会把在线台账撑爆」。按数据表各自设一个保留期：超过保留期的行搬进冷归档台账，在线表只留最近的数据，查询和翻页才不会越来越慢；搬走时连同一段校验码留底，需要时能整批回灌。归档只搬不删，界面上没有删除入口。"}
      </p>
      <div className="audit-stats">
        <div className="alarm-stat">
          <strong>{list ? list.total : "—"}</strong>
          <span className="alarm-stat-hint">冷归档批次</span>
        </div>
        <div className="alarm-stat">
          <strong>{archivable}</strong>
          <span className="alarm-stat-hint">现在能归档的行数</span>
        </div>
        <div className="alarm-stat">
          <strong>
            {enabledCount} / {policies.length || "—"}
          </strong>
          <span className="alarm-stat-hint">参与归档的表</span>
        </div>
        <div className="alarm-stat">
          <strong>{batchLimit ?? "—"}</strong>
          <span className="alarm-stat-hint">每张表单次最多搬多少行</span>
        </div>
      </div>
      <p className="small-label">
        {intervalSeconds && intervalSeconds > 0
          ? `平台每 ${Math.round(intervalSeconds / 3600)} 小时自动归档一次（由 FAULT_PLATFORM_ARCHIVE_INTERVAL_SECONDS 控制）。`
          : "平台自动归档已关闭（FAULT_PLATFORM_ARCHIVE_INTERVAL_SECONDS=0），只能像下面这样手动点一次。"}
      </p>
      <div className="filters">
        <button
          type="button"
          className="primary"
          disabled={running || !canWrite}
          onClick={() => void runArchive(true)}
        >
          {running ? "预演中…" : "预演归档"}
        </button>
        <button type="button" disabled={running || !canWrite} onClick={() => void runArchive(false)}>
          {running ? "执行中…" : "立即归档"}
        </button>
        <button type="button" onClick={() => void loadPolicies()} disabled={loading}>
          刷新保留设置
        </button>
        {!canWrite ? <p className="small-label">{writePermissionHint("admin.backups.write")}</p> : null}
      </div>
      {lastRun ? (
        <p className="small-label">
          {runHeadline(lastRun)}
          {lastRun.tables.length > 0
            ? `；分表明细：${lastRun.tables
                .map(
                  (row) =>
                    `${tableLabel(row.table_name)} 候选 ${row.candidates} 行、${
                      row.dry_run ? "预演不搬运" : `归档 ${row.archived} 行`
                    }（${handlerLabel(row.handler)}）`,
                )
                .join("；")}`
            : ""}
        </p>
      ) : null}
      <div className="table-scroll">
        <table aria-label="冷热保留策略">
          <thead>
            <tr>
              <th>数据表</th>
              <th>在线保留天数</th>
              <th>参与归档</th>
              <th>在线台账行数</th>
              <th>够期可归档</th>
              <th>截止时刻</th>
              <th>操作</th>
            </tr>
          </thead>
          <tbody>
            {policies.length === 0 ? (
              <tr>
                <td colSpan={7} className="small-label">
                  {tables.length > 0 ? "还没有保留设置：可以先点「立即归档」，平台会一并初始化。" : "还没读到保留设置。"}
                </td>
              </tr>
            ) : (
              policies.map((row) => {
                const draft = drafts[row.table_name];
                return (
                  <tr key={row.table_name}>
                    <td>{tableLabel(row.table_name)}</td>
                    <td>
                      <input
                        type="number"
                        min={0}
                        max={3650}
                        value={draft?.hotDays ?? String(row.hot_days)}
                        disabled={!canWrite}
                        onChange={(e) =>
                          setDrafts((prev) => ({
                            ...prev,
                            [row.table_name]: {
                              hotDays: e.target.value,
                              enabled: prev[row.table_name]?.enabled ?? row.enabled,
                            },
                          }))
                        }
                      />
                    </td>
                    <td>
                      <input
                        type="checkbox"
                        checked={draft?.enabled ?? row.enabled}
                        disabled={!canWrite}
                        onChange={(e) =>
                          setDrafts((prev) => ({
                            ...prev,
                            [row.table_name]: {
                              hotDays: prev[row.table_name]?.hotDays ?? String(row.hot_days),
                              enabled: e.target.checked,
                            },
                          }))
                        }
                      />
                    </td>
                    <td>{row.total_rows ?? "—"}</td>
                    <td>
                      {(row.archivable_rows ?? 0) > 0 ? (
                        <span className="badge warning">{row.archivable_rows} 行待归档</span>
                      ) : (
                        row.archivable_rows ?? "—"
                      )}
                    </td>
                    <td className="mono">{row.cutoff_at ? formatTimestamp(row.cutoff_at) : "—"}</td>
                    <td>
                      <button
                        type="button"
                        disabled={saving === row.table_name || !canWrite}
                        onClick={() => void savePolicy(row.table_name)}
                      >
                        {saving === row.table_name ? "保存中…" : "保存"}
                      </button>
                    </td>
                  </tr>
                );
              })
            )}
          </tbody>
        </table>
      </div>
      <h4>冷归档批次</h4>
      <p className="small-label">{archiveHeadline(list)}</p>
      <div className="table-scroll">
        <table aria-label="冷归档批次">
          <thead>
            <tr>
              <th>归档 ID</th>
              <th>数据表</th>
              <th>截止时刻</th>
              <th>行数</th>
              <th>校验码</th>
              <th>归档人</th>
              <th>归档时间</th>
              <th>回灌状态</th>
              <th>操作</th>
            </tr>
          </thead>
          <tbody>
            {!list || list.records.length === 0 ? (
              <tr>
                <td colSpan={9} className="small-label">
                  {list ? "还没有冷归档：执行一次「立即归档」后，这里会按批次列出来。" : "正在读取冷归档…"}
                </td>
              </tr>
            ) : (
              list.records.map((row) => {
                const restore = archiveRestoreLabel(row);
                return (
                  <tr key={row.archive_id}>
                    <td className="mono">{row.archive_id.slice(0, 8)}…</td>
                    <td>{tableLabel(row.table_name)}</td>
                    <td className="mono">{formatTimestamp(row.cutoff_at)}</td>
                    <td>{row.row_count}</td>
                    <td className="mono">{row.checksum.slice(0, 12)}…</td>
                    <td>{row.created_by || "—"}</td>
                    <td className="mono">{formatTimestamp(row.created_at)}</td>
                    <td>
                      <span className={`badge ${restore.tone === "normal" ? "success" : restore.tone === "warning" ? "warning" : ""}`}>
                        {restore.text}
                      </span>
                      {row.restored_at ? (
                        <div className="small-label">
                          {row.restored_by || "system"} · {formatTimestamp(row.restored_at)}
                        </div>
                      ) : null}
                    </td>
                    <td>
                      <button type="button" onClick={() => void exportArchive(row.archive_id)}>
                        导出
                      </button>{" "}
                      <button
                        type="button"
                        disabled={restoring === row.archive_id || !canWrite}
                        onClick={() => void restoreArchive(row.archive_id)}
                      >
                        {restoring === row.archive_id ? "回灌中…" : "回灌"}
                      </button>
                    </td>
                  </tr>
                );
              })
            )}
          </tbody>
        </table>
      </div>
      <h4>冷归档回灌记录</h4>
      <p className="small-label">{restoreListHeadline(restores)}</p>
      <div className="table-scroll">
        <table aria-label="冷归档回灌记录">
          <thead>
            <tr>
              <th>回灌时间</th>
              <th>归档 ID</th>
              <th>数据表</th>
              <th>归档时的行数</th>
              <th>写回行数</th>
              <th>跳过行数（在线已有）</th>
              <th>操作人</th>
            </tr>
          </thead>
          <tbody>
            {!restores || restores.records.length === 0 ? (
              <tr>
                <td colSpan={7} className="small-label">
                  {restores ? "暂无回灌记录。" : "正在读取回灌记录…"}
                </td>
              </tr>
            ) : (
              restores.records.map((row) => (
                <tr key={row.restore_id}>
                  <td className="mono">{formatTimestamp(row.created_at)}</td>
                  <td className="mono">{row.archive_id.slice(0, 8)}…</td>
                  <td>{tableLabel(row.table_name)}</td>
                  <td>{row.row_count}</td>
                  <td>{row.restored > 0 ? <span className="badge success">{row.restored}</span> : row.restored}</td>
                  <td>{row.skipped > 0 ? <span className="badge warning">{row.skipped}</span> : row.skipped}</td>
                  <td>{row.created_by || "—"}</td>
                </tr>
              ))
            )}
          </tbody>
        </table>
      </div>
    </section>
  );
}
