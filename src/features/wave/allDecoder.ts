/**
 * 浏览器端 `.all` / `.vall` 录波解码器。
 *
 * 规则与 `offline_faultlocation/decode/all_file_decoder.py` 逐行对齐（同一套站端格式）：
 * - 头部是 16 个空格分隔的定长字段，数据区起点为该行首个 `\n` 之后；
 * - 数据区按 6 字节一组交错存放 A/B/C 三相；
 * - 点数 < 32769 时是 12bit 打包：`((hi << 4) | lo) - 0x800`；
 * - 点数 ≥ 32769 时是 int16 小端，3 通道交错；
 * - 末尾补 150 个 0（与离线程序一致的收尾补齐）。
 *
 * 这一层只做"读文件 → 三相样点"，不碰上传、不碰入库：导入录波是一个离线小工具。
 */

export const ALL_MAX_DATA_LENGTH = 512 * 1024;
export const ALL_PADDING_POINTS = 150;
const HEADER_SCAN_LIMIT = 4096;
const SPACE_COUNT = 16;

export type AllDecodeMode = "packed12" | "int16";

export type DecodedAll = {
  fileName: string;
  /** 站号（头部第 1 字段）。 */
  stationNo: number;
  /** 线路号（头部第 2 字段）。 */
  lineNo: number;
  /** 录波时标，形如 `2016-05-10 10:13:41.000`；字段不合法时为空串。 */
  timestamp: string;
  gpsFlag: number;
  gpsFrequency: string;
  startupType: number;
  /** 数据区内的有效点数（不含 150 点补齐）。 */
  sampleCount: number;
  /** 补齐后的总点数。 */
  paddedCount: number;
  mode: AllDecodeMode;
  /** 采样率（Hz）；头部没写或不可解析时为 null。 */
  sampleRateHz: number | null;
  /** A/B/C 交错样点，长度 = paddedCount × 3。 */
  interleaved: number[];
  headerText: string;
};

export type AllDecodeFailureCode = "empty" | "too-large" | "header" | "payload" | "no-data";

/** 解码失败时抛这个，带可展示的中文说明与定位码。 */
export class AllDecodeError extends Error {
  readonly code: AllDecodeFailureCode;

  constructor(code: AllDecodeFailureCode, message: string) {
    super(message);
    this.name = "AllDecodeError";
    this.code = code;
  }
}

function parseStringField(bytes: Uint8Array, start: number, end: number): string {
  let from = Math.max(0, start);
  let to = Math.min(bytes.length, end);
  while (from < to && [0x20, 0x09, 0x0d, 0x0a].includes(bytes[from]!)) from += 1;
  while (to > from && [0x20, 0x09, 0x0d, 0x0a].includes(bytes[to - 1]!)) to -= 1;
  if (to <= from) return "";
  let text = "";
  for (let index = from; index < to; index += 1) {
    const code = bytes[index]!;
    // 与 Python 端 `decode("ascii", errors="ignore")` 对齐：非 ASCII 直接丢弃。
    text += code < 128 ? String.fromCharCode(code) : "";
  }
  return text.trim();
}

function parseIntField(bytes: Uint8Array, start: number, end: number): number {
  const text = parseStringField(bytes, start, end);
  if (!text) return 0;
  const value = Number.parseInt(text, 10);
  return Number.isFinite(value) ? value : 0;
}

function parseFloatField(bytes: Uint8Array, start: number, end: number): number {
  const text = parseStringField(bytes, start, end);
  if (!text) return 0;
  const value = Number.parseFloat(text);
  return Number.isFinite(value) ? value : 0;
}

function twoDigits(value: number, width = 2): string {
  return String(Math.trunc(value)).padStart(width, "0");
}

/**
 * 头部 `gps_frequency` 字段换算为 Hz（对齐 `domain::wave_all::sampling_rate_hz_from_gps` 与 `ALG-PRJ-0722`）：
 * - `[0.1, 100)` 如 `1.25` / `0.625` 为 MHz；
 * - `[100, 100_000)` 如 `624.97969` / `2000` 为 kHz（站端标准晶振实测 kHz）；
 * - `>= 100_000` 如 `625000` / `1000000` 为 Hz。
 */
function sampleRateFromFrequency(text: string): number | null {
  if (!text) return null;
  const trimmed = text.trim().toLowerCase();
  const value = Number.parseFloat(trimmed);
  if (!Number.isFinite(value) || value <= 0) return null;
  if (trimmed.endsWith("mhz")) return value * 1e6;
  if (trimmed.endsWith("khz")) return value * 1e3;
  if (trimmed.endsWith("hz")) return value;
  if (value >= 0.1 && value < 100) return value * 1e6; // MHz
  if (value >= 100 && value < 1e5) return value * 1e3; // kHz（含 624.97969 kHz）
  if (value >= 1e5 && value <= 5e7) return value; // Hz
  return null;
}

/**
 * 解码一个 `.all` 文件。
 *
 * @throws {AllDecodeError} 头部格式、数据长度或点数为零时抛出。
 */
export function decodeAll(buffer: ArrayBuffer | Uint8Array, fileName = "recording.all"): DecodedAll {
  const bytes = buffer instanceof Uint8Array ? buffer : new Uint8Array(buffer);
  if (bytes.length === 0) throw new AllDecodeError("empty", "文件是空的，没有可解码的内容。");
  if (bytes.length > ALL_MAX_DATA_LENGTH) {
    throw new AllDecodeError(
      "too-large",
      `文件 ${(bytes.length / 1024).toFixed(0)} KB 超过站端单文件上限 ${ALL_MAX_DATA_LENGTH / 1024} KB，请确认是不是选错了文件。`,
    );
  }

  const spaces: number[] = [];
  const scanLimit = Math.min(HEADER_SCAN_LIMIT, bytes.length);
  for (let index = 0; index < scanLimit; index += 1) {
    if (bytes[index] === 0x20) {
      spaces.push(index);
      if (spaces.length === SPACE_COUNT) break;
    }
  }
  if (spaces.length < SPACE_COUNT) {
    throw new AllDecodeError(
      "header",
      `头部格式不对：前 ${scanLimit} 字节里找不到 ${SPACE_COUNT} 个分隔空格，可能不是站端 .all 录波。`,
    );
  }

  const lastSpace = spaces[SPACE_COUNT - 1]!;
  let payloadStart = -1;
  const scanEnd = Math.min(bytes.length, lastSpace + HEADER_SCAN_LIMIT);
  for (let index = lastSpace; index < scanEnd; index += 1) {
    if (bytes[index] === 0x0a) {
      payloadStart = index + 1;
      break;
    }
  }
  if (payloadStart < 0 || payloadStart >= bytes.length) {
    throw new AllDecodeError("payload", "头部没有以换行结束，无法确定二进制数据起点。");
  }

  const payloadBytes = bytes.length - payloadStart;
  if (payloadBytes % 6 !== 0) {
    throw new AllDecodeError(
      "payload",
      `数据区长度 ${payloadBytes} 不是 6 的整数倍（差 ${payloadBytes % 6} 字节），头部偏移可能不对。`,
    );
  }
  const sampleCount = payloadBytes / 6;
  if (sampleCount <= 0) {
    throw new AllDecodeError("no-data", "数据区点数为 0，文件里没有录波样点。");
  }

  const mode: AllDecodeMode = sampleCount < 32769 ? "packed12" : "int16";
  const interleaved = new Array<number>((sampleCount + ALL_PADDING_POINTS) * 3).fill(0);
  if (mode === "packed12") {
    for (let index = 0; index < sampleCount; index += 1) {
      const base = payloadStart + index * 6;
      const a0 = bytes[base]!;
      const a1 = bytes[base + 1]!;
      const b0 = bytes[base + 2]!;
      const b1 = bytes[base + 3]!;
      const c0 = bytes[base + 4]!;
      const c1 = bytes[base + 5]!;
      const out = index * 3;
      interleaved[out] = ((a1 << 4) | a0) - 0x800;
      interleaved[out + 1] = ((b1 << 4) | b0) - 0x800;
      interleaved[out + 2] = ((c1 << 4) | c0) - 0x800;
    }
  } else {
    const view = new DataView(bytes.buffer, bytes.byteOffset + payloadStart, sampleCount * 6);
    for (let index = 0; index < sampleCount * 3; index += 1) {
      interleaved[index] = view.getInt16(index * 2, true);
    }
  }

  const stationNo = parseIntField(bytes, 0, spaces[0]!);
  const lineNo = parseIntField(bytes, spaces[0]!, spaces[1]!);
  const year = parseIntField(bytes, spaces[1]!, spaces[2]!);
  const month = parseIntField(bytes, spaces[2]!, spaces[3]!);
  const day = parseIntField(bytes, spaces[3]!, spaces[4]!);
  const hour = parseIntField(bytes, spaces[4]!, spaces[5]!);
  const minute = parseIntField(bytes, spaces[5]!, spaces[6]!);
  const second = parseIntField(bytes, spaces[6]!, spaces[7]!);
  const microSecond = parseStringField(bytes, spaces[7]!, spaces[8]!);
  const gpsFrequency = parseStringField(bytes, spaces[8]!, spaces[9]!);
  const gpsFlag = parseIntField(bytes, spaces[9]!, spaces[10]!);
  const startupType = parseIntField(bytes, spaces[11]!, spaces[12]!);
  parseFloatField(bytes, spaces[12]!, spaces[13]!);

  const hasDate = year > 0 && month > 0 && day > 0;
  const micro = microSecond.replace(/[^\d]/g, "").slice(0, 6);
  const timestamp = hasDate
    ? `${year}-${twoDigits(month)}-${twoDigits(day)} ${twoDigits(hour)}:${twoDigits(minute)}:${twoDigits(second)}${micro ? `.${micro}` : ""}`
    : "";
  const headerText = parseStringField(bytes, 0, Math.max(0, payloadStart - 1));

  return {
    fileName,
    stationNo,
    lineNo,
    timestamp,
    gpsFlag,
    gpsFrequency,
    startupType,
    sampleCount,
    paddedCount: sampleCount + ALL_PADDING_POINTS,
    mode,
    sampleRateHz: sampleRateFromFrequency(gpsFrequency),
    interleaved,
    headerText,
  };
}

/** 把解码结果压成一行可展示的摘要（列表与提示条共用）。 */
export function allSummaryText(decoded: DecodedAll): string {
  const rate = decoded.sampleRateHz ? ` · ${(decoded.sampleRateHz / 1000).toFixed(2)} kHz` : "";
  const station = decoded.stationNo ? `站号 ${decoded.stationNo}` : "站号未知";
  const line = decoded.lineNo ? `线路 ${decoded.lineNo}` : "线路未知";
  return `${station} / ${line} · ${decoded.sampleCount} 点 × 3 相${rate} · ${decoded.mode === "packed12" ? "12bit 打包" : "int16"}`;
}
