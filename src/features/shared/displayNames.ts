/**
 * 展示层名字翻译：把台账里的英文/编号写成运维看得懂的中文。
 *
 * 约束：只改展示，不改契约字段。原始值仍按 API 原样传输，这里只负责「怎么念给人听」。
 * 原则：能翻成中文就翻（line_007 → 7 号线路、line-a 220kV → 220kV 甲线），
 * 翻不了的（UUID、内部短码）不要原样露出，统一说「未登记」。
 */

/** 数字转中文甲乙丙……，超出范围就退回阿拉伯数字。 */
const BRANCH_ORDINAL = ["甲", "乙", "丙", "丁", "戊", "己", "庚", "辛"];

const CJK = /[\u3400-\u9fff]/;
const LINE_NUMBER_CODE = /^(?:line|ln|线路)[-_ ]?0*(\d+)$/i;
const DEVICE_NUMBER_CODE = /^(?:rtu|dev|device|unit|u|装置)[-_ ]?0*(\d+)$/i;
const STATION_NUMBER_CODE = /^(?:station|sta|st|sub|substation|站|变电站)[-_ ]?0*(\d+)$/i;
/** line-a 220kV / line_b 110kV：字母分支 + 电压等级。 */
const LINE_BRANCH_CODE = /^(?:line|ln)[-_ ]?([a-z])(?:[-_ ]?(\d+(?:\.\d+)?))\s*kv$/i;
/** 纯编号型标识（含 UUID 片段、内部短码），不面向运维。 */
const OPAQUE_CODE = /^(?:[0-9a-f]{8,}[0-9a-f-]*|[a-z]{1,4}[-_]?[a-z]{1,4}|[a-z]{1,4}[-_]?\d{1,6}|[A-Za-z0-9]{1,6})$/;

function text(value: unknown): string {
  return typeof value === "string" ? value.trim() : "";
}

function voltageNumber(raw: string): string {
  const value = Number(raw);
  return Number.isFinite(value) ? String(value) : raw;
}

/** 线路名：line_007 → 7 号线路；line-a 220kV → 220kV 甲线；中文名原样返回。 */
export function readableLineName(value: unknown): string {
  const raw = text(value);
  if (!raw) return "未登记线路";
  const numbered = raw.match(LINE_NUMBER_CODE);
  if (numbered) return `${Number(numbered[1])} 号线路`;
  const branch = raw.match(LINE_BRANCH_CODE);
  if (branch) {
    const letter = branch[1].toLowerCase();
    const ordinal = BRANCH_ORDINAL[letter.charCodeAt(0) - 97];
    const voltage = branch[2] ? `${voltageNumber(branch[2])}kV ` : "";
    return `${voltage}${ordinal ? `${ordinal}线` : `${letter.toUpperCase()} 线`}`;
  }
  if (CJK.test(raw)) return raw;
  if (OPAQUE_CODE.test(raw)) return "未登记线路";
  return raw;
}

/** 装置名：rtu-03 → 3 号装置；中文名原样返回。 */
export function readableDeviceName(value: unknown): string {
  const raw = text(value);
  if (!raw) return "未登记装置";
  const numbered = raw.match(DEVICE_NUMBER_CODE);
  if (numbered) return `${Number(numbered[1])} 号装置`;
  if (CJK.test(raw)) return raw;
  if (OPAQUE_CODE.test(raw)) return "未登记装置";
  return raw;
}

/** 场站名：station_02 → 2 号变电站；中文名原样返回。 */
export function readableStationName(value: unknown): string {
  const raw = text(value);
  if (!raw) return "";
  const numbered = raw.match(STATION_NUMBER_CODE);
  if (numbered) return `${Number(numbered[1])} 号变电站`;
  if (CJK.test(raw)) return raw;
  if (OPAQUE_CODE.test(raw)) return "";
  return raw;
}

/** 线路两端：「杨马变—红寺堡变」；缺一端就只写一端，两端都没有留空。 */
export function readableLineSpan(from: unknown, to: unknown): string {
  const start = readableStationName(from);
  const end = readableStationName(to);
  if (start && end) return `${start}—${end}`;
  return start || end;
}

/** 波形类型/来源等枚举值的中文说法。 */
export function readableEnum(value: unknown, labels: Record<string, string>, fallback = "待确认"): string {
  const raw = text(value);
  if (!raw) return fallback;
  if (labels[raw]) return labels[raw];
  if (CJK.test(raw)) return raw;
  if (OPAQUE_CODE.test(raw)) return fallback;
  return raw;
}

