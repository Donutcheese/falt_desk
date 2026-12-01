import { useState } from "react";
import {
  COMTRADE_FORM_HINT,
  COMTRADE_IMPORT_PATH,
  calibrationText,
  formatRate,
  importErrorText,
  importSummary,
  previewText,
  importQuality,
  qualityText,
  type ComtradeImportRequest,
  type ComtradeImportResult,
} from "../../api/waveImport.ts";
import { flagText, verdictText } from "../../api/waveQuality.ts";
import { useAppSession } from "../../state/index.ts";

type Props = {
  /** 导入成功后把新波形交给页面选中，省掉再翻一次列表。 */
  onImported?: (waveId: string) => void;
};

/** 站点导出的 .dat 有 ASCII 与二进制两种，选文件时按内容判形态，别让人自己去想 ft 是什么。 */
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

/**
 * 本地录波文件导入（COMTRADE .cfg + .dat）。
 *
 * 这不是 docx 817 的条目：docx 只要求参数批量导入导出（已由 G4 覆盖）。这里承接 PyQt 版的
 * 「打开录波文件 + 画波形」，补齐 Web 侧缺口 capability.wave.import。后端同步解析、直接入库，
 * 返回的是入库结果摘要，不是任务单；同文件重复导入幂等（返回同一个 wave_id）。
 */
export function ComtradeImportPanel({ onImported }: Props) {
  const { token, fetchJson, pushToast, can } = useAppSession();
  const authToken = token ?? "";
  const canWrite = can("waves.import");
  const [cfg, setCfg] = useState("");
  const [dat, setDat] = useState("");
  const [datHex, setDatHex] = useState("");
  const [channel, setChannel] = useState("");
  const [deviceId, setDeviceId] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<{ reason: string | null; message: string } | null>(null);
  const [result, setResult] = useState<ComtradeImportResult | null>(null);

  const pickCfg = async (file: File | undefined) => {
    if (!file) return;
    setCfg(await file.text());
    setError(null);
  };

  const pickDat = async (file: File | undefined) => {
    if (!file) return;
    const bytes = new Uint8Array(await file.arrayBuffer());
    if (looksTextual(bytes)) {
      setDat(new TextDecoder().decode(bytes));
      setDatHex("");
    } else {
      setDatHex(toHex(bytes));
      setDat("");
    }
    setError(null);
  };

  const submit = async () => {
    if (!canWrite || busy) return;
    setBusy(true);
    setError(null);
    const payload: ComtradeImportRequest = { cfg };
    if (dat.trim()) payload.dat = dat;
    if (datHex.trim()) payload.dat_hex = datHex.replace(/\s+/g, "").toUpperCase();
    if (channel.trim()) payload.channel = channel.trim();
    if (deviceId.trim()) payload.device_id = deviceId.trim();
    const res = await fetchJson<ComtradeImportResult>(COMTRADE_IMPORT_PATH, authToken, {
      method: "POST",
      body: JSON.stringify(payload),
    });
    setBusy(false);
    if (!res.ok) {
      const reason = typeof res.failure.details?.reason === "string" ? res.failure.details.reason : null;
      setError({ reason, message: res.failure.message });
      setResult(null);
      pushToast("danger", importErrorText(reason));
      return;
    }
    setResult(res.data);
    pushToast("success", `已导入 ${res.data.device_id} 的波形 ${res.data.wave_id.slice(0, 8)}…`);
    onImported?.(res.data.wave_id);
  };

  const datFilled = dat.trim().length > 0 || datHex.trim().length > 0;
  const ready = canWrite && cfg.trim().length > 0 && datFilled && !busy;

  return (
    <section className="panel" data-region="wave.import">
      <h2>本地录波导入（COMTRADE）</h2>
      <p className="small-label">
        导入站端导出的 COMTRADE 文件对（.cfg + .dat），由平台读取后直接入库，可在波形列表里查看。{COMTRADE_FORM_HINT}
        多采样率文件只导入第一段，并在结果里写明；同一份文件重复导入只记一次。
      </p>
      <div className="filters">
        <label>
          选 .cfg 文件
          <input
            type="file"
            accept=".cfg,.CFG,text/plain"
            data-region="wave.import.pick-cfg"
            onChange={(event) => void pickCfg(event.target.files?.[0])}
          />
        </label>
        <label>
          选 .dat 文件
          <input
            type="file"
            accept=".dat,.DAT"
            data-region="wave.import.pick-dat"
            onChange={(event) => void pickDat(event.target.files?.[0])}
          />
        </label>
        <label>
          通道（名字或序号，可空）
          <input value={channel} onChange={(event) => setChannel(event.target.value)} style={{ width: 160 }} />
        </label>
        <label>
          装置编号（可空）
          <input value={deviceId} onChange={(event) => setDeviceId(event.target.value)} style={{ width: 160 }} />
        </label>
      </div>
      <label className="small-label">
        .cfg 全文
        <textarea
          className="mono"
          data-region="wave.import.cfg"
          value={cfg}
          onChange={(event) => {
            setCfg(event.target.value);
            setError(null);
          }}
          rows={6}
          style={{ width: "100%" }}
          aria-label="COMTRADE .cfg 全文"
        />
      </label>
      {dat ? (
        <label className="small-label">
          ASCII .dat 全文（已按文本识别填入）
          <textarea
            className="mono"
            data-region="wave.import.dat"
            value={dat}
            onChange={(event) => setDat(event.target.value)}
            rows={5}
            style={{ width: "100%" }}
            aria-label="COMTRADE ASCII .dat 全文"
          />
        </label>
      ) : null}
      {datHex ? (
        <label className="small-label">
          二进制 .dat 的 HEX（已按二进制识别填入，共 {datHex.length / 2} 字节）
          <textarea
            className="mono"
            data-region="wave.import.dat-hex"
            value={datHex}
            onChange={(event) => setDatHex(event.target.value)}
            rows={4}
            style={{ width: "100%" }}
            aria-label="COMTRADE 二进制 .dat 的十六进制内容"
          />
        </label>
      ) : null}
      <div className="filters">
        <button type="button" className="primary" disabled={!ready} onClick={() => void submit()}>
          {busy ? "导入中…" : "导入并入库"}
        </button>
        <button
          type="button"
          onClick={() => {
            setCfg("");
            setDat("");
            setDatHex("");
            setChannel("");
            setDeviceId("");
            setError(null);
            setResult(null);
          }}
        >
          清空
        </button>
        {!canWrite ? <span className="small-label">当前账号不能导入录波，只能查看。</span> : null}
      </div>
      {error ? (
        <p className="badge danger" data-region="wave.import.error" data-reason={error.reason ?? ""}>
          {importErrorText(error.reason)}；平台说明：{error.message}
        </p>
      ) : null}
      {result ? (
        <>
          <p data-region="wave.import.result" data-imported={result.imported ? "true" : "false"}>
            <span className={`badge ${result.imported ? "success" : "warning"}`}>
              {result.imported ? "已入库" : "未入库"}
            </span>{" "}
            {importSummary(result)}
          </p>
          <div className="small-label" data-region="wave.import.result.detail">
            <span>波形 {result.wave_id}</span> · <span>{result.profile}</span> · <span>{result.encoding}</span> ·{" "}
            <span>{formatRate(result.sample_rate_hz)}</span> · <span>通道序号 {result.channel.index}</span>
            {result.channel.phase ? <span> · {result.channel.phase} 相</span> : null}
          </div>
          <p className="small-label" data-region="wave.import.calibration">
            标定关系：{calibrationText(result)}
          </p>
          <p className="mono small-label" data-region="wave.import.preview">
            前 {result.samples_preview.length} 个码值：{previewText(result)}
          </p>
          <p
            className="small-label"
            data-region="wave.import.quality"
            data-verdict={importQuality(result)?.verdict ?? ""}
          >
            预处理标记：{verdictText(importQuality(result)?.verdict)} · {qualityText(importQuality(result))}
            {(importQuality(result)?.flags ?? []).length > 0
              ? ` · ${(importQuality(result)?.flags ?? []).map((flag) => flagText(flag)).join("、")}`
              : ""}
          </p>
          {result.warnings.length > 0 ? (
            <ul data-region="wave.import.warnings">
              {result.warnings.map((warning, index) => (
                <li key={`${index}-${warning}`}>{warning}</li>
              ))}
            </ul>
          ) : (
            <p className="small-label">没有额外提示。</p>
          )}
          <details data-region="wave.import.caliber">
            <summary>查看口径</summary>
            <p className="small-label">{result.caliber}</p>
            <p className="small-label">
              入库时刻 {result.recorded_at.replace("T", " ").slice(0, 19)} · 文件指纹 {result.digest}（由 .cfg、.dat 与
              通道名算出；同一份文件重复导入只记一次）
            </p>
          </details>
        </>
      ) : null}
    </section>
  );
}
