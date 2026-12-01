import { useCallback, useEffect, useRef, useState } from "react";
import { useAppSession } from "../../state/index.ts";
import {
  drillHeadline,
  intervalLabel,
  pruneHeadline,
  runTriggerLabel,
  scheduleHeadline,
  verifyLabel,
  type BackupDrill,
  type BackupPrune,
  type BackupSchedule,
  type BackupVerify,
} from "../../api/backup";
import { formatTimestamp } from "../shared/format";

type Tone = "normal" | "warning" | "error" | "unknown";

function toneClass(tone: Tone): string {
  if (tone === "normal") return "badge success";
  if (tone === "warning") return "badge warning";
  if (tone === "error") return "badge danger";
  return "badge";
}

/** docx 段 242：定时备份配置、最近运行记录、备份校验与保留清理。 */
export function BackupSchedulePanel() {
  const { token, can, pushToast, fetchJson } = useAppSession();
  const authToken = token ?? "";
  const [schedule, setSchedule] = useState<BackupSchedule | null>(null);
  const [verify, setVerify] = useState<BackupVerify | null>(null);
  const [drill, setDrill] = useState<BackupDrill | null>(null);
  const [verifyId, setVerifyId] = useState("");
  const [busy, setBusy] = useState(false);
  const scope = useRef(new AbortController());

  const load = useCallback(async () => {
    if (!can("admin.backups.read")) {
      setSchedule(null);
      return;
    }
    const signal = scope.current.signal;
    const result = await fetchJson<BackupSchedule>(
      "/api/v2/admin/backups/schedule",
      authToken,
      { signal },
    );
    if (signal.aborted) return;
    if (!result.ok) {
      pushToast("danger", result.failure.message);
      return;
    }
    setSchedule(result.data);
    const latest = result.data.recent_runs.find(
      (run) => run.status === "succeeded" && run.result?.backup_id,
    );
    setVerifyId(latest?.result?.backup_id ?? "");
  }, [authToken, can, fetchJson, pushToast]);

  useEffect(() => {
    scope.current.abort();
    scope.current = new AbortController();
    setSchedule(null);
    setVerify(null);
    return () => scope.current.abort();
  }, [load]);

  useEffect(() => {
    void load();
  }, [load]);

  async function runVerify() {
    if (!verifyId) {
      pushToast("info", "还没有可校验的备份：先创建一次备份。");
      return;
    }
    setBusy(true);
    const signal = scope.current.signal;
    const result = await fetchJson<BackupVerify>(
      `/api/v2/admin/backups/${encodeURIComponent(verifyId)}/verify`,
      authToken,
      { signal },
    );
    if (signal.aborted) return;
    setBusy(false);
    if (!result.ok) {
      pushToast("danger", result.failure.message);
      return;
    }
    setVerify(result.data);
    const label = verifyLabel(result.data);
    pushToast(result.data.ok ? "success" : "danger", label.text);
  }

  async function runDrill() {
    if (!can("admin.backups.write")) {
      pushToast("warning", "当前账号没有「备份写入」权限，不能发起恢复演练。");
      return;
    }
    setBusy(true);
    const signal = scope.current.signal;
    const result = await fetchJson<BackupDrill>("/api/v2/admin/backups/drill", authToken, {
      method: "POST",
      signal,
    });
    if (signal.aborted) return;
    setBusy(false);
    if (!result.ok) {
      pushToast("danger", result.failure.message);
      return;
    }
    setDrill(result.data);
    const label = drillHeadline(result.data);
    pushToast(result.data.ok ? "success" : "warning", label.text);
  }

  async function runPrune() {
    if (!can("admin.backups.write")) {
      pushToast("warning", "当前账号没有「备份写入」权限，不能清理旧备份。");
      return;
    }
    setBusy(true);
    const signal = scope.current.signal;
    const result = await fetchJson<BackupPrune>(
      "/api/v2/admin/backups/prune",
      authToken,
      { method: "POST", body: JSON.stringify({ keep: schedule?.retain ?? 7 }), signal },
    );
    if (signal.aborted) return;
    setBusy(false);
    if (!result.ok) {
      pushToast("danger", result.failure.message);
      return;
    }
    pushToast(result.data.removed > 0 ? "success" : "info", pruneHeadline(result.data));
    void load();
  }

  if (!can("admin.backups.read")) {
    return null;
  }

  const verifyLabelValue = verifyLabel(verify);

  return (
    <section className="packet-center">
      <h3>定时备份与保留</h3>
      <details className="operator-help"><summary>操作说明</summary><p className="small-label long-zh">
        看平台有没有按计划自动备份、最近一次校验过没过，以及旧备份什么时候清掉。平时不用管；换季排查数据问题、或者要确认「备份能不能用」时，点「校验最近备份」核对一遍，点「演练最近备份」真的恢复一份临时副本试一次。自动做还是手动点，以这里的按钮和你账号的权限为准。
      </p></details>
      <p className="small-label">
        {schedule ? scheduleHeadline(schedule) : "正在读取定时备份配置…"}
      </p>
      <div className="filters">
        <button type="button" className="primary" disabled={busy} onClick={() => void runVerify()}>
          {busy ? "处理中…" : "校验最近备份"}
        </button>
        <button
          type="button"
          data-region="user.backup.drill"
          disabled={busy || !can("admin.backups.write")}
          onClick={() => void runDrill()}
        >
          {busy ? "处理中…" : "演练最近备份"}
        </button>
        <button
          type="button"
          disabled={busy || !can("admin.backups.write")}
          onClick={() => void runPrune()}
        >
          按保留数清理旧备份
        </button>
        <button type="button" disabled={busy} onClick={() => void load()}>
          刷新
        </button>
      </div>
      <p className="small-label">
        校验结论：
        <span className={toneClass(verifyLabelValue.tone)}>{verifyLabelValue.text}</span>
        {verify ? <span className="mono"> （{verify.id}，校验于 {formatTimestamp(verify.checked_at)}）</span> : null}
      </p>
      <p className="small-label">
        恢复演练：
        <span className={toneClass(drill ? drillHeadline(drill).tone : "unknown")} data-region="user.backup.drill.result">
          {drill ? drillHeadline(drill).text : "尚未演练：点「演练最近备份」把最新备份恢复成临时副本验一遍"}
        </span>
        {drill?.backup_id ? <span className="mono"> （{drill.backup_id}）</span> : null}
      </p>
      <h4>最近备份运行</h4>
      {schedule && schedule.recent_runs.length > 0 ? (
        <div className="table-scroll">
          <table>
            <thead>
              <tr>
                <th>创建时间</th>
                <th>来源</th>
                <th>状态</th>
                <th>备份</th>
                <th>校验</th>
                <th>清理</th>
              </tr>
            </thead>
            <tbody>
              {schedule.recent_runs.map((run) => (
                <tr key={run.job_id}>
                  <td className="mono">{formatTimestamp(run.created_at)}</td>
                  <td>{runTriggerLabel(run)}</td>
                  <td>
                    <span className={run.status === "succeeded" ? "badge success" : "badge danger"}>
                      {run.status === "succeeded" ? "成功" : run.status === "failed" ? "失败" : run.status}
                    </span>
                  </td>
                  <td className="mono">{run.result?.backup_id ?? "—"}</td>
                  <td>
                    {run.result?.verified === true
                      ? "通过"
                      : run.result?.verified === false
                        ? "未通过"
                        : "未校验"}
                  </td>
                  <td>
                    {run.result?.removed === undefined
                      ? "—"
                      : `删除 ${run.result.removed} 份`}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      ) : (
        <p className="small-label">还没有备份运行记录。</p>
      )}
      {schedule ? (
        <p className="small-label">
          当前间隔 {intervalLabel(schedule.interval_seconds)}，保留 {schedule.retain} 份。
          {schedule.caliber}
        </p>
      ) : null}
    </section>
  );
}
