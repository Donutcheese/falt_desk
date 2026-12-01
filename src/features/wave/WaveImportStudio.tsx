/**
 * 统一录波导入面板：拖入/选择文件自动识别 `.all` 单文件与 COMTRADE `.cfg`+`.dat`。
 *
 * 语义保持与原有两个面板一致，不改契约字段：
 * - `.all`：`POST /api/v2/waves/imports` → 202 任务 → 轮询 `/api/v2/jobs/{id}`；
 * - COMTRADE：`POST /api/v2/waves/comtrade-imports`，同步返回导入摘要。
 *
 * 后端没起时所有请求都会失败，因此这里做了两条降级：
 * 1. 失败只提示、不白屏；
 * 2. 「演示波形」入口直接合成三相录波，工作台无需后端即可展示。
 */
import { useEffect, useMemo, useRef, useState } from "react";
import {
  COMTRADE_IMPORT_PATH,
  calibrationText,
  importErrorText,
  importSummary,
  qualityText,
  importQuality,
  type ComtradeImportRequest,
  type ComtradeImportResult,
} from "../../api/waveImport.ts";
import {
  WAVE_IMPORT_PATH,
  buildWaveImportRequest,
  cancelWaveImport,
  importResultText,
  isTerminalStatus,
  jobProgressText,
  jobStatusText,
  sha256Hex,
  waveImportErrorText,
  type WaveImportJob,
} from "../../api/waveFileImport.ts";
import { useAppSession } from "../../state/index.ts";
import type { WindowPlot } from "../shared/types";
import { exactWindow } from "./exactWindow.ts";
import {
  STUDIO_FORMAT_TEXT,
  classifyWaveFileName,
  detectStudioFormat,
  resolveStudioFormat,
  studioFormatDescription,
  type StudioFormat,
} from "./waveFormatDetect.ts";
import {
  AUTO_DECIMATE_THRESHOLD,
  demoWaveTrace,
  traceFromInterleaved,
  traceFromPreview,
  type WaveTrace,
} from "./waveTrace.ts";
import { WaveStudioWorkbench } from "./WaveStudioWorkbench.tsx";
import { AllDecodeError, allSummaryText, decodeAll } from "./allDecoder.ts";
import "./wave-studio.css";

type ManualFormat = "auto" | StudioFormat;

const MANUAL_FORMATS: Array<{ value: ManualFormat; label: string }> = [
  { value: "auto", label: "自动" },
  { value: "all", label: ".all" },
  { value: "comtrade", label: "COMTRADE" },
];

const POLL_INTERVAL_MS = 1000;
const POLL_LIMIT = 60;
const WAVE_WINDOW_PREFIX = "/api/v2/waves";
const DEMO_LABEL = "演示波形（合成三相）";

/** 站点导出的 `.dat` 有 ASCII 与二进制两种；判形态只决定填 `dat` 还是 `dat_hex`。 */
function looksTextual(bytes: Uint8Array): boolean {
  if (bytes.length === 0) return true;
  let printable = 0;
  for (const byte of bytes) {
    if (byte === 0) return false;
    if (byte === 9 || byte === 10 || byte === 13 || (byte >= 32 && byte < 127)) printable += 1;
  }
  return printable / bytes.length > 0.95;
}

function toHex(bytes: Uint8Array): string {
  let out = "";
  for (const byte of bytes) out += byte.toString(16).toUpperCase().padStart(2, "0");
  return out;
}

function idempotencyKey(): string {
  try {
    if (typeof crypto !== "undefined" && typeof crypto.randomUUID === "function") return crypto.randomUUID();
  } catch {
    // 非安全上下文没有 randomUUID，退回时间戳 + 随机串。
  }
  return `wave-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`;
}

function detailReason(failure: { code?: string | null; details?: unknown }): string | null {
  const details = failure.details as { reason?: unknown } | undefined;
  return typeof details?.reason === "string" ? details.reason : null;
}

function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

export type WaveImportStudioProps = {
  /** `.all` / COMTRADE 导入成功后的回调，由页面选中波形。 */
  onImported?: (waveId: string) => void;
};

export function WaveImportStudio({ onImported }: WaveImportStudioProps) {
  const { token, fetchJson, pushToast, can } = useAppSession();
  const authToken = token ?? "";
  const canImport = can("waves.import");

  const [files, setFiles] = useState<File[]>([]);
  const [manualFormat, setManualFormat] = useState<ManualFormat>("auto");
  const [dragging, setDragging] = useState(false);
  const [busy, setBusy] = useState(false);
  /** `.all` 本地解码过程中的轻量 loading，与后台上传的 busy 分开，避免按钮文案互相影响。 */
  const [loadingLocal, setLoadingLocal] = useState(false);
  const [job, setJob] = useState<WaveImportJob | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [note, setNote] = useState<string | null>(null);
  const [trace, setTrace] = useState<WaveTrace | null>(null);
  const [comtradeResult, setComtradeResult] = useState<ComtradeImportResult | null>(null);

  const fileInputRef = useRef<HTMLInputElement | null>(null);
  const generationRef = useRef(0);
  const abortRef = useRef<AbortController | null>(null);

  useEffect(
    () => () => {
      generationRef.current += 1;
      abortRef.current?.abort();
    },
    [],
  );

  const detection = useMemo(
    () => detectStudioFormat(files.map((file) => ({ name: file.name, size: file.size }))),
    [files],
  );
  const resolved = resolveStudioFormat(detection, manualFormat);
  const resolvedDescription = studioFormatDescription(resolved.format);
  const detectionTone = detection.conflict || resolved.format === "unknown" ? "warn" : undefined;
  const allReady = detection.all !== null;
  const comtradeReady = detection.cfg !== null && detection.dat !== null;
  const allFile = files.find((file) => /\.(all|vall)$/i.test(file.name)) ?? null;
  const ready = resolved.format === "all" ? allReady : resolved.format === "comtrade" ? comtradeReady : false;
  const canSubmit = canImport && !busy && files.length > 0 && ready;
  const terminal = isTerminalStatus(job?.status);
  const success = job?.status === "succeeded";

  function addFiles(incoming: Iterable<File>) {
    const next = Array.from(incoming).filter((file) => file.size >= 0);
    if (next.length === 0) return;
    setFiles(next);
    setManualFormat("auto");
    setError(null);
    setNote(null);
    setJob(null);
    setComtradeResult(null);
    setTrace(null);
    // `.all` 是单文件离线格式：选中即本地解码出图，不等后端。
    const localAll = next.find((file) => /\.(all|vall)$/i.test(file.name));
    if (localAll) void decodeLocalAll(localAll);
  }

  function clearAll() {
    generationRef.current += 1;
    setFiles([]);
    setManualFormat("auto");
    setError(null);
    setNote(null);
    setJob(null);
    setComtradeResult(null);
    setTrace(null);
  }

  async function writeTraceFromAll(
    waveId: string,
    filename: string,
    result: NonNullable<WaveImportJob["result"]> | null | undefined,
  ) {
    const channelCount = Math.max(1, Math.min(3, result?.channel_ids?.length ?? 3));
    const sampled = Math.max(0, Math.floor(result?.sample_count ?? 0));
    const perPhase = Math.min(sampled, AUTO_DECIMATE_THRESHOLD);
    const total = perPhase * channelCount;
    if (total <= 0) {
      setNote("导入成功，但响应里没有可用的样点数，暂时无法绘图。");
      return;
    }
    const controller = new AbortController();
    abortRef.current = controller;
    try {
      const plot = await exactWindow(
        0,
        total,
        async (left, right): Promise<WindowPlot> => {
          const query = new URLSearchParams({
            start_sample: String(left),
            end_sample_exclusive: String(right),
            max_bins: "8192",
          });
          const response = await fetchJson<WindowPlot>(
            `${WAVE_WINDOW_PREFIX}/${encodeURIComponent(waveId)}/window?${query.toString()}`,
            authToken,
          );
          if (!response.ok) {
            throw new Error(waveImportErrorText(response.failure.code ?? null, response.failure.message));
          }
          return response.data;
        },
        controller.signal,
        undefined,
        total,
      );
      const samples = plot.bins.map((bin) => bin.min);
      const built = traceFromInterleaved({
        samples,
        channelCount,
        sampleRateHz: result?.sample_rate_hz ?? null,
        label: filename,
        maxNativePoints: perPhase,
      });
      setTrace(built);
      setNote(
        `已载入 ${built.total} 点 × ${Object.keys(built.phases).length} 相（第 ${perPhase} 点前交错取样）。`,
      );
    } catch (failure) {
      if (controller.signal.aborted) return;
      setTrace(null);
      setError(
        `导入成功，但从后端读取样点失败：${String(failure)}。可先用「演示波形」验收多视图工作台。`,
      );
    }
  }

  async function pollJob(jobId: string, filename: string) {
    const generation = generationRef.current;
    for (let attempt = 0; attempt < POLL_LIMIT; attempt += 1) {
      await sleep(POLL_INTERVAL_MS);
      if (generationRef.current !== generation) return;
      let response;
      try {
        response = await fetchJson<WaveImportJob>(
          `/api/v2/jobs/${encodeURIComponent(jobId)}`,
          authToken,
        );
      } catch (failure) {
        if (generationRef.current !== generation) return;
        setError(`读取导入进度失败：${String(failure)}`);
        setBusy(false);
        return;
      }
      if (generationRef.current !== generation) return;
      if (!response.ok) {
        setError(waveImportErrorText(response.failure.code ?? null, response.failure.message));
        setBusy(false);
        return;
      }
      setJob(response.data);
      if (!isTerminalStatus(response.data.status)) continue;
      if (response.data.status === "succeeded") {
        await completeAllImport(response.data, filename);
      } else if (response.data.status === "failed") {
        setError(response.data.reason ?? "后端解码失败，请检查 .all 文件是否完整。");
      } else {
        setNote("导入已取消，波形没有入库。");
      }
      setBusy(false);
      return;
    }
    setBusy(false);
    setError("导入等待超时：可能还在排队，请稍后到波形库确认。");
  }

  async function completeAllImport(finished: WaveImportJob, filename: string) {
    const result = finished.result;
    const waveId = result?.wave_id;
    if (!waveId) {
      setError("导入已完成，但没有拿到波形编号，请到波形库确认。");
      return;
    }
    pushToast("success", "波形已导入，正在打开分析。");
    onImported?.(waveId);
    await writeTraceFromAll(waveId, filename, result);
  }

  async function importAll() {
    const file = files.find((candidate) => classifyWaveFileName(candidate.name) === "all");
    if (!file) {
      setError("没有找到 .all 文件：拖入单个 .all 录波即可。");
      return;
    }
    if (!canImport) {
      setError("当前账号没有「导入录波」权限，登录后重试；也可以先用「演示波形」验收工作台。");
      return;
    }
    generationRef.current += 1;
    setBusy(true);
    setError(null);
    setNote(null);
    setJob(null);
    setComtradeResult(null);
    setTrace(null);
    try {
      const bytes = new Uint8Array(await file.arrayBuffer());
      const sha256 = await sha256Hex(bytes);
      const built = buildWaveImportRequest({ format: "all", filename: file.name, bytes, sha256 });
      if (!built.ok) {
        setError(built.error);
        return;
      }
      const response = await fetchJson<WaveImportJob>(WAVE_IMPORT_PATH, authToken, {
        method: "POST",
        headers: {
          "content-type": "application/json",
          "idempotency-key": idempotencyKey(),
        },
        body: JSON.stringify(built.body),
      });
      if (!response.ok) {
        setError(waveImportErrorText(response.failure.code ?? null, response.failure.message));
        return;
      }
      setJob(response.data);
      if (response.data.status === "succeeded") {
        await completeAllImport(response.data, file.name);
        return;
      }
      const jobId = response.data.job_id ?? "";
      if (!jobId) {
        setError("平台没有返回任务号，无法继续轮询；请到波形库手动确认。");
        return;
      }
      await pollJob(jobId, file.name);
    } catch (failure) {
      setError(`导入请求没发出去：${String(failure)}。后端未启动时可以先用「演示波形」。`);
    } finally {
      setBusy(false);
    }
  }

  async function importComtrade() {
    const cfgFile = files.find((candidate) => classifyWaveFileName(candidate.name) === "cfg");
    const datFile = files.find((candidate) => classifyWaveFileName(candidate.name) === "dat");
    if (!cfgFile || !datFile) {
      setError("COMTRADE 需要同时选择 .cfg 与 .dat 两个文件。");
      return;
    }
    if (!canImport) {
      setError("当前账号没有「导入录波」权限，登录后重试；也可以先用「演示波形」验收工作台。");
      return;
    }
    generationRef.current += 1;
    setBusy(true);
    setError(null);
    setNote(null);
    setJob(null);
    setComtradeResult(null);
    setTrace(null);
    try {
      const cfg = await cfgFile.text();
      const datBytes = new Uint8Array(await datFile.arrayBuffer());
      const payload: ComtradeImportRequest = { cfg };
      if (looksTextual(datBytes)) payload.dat = new TextDecoder().decode(datBytes);
      else payload.dat_hex = toHex(datBytes);
      const response = await fetchJson<ComtradeImportResult>(COMTRADE_IMPORT_PATH, authToken, {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify(payload),
      });
      if (!response.ok) {
        const reason = detailReason(response.failure);
        setError(importErrorText(reason) || response.failure.message);
        return;
      }
      const result = response.data;
      setComtradeResult(result);
      const summary = importSummary(result);
      const extra = [calibrationText(result), qualityText(importQuality(result))].filter(
        (part): part is string => typeof part === "string" && part.length > 0,
      );
      const warnings = (result.warnings ?? []).slice(0, 2).join("；");
      setNote([summary, ...extra, warnings].filter((part) => part.length > 0).join(" ｜ "));
      setTrace(
        traceFromPreview({
          samples: result.samples_preview ?? [],
          sampleRateHz: result.sample_rate_hz ?? null,
          unit: result.channel?.unit ?? "code",
          label: `${datFile.name} · ${result.channel?.name ?? "通道"}`,
        }),
      );
      pushToast("success", summary);
      onImported?.(result.wave_id);
    } catch (failure) {
      setError(`COMTRADE 导入请求没发出去：${String(failure)}。后端未启动时可以先用「演示波形」。`);
    } finally {
      setBusy(false);
    }
  }

  async function submit() {
    if (!canSubmit) return;
    if (resolved.format === "all") await importAll();
    else if (resolved.format === "comtrade") await importComtrade();
  }

  async function cancel() {
    const jobId = job?.job_id;
    if (!jobId) return;
    const result = await cancelWaveImport(jobId, authToken);
    if (result.ok) {
      setJob(result.job);
      setNote(result.header && result.header.length > 0 ? "取消已受理，任务不会再入库。" : "取消请求已提交。");
    } else {
      setError(result.message);
    }
  }

  function loadDemo() {
    generationRef.current += 1;
    const demo = demoWaveTrace({ points: 20000, sampleRateHz: 1_000_000 });
    setTrace(demo);
    setError(null);
    setJob(null);
    setComtradeResult(null);
    setNote("演示波形：合成三相，62% 处有故障波头，无需后端即可验收缩放、框选与三种视图。");
    pushToast("info", "已载入演示波形");
  }

  function openPicker() {
    fileInputRef.current?.click();
  }

  /**
   * `.all` 的默认路径：纯前端解码后立刻画图。
   *
   * 这个页面是"离线圈分析工具"，不是数据入库入口——现场要的是选完文件马上看到波形，
   * 不该等后端建任务、轮询、再回读样点。上传入库仍保留在「上传入库（可选）」里。
   */
  async function decodeLocalAll(file: File) {
    generationRef.current += 1;
    const generation = generationRef.current;
    setLoadingLocal(true);
    setError(null);
    setNote(null);
    setJob(null);
    setComtradeResult(null);
    try {
      const buffer = await file.arrayBuffer();
      const decoded = decodeAll(buffer, file.name);
      if (generationRef.current !== generation) return;
      const built = traceFromInterleaved({
        samples: decoded.interleaved,
        channelCount: 3,
        sampleRateHz: decoded.sampleRateHz,
        unit: "A",
        label: file.name,
        maxNativePoints: decoded.paddedCount,
      });
      setTrace(built);
      setNote(
        `本地解码完成：${allSummaryText(decoded)}${decoded.timestamp ? ` · ${decoded.timestamp}` : ""}；文件未上传、未入库。`,
      );
      pushToast("info", "已解码并显示波形");
    } catch (failure) {
      if (generationRef.current !== generation) return;
      setTrace(null);
      setError(
        failure instanceof AllDecodeError
          ? `解析失败：${failure.message}`
          : `解析失败：${failure instanceof Error ? failure.message : String(failure)}`,
      );
    } finally {
      if (generationRef.current === generation) setLoadingLocal(false);
    }
  }

  return (
    <section className="wave-studio" data-region="wave.studio" aria-label="波形工作台">
      <div className="wave-studio-head">
        <div className="wave-studio-title">
          <h2>波形工作台</h2>
          <p>{resolvedDescription} · .all 在浏览器内直接解码，不上传、不入库</p>
        </div>
        <div className="wave-capsule-group" role="group" aria-label="录波文件格式">
          {MANUAL_FORMATS.map((format) => (
            <button
              key={format.value}
              type="button"
              className="wave-capsule"
              data-active={manualFormat === format.value}
              data-region={`wave.studio.capsule.${format.value}`}
              onClick={() => setManualFormat(format.value)}
            >
              {format.label}
            </button>
          ))}
        </div>
      </div>

      <div className="wave-studio-body">
        <div
          className="wave-dropzone"
          data-region="wave.studio.dropzone"
          data-dragging={dragging}
          role="button"
          tabIndex={0}
          onClick={openPicker}
          onKeyDown={(event) => {
            if (event.key === "Enter" || event.key === " ") {
              event.preventDefault();
              openPicker();
            }
          }}
          onDragOver={(event) => {
            event.preventDefault();
            setDragging(true);
          }}
          onDragLeave={() => setDragging(false)}
          onDrop={(event) => {
            event.preventDefault();
            setDragging(false);
            addFiles(event.dataTransfer.files);
          }}
        >
          <span className="wave-dropzone-lead">拖入录波文件，自动识别格式</span>
          <span className="wave-dropzone-hint">.all 选中即本地解码出图 · COMTRADE 需 .cfg 与 .dat 两个文件</span>
          {files.length > 0 ? (
            <ul className="wave-file-list">
              {files.map((file) => {
                const kind = classifyWaveFileName(file.name);
                return (
                  <li key={`${file.name}-${file.size}`} className="wave-file-item" data-kind={kind}>
                    {file.name}
                    <span className="wave-status-meta">{Math.max(1, Math.round(file.size / 1024))} KiB</span>
                  </li>
                );
              })}
            </ul>
          ) : null}
          <input
            ref={fileInputRef}
            type="file"
            multiple
            hidden
            accept=".all,.cfg,.dat"
            data-region="wave.studio.file-input"
            onChange={(event) => {
              if (event.target.files) addFiles(event.target.files);
              event.target.value = "";
            }}
          />
        </div>

        <div className="wave-studio-actions">
          {resolved.format === "all" ? (
            <>
              <button
                type="button"
                className="wave-btn primary"
                data-region="wave.studio.local-decode"
                disabled={!allFile || loadingLocal}
                onClick={() => {
                  if (allFile) void decodeLocalAll(allFile);
                }}
              >
                {loadingLocal ? "解码中…" : "本地解码并显示"}
              </button>
              <button
                type="button"
                className="wave-btn ghost"
                data-region="wave.studio.submit"
                disabled={!canSubmit}
                onClick={() => void submit()}
              >
                {busy ? "上传中…" : "上传入库（可选）"}
              </button>
            </>
          ) : resolved.format === "comtrade" ? (
            <button
              type="button"
              className="wave-btn primary"
              data-region="wave.studio.submit"
              disabled={!canSubmit}
              onClick={() => void submit()}
            >
              {busy ? "导入中…" : "导入 COMTRADE"}
            </button>
          ) : (
            <button
              type="button"
              className="wave-btn primary"
              data-region="wave.studio.pick"
              onClick={openPicker}
            >
              选择录波文件
            </button>
          )}
          <button type="button" className="wave-btn" data-region="wave.studio.demo" onClick={loadDemo}>
            演示波形
          </button>
          {files.length > 0 ? (
            <button type="button" className="wave-btn ghost" onClick={clearAll}>
              清空文件
            </button>
          ) : null}
        </div>
      </div>

      {resolved.reason ? (
        <p className="wave-detection-hint" data-tone={detectionTone} data-region="wave.studio.detection">
          {resolved.reason}
        </p>
      ) : null}

      {job ? (
        <div
          className="wave-studio-status"
          data-region="wave.studio.job"
          data-tone={job.status === "failed" ? "error" : success ? "success" : undefined}
        >
          <div className="wave-status-head">
            <strong>{jobStatusText(job.status)}</strong>
            <span className="wave-status-meta">{job.job_id ? `任务 ${job.job_id}` : jobProgressText(job)}</span>
          </div>
          {!terminal ? (
            <div className="wave-progress">
              <span style={{ width: `${Math.max(0, Math.min(100, job.progress ?? 0))}%` }} />
            </div>
          ) : null}
          <span className="wave-status-meta">
            {success ? importResultText(job) : job.reason ?? jobProgressText(job)}
          </span>
          {job.job_id && !terminal ? (
            <div>
              <button type="button" className="wave-btn ghost" onClick={() => void cancel()}>
                取消导入
              </button>
            </div>
          ) : null}
        </div>
      ) : null}

      {comtradeResult && !job ? (
        <div className="wave-studio-status" data-tone="success" data-region="wave.studio.result">
          <div className="wave-status-head">
            <strong>COMTRADE 已入库</strong>
            <span className="wave-status-meta">{comtradeResult.encoding}</span>
          </div>
          <span className="wave-status-meta">
            {importSummary(comtradeResult)} · 预览 {comtradeResult.samples_preview?.length ?? 0} 点
          </span>
        </div>
      ) : null}

      {error ? (
        <div className="wave-studio-status" data-tone="error" data-region="wave.studio.error" role="alert">
          {error}
        </div>
      ) : null}

      {note ? (
        <p className="wave-note" data-region="wave.studio.note">
          {note}
        </p>
      ) : null}

      {trace ? <WaveStudioWorkbench trace={trace} /> : null}

      {!trace ? (
        <p className="wave-detection-hint">
          选一个 .all 文件就能在这里直接看到波形；也可以点「演示波形」看合成三相录波的三种视图。
          COMTRADE 需要 .cfg 与 .dat 两个文件，一样会自动识别。
        </p>
      ) : null}
    </section>
  );
}

