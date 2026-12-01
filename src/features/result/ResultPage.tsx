import { useCallback, useEffect, useState } from "react";
import { BatchPanel } from "./BatchPanel";
import { DiagnosisPanel } from "./DiagnosisPanel";
import { doubleEndJobBody } from "../../locationRequest";
import { useFormDraftJson, useSessionActiveTab } from "../shell/pageSessionHelpers.ts";
import { usePageSessionSlice } from "../shell/usePageSessionSlice.ts";
import { PageState } from "../shared/PageState";
import { readableDeviceName } from "../shared/displayNames.ts";
import { formatDistanceKm } from "../shared/format";
import { useAppSession } from "../../state/index.ts";
import { parseBranchRecords, type BranchOption } from "./branchOptions.ts";
import {
  waveSpeedBlockReason,
  waveSpeedSourceLabel,
  type WaveSpeedSource,
} from "./waveSpeedUi.ts";
import {
  LOCATION_WRITE_READONLY_HINT,
  sessionHasPermission,
  writePermissionHintPoint,
} from "../shared/permissionUi.ts";

type Tab = "location" | "diagnosis" | "batch";

type LocationInputsDraft = {
  branchId: string;
  length: string;
  speed: string;
  speedSource: WaveSpeedSource;
  tA: string;
  tB: string;
  t1: string;
  t2: string;
};

const LOCATION_INPUTS_FALLBACK: LocationInputsDraft = {
  branchId: "",
  length: "",
  speed: "",
  speedSource: "empty",
  tA: "",
  tB: "",
  t1: "",
  t2: "",
};

const JOB_STATUS_TEXT: Record<string, string> = { queued: "排队中", running: "执行中", succeeded: "成功", failed: "失败", cancelled: "已取消", accepted: "已受理" };

type JobHistoryEntry = {
  job_id: string;
  kind: string;
  status: string;
  created_at: string;
};

type JobDetail = {
  job_id: string;
  kind: string;
  status: string;
  request?: Record<string, unknown>;
  result?: Record<string, unknown> | null;
};

function mergeLocationDraft(raw: Partial<LocationInputsDraft> | undefined): LocationInputsDraft {
  const merged = { ...LOCATION_INPUTS_FALLBACK, ...raw };
  const source = merged.speedSource;
  merged.speedSource =
    source === "branch" || source === "manual" || source === "empty" ? source : "empty";
  return merged;
}

function branchPrefill(branch: BranchOption): Pick<LocationInputsDraft, "length" | "speed" | "speedSource"> {
  const length =
    branch.length_km != null && Number.isFinite(branch.length_km) ? String(branch.length_km) : "";
  if (branch.wave_speed_km_per_ms != null) {
    return {
      length,
      speed: String(branch.wave_speed_km_per_ms),
      speedSource: "branch",
    };
  }
  return {
    length,
    speed: "",
    speedSource: "empty",
  };
}

export function ResultPage() {
  const { token, health, pushToast, fetchJson, can, principal } = useAppSession();
  const permissions = principal?.permissions ?? [];
  const authToken = token ?? "";
  const [tabRaw, setTabRaw] = useSessionActiveTab("result", "location");
  const tab = (tabRaw === "diagnosis" || tabRaw === "batch" ? tabRaw : "location") as Tab;
  const setTab = (next: Tab) => setTabRaw(next);
  // 首页「双端测距 / 单端测距」快捷入口会写入一次性 focus 标记：落页后高亮对应表单并滚动到视野内。
  const [resultSlice, patchResultSession] = usePageSessionSlice("result");
  const focusRaw = resultSlice.filters?.focus;
  const focusMethod = focusRaw === "double" || focusRaw === "single" ? focusRaw : "";
  const [flashMethod, setFlashMethod] = useState<"double" | "single" | "">("");
  useEffect(() => {
    if (!focusMethod) return;
    setFlashMethod(focusMethod);
    const node = document.getElementById(`result-${focusMethod}`);
    node?.scrollIntoView?.({ behavior: "smooth", block: "center" });
    // 一次性意图：消费后清空，避免再次进页时重复高亮。
    patchResultSession({ filters: { focus: "" } });
  }, [focusMethod, patchResultSession]);
  useEffect(() => {
    if (!flashMethod) return;
    const timer = window.setTimeout(() => setFlashMethod(""), 1800);
    return () => window.clearTimeout(timer);
  }, [flashMethod]);
  const [inputsRaw, setInputsRaw] = useFormDraftJson("result", "locationInputs", LOCATION_INPUTS_FALLBACK);
  const inputs = mergeLocationDraft(inputsRaw as Partial<LocationInputsDraft>);
  const setInputs = (next: LocationInputsDraft) => setInputsRaw(next);

  const length = String(inputs.length);
  const speed = String(inputs.speed);
  const tA = String(inputs.tA);
  const tB = String(inputs.tB);
  const t1 = String(inputs.t1);
  const t2 = String(inputs.t2);
  const branchId = String(inputs.branchId);
  const speedSource = inputs.speedSource;

  const patchInput = (key: keyof LocationInputsDraft, value: string) =>
    setInputs({ ...inputs, [key]: value });

  const patchSpeed = (value: string) => {
    const trimmed = value.trim();
    let nextSource: WaveSpeedSource = "manual";
    if (!trimmed) nextSource = "empty";
    else if (branchId) {
      const branch = branches.find((b) => b.branch_id === branchId);
      if (branch?.wave_speed_km_per_ms != null && String(branch.wave_speed_km_per_ms) === trimmed) {
        nextSource = "branch";
      }
    }
    setInputs({ ...inputs, speed: value, speedSource: nextSource });
  };

  const [branches, setBranches] = useState<BranchOption[]>([]);
  const [branchesState, setBranchesState] = useState<"idle" | "loading" | "ok" | "fail">("idle");

  const [jobDetail, setJobDetail] = useState<JobDetail | null>(null);
  /** 本会话内存任务列表；刷新页面清空。持久历史由 linker state + 后端 list 接口提供。 */
  const [sessionJobs, setSessionJobs] = useState<JobHistoryEntry[]>([]);
  const [busy, setBusy] = useState(false);

  const loadBranches = useCallback(async () => {
    if (!authToken || !health.online) {
      setBranches([]);
      setBranchesState("idle");
      return;
    }
    setBranchesState("loading");
    const result = await fetchJson<{ records: Record<string, unknown>[] }>(
      "/api/v1/parameters/branches",
      authToken,
    );
    if (result.ok) {
      setBranches(parseBranchRecords(result.data.records ?? []));
      setBranchesState("ok");
    } else {
      setBranches([]);
      setBranchesState("fail");
    }
  }, [authToken, health.online, fetchJson]);

  useEffect(() => {
    void loadBranches();
  }, [loadBranches]);

  const handleBranchSelect = (nextBranchId: string) => {
    if (nextBranchId === branchId) return;
    const branch = branches.find((b) => b.branch_id === nextBranchId);
    const manualLocked = speedSource === "manual" && speed.trim() !== "";
    if (manualLocked && branch) {
      const prefill = branchPrefill(branch);
      const wouldChangeSpeed = prefill.speed !== speed.trim();
      const wouldChangeLength = prefill.length !== length.trim();
      if (wouldChangeSpeed || wouldChangeLength) {
        const ok = window.confirm(
          "当前波速为人工填写。切换支路将按新支路配置覆盖线路长度与波速，是否继续？",
        );
        if (!ok) return;
      }
    } else if (manualLocked && !nextBranchId) {
      const ok = window.confirm("取消支路选择将保留当前人工填写的波速；线路长度不会自动还原。是否继续？");
      if (!ok) return;
    }
    if (!nextBranchId) {
      setInputs({ ...inputs, branchId: "" });
      return;
    }
    if (!branch) {
      setInputs({ ...inputs, branchId: nextBranchId });
      return;
    }
    const prefill = branchPrefill(branch);
    setInputs({
      ...inputs,
      branchId: nextBranchId,
      length: prefill.length,
      speed: prefill.speed,
      speedSource: prefill.speedSource,
    });
  };

  const speedReason = waveSpeedBlockReason(speed);
  const lengthMissing = length.trim() === "";
  const canLocationWrite = sessionHasPermission(permissions, can, "location.write");
  const locationSubmitDisabled =
    busy || !health.online || speedReason != null || lengthMissing || !canLocationWrite;
  const lengthRequiredHint = lengthMissing ? "需要填写线路长度 km（可从支路配置预填）。" : null;
  const locationWriteHint = !canLocationWrite ? writePermissionHintPoint("location.write") : null;

  const appendSessionJob = useCallback((entry: JobHistoryEntry) => {
    setSessionJobs((prev) => [entry, ...prev.filter((item) => item.job_id !== entry.job_id)].slice(0, 50));
  }, []);

  async function loadJob(id: string) {
    const got = await fetchJson<JobDetail>(`/api/v2/jobs/${encodeURIComponent(id)}`, authToken);
    if (got.ok) {
      setJobDetail(got.data);
      setSessionJobs((prev) =>
        prev.map((row) => (row.job_id === id ? { ...row, status: got.data.status } : row)),
      );
    } else pushToast("danger", got.failure.message);
  }

  async function submitDouble(event: React.FormEvent) {
    event.preventDefault();
    const job = doubleEndJobBody(length, speed, tA, tB);
    if (!job.ok) {
      pushToast("danger", job.error);
      return;
    }
    setBusy(true);
    const created = await fetchJson<{ job_id: string; status: string; result: Record<string, unknown> }>(
      "/api/v2/location/jobs",
      authToken,
      { method: "POST", body: JSON.stringify(job.body) },
    );
    setBusy(false);
    if (!created.ok) {
      pushToast("danger", created.failure.message);
      return;
    }
    appendSessionJob({
      job_id: created.data.job_id,
      kind: "location",
      status: created.data.status,
      created_at: new Date().toISOString(),
    });
    await loadJob(created.data.job_id);
  }

  async function submitSingle(event: React.FormEvent) {
    event.preventDefault();
    if (length.trim() === "") {
      pushToast("danger", "需要线路长度 km。");
      return;
    }
    const blocked = waveSpeedBlockReason(speed);
    if (blocked) {
      pushToast("danger", blocked);
      return;
    }
    if (t1.trim() === "" || t2.trim() === "") {
      pushToast("danger", "单端测距需要填写 t1 与 t2（空值不能当作 0 ms）。");
      return;
    }
    setBusy(true);
    const created = await fetchJson<{ job_id: string; status: string; result: Record<string, unknown> }>(
      "/api/v2/location/jobs",
      authToken,
      {
        method: "POST",
        body: JSON.stringify({
          mode: "single",
          line_length_km: Number(length),
          wave_speed_km_per_ms: Number(speed),
          t1_ms: Number(t1),
          t2_ms: Number(t2),
        }),
      },
    );
    setBusy(false);
    if (!created.ok) {
      pushToast("danger", created.failure.message);
      return;
    }
    appendSessionJob({
      job_id: created.data.job_id,
      kind: "location",
      status: created.data.status,
      created_at: new Date().toISOString(),
    });
    await loadJob(created.data.job_id);
  }

  const branchHint =
    branchesState === "fail"
      ? "支路配置读不到：请人工填写线路长度与波速。"
      : branchesState === "loading"
        ? "正在加载支路配置…"
        : branches.length === 0 && branchesState === "ok"
          ? "暂无支路记录；波速须人工填写。"
          : null;

  return (
    <div>
      <div className="page-tabs">
        <button type="button" className={tab === "location" ? "selected" : ""} onClick={() => setTab("location")}>
          测距任务
        </button>
        <button type="button" className={tab === "diagnosis" ? "selected" : ""} onClick={() => setTab("diagnosis")}>
          诊断 / 自诊断
        </button>
        <button type="button" className={tab === "batch" ? "selected" : ""} onClick={() => setTab("batch")}>
          批次计算
        </button>
      </div>

      {tab === "location" ? (
        <>
          <div className="result-methods">
          <section
            id="result-double"
            className={`result-method${flashMethod === "double" ? " is-focus" : ""}`}
            aria-label="双端测距"
          >
            <header className="result-method-head">
              <h2>双端测距</h2>
              <p>两端装置同时录波，用 A、B 端到达时刻推算故障位置。</p>
            </header>
          <form className="filters" onSubmit={(e) => void submitDouble(e)}>
            <label>
              线路支路
              <select value={branchId} onChange={(e) => handleBranchSelect(e.target.value)}>
                <option value="">手动填写线路长度与波速</option>
                {branches.map((b) => (
                  <option key={b.branch_id} value={b.branch_id}>
                    {b.label}
                    {b.wave_speed_km_per_ms != null ? ` · 波速 ${b.wave_speed_km_per_ms} km/ms` : " · 未配波速"}
                  </option>
                ))}
              </select>
            </label>
            {branchHint ? <p className="small-label long-zh">{branchHint}</p> : null}
            <label>
              线路长度（km）
              <input value={length} required onChange={(e) => patchInput("length", e.target.value)} />
            </label>
            <label>
              波速（km/ms）
              <input value={speed} required onChange={(e) => patchSpeed(e.target.value)} aria-describedby="wave-speed-source" />
            </label>
            <p id="wave-speed-source" className="small-label">
              {[
                `波速来源：${waveSpeedSourceLabel(speedSource)}`,
                lengthRequiredHint,
                speedReason ? `提交已禁用：${speedReason}` : null,
                // 无写权限时只留一条完整说明，避免「当前账号没有…」与「只读：当前账号没有…」重复两遍。
                canLocationWrite ? locationWriteHint : LOCATION_WRITE_READONLY_HINT,
              ]
                .filter((part): part is string => Boolean(part && part.trim()))
                .filter((part, index, all) => all.indexOf(part) === index)
                .join(' · ')}
            </p>
            <label>
              A 端到达（ms）
              <input value={tA} onChange={(e) => patchInput("tA", e.target.value)} />
            </label>
            <label>
              B 端到达（ms）
              <input value={tB} onChange={(e) => patchInput("tB", e.target.value)} />
            </label>
            <button className="primary" type="submit" disabled={locationSubmitDisabled} title={speedReason ?? undefined}>
              开始双端测距
            </button>
          </form>
          </section>
          <section
            id="result-single"
            className={`result-method${flashMethod === "single" ? " is-focus" : ""}`}
            aria-label="单端测距"
          >
            <header className="result-method-head">
              <h2>单端测距</h2>
              <p>只有一台装置录波时，用故障点与对端反射波反推距离。</p>
            </header>
          <form className="filters" onSubmit={(e) => void submitSingle(e)}>
            <label>
              故障点反射（ms）
              <input value={t1} onChange={(e) => patchInput("t1", e.target.value)} />
            </label>
            <label>
              对端反射（ms）
              <input value={t2} onChange={(e) => patchInput("t2", e.target.value)} />
            </label>
            <button type="submit" disabled={locationSubmitDisabled} title={speedReason ?? undefined}>
              开始单端测距
            </button>
          </form>
          </section>
          </div>
          <PageState
            region="fault.detail"
            state={jobDetail ? (jobDetail.status === "failed" ? "failed" : "real") : "empty"}
            reason={jobDetail?.status === "failed" ? "job_failed" : !jobDetail ? "no_selection" : undefined}
          >
            {jobDetail ? <LocationResultTable job={jobDetail} waveSpeed={speed} lineLength={length} /> : null}
          </PageState>
          <section>
            <h2>本次任务</h2>
            <p className="small-label">只列本次打开页面后创建的任务，刷新即清空。</p>
            <div className="table-scroll">
              <table aria-label="测距任务历史">
                <thead>
                  <tr>
                    <th>任务</th>
                    <th>状态</th>
                    <th>操作</th>
                  </tr>
                </thead>
                <tbody>
                  {sessionJobs.map((row, index) => (
                    <tr key={row.job_id}>
                      <td title={row.job_id}>第 {index + 1} 次</td>
                      <td>{JOB_STATUS_TEXT[row.status] ?? row.status}</td>
                      <td>
                        <button type="button" onClick={() => void loadJob(row.job_id)}>
                          查看结果
                        </button>
                      </td>
                    </tr>
                  ))}
                  {sessionJobs.length === 0 ? (
                    <tr>
                      <td colSpan={3}>本次还没有测距任务。</td>
                    </tr>
                  ) : null}
                </tbody>
              </table>
            </div>
          </section>
        </>
      ) : null}

      {tab === "diagnosis" ? <DiagnosisPanel /> : null}

      {tab === "batch" ? <BatchPanel /> : null}
    </div>
  );
}

function LocationResultTable({
  job,
  waveSpeed,
  lineLength,
}: {
  job: JobDetail;
  waveSpeed: string;
  lineLength: string;
}) {
  const result = job.result ?? {};
  const request = job.request ?? {};
  if (result.error) {
    return <p className="badge danger">{String(result.error)}</p>;
  }
  return (
    <table>
      <tbody>
        <tr>
          <th>状态</th>
          <td>{JOB_STATUS_TEXT[job.status] ?? job.status}</td>
        </tr>
        <tr>
          <th>模式</th>
          <td>{request.mode === "double" ? "双端" : request.mode === "single" ? "单端" : "—"}</td>
        </tr>
        <tr>
          <th>线路长度（km）</th>
          <td className="mono">{String(request.line_length_km ?? lineLength)}</td>
        </tr>
        <tr>
          <th>波速（km/ms）</th>
          <td className="mono">{String(request.wave_speed_km_per_ms ?? waveSpeed)}</td>
        </tr>
        <tr>
          <th>线路两端</th>
          <td>
            {request.endpoint_a != null ? readableDeviceName(String(request.endpoint_a)) : "—"} /{" "}
            {request.endpoint_b != null ? readableDeviceName(String(request.endpoint_b)) : "—"}
          </td>
        </tr>
        <tr>
          <th>距 A 端（km）</th>
          <td className="mono">{formatDistanceKm(Number(result.distance_from_a_km))}</td>
        </tr>
        <tr>
          <th>距 B 端（km）</th>
          <td className="mono">{formatDistanceKm(Number(result.distance_from_b_km))}</td>
        </tr>
        <tr>
          <th>单端 · 故障点反射（km）</th>
          <td className="mono">{formatDistanceKm(Number(result.direct_km))}</td>
        </tr>
        <tr>
          <th>单端 · 对端反射（km）</th>
          <td className="mono">{formatDistanceKm(Number(result.remote_km))}</td>
        </tr>
      </tbody>
    </table>
  );
}
