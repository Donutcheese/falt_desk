import { apiBase } from "../api.ts";

/**
 * 本地录波文件导入（`.all` / `.npy` / `.csv` / `.txt`）的请求组装与文案。
 *
 * 这一段对应契约 `POST /api/v2/waves/imports`：请求体带 base64 原文 + 摘要 + 字节数，
 * 服务端 202 排队、后台解码入库，客户端拿 `job_id` 轮询 `GET /api/v2/jobs/{id}` 到终态。
 *
 * 口径（与 `x-import-rules` 一致）：只支持 all/npy/csv/txt，`.vall` 不受理；
 * `.all` 单文件上限 512 KiB，解码时按参考实现每通道尾部补 150 个 0（不改写原始字节）；
 * `queued` 只表示已受理，不代表已解码，界面必须等终态才说「导入成功」。
 */

export const WAVE_IMPORT_PATH = "/api/v2/waves/imports";

/** 契约 `POST /api/v2/jobs/{id}/cancel`（`x-slice: job-cancel`）：取消是逻辑终态，不表示执行器已停。 */
export function waveJobCancelPath(jobId: string): string {
  return `/api/v2/jobs/${encodeURIComponent(jobId)}/cancel`;
}

/** 契约用响应头 `X-Job-Cancel` 区分「本次接受」与「早就取消过」。 */
export const JOB_CANCEL_HEADER_TEXT: Record<string, string> = {
  accepted: "取消已受理：这次导入已标为取消，波形不会入库。",
  already_cancelled: "这次导入此前已经取消过，状态未变。",
};

export type WaveFileFormat = "all" | "npy" | "csv" | "txt";

export const WAVE_FORMAT_TEXT: Record<WaveFileFormat, string> = {
  all: "站端 .all 原始录波",
  npy: "NumPy .npy 数组",
  csv: "CSV 表格（逗号分隔）",
  txt: "TXT 表格（空白分隔）",
};

export const WAVE_FORMAT_ACCEPT: Record<WaveFileFormat, string> = {
  all: ".all",
  npy: ".npy",
  csv: ".csv",
  txt: ".txt",
};

/** 单文件字节上限，来自契约 `x-import-rules.max_file_bytes`。 */
export const WAVE_IMPORT_MAX_BYTES = 512 * 1024;

/** 解码后每通道尾部补零的点数（`.all` 专用，CSV/TXT/NPY 不补）。 */
export const WAVE_ALL_PADDING_POINTS = 150;

export const WAVE_IMPORT_CALIBER =
  "站端 `.all` 按现场格式解析：文件头前 16 个字段给出站号、线路、时标与 GPS 频率；" +
  "采样值按 12 位打包或三通道 int16 直读，每个通道尾部补 150 个 0（不改动原始字节，只影响解码后的点数）；" +
  "CSV/TXT/NPY 按声明的列取通道，不补零；`.vall` 本版本不受理。" +
  "采样率优先用你填的值，`.all` 没填时按文件头的 GPS 频率换算（与离线版参考实现一致）。";

export type TableDelimiter = "comma" | "tab" | "semicolon" | "whitespace";

export const DELIMITER_TEXT: Record<TableDelimiter, string> = {
  comma: "逗号 ,",
  tab: "制表符",
  semicolon: "分号 ;",
  whitespace: "空白（空格/制表）",
};

export type ChannelDecl = { column: string | number; channel_id: string };

export type TableSpec = {
  delimiter: TableDelimiter;
  has_header: boolean;
  sample_rate_hz: number;
  unit: "A" | "V" | "code";
  time_column: string | number | null;
  channels: ChannelDecl[];
};

/** 按文件名扩展名判形态；`.vall` 明确拒收（契约 `vall_accepted: false`）。 */
export function formatFromFilename(name: string): WaveFileFormat | null {
  const lower = name.toLowerCase();
  if (lower.endsWith(".vall")) return null;
  if (lower.endsWith(".all")) return "all";
  if (lower.endsWith(".npy")) return "npy";
  if (lower.endsWith(".csv")) return "csv";
  if (lower.endsWith(".txt")) return "txt";
  return null;
}

/** 浏览器里把字节编成 base64；分块拼字符串，避免 512 KiB 时爆栈。 */
export function bytesToBase64(bytes: Uint8Array): string {
  const alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
  let out = "";
  let index = 0;
  while (index < bytes.length) {
    const b0 = bytes[index++];
    const b1 = index < bytes.length ? bytes[index++] : undefined;
    const b2 = index < bytes.length ? bytes[index++] : undefined;
    const triple = (b0 << 16) | ((b1 ?? 0) << 8) | (b2 ?? 0);
    out += alphabet[(triple >> 18) & 0x3f];
    out += alphabet[(triple >> 12) & 0x3f];
    out += b1 === undefined ? "=" : alphabet[(triple >> 6) & 0x3f];
    out += b2 === undefined ? "=" : alphabet[triple & 0x3f];
  }
  return out;
}

/** SHA-256 十六进制摘要（服务端逐字节对账用）。 */
export async function sha256Hex(bytes: Uint8Array): Promise<string> {
  const copy = new Uint8Array(bytes.length);
  copy.set(bytes);
  const digest = await crypto.subtle.digest("SHA-256", copy.buffer);
  return Array.from(new Uint8Array(digest))
    .map((byte) => byte.toString(16).padStart(2, "0"))
    .join("");
}

/** `列:通道` 逗号分隔的映射，列可以是表头名或从 0 起的数字索引。 */
export function parseChannelSpec(
  raw: string,
): { ok: true; channels: ChannelDecl[] } | { ok: false; error: string } {
  const pieces = raw
    .split(",")
    .map((piece) => piece.trim())
    .filter((piece) => piece.length > 0);
  if (pieces.length === 0) return { ok: false, error: "至少声明一个通道，格式如 a:IA,b:IB" };
  const channels: ChannelDecl[] = [];
  const seen = new Set<string>();
  for (const piece of pieces) {
    const [column, channelId] = piece.split(":").map((part) => part.trim());
    if (!column || !channelId) {
      return { ok: false, error: `通道声明「${piece}」缺少列名或通道名，格式如 a:IA` };
    }
    if (seen.has(channelId)) return { ok: false, error: `通道名「${channelId}」重复` };
    seen.add(channelId);
    const numeric = Number(column);
    channels.push({
      column: Number.isInteger(numeric) && String(numeric) === column ? numeric : column,
      channel_id: channelId,
    });
  }
  return { ok: true, channels };
}

export type WaveImportRequestBody = {
  format: WaveFileFormat;
  filename: string;
  content_sha256: string;
  byte_length: number;
  content_base64: string;
  delimiter?: TableDelimiter;
  has_header?: boolean;
  sample_rate_hz?: number;
  unit?: "A" | "V" | "code";
  time_column?: string | number | null;
  channels?: ChannelDecl[];
  channel_ids?: string[];
  channel_axis?: 0 | 1 | null;
};

export function buildWaveImportRequest(input: {
  format: WaveFileFormat;
  filename: string;
  bytes: Uint8Array;
  sha256: string;
  table?: TableSpec;
  channelIds?: string[];
  channelAxis?: 0 | 1 | null;
}): { ok: true; body: WaveImportRequestBody } | { ok: false; error: string } {
  if (input.bytes.length === 0) return { ok: false, error: "文件是空的" };
  if (input.bytes.length > WAVE_IMPORT_MAX_BYTES) {
    return { ok: false, error: `文件 ${input.bytes.length} 字节，超过上限 ${WAVE_IMPORT_MAX_BYTES} 字节` };
  }
  const detected = formatFromFilename(input.filename);
  if (detected === null) {
    return { ok: false, error: "只支持 .all / .npy / .csv / .txt 四种扩展名（.vall 本版本不受理）" };
  }
  if (detected !== input.format) {
    return { ok: false, error: `文件名扩展名是 ${detected}，与所选格式 ${input.format} 不一致` };
  }
  const body: WaveImportRequestBody = {
    format: input.format,
    filename: input.filename,
    content_sha256: input.sha256.toLowerCase(),
    byte_length: input.bytes.length,
    content_base64: bytesToBase64(input.bytes),
  };
  if (input.format === "all") return { ok: true, body };
  if (input.format === "npy") {
    const ids = (input.channelIds ?? []).map((id) => id.trim()).filter((id) => id.length > 0);
    if (ids.length === 0) return { ok: false, error: ".npy 必须声明通道名（逗号分隔）" };
    body.channel_ids = ids;
    body.channel_axis = input.channelAxis ?? null;
    return { ok: true, body };
  }
  if (!input.table) return { ok: false, error: `${input.format} 需要表格参数（分隔符、采样率、通道列）` };
  if (!Number.isFinite(input.table.sample_rate_hz) || input.table.sample_rate_hz <= 0) {
    return { ok: false, error: "采样率必须是正数（Hz）" };
  }
  if (input.table.channels.length === 0) return { ok: false, error: "至少声明一个通道列" };
  body.delimiter = input.table.delimiter;
  body.has_header = input.table.has_header;
  body.sample_rate_hz = input.table.sample_rate_hz;
  body.unit = input.table.unit;
  body.time_column = input.table.time_column;
  body.channels = input.table.channels;
  return { ok: true, body };
}

/** 任务状态文案：`queued` 只代表受理，别写「已导入」。 */
export function jobStatusText(status: string | null | undefined): string {
  switch (status) {
    case "queued":
      return "已受理，等待解码";
    case "running":
      return "正在解码入库";
    case "succeeded":
      return "导入成功";
    case "failed":
      return "导入失败";
    case "cancelled":
      return "已取消（不会再变成成功，波形未入库）";
    default:
      return status && status.length > 0 ? status : "等待平台受理";
  }
}

/** 终态包括取消：取消之后不会再有 `succeeded`（契约 `accepted_cancel_blocks_success`）。 */
export function isTerminalStatus(status: string | null | undefined): boolean {
  return status === "succeeded" || status === "failed" || status === "cancelled";
}

export type WaveImportJob = {
  job_id?: string;
  status?: string;
  progress?: number;
  reason?: string | null;
  result?: {
    wave_id?: string;
    format?: string;
    channel_ids?: string[];
    sample_count?: number;
    sample_rate_hz?: number | null;
    sample_rate_source?: string;
    encoding?: string;
    padding_points?: number;
    clock_text?: string | null;
    values_were_integral?: boolean;
  } | null;
};

export function jobProgressText(job: WaveImportJob | null | undefined): string {
  if (!job) return "—";
  const progress = typeof job.progress === "number" ? job.progress : 0;
  return `${jobStatusText(job.status)}（${progress}%）`;
}

export function importResultText(job: WaveImportJob | null | undefined): string {
  const result = job?.result;
  if (!result || job?.status !== "succeeded") return job?.reason ?? "—";
  const channels = result.channel_ids?.length ?? 0;
  const samples = result.sample_count ?? 0;
  const rate = result.sample_rate_hz ? `${Math.round(result.sample_rate_hz)} Hz` : "未知采样率";
  const parts = [
    `波形 ${result.wave_id ?? "—"}`,
    `${channels} 个通道 × ${samples} 点`,
    rate,
    result.encoding ? `编码 ${result.encoding}` : null,
    result.padding_points ? `补零 ${result.padding_points} 点` : null,
    result.clock_text ? `时标 ${result.clock_text}` : null,
  ].filter((part): part is string => part !== null);
  return parts.join("｜");
}

export type WaveJobCancelResult =
  | { ok: true; header: string | null; job: WaveImportJob }
  | { ok: false; code: string | null; message: string };

/**
 * 取消排队中/执行中的导入任务。
 *
 * 不吞响应头：`X-Job-Cancel: accepted` 与 `already_cancelled` 是两种事实，页面要照实说。
 * 已成功或已失败的任务服务端回 409 `job_cancel_rejected`，这属于正常拒绝，不是网络错误。
 */
export async function cancelWaveImport(
  jobId: string,
  authToken: string,
): Promise<WaveJobCancelResult> {
  const headers: Record<string, string> = {};
  if (authToken) headers.authorization = `Bearer ${authToken}`;
  let response: Response;
  try {
    response = await fetch(`${apiBase()}${waveJobCancelPath(jobId)}`, {
      method: "POST",
      headers,
    });
  } catch (error) {
    return { ok: false, code: null, message: `取消请求没发出去：${String(error)}` };
  }
  const header = response.headers.get("x-job-cancel");
  let payload: unknown = null;
  try {
    payload = await response.json();
  } catch {
    payload = null;
  }
  if (!response.ok) {
    const body = (payload ?? {}) as { code?: string; message?: string };
    return {
      ok: false,
      code: body.code ?? null,
      message: waveImportErrorText(body.code, body.message ?? `取消失败（HTTP ${response.status}）`),
    };
  }
  return { ok: true, header, job: (payload ?? {}) as WaveImportJob };
}

export const WAVE_IMPORT_ERROR_TEXT: Record<string, string> = {
  idempotency_required: "导入需要「重复提交保护」凭据（页面会自动带上，不用你填）",
  idempotency_conflict: "同一份重复提交保护凭据已经用在别的内容上，请重新选文件再提交",
  unsupported_format: "只支持 .all / .npy / .csv / .txt",
  import_file_too_large: "文件超过 512 KiB 上限",
  byte_length_mismatch: "字节数与内容对不上，请重新选文件",
  content_digest_mismatch: "内容摘要对不上，请重新选文件",
  filename_mismatch: "文件名扩展名与格式不一致",
  wave_file_empty: "文件是空的",
  all_header_incomplete: ".all 头部字段不足 16 个，不是站端录波文件",
  all_header_newline_missing: ".all 头部之后没有换行，文件可能被截断",
  all_payload_unaligned: ".all 负载不是 6 的整数倍，文件可能被截断",
  all_payload_empty: ".all 负载没有样点",
  import_channels_missing: "没有声明通道",
  import_column_missing: "声明的列在文件里找不到",
  import_row_width_mismatch: "表格每行列数不一致",
  import_value_not_numeric: "表格里有非数字单元格",
  import_npy_invalid: ".npy 结构不合法",
  job_cancel_rejected: "任务已经成功或失败，不能取消",
  not_found: "任务不存在",
  unauthorized: "登录已过期，请重新登录",
  forbidden: "当前账号没有「导入录波」权限，只能查看已有波形",
};

export function waveImportErrorText(code: string | null | undefined, fallback?: string): string {
  if (code && WAVE_IMPORT_ERROR_TEXT[code]) return WAVE_IMPORT_ERROR_TEXT[code];
  if (fallback && fallback.trim().length > 0) return fallback;
  return code ? `${code}（平台未登记这条错误的中文说明）` : "导入失败，请稍后重试";
}
