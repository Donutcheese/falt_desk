import { useCallback, useEffect, useState } from "react";
import { useAppSession } from "../../state/index.ts";
import { PageState } from "../shared/PageState";
import { formatDistanceKm } from "../shared/format";
import { sessionHasPermission, writePermissionHintPoint } from "../shared/permissionUi.ts";

/** `/api/v2/waves` 列表项里诊断需要的字段（其余字段见后端 WaveMetadata）。 */
type WaveRow = {
  wave_id: string;
  device_id: string;
  clock_text?: string | null;
  sample_rate_hz?: number | null;
  sample_rate_source?: string;
  sample_count?: number;
  integrity?: string;
  gps_valid?: boolean;
};

type EvidenceEndpoint = {
  wave_id?: string;
  device_id?: string;
  arrival_ms?: number;
  head_index?: number;
  offset_ms?: number;
  clock?: string;
  clock_text?: string;
  sample_rate_hz?: number | null;
};

type EvidenceHead = {
  index?: number;
  offset_ms?: number;
  arrival_ms?: number;
};

type Candidate = {
  model: "direct_fault_reflection" | "remote_end_reflection" | string;
  distance_from_a_km: number;
  distance_from_b_km?: number;
};

type DiagnosisResult = {
  job_id: string;
  mode?: "double" | "single";
  status: "succeeded" | "failed";
  record_id?: string | null;
  distance_from_a_km?: number | null;
  distance_from_b_km?: number | null;
  confidence?: number | null;
  candidates?: Candidate[];
  ambiguous?: boolean;
  review_required?: boolean;
  reason?: string | null;
  evidence?: {
    clock?: string;
    second_head_ratio?: number;
    min_separation_ms?: number;
    time_sync?: string;
    delta_ms?: number;
    endpoint_a?: EvidenceEndpoint;
    endpoint_b?: EvidenceEndpoint;
    first_head?: EvidenceHead;
    second_head?: EvidenceHead;
    detector?: string;
    error?: string;
  };
};

/** 契约 `wave_speed_max_km_per_ms`。 */
const WAVE_SPEED_MAX = 299.792_458;

const PAGE_LIMIT = 100;

/** 单端两个候选的中文名：模型名直接来自契约 `LocationCandidate.model`。 */
const CANDIDATE_LABELS: Record<string, string> = {
  direct_fault_reflection: "故障点反射（近端）",
  remote_end_reflection: "对端反射（远端）",
};

function waveLabel(wave: WaveRow): string {
  const device = wave.device_id || "未知装置";
  const clock = wave.clock_text ? ` · ${wave.clock_text}` : " · 无时标";
  const gps = wave.gps_valid ? "GPS" : "无 GPS";
  return `${device}${clock} · ${gps}`;
}

function check(
  mode: "double" | "single",
  form: { a: string; b: string; length: string; speed: string },
): string | null {
  if (!form.a) return "需要选择参与计算的波形。";
  if (mode === "double") {
    if (!form.b) return "需要选择 A、B 两端波形。";
    if (form.a === form.b) return "A、B 端不能是同一份波形。";
  }
  const length = Number(form.length);
  if (!Number.isFinite(length) || length <= 0) return "线路长度需要大于 0 km。";
  const speed = Number(form.speed);
  if (!Number.isFinite(speed) || speed <= 0) return "波速需要大于 0 km/ms。";
  if (speed > WAVE_SPEED_MAX) return `波速不能超过 ${WAVE_SPEED_MAX} km/ms。`;
  return null;
}

/**
 * docx 817 §3.3 / §4.3：用已入库波形执行定位诊断。
 *
 * - 双端：两侧波形各取一个波头，按 `d_A = (L + v * (t_B - t_A)) / 2` 得到唯一距离并写故障记录。
 * - 单端：一份波形取两个到达波头，只能给出「故障点反射」与「对端反射」两个候选；
 *   二义性无法用公式消掉，因此只留任务与审计，不写故障记录，交人工复核。
 */
export function DiagnosisPanel() {
  const { token, health, pushToast, fetchJson, can, principal } = useAppSession();
  const permissions = principal?.permissions ?? [];
  const authToken = token ?? "";

  const [waves, setWaves] = useState<WaveRow[]>([]);
  const [wavesState, setWavesState] = useState<"idle" | "loading" | "ok" | "fail">("idle");
  const [mode, setMode] = useState<"double" | "single">("double");
  const [a, setA] = useState("");
  const [b, setB] = useState("");
  const [lineId, setLineId] = useState("");
  const [lineName, setLineName] = useState("");
  const [length, setLength] = useState("");
  const [speed, setSpeed] = useState("");
  const [faultType, setFaultType] = useState("");
  const [busy, setBusy] = useState(false);
  const [result, setResult] = useState<DiagnosisResult | null>(null);
  const [confirming, setConfirming] = useState<string | null>(null);
  const [confirmNote, setConfirmNote] = useState("");
  const [confirmedRecord, setConfirmedRecord] = useState<string | null>(null);

  const canRun = sessionHasPermission(permissions, can, "analysis.run");
  const canReview = sessionHasPermission(permissions, can, "faults.review");

  const loadWaves = useCallback(async () => {
    if (!authToken || !health.online) {
      setWaves([]);
      setWavesState("idle");
      return;
    }
    setWavesState("loading");
    const got = await fetchJson<{ records?: WaveRow[]; total?: number }>(
      `/api/v2/waves?limit=${PAGE_LIMIT}`,
      authToken,
    );
    if (got.ok) {
      setWaves(got.data.records ?? []);
      setWavesState("ok");
    } else {
      setWaves([]);
      setWavesState("fail");
    }
  }, [authToken, health.online, fetchJson]);

  useEffect(() => {
    void loadWaves();
  }, [loadWaves]);

  const blocked = check(mode, { a, b, length, speed });
  const submitDisabled = busy || !health.online || !canRun || blocked != null;
  const permissionHint = !canRun ? writePermissionHintPoint("analysis.run") : null;
  const resultMode = result?.mode ?? mode;

  async function submit(event: React.FormEvent) {
    event.preventDefault();
    const reason = check(mode, { a, b, length, speed });
    if (reason) {
      pushToast("danger", reason);
      return;
    }
    setBusy(true);
    const payload: Record<string, unknown> = {
      mode,
      line_id: lineId.trim() || "未指定线路",
      line_name: lineName.trim() || lineId.trim() || undefined,
      line_length_km: Number(length),
      wave_speed_km_per_ms: Number(speed),
      endpoint_a_wave: a,
      fault_type: faultType.trim() || undefined,
    };
    if (mode === "double") payload.endpoint_b_wave = b;
    const created = await fetchJson<DiagnosisResult>("/api/v2/diagnosis/jobs", authToken, {
      method: "POST",
      body: JSON.stringify(payload),
    });
    setBusy(false);
    if (!created.ok) {
      pushToast("danger", created.failure.message);
      return;
    }
    setResult(created.data);
    if (created.data.status !== "succeeded") {
      pushToast("danger", `诊断未完成：${created.data.reason ?? "未知原因"}`);
      return;
    }
    if ((created.data.mode ?? mode) === "single") {
      const candidates = created.data.candidates ?? [];
      const summary = candidates
        .map((candidate) => formatDistanceKm(candidate.distance_from_a_km))
        .join(" / ");
      pushToast("success", `单端诊断完成：两个候选 ${summary} km，待复核`);
    } else {
      pushToast("success", `诊断完成：距 A 端 ${formatDistanceKm(created.data.distance_from_a_km ?? null)}`);
    }
  }

  /** 单端候选复核：人工选定模型后写一条 confirmed 故障记录。 */
  async function confirmCandidate(candidate: string) {
    if (!result) return;
    setConfirming(candidate);
    const created = await fetchJson<{ record_id: string; distance_from_a_km: number }>(
      `/api/v2/diagnosis/jobs/${encodeURIComponent(result.job_id)}/confirm`,
      authToken,
      {
        method: "POST",
        body: JSON.stringify({
          candidate,
          note: confirmNote.trim() || undefined,
        }),
      },
    );
    setConfirming(null);
    if (!created.ok) {
      pushToast("danger", created.failure.message);
      return;
    }
    setConfirmedRecord(created.data.record_id);
    pushToast(
      "success",
      `已确认为故障记录 ${created.data.record_id}：距 A 端 ${formatDistanceKm(created.data.distance_from_a_km)}，请到人工复核完成后续处置`,
    );
  }

  const selected = (id: string) => waves.find((wave) => wave.wave_id === id);
  const evidenceA = result?.evidence?.endpoint_a;
  const evidenceB = result?.evidence?.endpoint_b;
  const firstHead = result?.evidence?.first_head;
  const secondHead = result?.evidence?.second_head;

  return (
    <>
      <form className="filters" onSubmit={(event) => void submit(event)}>
        <label>
          诊断模式
          <select
            value={mode}
            onChange={(event) => {
              const next = event.target.value === "single" ? "single" : "double";
              setMode(next);
              setResult(null);
              setConfirmedRecord(null);
            }}
          >
            <option value="double">双端（两侧波形）</option>
            <option value="single">单端（一份波形两个波头）</option>
          </select>
        </label>
        <label>
          {mode === "single" ? "诊断波形（测量端）" : "A 端波形"}
          <select value={a} required onChange={(event) => setA(event.target.value)}>
            <option value="">（选择已入库波形）</option>
            {waves.map((wave) => (
              <option key={wave.wave_id} value={wave.wave_id}>
                {waveLabel(wave)}
              </option>
            ))}
          </select>
        </label>
        {mode === "double" ? (
          <label>
            B 端波形
            <select value={b} required onChange={(event) => setB(event.target.value)}>
              <option value="">（选择已入库波形）</option>
              {waves.map((wave) => (
                <option key={wave.wave_id} value={wave.wave_id}>
                  {waveLabel(wave)}
                </option>
              ))}
            </select>
          </label>
        ) : null}
        <label>
          线路
          <input
            value={lineId}
            placeholder="线路编号（例如 line-1）"
            onChange={(event) => setLineId(event.target.value)}
          />
        </label>
        <label>
          线路名称
          <input
            value={lineName}
            placeholder="展示名，可留空"
            onChange={(event) => setLineName(event.target.value)}
          />
        </label>
        <label>
          线路长度 km
          <input value={length} required onChange={(event) => setLength(event.target.value)} />
        </label>
        <label>
          波速 km/ms
          <input value={speed} required onChange={(event) => setSpeed(event.target.value)} />
        </label>
        <label>
          故障类型
          <input
            value={faultType}
            placeholder="例如 单相接地；留空由复核判定"
            onChange={(event) => setFaultType(event.target.value)}
          />
        </label>
        <label>
          复核备注
          <input
            value={confirmNote}
            placeholder="确认候选时一并记入复核备注，可留空"
            onChange={(event) => setConfirmNote(event.target.value)}
          />
        </label>
        <button className="primary" type="submit" disabled={submitDisabled}>
          {busy ? "诊断中…" : mode === "single" ? "执行单端诊断" : "执行双端诊断"}
        </button>
        <p className="small-label long-zh">
          {mode === "single"
            ? "单端用同一份波形里的首个波头与后续到达波头测距；一份录波无法区分故障点反射与对端反射，结果保留两个候选并交人工复核，不直接写入故障记录。"
            : "波头到达时刻由平台按采样点与 GPS 时标自动算出，不用手填。只有一侧有 GPS 时标时仍会计算，但结果会标为「未同步」并降低置信度；算出超过线路长度的结果直接判为不成立，不会硬压回范围内。参数或数据有问题时，任务会记为失败并留下处置记录。"}
          {blocked ? ` · ${blocked}` : null}
          {permissionHint ? ` · ${permissionHint}` : null}
          {wavesState === "fail" ? " · 波形列表读不到：请确认服务是否在线、账号是否已登录。" : null}
          {wavesState === "ok" && waves.length === 0 ? " · 本库暂无已入库波形，先等待采集入库。" : null}
        </p>
      </form>

      <PageState
        region="result.diagnosis"
        state={result ? (result.status === "failed" ? "failed" : "real") : "empty"}
        reason={result?.status === "failed" ? "job_failed" : result ? undefined : "no_selection"}
      >
        {result ? (
          <table aria-label={resultMode === "single" ? "单端诊断结果" : "双端诊断结果"}>
            <tbody>
              <tr>
                <th>任务</th>
                <td className="mono">{result.job_id}</td>
              </tr>
              <tr>
                <th>模式</th>
                <td>{resultMode === "single" ? "单端（两个候选）" : "双端"}</td>
              </tr>
              <tr>
                <th>状态</th>
                <td>{result.status === "succeeded" ? "成功" : "未完成"}</td>
              </tr>
              {result.reason ? (
                <tr>
                  <th>原因</th>
                  <td className="long-zh">{result.reason}</td>
                </tr>
              ) : null}
              {resultMode === "single" ? (
                (result.candidates ?? []).map((candidate) => (
                  <tr key={candidate.model}>
                    <th>{CANDIDATE_LABELS[candidate.model] ?? candidate.model}</th>
                    <td className="mono">{formatDistanceKm(candidate.distance_from_a_km)}</td>
                    <td>
                      {confirmedRecord ? (
                        <span className="small-label">已确认 {confirmedRecord}</span>
                      ) : (
                        <button
                          type="button"
                          disabled={
                            confirming != null ||
                            result.status !== "succeeded" ||
                            !canReview
                          }
                          onClick={() => void confirmCandidate(candidate.model)}
                        >
                          {confirming === candidate.model ? "确认中…" : "确认此候选"}
                        </button>
                      )}
                    </td>
                  </tr>
                ))
              ) : (
                <>
                  <tr>
                    <th>距 A 端 km</th>
                    <td className="mono">{formatDistanceKm(result.distance_from_a_km ?? null)}</td>
                  </tr>
                  <tr>
                    <th>距 B 端 km</th>
                    <td className="mono">{formatDistanceKm(result.distance_from_b_km ?? null)}</td>
                  </tr>
                </>
              )}
              <tr>
                <th>置信度</th>
                <td className="mono">{result.confidence == null ? "—" : result.confidence.toFixed(2)}</td>
              </tr>
              {resultMode === "single" ? (
                <>
                  <tr>
                    <th>首波头</th>
                    <td className="mono">
                      第 {firstHead?.index ?? evidenceA?.head_index ?? "—"} 点 ·{" "}
                      {(firstHead?.offset_ms ?? evidenceA?.offset_ms)?.toFixed(3) ?? "—"} ms ·{" "}
                      {(result.evidence?.clock ?? evidenceA?.clock) === "gps" ? "GPS 时标" : "接收时间"}
                    </td>
                  </tr>
                  <tr>
                    <th>第二个到达波</th>
                    <td className="mono">
                      第 {secondHead?.index ?? "—"} 点 · {secondHead?.offset_ms?.toFixed(3) ?? "—"} ms
                    </td>
                  </tr>
                  <tr>
                    <th>检波门限</th>
                    <td className="long-zh">
                      相对能量门限{" "}
                      {(result.evidence?.second_head_ratio ?? 0.1).toFixed(2)} · 最小间隔{" "}
                      {(result.evidence?.min_separation_ms ?? 0.5).toFixed(2)} ms
                    </td>
                  </tr>
                  <tr>
                    <th>复核提示</th>
                    <td className="long-zh">
                      两个候选都可能成立：选一个点「确认此候选」，平台会按它生成一条待复核的故障记录；确认之前，这次诊断不写故障记录。
                      {!canReview ? " 当前账号不能复核，只能查看。" : null}
                    </td>
                  </tr>
                </>
              ) : (
                <>
                  <tr>
                    <th>时间同步</th>
                    <td>
                      {result.evidence?.time_sync === "synchronized"
                        ? "两侧 GPS 同步"
                        : result.evidence?.time_sync === "unsynchronized"
                          ? "未同步（缺少一侧 GPS）"
                          : "—"}
                    </td>
                  </tr>
                  <tr>
                    <th>A 端波头</th>
                    <td className="mono">
                      第 {evidenceA?.head_index ?? "—"} 点 · {evidenceA?.offset_ms?.toFixed(3) ?? "—"} ms ·{" "}
                      {evidenceA?.clock === "gps" ? "GPS 时标" : "接收时间"}
                    </td>
                  </tr>
                  <tr>
                    <th>B 端波头</th>
                    <td className="mono">
                      第 {evidenceB?.head_index ?? "—"} 点 · {evidenceB?.offset_ms?.toFixed(3) ?? "—"} ms ·{" "}
                      {evidenceB?.clock === "gps" ? "GPS 时标" : "接收时间"}
                    </td>
                  </tr>
                </>
              )}
              <tr>
                <th>Δ 到达 ms</th>
                <td className="mono">{result.evidence?.delta_ms?.toFixed(3) ?? "—"}</td>
              </tr>
              {result.record_id ? (
                <tr>
                  <th>故障记录</th>
                  <td className="mono">{result.record_id}（已生成待复核记录）</td>
                </tr>
              ) : null}
            </tbody>
          </table>
        ) : null}
      </PageState>

      {selected(a) || selected(b) ? (
        <section>
          <h2>所选波形</h2>
          <div className="table-scroll">
            <table aria-label="所选波形信息">
              <thead>
                <tr>
                  <th>线路端</th>
                  <th>装置</th>
                  <th>时标</th>
                  <th>采样率 Hz</th>
                  <th>样点</th>
                  <th>完整性</th>
                </tr>
              </thead>
              <tbody>
                {([
                  { endpoint: mode === "single" ? "测量端" : "A", wave: selected(a) },
                  { endpoint: "B", wave: mode === "single" ? undefined : selected(b) },
                ] as { endpoint: string; wave?: WaveRow }[]).map(({ endpoint, wave }) =>
                  wave ? (
                    <tr key={endpoint}>
                      <td>{endpoint}</td>
                      <td>{wave.device_id}</td>
                      <td className="mono">{wave.clock_text ?? "—"}</td>
                      <td className="mono">{wave.sample_rate_hz ?? "—"}</td>
                      <td className="mono">{wave.sample_count ?? "—"}</td>
                      <td>{wave.integrity ?? "—"}</td>
                    </tr>
                  ) : null,
                )}
              </tbody>
            </table>
          </div>
        </section>
      ) : null}
    </>
  );
}
