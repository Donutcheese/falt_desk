import { useEffect, useRef, useState } from "react";
import { apiBase } from "../../api.ts";
import {
  DELIMITER_TEXT,
  JOB_CANCEL_HEADER_TEXT,
  WAVE_FORMAT_ACCEPT,
  WAVE_FORMAT_TEXT,
  WAVE_IMPORT_CALIBER,
  WAVE_IMPORT_PATH,
  buildWaveImportRequest,
  cancelWaveImport,
  formatFromFilename,
  importResultText,
  isTerminalStatus,
  jobProgressText,
  jobStatusText,
  parseChannelSpec,
  sha256Hex,
  waveImportErrorText,
  type TableDelimiter,
  type WaveFileFormat,
  type WaveImportJob,
} from "../../api/waveFileImport.ts";
import {
  desktopBridgeAvailable,
  desktopFileErrorText,
  listenDesktopOpenFiles,
  listPendingDesktopFiles,
  readDesktopFile,
  type DesktopFileError,
  type DesktopPendingFile,
} from "../../api/desktop.ts";
import { useAppSession } from "../../state/index.ts";

const POLL_INTERVAL_MS = 1000;
const MAX_POLLS = 60;

type Failure = { code: string | null; message: string };

function jobPath(jobId: string): string {
  return `/api/v2/jobs/${jobId}`;
}

/**
 * 本地录波文件导入（`.all` / `.npy` / `.csv` / `.txt`）。
 *
 * 契约 `/api/v2/waves/imports` 是 202 排队模型：受理后客户端轮询 `GET /api/v2/jobs/{id}`，
 * 只有任务 `succeeded` 才说「导入成功」。`.vall` 不受理（契约 `vall_accepted: false`）：
 * 站端 `.vall` 的位宽/通道布局在本仓库没有权威参考实现，宁可如实拒收也不猜。
 */
export function WaveFileImportPanel() {
  const { token, fetchJson, pushToast, can } = useAppSession();
  const authToken = token ?? "";
  const canWrite = can("waves.import");
  const canCancel = can("jobs.cancel");
  const [format, setFormat] = useState<WaveFileFormat>("all");
  const [file, setFile] = useState<File | null>(null);
  const [delimiter, setDelimiter] = useState<TableDelimiter>("comma");
  const [hasHeader, setHasHeader] = useState(true);
  const [sampleRate, setSampleRate] = useState("1000");
  const [unit, setUnit] = useState<"A" | "V" | "code">("code");
  const [timeColumn, setTimeColumn] = useState("time");
  const [channelSpec, setChannelSpec] = useState("a:IA,b:IB,c:IC");
  const [channelIds, setChannelIds] = useState("IA,IB,IC");
  const [channelAxis, setChannelAxis] = useState<"0" | "1" | "">("");
  const [busy, setBusy] = useState(false);
  const [cancelBusy, setCancelBusy] = useState(false);
  const [error, setError] = useState<Failure | null>(null);
  const [job, setJob] = useState<WaveImportJob | null>(null);
  const pollGeneration = useRef(0);
  // 桌面壳入口：只有 Tauri 里才有 window.__TAURI__，浏览器里整块不显示。
  const desktopReady = desktopBridgeAvailable();
  const [desktopFiles, setDesktopFiles] = useState<DesktopPendingFile[]>([]);
  const [desktopRejected, setDesktopRejected] = useState<DesktopFileError[]>([]);
  const [desktopBusy, setDesktopBusy] = useState(false);

  const isTable = format === "csv" || format === "txt";

  const pickFile = (picked: File | undefined) => {
    if (!picked) return;
    setFile(picked);
    setError(null);
    setJob(null);
    const detected = formatFromFilename(picked.name);
    if (detected === null) {
      setError({
        code: "unsupported_format",
        message: picked.name.toLowerCase().endsWith(".vall")
          ? "`.vall` 本版不接收：没有权威的格式说明，宁可拒收也不猜"
          : "只支持 .all / .npy / .csv / .txt 四种文件",
      });
      return;
    }
    setFormat(detected);
  };

  /** 桌面壳：把壳层读到的字节包成 File，走与「选择文件」完全相同的上传链路。 */
  const takeDesktopFile = async (path: string) => {
    setDesktopBusy(true);
    setError(null);
    const read = await readDesktopFile(path);
    setDesktopBusy(false);
    if (!read.ok) {
      setError({ code: read.code, message: desktopFileErrorText(read.code, read.message) });
      return;
    }
    setDesktopFiles((current) => current.filter((item) => item.path !== path));
    const picked = new File([read.bytes], read.name, { type: "application/octet-stream" });
    pickFile(picked);
  };

  useEffect(() => {
    if (!desktopReady) return;
    let alive = true;
    let unlisten: (() => void) | null = null;
    void (async () => {
      const pending = await listPendingDesktopFiles();
      if (!alive) return;
      setDesktopFiles(pending.files);
      setDesktopRejected(pending.rejected);
      unlisten = await listenDesktopOpenFiles((snapshot) => {
        if (!alive) return;
        setDesktopFiles(snapshot.files);
        setDesktopRejected(snapshot.rejected);
      });
    })();
    return () => {
      alive = false;
      if (unlisten) unlisten();
    };
  }, [desktopReady]);

  /** 轮询任务到终态；用户离开页面或重新提交时用世代号停掉旧循环。 */
  const pollJob = async (jobId: string) => {
    const generation = ++pollGeneration.current;
    for (let attempt = 0; attempt < MAX_POLLS; attempt += 1) {
      if (generation !== pollGeneration.current) return;
      const result = await fetchJson<WaveImportJob>(jobPath(jobId), authToken);
      if (!result.ok) {
        setError({ code: result.failure.code ?? null, message: waveImportErrorText(result.failure.code, result.failure.message) });
        return;
      }
      setJob(result.data);
      if (isTerminalStatus(result.data.status)) {
        const succeeded = result.data.status === "succeeded";
        pushToast(succeeded ? "success" : "danger", succeeded ? "录波文件已解码入库。" : "录波文件导入失败。");
        return;
      }
      await new Promise((resolve) => setTimeout(resolve, POLL_INTERVAL_MS));
    }
    setError({ code: null, message: "等了 60 秒还没结束：解码可能仍在进行，稍后刷新本页再看结果。" });
  };

  /** 取消排队中/执行中的导入任务：先停轮询，再把服务端事实写回页面。 */
  const cancelJob = async () => {
    const jobId = job?.job_id;
    if (!jobId) return;
    if (!canCancel) {
      setError({ code: "forbidden", message: "当前账号不能取消任务" });
      return;
    }
    setCancelBusy(true);
    setError(null);
    pollGeneration.current += 1;
    const result = await cancelWaveImport(jobId, authToken);
    setCancelBusy(false);
    if (!result.ok) {
      setError({ code: result.code, message: result.message });
      if (result.code === "job_cancel_rejected") {
        pushToast("info", "这个任务在平台上已经结束，没有可取消的进行中任务。");
      }
      // 点取消时上一轮轮询已经停了：取消被拒说明服务端其实已经收尾，必须立刻补一次快照把
      // 页面从「正在解码」纠正成事实状态；万一还没到终态，就恢复轮询，不能让页面停在旧状态。
      const latest = await fetchJson<WaveImportJob>(jobPath(jobId), authToken);
      if (latest.ok) {
        setJob(latest.data);
        if (!isTerminalStatus(latest.data.status)) {
          await pollJob(jobId);
        }
      }
      return;
    }
    setJob(result.job);
    const headerText = result.header ? (JOB_CANCEL_HEADER_TEXT[result.header] ?? result.header) : "已发出取消请求，正在等平台处理。";
    pushToast("warning", headerText);
  };

  const submit = async () => {
    if (!file) {
      setError({ code: null, message: "先选一个文件" });
      return;
    }
    if (!canWrite) {
      setError({ code: "forbidden", message: "当前账号没有 waves.import 权限" });
      return;
    }
    setBusy(true);
    setError(null);
    setJob(null);
    try {
      const bytes = new Uint8Array(await file.arrayBuffer());
      const sha256 = await sha256Hex(bytes);
      const table = isTable
        ? (() => {
            const parsed = parseChannelSpec(channelSpec);
            if (!parsed.ok) return { ok: false as const, error: parsed.error };
            return {
              ok: true as const,
              spec: {
                delimiter: format === "txt" ? ("whitespace" as TableDelimiter) : delimiter,
                has_header: hasHeader,
                sample_rate_hz: Number(sampleRate),
                unit,
                time_column: timeColumn.trim().length > 0 ? timeColumn.trim() : null,
                channels: parsed.channels,
              },
            };
          })()
        : null;
      if (table && !table.ok) {
        setError({ code: null, message: table.error });
        return;
      }
      const built = buildWaveImportRequest({
        format,
        filename: file.name,
        bytes,
        sha256,
        table: table?.ok ? table.spec : undefined,
        channelIds: channelIds.split(",").map((id) => id.trim()),
        channelAxis: channelAxis === "" ? null : (Number(channelAxis) as 0 | 1),
      });
      if (!built.ok) {
        setError({ code: null, message: built.error });
        return;
      }
      const key =
        typeof crypto.randomUUID === "function"
          ? crypto.randomUUID()
          : `wave-${Date.now()}-${Math.random().toString(36).slice(2, 10)}`;
      const accepted = await fetchJson<WaveImportJob>(WAVE_IMPORT_PATH, authToken, {
        method: "POST",
        headers: { "content-type": "application/json", "idempotency-key": key },
        body: JSON.stringify(built.body),
      });
      if (!accepted.ok) {
        setError({
          code: accepted.failure.code ?? null,
          message: waveImportErrorText(accepted.failure.code, accepted.failure.message),
        });
        return;
      }
      setJob(accepted.data);
      const jobId = accepted.data.job_id;
      if (!jobId) {
        setError({ code: null, message: "平台没有返回任务号，无法跟踪这次导入" });
        return;
      }
      pushToast("info", "导入已受理，正在跟踪解码任务。");
      await pollJob(jobId);
    } catch (thrown) {
      setError({ code: null, message: `提交失败：${thrown instanceof Error ? thrown.message : String(thrown)}` });
    } finally {
      setBusy(false);
    }
  };

  return (
    <section className="card stack" data-region="wave.file-import" data-state="real">
      <header className="filters">
        <div className="stack tight">
          <h3>本地录波文件导入（.all / .npy / .csv / .txt）</h3>
          <details className="operator-help"><summary>操作说明</summary><p className="muted">
            上传后由平台解码入库：`.all` 按站端格式读取并补 150 点，CSV/TXT/NPY 按填写的列取通道。
          </p></details>
        </div>
      </header>

      {!canWrite ? (
        <p className="hint" data-region="wave.file-import.denied">
          当前账号不能导入录波，只能查看。
        </p>
      ) : null}

      {desktopReady ? (
        <div className="stack tight" data-region="wave.file-import.desktop" data-count={desktopFiles.length}>
          <details className="operator-help"><summary>操作说明</summary><p className="muted">
            桌面入口：把文件拖到这个窗口，或在资源管理器里用「打开方式」选本程序。程序只读取你用「打开方式」交给它的那份文件，其他路径一律不读。
          </p></details>
          {desktopFiles.map((item) => (
            <div className="filters" key={item.path}>
              <span className="muted">
                {item.name}（{item.size_bytes} 字节）
              </span>
              <button
                type="button"
                className="ghost"
                data-region="wave.file-import.desktop.use"
                disabled={desktopBusy || busy || !canWrite}
                onClick={() => void takeDesktopFile(item.path)}
              >
                {desktopBusy ? "读取中…" : "用这个文件导入"}
              </button>
            </div>
          ))}
          {desktopFiles.length === 0 ? (
            <p className="hint" data-region="wave.file-import.desktop.empty">
              还没有从桌面收到文件：把文件拖进来，或在资源管理器里用「打开方式」交给本程序。
            </p>
          ) : null}
          {desktopRejected.length > 0 ? (
            <p className="error" data-region="wave.file-import.desktop.rejected">
              {desktopRejected.map((item) => desktopFileErrorText(item.code, item.message)).join("；")}
            </p>
          ) : null}
        </div>
      ) : null}

      <div className="form-grid">
        <label className="stack tight">
          文件
          <input
            data-region="wave.file-import.file"
            type="file"
            accept=".all,.npy,.csv,.txt"
            disabled={busy || !canWrite}
            onChange={(event) => pickFile(event.target.files?.[0])}
          />
        </label>
        <label className="stack tight">
          形态
          <select
            data-region="wave.file-import.format"
            value={format}
            disabled={busy || !canWrite}
            onChange={(event) => setFormat(event.target.value as WaveFileFormat)}
          >
            {(Object.keys(WAVE_FORMAT_TEXT) as WaveFileFormat[]).map((key) => (
              <option key={key} value={key}>
                {WAVE_FORMAT_TEXT[key]}（{WAVE_FORMAT_ACCEPT[key]}）
              </option>
            ))}
          </select>
        </label>
      </div>

      {isTable ? (
        <div className="form-grid" data-region="wave.file-import.table">
          <label className="stack tight">
            分隔符
            <select value={delimiter} disabled={busy || format === "txt"} onChange={(event) => setDelimiter(event.target.value as TableDelimiter)}>
              {(Object.keys(DELIMITER_TEXT) as TableDelimiter[]).map((key) => (
                <option key={key} value={key}>
                  {DELIMITER_TEXT[key]}
                </option>
              ))}
            </select>
          </label>
          <label className="stack tight">
            表头
            <select value={hasHeader ? "yes" : "no"} disabled={busy} onChange={(event) => setHasHeader(event.target.value === "yes")}>
              <option value="yes">首行是表头</option>
              <option value="no">没有表头</option>
            </select>
          </label>
          <label className="stack tight">
            采样率（Hz）
            <input value={sampleRate} disabled={busy} onChange={(event) => setSampleRate(event.target.value)} />
          </label>
          <label className="stack tight">
            单位
            <select value={unit} disabled={busy} onChange={(event) => setUnit(event.target.value as "A" | "V" | "code")}>
              <option value="code">原始码值</option>
              <option value="A">安培 A</option>
              <option value="V">伏特 V</option>
            </select>
          </label>
          <label className="stack tight">
            时间列（留空表示无）
            <input value={timeColumn} disabled={busy} onChange={(event) => setTimeColumn(event.target.value)} />
          </label>
          <label className="stack tight">
            通道对应（列号:通道名）
            <input value={channelSpec} disabled={busy} onChange={(event) => setChannelSpec(event.target.value)} placeholder="a:IA,b:IB" />
          </label>
        </div>
      ) : null}

      {format === "npy" ? (
        <div className="form-grid" data-region="wave.file-import.npy">
          <label className="stack tight">
            通道名（逗号分隔）
            <input value={channelIds} disabled={busy} onChange={(event) => setChannelIds(event.target.value)} />
          </label>
          <label className="stack tight">
            通道轴
            <select value={channelAxis} disabled={busy} onChange={(event) => setChannelAxis(event.target.value as "0" | "1" | "")}>
              <option value="">按行优先自动判断</option>
              <option value="0">0（通道在第一维）</option>
              <option value="1">1（通道在第二维）</option>
            </select>
          </label>
        </div>
      ) : null}

      <div className="filters">
        <button className="primary" data-region="wave.file-import.submit" disabled={busy || !canWrite || !file} onClick={() => void submit()}>
          {busy ? "导入了…" : "上传并解码"}
        </button>
        <span className="muted" data-region="wave.file-import.picked">
          {file ? `${file.name}（${file.size} 字节）` : "未选文件"}
        </span>
      </div>

      {error ? (
        <p className="error" data-region="wave.file-import.error">
          {error.message}
          {error.code ? `（${error.code}）` : null}
        </p>
      ) : null}

      {job ? (
        <div className="stack tight" data-region="wave.file-import.job" data-status={job.status ?? "unknown"}>
          <dl className="kv">
            <dt>任务</dt>
            <dd>{job.job_id ?? "—"}</dd>
            <dt>状态</dt>
            <dd>{jobStatusText(job.status)}</dd>
            <dt>进度</dt>
            <dd>{jobProgressText(job)}</dd>
            <dt>结果</dt>
            <dd>{importResultText(job)}</dd>
          </dl>
          {job.job_id && !isTerminalStatus(job.status) ? (
            <div className="filters">
              <button
                type="button"
                className="ghost"
                data-region="wave.file-import.cancel"
                disabled={!canCancel || cancelBusy}
                onClick={() => void cancelJob()}
              >
                {cancelBusy ? "正在取消…" : "取消导入"}
              </button>
              {!canCancel ? <span className="muted">当前账号不能取消任务</span> : null}
            </div>
          ) : null}
          <p className="hint" data-region="wave.file-import.result">
            {job.status === "queued" || job.status === "running"
              ? "排队中：受理不等于已解码，等状态变成导入成功后再去波形列表里看。"
              : job.status === "cancelled"
                ? `已取消：${job.reason ?? "用户取消"}；波形没有入库。`
                : job.status === "failed"
                  ? `失败原因：${job.reason ?? "平台没有给出原因"}`
                  : "已入库：可在页面上方的波形列表里选中这条波形，看样点与波形图。"}
          </p>
        </div>
      ) : null}

      <details data-region="wave.file-import.caliber">
        <summary>查看口径</summary>
        <p>{WAVE_IMPORT_CALIBER}</p>
        <details className="operator-help"><summary>操作说明</summary><p className="muted">
          上限 512 KiB；`.vall` 拒收；CSV/TXT 需要声明列与采样率；NPY 需要通道名。
        </p></details>
        <p className="muted" data-region="wave.file-import.cancel-caliber">
          取消口径：排队或解码中的任务可以点「取消导入」，取消后波形不会入库；任务已经完成或失败时平台会拒绝取消，本页会立即按平台的最新状态纠正显示。
        </p>
      </details>
    </section>
  );
}
