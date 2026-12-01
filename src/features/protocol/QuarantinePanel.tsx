import { useCallback, useEffect, useState } from "react";

import { useAppSession } from "../../state/index.ts";
import { formatTimestamp } from "../shared/format";
import { readableDeviceName } from "../shared/displayNames";
import { writePermissionHint } from "../shared/permissionUi.ts";
import {
  QUARANTINE_STATUSES,
  canReplayQuarantine,
  quarantineListHeadline,
  quarantineQueryPath,
  quarantineReasonLabel,
  quarantineStatusLabel,
  resolveQuarantineSummary,
  type QuarantineList,
  type QuarantineRecord,
  type QuarantineResolveResult,
} from "../../api/quarantine.ts";

const STATUS_OPTIONS: { value: string; label: string }[] = [
  { value: "", label: "全部状态" },
  { value: "pending", label: "待处置" },
  { value: "replayed", label: "已补录" },
  { value: "discarded", label: "已丢弃" },
];

const LIMIT_OPTIONS = [20, 50, 100, 200];

const TONE_CLASS: Record<string, string> = {
  normal: "success",
  warning: "warning",
  error: "danger",
  unknown: "",
};

/**
 * docx 817 段 228「数据入库容错」的处置闭环。
 *
 * 留存清单来自 `GET /api/v2/ingest/quarantine`；补录（按留存样点生成正式波形）
 * 与丢弃（终态标记）都走 `POST /api/v2/ingest/quarantine/{id}/resolve`，
 * 一条留存只能处置一次。
 */
export function QuarantinePanel() {
  const { token, can, fetchJson, pushToast } = useAppSession();
  const authToken = token ?? "";
  const canResolve = can("waves.import");
  const [list, setList] = useState<QuarantineList | null>(null);
  const [status, setStatus] = useState("");
  const [limit, setLimit] = useState(20);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [notes, setNotes] = useState<Record<string, string>>({});
  const [rates, setRates] = useState<Record<string, string>>({});

  const load = useCallback(async () => {
    const result = await fetchJson<QuarantineList>(
      quarantineQueryPath({ status }, limit),
      authToken,
    );
    if (result.ok) setList(result.data);
    else setList(null);
  }, [authToken, fetchJson, limit, status]);

  useEffect(() => {
    void load();
  }, [load]);

  async function resolve(record: QuarantineRecord, action: "replay" | "discard") {
    if (!canResolve) return;
    setBusyId(record.quarantine_id);
    const body: Record<string, unknown> = { action };
    const note = notes[record.quarantine_id]?.trim();
    if (note) body.note = note;
    if (action === "replay") {
      const raw = rates[record.quarantine_id]?.trim();
      const rate = raw ? Number(raw) : undefined;
      if (raw && (!Number.isFinite(rate) || (rate ?? 0) <= 0)) {
        setBusyId(null);
        pushToast("danger", "采样率要填大于 0 的数字（单位赫兹）。");
        return;
      }
      if (rate !== undefined) body.sample_rate_hz = rate;
    }
    const result = await fetchJson<QuarantineResolveResult>(
      `/api/v2/ingest/quarantine/${encodeURIComponent(record.quarantine_id)}/resolve`,
      authToken,
      { method: "POST", body: JSON.stringify(body) },
    );
    setBusyId(null);
    if (!result.ok) {
      pushToast("danger", result.failure.message);
      return;
    }
    pushToast(result.data.action === "replay" ? "success" : "info", resolveQuarantineSummary(result.data));
    setNotes((current) => {
      const next = { ...current };
      delete next[record.quarantine_id];
      return next;
    });
    void load();
  }

  const pendingCount = list?.records.filter((record) => record.status === "pending").length ?? 0;

  return (
    <section className="audit-integrity">
      <h3>异常留存处置（补录 / 丢弃）</h3>
      <details className="operator-help"><summary>操作说明</summary><p className="small-label">
        采集到的报文如果有毛病（样点全空、采样率不合法），平台不会硬塞进正式波形里，而是先单独存一笔并标明原因——这就是「异常留存」。
        确认后能补回正式波形就点「补录」，确实没用就点「丢弃」。这一步是一次性决定，一条留存只能处置一次；谁处置的、怎么处置的、说明了什么、补出来的波形是哪条，都会一并留档。
      </p></details>

      <div className="alarm-stats">
        <div className="alarm-stat">
          <span className="alarm-stat-value">{list ? list.total : "—"}</span>
          <span className="alarm-stat-hint">留存总数</span>
        </div>
        <div className="alarm-stat">
          <span className="alarm-stat-value">{list ? pendingCount : "—"}</span>
          <span className="alarm-stat-hint">当前页待处置</span>
        </div>
        <div className="alarm-stat">
          <span className="alarm-stat-value">
            {list ? list.records.filter((record) => record.status === "replayed").length : "—"}
          </span>
          <span className="alarm-stat-hint">当前页已补录</span>
        </div>
        <div className="alarm-stat">
          <span className="alarm-stat-value">
            {list ? list.records.filter((record) => record.status === "discarded").length : "—"}
          </span>
          <span className="alarm-stat-hint">当前页已丢弃</span>
        </div>
      </div>

      <div className="filters">
        <label>
          状态
          <select
            value={status}
            onChange={(event) => setStatus(event.target.value)}
            aria-label="留存状态过滤"
          >
            {STATUS_OPTIONS.map((option) => (
              <option key={option.value || "all"} value={option.value}>
                {option.label}
              </option>
            ))}
          </select>
        </label>
        <label>
          条数
          <select
            value={String(limit)}
            onChange={(event) => setLimit(Number(event.target.value))}
            aria-label="留存条数"
          >
            {LIMIT_OPTIONS.map((value) => (
              <option key={value} value={String(value)}>
                {value}
              </option>
            ))}
          </select>
        </label>
        <button type="button" onClick={() => void load()}>
          刷新
        </button>
      </div>

      {!canResolve ? <p className="small-label">{writePermissionHint("waves.import")}</p> : null}

      <p className="small-label">{quarantineListHeadline(list)}</p>

      <table className="quarantine-table" aria-label="异常留存清单">
        <thead>
          <tr>
            <th>留存时间</th>
            <th>装置</th>
            <th>原因</th>
            <th>样点</th>
            <th>采样率</th>
            <th>状态</th>
            <th>处置</th>
          </tr>
        </thead>
        <tbody>
          {list?.records.length ? (
            list.records.map((record) => {
              const label = quarantineStatusLabel(record.status);
              const pending = record.status === "pending";
              const replayable = canReplayQuarantine(record);
              return (
                <tr key={record.quarantine_id}>
                  <td className="mono">{formatTimestamp(record.created_at)}</td>
                  <td>
                    <div>{readableDeviceName(record.device_id)}</div>
                    <div className="small-label">报文类型 {record.packet_type}</div>
                  </td>
                  <td>
                    <div>{quarantineReasonLabel(record.reason)}</div>
                    <div className="small-label">{record.detail}</div>
                  </td>
                  <td>{record.sample_count}</td>
                  <td>{record.sample_rate_hz == null ? "—" : `${record.sample_rate_hz} Hz`}</td>
                  <td>
                    <span className={`badge ${TONE_CLASS[label.tone] ?? ""}`.trim()}>{label.text}</span>
                    {record.resolved_at ? (
                      <span className="small-label">
                        {record.resolved_by ?? "—"} · {formatTimestamp(record.resolved_at)}
                        {record.replay_wave_id ? ` · 波形 ${record.replay_wave_id.slice(0, 8)}` : ""}
                        {record.resolution_note ? ` · ${record.resolution_note}` : ""}
                      </span>
                    ) : null}
                  </td>
                  <td>
                    {pending ? (
                      <div className="quarantine-actions">
                        {replayable ? (
                          <input
                            aria-label={`补录采样率 ${record.quarantine_id}`}
                            placeholder={record.sample_rate_hz ? String(record.sample_rate_hz) : "采样率 Hz"}
                            value={rates[record.quarantine_id] ?? ""}
                            onChange={(event) =>
                              setRates((current) => ({
                                ...current,
                                [record.quarantine_id]: event.target.value,
                              }))
                            }
                          />
                        ) : null}
                        <input
                          aria-label={`处置说明 ${record.quarantine_id}`}
                          placeholder="说明（可选）"
                          value={notes[record.quarantine_id] ?? ""}
                          onChange={(event) =>
                            setNotes((current) => ({
                              ...current,
                              [record.quarantine_id]: event.target.value,
                            }))
                          }
                        />
                        <button
                          type="button"
                          disabled={!canResolve || !replayable || busyId === record.quarantine_id}
                          onClick={() => void resolve(record, "replay")}
                        >
                          补录
                        </button>
                        <button
                          type="button"
                          disabled={!canResolve || busyId === record.quarantine_id}
                          onClick={() => void resolve(record, "discard")}
                        >
                          丢弃
                        </button>
                      </div>
                    ) : (
                      <span className="small-label">已处置</span>
                    )}
                  </td>
                </tr>
              );
            })
          ) : (
            <tr>
              <td colSpan={7} className="small-label">
                {list ? "当前筛选条件下没有留存记录，换个状态再试试。" : "还没有读到留存清单。"}
              </td>
            </tr>
          )}
        </tbody>
      </table>

      {list?.caliber ? <p className="small-label">{list.caliber}</p> : null}
      <p className="small-label">
        状态含义：{QUARANTINE_STATUSES.map((value) => quarantineStatusLabel(value).text).join(" / ")}。
        补录必须填一个有效的采样率；样点是空的留存补不了，只能丢弃，或者等装置重发一次。
      </p>
    </section>
  );
}


