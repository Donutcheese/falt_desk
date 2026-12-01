import { useCallback, useEffect, useState } from "react";
import { useAppSession } from "../../state/index.ts";
import { PageState } from "../shared/PageState";
import { writePermissionHint } from "../shared/permissionUi.ts";

type PacketStatus = "packed" | "diagnosed" | "diagnosis_failed";

type WavePacket = {
  packet_id: string;
  line_id: string | null;
  line_name: string | null;
  window_start: string;
  window_end: string;
  window_ms: number;
  device_count: number;
  wave_count: number;
  wave_ids: string[];
  status: PacketStatus;
  job_id: string | null;
  created_at: string;
  updated_at: string;
};

type PacketPage = {
  records: WavePacket[];
  total: number;
  offset: number;
  limit: number;
};

type BuildResult = {
  window_ms: number;
  packed_waves: number;
  scanned_waves: number;
  packets: WavePacket[];
};

type DiagnoseResult = {
  packet_id: string;
  status: PacketStatus;
  job_id: string | null;
  distance_from_a_km: number | null;
  confidence: number | null;
  reason: string | null;
  diagnosis_status: string;
};

type BatchResult = { requested: number; diagnosed: number; failed: number };

const STATUS_LABELS: Record<PacketStatus, string> = {
  packed: "已组包",
  diagnosed: "已复盘",
  diagnosis_failed: "复盘失败",
};

function formatTime(value: string): string {
  if (!value) return "—";
  const parsed = new Date(value);
  if (Number.isNaN(parsed.getTime())) return value;
  return parsed.toISOString().slice(0, 19).replace("T", " ");
}

/** docx §4.3 自动组包：按「线路 × 时间窗」聚合离散波形，并支持批量复盘计算。 */
export function PacketCenter({ onDiagnosed }: { onDiagnosed?: () => void }) {
  const { token, health, fetchJson, pushToast, can } = useAppSession();
  const authToken = token ?? "";
  const [windowMs, setWindowMs] = useState("60000");
  const [lineId, setLineId] = useState("");
  const [lineLengthKm, setLineLengthKm] = useState("100");
  const [waveSpeed, setWaveSpeed] = useState("0.298");
  const [packets, setPackets] = useState<WavePacket[]>([]);
  const [total, setTotal] = useState(0);
  const [offset, setOffset] = useState(0);
  const limit = 10;
  const [state, setState] = useState<"loading" | "real" | "empty" | "error">("loading");
  const [building, setBuilding] = useState(false);
  const [diagnosing, setDiagnosing] = useState("");
  const [summary, setSummary] = useState("");
  const canRun = can("analysis.run");

  const loadPackets = useCallback(
    async (nextOffset: number) => {
      if (!authToken) return;
      setState("loading");
      const result = await fetchJson<PacketPage>(
        `/api/v2/packets?offset=${nextOffset}&limit=${limit}`,
        authToken,
      );
      if (!result.ok) {
        setState("error");
        return;
      }
      setPackets(result.data.records ?? []);
      setTotal(result.data.total ?? 0);
      setOffset(result.data.offset ?? nextOffset);
      setState(result.data.records?.length ? "real" : "empty");
    },
    [authToken, fetchJson],
  );

  useEffect(() => {
    void loadPackets(0);
  }, [loadPackets]);

  const readNumbers = (): { length: number; speed: number } | null => {
    const length = Number(lineLengthKm);
    const speed = Number(waveSpeed);
    if (!Number.isFinite(length) || length <= 0) {
      pushToast("danger", "线路长度必须大于 0。");
      return null;
    }
    if (!Number.isFinite(speed) || speed <= 0 || speed > 299.792458) {
      pushToast("danger", "波速需在 (0, 299.792458] km/ms 之间。");
      return null;
    }
    return { length, speed };
  };

  const runBuild = async () => {
    if (!canRun) return;
    const parsedWindow = Number(windowMs);
    if (!Number.isFinite(parsedWindow) || parsedWindow < 1000 || parsedWindow > 86_400_000) {
      pushToast("danger", "组包周期需在 1000–86400000 毫秒之间。");
      return;
    }
    setBuilding(true);
    setSummary("");
    const result = await fetchJson<BuildResult>("/api/v2/packets", authToken, {
      method: "POST",
      body: JSON.stringify({
        window_ms: Math.round(parsedWindow),
        line_id: lineId.trim() || undefined,
      }),
    });
    setBuilding(false);
    if (!result.ok) {
      pushToast("danger", result.failure.message || "自动组包失败。");
      return;
    }
    setSummary(
      `本次扫描 ${result.data.scanned_waves} 条波形，生成 ${result.data.packets.length} 个组包，覆盖 ${result.data.packed_waves} 条波形。`,
    );
    pushToast("success", "自动组包已完成。");
    void loadPackets(0);
  };

  const diagnoseOne = async (packet: WavePacket) => {
    if (!canRun) return;
    const numbers = readNumbers();
    if (!numbers) return;
    setDiagnosing(packet.packet_id);
    const result = await fetchJson<DiagnoseResult>(
      `/api/v2/packets/${encodeURIComponent(packet.packet_id)}/diagnose`,
      authToken,
      {
        method: "POST",
        body: JSON.stringify({
          line_length_km: numbers.length,
          wave_speed_km_per_ms: numbers.speed,
        }),
      },
    );
    setDiagnosing("");
    if (!result.ok) {
      pushToast("danger", result.failure.message || "复盘失败。");
      return;
    }
    if (result.data.status === "diagnosed") {
      const distance = result.data.distance_from_a_km;
      const confidence = result.data.confidence;
      pushToast(
        "success",
        `复盘完成：距 A 端 ${distance != null ? distance.toFixed(3) : "—"} km（置信度 ${
          confidence != null ? confidence.toFixed(2) : "—"
        }）。`,
      );
    } else {
      pushToast("warning", `复盘未通过：${result.data.reason ?? "未知原因"}`);
    }
    void loadPackets(offset);
    onDiagnosed?.();
  };

  const diagnosePage = async () => {
    if (!canRun) return;
    const candidates = packets.filter((packet) => packet.status === "packed");
    const ids = candidates.filter((packet) => packet.wave_count >= 2).map((packet) => packet.packet_id);
    const skipped = candidates.length - ids.length;
    if (ids.length === 0) {
      pushToast(
        "warning",
        skipped > 0
          ? `当前页有 ${skipped} 个组包波形不足 2 条，无法复盘。`
          : "当前页没有待复盘的组包。",
      );
      return;
    }
    const numbers = readNumbers();
    if (!numbers) return;
    setDiagnosing("page");
    const result = await fetchJson<BatchResult>("/api/v2/packets/diagnose", authToken, {
      method: "POST",
      body: JSON.stringify({
        packet_ids: ids,
        line_length_km: numbers.length,
        wave_speed_km_per_ms: numbers.speed,
      }),
    });
    setDiagnosing("");
    if (!result.ok) {
      pushToast("danger", result.failure.message || "批量复盘失败。");
      return;
    }
    pushToast(
      "success",
      `批量复盘完成：提交 ${result.data.requested} 个组包，成功 ${result.data.diagnosed} 个，失败 ${result.data.failed} 个${
        skipped > 0 ? `；另有 ${skipped} 个组包波形不足 2 条未提交` : ""
      }。`,
    );
    void loadPackets(offset);
    onDiagnosed?.();
  };

  return (
    <section className="packet-center">
      <h3>自动组包与批量复盘</h3>
      <details className="operator-help"><summary>操作说明</summary><p className="small-label">
        把同一时间段内、同一条线路的多台装置波形合成一个「组包」，时间窗可自己定；线路按装置配置来，没登记线路的装置归入「未分配线路」。
      </p></details>
      <div className="filters">
        <label>
          组包周期（毫秒）
          <input value={windowMs} onChange={(event) => setWindowMs(event.target.value)} inputMode="numeric" />
        </label>
        <label>
          线路 ID（可空）
          <input value={lineId} onChange={(event) => setLineId(event.target.value)} placeholder="如 line-a" />
        </label>
        <label>
          线路长度 km
          <input
            value={lineLengthKm}
            onChange={(event) => setLineLengthKm(event.target.value)}
            inputMode="decimal"
          />
        </label>
        <label>
          波速 km/ms
          <input value={waveSpeed} onChange={(event) => setWaveSpeed(event.target.value)} inputMode="decimal" />
        </label>
        {!canRun ? <p className="small-label">{writePermissionHint("analysis.run")}</p> : null}
        <button
          type="button"
          className="primary"
          disabled={building || !health.online || !canRun}
          onClick={() => void runBuild()}
        >
          {building ? "组包中…" : "执行自动组包"}
        </button>
        <button type="button" disabled={diagnosing !== "" || !canRun} onClick={() => void diagnosePage()}>
          {diagnosing === "page" ? "复盘进行中…" : "批量复盘本页"}
        </button>
        <button type="button" disabled={state === "loading"} onClick={() => void loadPackets(0)}>
          刷新组包
        </button>
      </div>
      {summary ? <p className="small-label">{summary}</p> : null}
      <PageState
        region="wave.packets"
        state={state}
        reason={state === "empty" ? "no_packets" : undefined}
        title={state === "empty" ? "尚无组包记录：先执行自动组包。" : undefined}
      >
        <div className="table-scroll">
          <table aria-label="自动组包列表">
            <thead>
              <tr>
                <th>时间窗</th>
                <th>线路</th>
                <th>波形数</th>
                <th>装置数</th>
                <th>状态</th>
                <th>任务</th>
                <th>操作</th>
              </tr>
            </thead>
            <tbody>
              {packets.map((packet) => (
                <tr key={packet.packet_id}>
                  <td className="mono">
                    {formatTime(packet.window_start)}
                    <span className="small-label"> · {packet.window_ms} ms</span>
                  </td>
                  <td>{packet.line_name || packet.line_id || "未分配线路"}</td>
                  <td>{packet.wave_count}</td>
                  <td>{packet.device_count}</td>
                  <td>
                    <span
                      className={
                        packet.status === "diagnosed"
                          ? "badge success"
                          : packet.status === "diagnosis_failed"
                            ? "badge warning"
                            : "badge"
                      }
                    >
                      {STATUS_LABELS[packet.status]}
                    </span>
                  </td>
                  <td className="mono small-label">{packet.job_id ? `${packet.job_id.slice(0, 8)}…` : "—"}</td>
                  <td>
                    <button
                      type="button"
                      disabled={!canRun || packet.wave_count < 2 || diagnosing !== ""}
                      onClick={() => void diagnoseOne(packet)}
                    >
                      {diagnosing === packet.packet_id ? "复盘中…" : "复盘"}
                    </button>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
        <div className="pagination">
          <span className="small-label">
            共 {total} 个组包，第 {Math.floor(offset / limit) + 1} / {Math.max(1, Math.ceil(total / limit))} 页
          </span>
          <button type="button" disabled={offset <= 0} onClick={() => void loadPackets(Math.max(0, offset - limit))}>
            上一页
          </button>
          <button type="button" disabled={offset + limit >= total} onClick={() => void loadPackets(offset + limit)}>
            下一页
          </button>
        </div>
      </PageState>
    </section>
  );
}
