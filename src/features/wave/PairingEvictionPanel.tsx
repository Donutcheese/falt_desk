import { useCallback, useEffect, useState } from "react";
import {
  evictionStateLabel,
  sweepHeadline,
  ttlLabel,
  waitedLabel,
  type PairingEvictionPage,
  type PairingSweepResult,
} from "../../api/pairing.ts";
import { useAppSession } from "../../state/index.ts";
import { formatTimestamp } from "../shared/format";
import { readableDeviceName } from "../shared/displayNames";
import { PageState } from "../shared/PageState";
import { writePermissionHint } from "../shared/permissionUi.ts";

const LIMIT = 8;

function badgeClass(tone: string): string {
  if (tone === "normal") return "badge success";
  if (tone === "warning") return "badge warning";
  if (tone === "error") return "badge danger";
  return "badge";
}

/** docx 段 48：未完成配对组包的故障数据在 24 小时后弹出 FIFO。 */
export function PairingEvictionPanel() {
  const { token, health, fetchJson, pushToast, can } = useAppSession();
  const authToken = token ?? "";
  const [records, setRecords] = useState<PairingEvictionPage["records"]>([]);
  const [total, setTotal] = useState(0);
  const [offset, setOffset] = useState(0);
  const [ttlSeconds, setTtlSeconds] = useState(86_400);
  const [sweepSeconds, setSweepSeconds] = useState(600);
  const [caliber, setCaliber] = useState("");
  const [state, setState] = useState<"loading" | "real" | "empty" | "error">("loading");
  const [sweeping, setSweeping] = useState(false);
  const [requeuing, setRequeuing] = useState("");
  const canRun = can("analysis.run");

  const load = useCallback(
    async (nextOffset: number) => {
      if (!authToken) return;
      setState("loading");
      const result = await fetchJson<PairingEvictionPage>(
        `/api/v2/packets/pairing-evictions?offset=${nextOffset}&limit=${LIMIT}`,
        authToken,
      );
      if (!result.ok) {
        setState("error");
        return;
      }
      setRecords(result.data.records ?? []);
      setTotal(result.data.total ?? 0);
      setOffset(result.data.offset ?? nextOffset);
      setTtlSeconds(result.data.ttl_seconds ?? 86_400);
      setSweepSeconds(result.data.sweep_interval_seconds ?? 600);
      setCaliber(result.data.caliber ?? "");
      setState(result.data.records?.length ? "real" : "empty");
    },
    [authToken, fetchJson],
  );

  useEffect(() => {
    void load(0);
  }, [load]);

  const sweep = async () => {
    if (!canRun) return;
    setSweeping(true);
    const result = await fetchJson<PairingSweepResult>("/api/v2/packets/pairing-evictions", authToken, {
      method: "POST",
      body: JSON.stringify({}),
    });
    setSweeping(false);
    if (!result.ok) {
      pushToast("danger", result.failure.message || "配对超时清退失败。");
      return;
    }
    pushToast(result.data.evicted > 0 ? "success" : "info", sweepHeadline(result.data));
    void load(0);
  };

  const requeue = async (waveId: string) => {
    if (!canRun) return;
    setRequeuing(waveId);
    const result = await fetchJson<{ wave_id: string }>(
      `/api/v2/packets/pairing-evictions/${encodeURIComponent(waveId)}/requeue`,
      authToken,
      { method: "POST" },
    );
    setRequeuing("");
    if (!result.ok) {
      pushToast("danger", result.failure.message || "重新入队失败。");
      return;
    }
    pushToast("success", `波形 ${waveId} 已放回等待名单，下次组包会再试配对。`);
    void load(offset);
  };

  return (
    <section className="packet-center">
      <h3>配对等待超时（最长等 24 小时，到点自动移出等待名单）</h3>
      <p className="small-label">
        波形入库后，要等同一线路、同一时间窗内的对端波形才能配对组包。一直等不到对端的波形，超过等待时限后由后台服务移出等待名单并留一条记录，
        波形本身仍保留可查。当前等待时限 {ttlLabel(ttlSeconds)}，
        {sweepSeconds > 0
          ? `后台每 ${ttlLabel(sweepSeconds)} 检查一次。`
          : "后台定时检查已关闭，只在手动点「立即检查并清退」时执行。"}
      </p>
      <div className="filters">
        <button
          type="button"
          className="primary"
          disabled={sweeping || !health.online || !canRun}
          onClick={() => void sweep()}
        >
          {sweeping ? "清退中…" : "立即检查并清退"}
        </button>
        <button type="button" disabled={state === "loading"} onClick={() => void load(0)}>
          刷新清退记录
        </button>
        {!canRun ? <p className="small-label">{writePermissionHint("analysis.run")}</p> : null}
      </div>
      <PageState
        region="wave.pairingEvictions"
        state={state}
        reason={state === "empty" ? "no_pairing_evictions" : undefined}
        title={state === "empty" ? "暂无超时未配对波形：等待名单里没有超过等待时限的波形。" : undefined}
      >
        <div className="table-scroll">
          <table aria-label="配对超时清退记录">
            <thead>
              <tr>
                <th>波形</th>
                <th>线路</th>
                <th>装置</th>
                <th>收到时刻</th>
                <th>等待时长</th>
                <th>清退时刻</th>
                <th>状态</th>
                <th>操作</th>
              </tr>
            </thead>
            <tbody>
              {records.map((row) => {
                const label = evictionStateLabel(row);
                return (
                  <tr key={row.wave_id}>
                    <td className="mono" title={row.wave_id}>
                      {row.wave_id.length > 12 ? `${row.wave_id.slice(0, 12)}…` : row.wave_id}
                    </td>
                    <td>{row.line_name || row.line_id || "未分配线路"}</td>
                    <td>{readableDeviceName(row.device_id)}</td>
                    <td className="mono">{formatTimestamp(row.received_at)}</td>
                    <td>{waitedLabel(row.waited_seconds)}</td>
                    <td className="mono">{formatTimestamp(row.evicted_at)}</td>
                    <td>
                      <span
                        className={badgeClass(label.tone)}
                        title={row.requeued_at ? `重新入队：${row.requeued_by ?? "—"}` : row.reason}
                      >
                        {label.text}
                      </span>
                    </td>
                    <td>
                      <button
                        type="button"
                        disabled={!canRun || requeuing !== "" || Boolean(row.requeued_at)}
                        onClick={() => void requeue(row.wave_id)}
                      >
                        {requeuing === row.wave_id ? "入队中…" : "重新入队"}
                      </button>
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
        <div className="pagination">
          <span className="small-label">
            共 {total} 条清退记录，第 {Math.floor(offset / LIMIT) + 1} /{" "}
            {Math.max(1, Math.ceil(total / LIMIT))} 页
          </span>
          <button type="button" disabled={offset <= 0} onClick={() => void load(Math.max(0, offset - LIMIT))}>
            上一页
          </button>
          <button type="button" disabled={offset + LIMIT >= total} onClick={() => void load(offset + LIMIT)}>
            下一页
          </button>
        </div>
        {caliber ? <p className="small-label">{caliber}</p> : null}
      </PageState>
    </section>
  );
}


