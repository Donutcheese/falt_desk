import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { PageState } from "../shared/PageState";
import { useAppSession } from "../../state/index.ts";
import { readPermissionHint, writePermissionHint } from "../shared/permissionUi.ts";
import {
  MIGRATION_PREVIEW_STALE_MESSAGE,
  MIGRATION_TARGET_NOT_EMPTY_MESSAGE,
} from "../shared/reasonCopy.ts";
import { MigrationPanel } from "./MigrationPanel.tsx";
import { BackupSchedulePanel } from "./BackupSchedulePanel.tsx";

type AuditRow = { id: string; digest: string; created_at: string };

export function MaintenancePanel() {
  const { token, can, pushToast, fetchJson } = useAppSession();
  const authToken = token ?? "";
  const [backupResult, setBackupResult] = useState("");
  const [busy, setBusy] = useState(false);
  const [backups, setBackups] = useState<AuditRow[]>([]);
  const scope = useRef(new AbortController());

  const loadBackupAuditRows = useCallback(async () => {
    if (!can("admin.backups.read")) {
      setBackups([]);
      return;
    }
    const signal=scope.current.signal;
    const result = await fetchJson<{ records: AuditRow[] }>("/api/v2/admin/backups", authToken, { signal });
    if (result.ok && !signal.aborted) {
      setBackups(result.data.records);
    }
  }, [authToken, can, fetchJson]);

  useEffect(() => {
    scope.current.abort();
    scope.current=new AbortController();
    setBackups([]); setBackupResult(""); setBusy(false);
    void loadBackupAuditRows();
    return () => scope.current.abort();
  }, [loadBackupAuditRows]);

  const backupOptions = useMemo(
    () =>
      backups.map((row) => ({
        id: String(row.id),
        label: `${row.created_at} · ${row.id}`,
      })),
    [backups],
  );

  async function createBackup() {
    if (!can("admin.backups.write")) {
      pushToast("warning", writePermissionHint("admin.backups.write"));
      return;
    }
    setBusy(true);
    const signal=scope.current.signal;
    const result = await fetchJson<{ job_id: string }>(
      "/api/v2/admin/backups",
      authToken,
      { method: "POST", body: "{}", signal },
    );
    if (signal.aborted) return;
    if (!result.ok) {
      setBusy(false); pushToast("danger", result.failure.message);
      return;
    }
    if (result.status!==202 || !result.data.job_id) {
      setBusy(false); pushToast("danger", "没拿到这次备份的任务号：请稍后重试；反复失败请联系平台维护人员。"); return;
    }
    setBackupResult(`备份已开始（任务号 ${result.data.job_id}），正在做…`);
    for (let attempt=0; attempt<240 && !signal.aborted; attempt+=1) {
      const job=await fetchJson<{status:string;result?:{backup_id?:string;digest?:string;message?:string}}>(
        `/api/v2/jobs/${encodeURIComponent(result.data.job_id)}`,authToken,{signal});
      if (signal.aborted) return;
      if (!job.ok) {setBusy(false);pushToast("danger",job.failure.message);return;}
      if (job.data.status==="succeeded" && job.data.result?.backup_id) {
        setBackupResult(`备份 ${job.data.result.backup_id} · 校验码 ${job.data.result.digest ?? "—"}`);
        setBusy(false);pushToast("success","数据库备份已完成");void loadBackupAuditRows();return;
      }
      if (["failed","cancelled"].includes(job.data.status)) {
        setBusy(false);pushToast("danger",job.data.result?.message ?? "备份任务失败");return;
      }
      await new Promise((resolve)=>setTimeout(resolve,500));
    }
    if (!signal.aborted) {setBusy(false);pushToast("warning","备份还在后台跑：稍后点「刷新台账」看结果");}
  }

  return (
    <div>
      <PageState region="user.backup" state="real">
        <h2>备份归档</h2>
        <details className="operator-help"><summary>操作说明</summary><p className="small-label long-zh">
          给台账做整体备份：点「创建数据库备份」生成一份完整备份，下面列出已有的备份。换机器、排查数据问题、或者要长期留档之前用这里。备份完成会显示备份编号和校验码，留好这两个号，需要恢复时要用。
        </p></details>
        {!can("admin.backups.write") ? <p className="small-label">{writePermissionHint("admin.backups.write")}</p> : null}
        <button type="button" className="primary" disabled={busy || !can("admin.backups.write")} onClick={() => void createBackup()}>
          创建数据库备份
        </button>
        <p className="mono">{backupResult || "还没有创建备份。"}</p>
        <h3>备份列表</h3>
        {!can("admin.backups.read") ? (
          <p className="small-label">{readPermissionHint("admin.backups.read")}</p>
        ) : null}
        <ul>
          {can("admin.backups.read")
            ? backups.map((row) => (
                <li key={row.id} className="mono">
                  {row.created_at} · {row.id} · {row.digest}
                </li>
              ))
            : null}
          {can("admin.backups.read") && backups.length === 0 ? <li>还没有备份。</li> : null}
        </ul>
      </PageState>
      <BackupSchedulePanel />
      <PageState
        region="user.backup"
        state="failed"
        reason="capability_unavailable"
        title="把备份恢复出来"
        detail={
          <>
            现在还没有「一键整库恢复」的按钮。要把备份恢复出来，有两条路：一是用下面的「迁移维护」，把一份已校验的备份写成一份新的本地数据库文件；二是先到下面「定时备份与保留」点「演练最近备份」，只写临时副本、逐表比记录数，不动正在用的台账，用来确认这份备份到底能不能恢复。恢复操作需要「备份写入」权限。
          </>
        }
      />
      {!can("admin.backups.write") ? (
        <p className="small-label">{writePermissionHint("admin.backups.write")}（创建与恢复备份）</p>
      ) : null}
      <MigrationPanel backupOptions={backupOptions} />
      <p className="small-label long-zh">
        下面两种情况平台会拒绝执行迁移并说明原因：预览结果已过期，或目标文件里已经有数据。
        <br />
        预览过期（migration_preview_stale）— {MIGRATION_PREVIEW_STALE_MESSAGE}
        <br />
        目标已有数据（migration_target_not_empty）— {MIGRATION_TARGET_NOT_EMPTY_MESSAGE}
      </p>
    </div>
  );
}
