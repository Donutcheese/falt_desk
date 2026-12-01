import { useEffect, useRef, useState } from "react";
import { PageState } from "../shared/PageState";
import { useAppSession, executeLegacyMigration, migrationInvalidRuleOf } from "../../state/index.ts";
import { migrationInvalidHint } from "../../state/reason-labels.ts";
import type { MigrationPreviewResult } from "../../api/supplement-contract.ts";
import { ApiError } from "../../api/errors.ts";

type Props = { backupOptions: Array<{ id: string; label: string }> };
type Job = { status: string; result?: { message?: string; code?: string } };

export function MigrationPanel({ backupOptions }: Props) {
  const { token, can, apiBaseUrl, fetchJson } = useAppSession();
  const [target, setTarget] = useState("");
  const [backupId, setBackupId] = useState("");
  const [confirmation, setConfirmation] = useState("");
  const [preview, setPreview] = useState<MigrationPreviewResult | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [jobId, setJobId] = useState("");
  const [job, setJob] = useState<Job | null>(null);
  const scope = useRef(new AbortController());
  const operation = useRef<{ signature: string; key: string } | null>(null);
  const allowed = can("admin.migrations.manage");
  const running = !!jobId && job?.status !== "succeeded" && job?.status !== "failed";

  useEffect(() => {
    scope.current.abort();
    scope.current = new AbortController();
    setTarget(""); setBackupId(""); setPreview(null); setJobId(""); setJob(null); setError(""); setBusy(false);
    operation.current = null;
    return () => scope.current.abort();
  }, [token, apiBaseUrl]);

  useEffect(() => {
    if (!jobId) return;
    const controller = new AbortController();
    let timer: ReturnType<typeof setTimeout>;
    async function poll() {
      const result = await fetchJson<Job>(`/api/v2/jobs/${encodeURIComponent(jobId)}`, token ?? "", { signal: controller.signal });
      if (controller.signal.aborted) return;
      if (!result.ok) { setError(result.failure.message); return; }
      setJob(result.data);
      if (!["succeeded", "failed", "cancelled"].includes(result.data.status)) timer = setTimeout(() => void poll(), 500);
    }
    void poll();
    return () => { controller.abort(); clearTimeout(timer); };
  }, [jobId, token, fetchJson]);

  async function previewMigration() {
    const signal = scope.current.signal;
    setBusy(true); setError("");
    const result = await fetchJson<MigrationPreviewResult>("/api/v2/admin/migrations/preview", token ?? "", {
      method: "POST", body: JSON.stringify({ dry_run: true }), signal,
    });
    if (signal.aborted) return;
    setBusy(false);
    if (result.ok) { setPreview(result.data); operation.current = null; }
    else { setPreview(null); setError(result.failure.message); }
  }

  async function execute(event: React.FormEvent) {
    event.preventDefault();
    if (!preview || !allowed || !backupId || !target.trim() || confirmation !== "确认执行旧表迁移") return;
    const signal = scope.current.signal;
    const body = { preview_id: preview.preview_id, snapshot_token: preview.snapshot_token, backup_id: backupId, target: target.trim(), confirmation };
    const signature = JSON.stringify(body);
    if (operation.current?.signature !== signature) operation.current = { signature, key: crypto.randomUUID() };
    setBusy(true); setError("");
    try {
      const result = await executeLegacyMigration({ body, signal, idempotencyKey: operation.current!.key }, { baseUrl: apiBaseUrl, getToken: () => token });
      if (!signal.aborted) { setJobId(result.job_id); setJob({ status: "queued" }); }
    } catch (failure) {
      if (!signal.aborted) {
        const hint = migrationInvalidHint(migrationInvalidRuleOf(failure));
        setError(hint || (failure instanceof ApiError ? failure.message : "迁移请求失败，请重试"));
      }
    } finally { if (!signal.aborted) setBusy(false); }
  }

  async function cleanup() {
    const signal = scope.current.signal;
    setBusy(true);
    const result = await fetchJson("/api/v2/admin/migrations/cleanup", token ?? "", {
      method: "POST", body: JSON.stringify({ preview_id: preview?.preview_id }), signal,
    });
    if (signal.aborted) return;
    setBusy(false);
    if (result.ok) { setPreview(null); setError(""); operation.current = null; }
    else setError(result.failure.message);
  }

  return <PageState region="user.migration" state={allowed ? "real" : "denied"}>
    <h2>迁移维护</h2>
    <details className="operator-help"><summary>操作说明</summary><p className="small-label long-zh">
      把一份已校验的备份，重新写成一份新的本地数据库文件。换机器、换存储位置，或者要一份能单独打开的副本时用。先点「预览迁移」看会写入多少条记录，确认后选备份、填一个还不存在的文件名，再点「执行迁移」。原来的数据和全部备份都不会动。
    </p></details>
    {!allowed ? <p>当前账号没有「迁移管理」权限，做不了这一步。</p> : null}
    <button type="button" disabled={!allowed || busy || running} onClick={() => void previewMigration()}>预览迁移</button>
    <button type="button" disabled={!allowed || !preview || busy || running} onClick={() => void cleanup()}>释放预览</button>
    {preview ? <><p>数据结构版本：{preview.schema_revision}；只有版本对得上的备份才能迁移。</p>
      <ul>{preview.table_row_counts.map((row) => <li key={row.table_name}>{row.table_name}：{row.row_count} 条记录</li>)}</ul></> : null}
    {error ? <p role="alert" className="badge warning">{error}</p> : null}
    <form className="filters" onSubmit={(event) => void execute(event)}>
      <label>关联备份<select value={backupId} disabled={busy || running || !allowed} onChange={(event) => setBackupId(event.target.value)}>
        <option value="">请选择备份</option>{backupOptions.map((row) => <option key={row.id} value={row.id}>{row.label}</option>)}
      </select></label>
      <label>空迁移目标<input required autoComplete="off" value={target} disabled={busy || running || !allowed} onChange={(event) => setTarget(event.target.value)} placeholder="填一个新文件名，例如 migration-2026.db" /></label>
      <label>输入“确认执行旧表迁移”<input autoComplete="off" value={confirmation} disabled={busy || running || !allowed} onChange={(event) => setConfirmation(event.target.value)} /></label>
      <button type="submit" className="primary" disabled={!allowed || busy || running || !preview || !backupId || !target.trim() || confirmation !== "确认执行旧表迁移"}>执行迁移</button>
    </form>
    {jobId ? <p className="mono" role="status">任务 {jobId} · {job?.status === "succeeded" ? "已完成" : job?.status === "failed" ? "失败" : job?.status === "running" ? "进行中" : "正在读状态"}{job?.result?.message ? ` · ${job.result.message}` : ""}</p> : null}
  </PageState>;
}
