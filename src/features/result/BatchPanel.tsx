import { useCallback, useEffect, useState } from "react";
import { PageState } from "../shared/PageState";
import { useAppSession } from "../../state/index.ts";
import { sessionHasPermission } from "../shared/permissionUi.ts";
import {
  batchDiagnosisSummary,
  batchRunToast,
  diagnosisLabel,
  type BatchDiagnosis,
} from "../../api/batchCompute.ts";
import type { Tone } from "../../state/operational.ts";
import { formatTimestamp } from "../shared/format";

type BatchItem = {
  line_id: string;
  line_name?: string | null;
  packet_id?: string | null;
  wave_count?: number;
  status?: string;
  reason?: string | null;
  reason_label?: string | null;
  message?: string;
  diagnosis?: BatchDiagnosis | null;
};

type Batch = {
  batch_id: string;
  window_ms?: number;
  status?: string;
  total?: number;
  ready?: number;
  paused?: number;
  diagnose?: boolean;
  diagnosed?: number;
  diagnosis_failed?: number;
  diagnosis_skipped?: number;
  created_by?: string;
  created_at?: string;
  finished_at?: string | null;
  items?: BatchItem[];
  isolated_lines?: string[];
};

/** docx 段 234：诊断语气到徽标样式的映射。 */
function diagnosisBadgeClass(tone: Tone): string {
  if (tone === "normal") return "badge success";
  if (tone === "warning") return "badge warning";
  if (tone === "error") return "badge danger";
  return "badge";
}

type IsolatedLine = {
  line_id: string;
  line_name?: string | null;
  reason?: string;
  batch_id?: string;
  created_at?: string;
};

const STATUS_LABELS: Record<string, string> = {
  succeeded: "全部可计算",
  partial: "部分暂停",
  paused: "全部暂停",
};

const ITEM_STATUS_LABELS: Record<string, string> = {
  ready: "可计算",
  paused: "已暂停",
};

const REASON_LABELS: Record<string, string> = {
  no_packet: "无可用组包",
  insufficient_waves: "波形不足",
  missing_line_params: "线路参数缺失",
  missing_line_length: "缺少线路长度",
  missing_wave_speed: "缺少波速",
};

function reasonLabel(reason: string | null | undefined): string {
  if (!reason) return "—";
  return REASON_LABELS[reason] ?? reason;
}

function statusLabel(status: string | undefined): string {
  if (!status) return "—";
  return STATUS_LABELS[status] ?? status;
}

function itemStatusLabel(status: string | undefined): string {
  if (!status) return "—";
  return ITEM_STATUS_LABELS[status] ?? status;
}

export function BatchPanel() {
  const { token, pushToast, fetchJson, can, principal } = useAppSession();
  const authToken = token ?? "";
  const permissions = principal?.permissions ?? [];
  const canRun = sessionHasPermission(permissions, can, "analysis.run");

  const [batches, setBatches] = useState<Batch[]>([]);
  const [total, setTotal] = useState(0);
  const [caliber, setCaliber] = useState("");
  const [isolated, setIsolated] = useState<IsolatedLine[]>([]);
  const [isolatedCaliber, setIsolatedCaliber] = useState("");
  const [detail, setDetail] = useState<Batch | null>(null);
  const [state, setState] = useState<"idle" | "loading" | "ok" | "fail">("idle");
  const [running, setRunning] = useState(false);
  const [withDiagnosis, setWithDiagnosis] = useState(true);

  const load = useCallback(async () => {
    if (!authToken) {
      setState("idle");
      return;
    }
    setState("loading");
    const list = await fetchJson<{ records: Batch[]; total: number; caliber: string }>(
      "/api/v2/compute/batches?limit=20",
      authToken,
    );
    if (!list.ok) {
      setState("fail");
      setBatches([]);
      setTotal(0);
      return;
    }
    setBatches(list.data.records ?? []);
    setTotal(list.data.total ?? 0);
    setCaliber(list.data.caliber ?? "");
    const isolatedResult = await fetchJson<{ records: IsolatedLine[]; caliber: string }>(
      "/api/v2/compute/isolated",
      authToken,
    );
    if (isolatedResult.ok) {
      setIsolated(isolatedResult.data.records ?? []);
      setIsolatedCaliber(isolatedResult.data.caliber ?? "");
    }
    setState("ok");
  }, [authToken, fetchJson]);

  useEffect(() => {
    void load();
  }, [load]);

  async function runBatch() {
    setRunning(true);
    const created = await fetchJson<Batch>("/api/v2/compute/batches", authToken, {
      method: "POST",
      body: JSON.stringify({ window_ms: 60000, diagnose: withDiagnosis }),
    });
    setRunning(false);
    if (!created.ok) {
      pushToast("danger", created.failure.message);
      return;
    }
    setDetail(created.data);
    const toast = batchRunToast(created.data);
    pushToast(toast.kind, toast.message);
    await load();
  }

  async function openDetail(batchId: string) {
    const got = await fetchJson<Batch>(
      `/api/v2/compute/batches/${encodeURIComponent(batchId)}`,
      authToken,
    );
    if (got.ok) {
      setDetail(got.data);
      return;
    }
    pushToast("danger", got.failure.message);
  }

  return (
    <div>
      <div className="filters">
        <button className="primary" type="button" disabled={running || !canRun} onClick={() => void runBatch()}>
          {running ? "执行中…" : "执行批次计算"}
        </button>
        <button type="button" onClick={() => void load()}>
          刷新批次
        </button>
        <label className="inline-check" title="勾选后，可计算的线路会用组包前两条波形做双端测距，并生成测距任务">
          <input
            type="checkbox"
            checked={withDiagnosis}
            onChange={(event) => setWithDiagnosis(event.target.checked)}
            disabled={running}
          />
          同时执行双端诊断
        </label>
      </div>
      <p className="small-label long-zh">
        缺线路参数或数据不全的线路会先暂停、单独列出，并写明原因；其余线路照常计算。勾选「同时执行双端诊断」时，还会用每个组包的前两条波形做一次双端测距并生成任务。暂停原因和隔离清单都能复核，补齐后可重跑。
        {!canRun ? " 当前账号不能执行计算，只能查看。" : null}
      </p>

      {isolated.length > 0 ? (
        <section>
          <h2>隔离线路</h2>
          <p className="small-label long-zh">{isolatedCaliber}</p>
          <div className="table-scroll">
            <table aria-label="隔离线路">
              <thead>
                <tr>
                  <th>线路</th>
                  <th>暂停原因</th>
                  <th>批次</th>
                  <th>判定时间</th>
                </tr>
              </thead>
              <tbody>
                {isolated.map((row) => (
                  <tr key={`${row.batch_id}-${row.line_id}`}>
                    <td>{row.line_name ?? row.line_id}</td>
                    <td title={row.reason ?? undefined}>{reasonLabel(row.reason)}</td>
                    <td className="mono">{(row.batch_id ?? "").slice(0, 8)}…</td>
                    <td>{row.created_at ?? "—"}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        </section>
      ) : null}

      <PageState
        region="fault.detail"
        state={state === "fail" ? "failed" : state === "ok" && batches.length === 0 ? "empty" : state === "ok" ? "real" : "empty"}
        reason={state === "fail" ? "load_failed" : state === "ok" && batches.length === 0 ? "no_records" : undefined}
      >
        <div className="table-scroll">
          <table aria-label="计算批次">
            <thead>
              <tr>
                <th>批次</th>
                <th>创建时间</th>
                <th>状态</th>
                <th>线路数</th>
                <th>可计算</th>
                <th>暂停</th>
                <th>诊断（成功 / 失败）</th>
                <th>操作</th>
              </tr>
            </thead>
            <tbody>
              {batches.map((batch) => (
                <tr key={batch.batch_id}>
                  <td className="mono">{batch.batch_id.slice(0, 8)}…</td>
                  <td>{batch.created_at ? formatTimestamp(batch.created_at) : "—"}</td>
                  <td>{statusLabel(batch.status)}</td>
                  <td className="mono">{batch.total ?? 0}</td>
                  <td className="mono">{batch.ready ?? 0}</td>
                  <td className="mono">{batch.paused ?? 0}</td>
                  <td className="mono">
                    {batch.diagnose === false
                      ? "未执行"
                      : `${batch.diagnosed ?? 0} / ${batch.diagnosis_failed ?? 0}`}
                  </td>
                  <td>
                    <button type="button" onClick={() => void openDetail(batch.batch_id)}>
                      查看明细
                    </button>
                  </td>
                </tr>
              ))}
              {batches.length === 0 ? (
                <tr>
                  <td colSpan={9}>暂无批次记录。</td>
                </tr>
              ) : null}
            </tbody>
          </table>
        </div>
      </PageState>
      {caliber ? (
        <p className="small-label long-zh">
          共 {total} 个批次。{caliber}
        </p>
      ) : null}

      {detail ? (
        <section>
          <h2>批次明细</h2>
          <p className="small-label long-zh">
            批次 {detail.batch_id} · 时间窗 {detail.window_ms ?? "—"} ms · {statusLabel(detail.status)} ·
            可计算 {detail.ready ?? 0} / 暂停 {detail.paused ?? 0} · {batchDiagnosisSummary(detail)}
          </p>
          <div className="table-scroll">
            <table aria-label="批次明细">
              <thead>
                <tr>
                  <th>线路</th>
                  <th>组包</th>
                  <th>波形数</th>
                  <th>状态</th>
                  <th>暂停原因</th>
                  <th>说明</th>
                  <th>双端诊断</th>
                </tr>
              </thead>
              <tbody>
                {(detail.items ?? []).map((item) => (
                  <tr key={item.line_id}>
                    <td>{item.line_name ?? item.line_id}</td>
                    <td className="mono">{item.packet_id ? `${item.packet_id.slice(0, 8)}…` : "—"}</td>
                    <td className="mono">{item.wave_count ?? 0}</td>
                    <td>{itemStatusLabel(item.status)}</td>
                    <td title={item.reason ?? undefined}>
                      {item.reason_label ?? reasonLabel(item.reason)}
                    </td>
                    <td className="long-zh">{item.message ?? "—"}</td>
                    <td>
                      {(() => {
                        const label = diagnosisLabel(item.diagnosis);
                        return (
                          <span
                            className={diagnosisBadgeClass(label.tone)}
                            title={item.diagnosis?.message ?? undefined}
                          >
                            {label.text}
                          </span>
                        );
                      })()}
                    </td>
                  </tr>
                ))}
                {(detail.items ?? []).length === 0 ? (
                  <tr>
                    <td colSpan={7}>该批次没有线路明细。</td>
                  </tr>
                ) : null}
              </tbody>
            </table>
          </div>
        </section>
      ) : null}
    </div>
  );
}
