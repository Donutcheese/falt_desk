/**
 * 用户新增需求④「设备总览：遥测量 + 在线状态灯」的数据源。
 *
 * 后端 `GET /api/v2/devices/overview`（权限 `devices.read`）把台账、在线证据表
 * `device_presence` 与实时库 `device_working_status` 的装置并集起来，一台一行：
 * 在线三态、最近证据时间与来源、最新工况遥测。
 *
 * 口径（与后端 `caliber` 一致）：在线是**平台侧融合判定**——最后一次心跳/工况/波形上报
 * 距今不超过阈值即在线；有上报但超时是「离线」；从未上报是「未知」，单列不并进离线。
 * 本平台没有工频电压字段，装置没上报的量测不补 0，页面显示「—」。
 */

import { batteryText, currentText, temperatureText, type DeviceWorkingStatus } from "./deviceRealtime.ts";
import type { Tone } from "../state/operational.ts";

export type DeviceOverviewState = "online" | "offline" | "unknown";

export type DeviceOverviewRow = {
  device_id: string;
  line_id: string | null;
  line_name: string | null;
  state: DeviceOverviewState;
  age_seconds: number | null;
  last_seen_at: string | null;
  last_evidence: string | null;
  protocol: string | null;
  last_seen_unparsable: boolean;
  telemetry: DeviceWorkingStatus | null;
};

export type DeviceOverviewCounts = {
  online: number;
  offline: number;
  unknown: number;
  total: number;
};

export type DeviceOverviewPage = {
  records: DeviceOverviewRow[];
  total: number;
  filtered_total: number;
  offset: number;
  limit: number;
  counts: DeviceOverviewCounts;
  timeout_seconds: number;
  caliber: string;
  generated_at: string | null;
};

export type DeviceOverviewQuery = {
  state?: DeviceOverviewState | "";
  keyword?: string;
  offset?: number;
  limit?: number;
};

/** 页面说明口径：与后端 `caliber` 同义，避免两处文案漂移。 */
export const DEVICE_OVERVIEW_CALIBER =
  "在线 = 最后一次心跳 / 工况上报 / 波形入库距今没有超过在线判定门限（默认 180 秒）；有上报但已超时算「离线」，从来没上报过算「未知」——两者现场含义不同，不合并。遥测取装置工况报文里的最新值，装置没上报的量测显示「—」，本平台没有工频电压这一项。";

const STATE_LABELS: Record<DeviceOverviewState, string> = {
  online: "在线",
  offline: "离线",
  unknown: "未知",
};

const EVIDENCE_LABELS: Record<string, string> = {
  working_status: "工况上报",
  wave: "波形入库",
};

const PROTOCOL_LABELS: Record<string, string> = {
  g30: "表 G.30",
  "gbt-frame": "GBT 帧",
};

export function isDeviceOverviewState(value: unknown): value is DeviceOverviewState {
  return value === "online" || value === "offline" || value === "unknown";
}

export function deviceStateLabel(state: DeviceOverviewState): string {
  return STATE_LABELS[state];
}

/** 状态灯色调：在线正常、离线异常、未知待确认（未知 ≠ 离线，不能用红色吓人）。 */
export function deviceStateTone(state: DeviceOverviewState): Tone {
  if (state === "online") return "normal";
  if (state === "offline") return "error";
  return "unknown";
}

/** 「多久以前」：秒级给秒、分钟级给分钟，未知给「—」而不是 0 秒前。 */
export function deviceAgeText(ageSeconds: number | null | undefined): string {
  if (ageSeconds === null || ageSeconds === undefined) return "—";
  if (!Number.isFinite(ageSeconds) || ageSeconds < 0) return "—";
  if (ageSeconds < 60) return `${Math.round(ageSeconds)} 秒前`;
  if (ageSeconds < 3600) return `${Math.round(ageSeconds / 60)} 分钟前`;
  if (ageSeconds < 86_400) return `${Math.round(ageSeconds / 3600)} 小时前`;
  return `${Math.round(ageSeconds / 86_400)} 天前`;
}

/** 证据来源与协议标记：只翻已知取值，其余原样显示代码。 */
export function deviceEvidenceText(row: Pick<DeviceOverviewRow, "last_evidence" | "protocol" | "last_seen_unparsable">): string {
  if (row.last_seen_unparsable) return "证据时间无法解析（按未知处理）";
  const evidence = row.last_evidence ? EVIDENCE_LABELS[row.last_evidence] ?? row.last_evidence : "—";
  if (!row.protocol) return evidence;
  const protocol = PROTOCOL_LABELS[row.protocol] ?? row.protocol;
  return `${evidence} · ${protocol}`;
}

/** 遥测一行：三个量测保持协议原文单位，缺失显示「─」。 */
export function telemetrySummary(telemetry: DeviceWorkingStatus | null | undefined): string {
  if (!telemetry) return "—";
  return [
    `电池 ${batteryText(telemetry.battery_mv)}`,
    `温度 ${temperatureText(telemetry.temperature_c)}`,
    `电流 ${currentText(telemetry.current_a)}`,
  ].join(" · ");
}

/** 拼查询串：空关键字/空状态不带上，offset 0 也不带，便于日志里看清用户到底筛了什么。 */
export function deviceOverviewQuery(query: DeviceOverviewQuery = {}): string {
  const params = new URLSearchParams();
  if (query.state && isDeviceOverviewState(query.state)) params.set("state", query.state);
  const keyword = query.keyword?.trim();
  if (keyword) params.set("keyword", keyword);
  if (Number.isSafeInteger(query.offset) && (query.offset ?? 0) > 0) params.set("offset", String(query.offset));
  if (Number.isSafeInteger(query.limit) && (query.limit ?? 0) > 0) params.set("limit", String(query.limit));
  const suffix = params.toString();
  return suffix ? `/api/v2/devices/overview?${suffix}` : "/api/v2/devices/overview";
}

/** 抬头：三态计数 + 阈值，先给结论再给明细。 */
export function deviceOverviewHeadline(page: DeviceOverviewPage | null): string {
  if (!page) return "设备总览未加载";
  const { counts } = page;
  if (counts.total === 0) {
    return "台账里还没有装置：先在「设备配置 / 参数库」登记装置，或让装置上报一次工况 / 波形。";
  }
  return `共 ${counts.total} 台：在线 ${counts.online}、离线 ${counts.offline}、未知 ${counts.unknown}；在线判定门限 ${page.timeout_seconds} 秒。`;
}

function isCount(value: unknown): value is number {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
}

function isNullableString(value: unknown): value is string | null {
  return value === null || typeof value === "string";
}

/** 只接受契约承诺的形状：计数与分页字段必须齐；单行脏了只丢那一行。 */
export function parseDeviceOverview(raw: unknown): DeviceOverviewPage | null {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
  const body = raw as Record<string, unknown>;
  const counts = body.counts;
  if (!counts || typeof counts !== "object" || Array.isArray(counts)) return null;
  const counters = counts as Record<string, unknown>;
  if (!isCount(counters.online) || !isCount(counters.offline) || !isCount(counters.unknown) || !isCount(counters.total)) {
    return null;
  }
  if (!Array.isArray(body.records)) return null;
  const records: DeviceOverviewRow[] = [];
  for (const item of body.records) {
    if (!item || typeof item !== "object" || Array.isArray(item)) continue;
    const entry = item as Record<string, unknown>;
    if (typeof entry.device_id !== "string" || !entry.device_id) continue;
    if (!isDeviceOverviewState(entry.state)) continue;
    const age = entry.age_seconds;
    const telemetry = entry.telemetry;
    records.push({
      device_id: entry.device_id,
      line_id: isNullableString(entry.line_id) ? entry.line_id : null,
      line_name: isNullableString(entry.line_name) ? entry.line_name : null,
      state: entry.state,
      age_seconds: typeof age === "number" && Number.isFinite(age) && age >= 0 ? age : null,
      last_seen_at: isNullableString(entry.last_seen_at) ? entry.last_seen_at : null,
      last_evidence: isNullableString(entry.last_evidence) ? entry.last_evidence : null,
      protocol: isNullableString(entry.protocol) ? entry.protocol : null,
      last_seen_unparsable: entry.last_seen_unparsable === true,
      telemetry: telemetry && typeof telemetry === "object" && !Array.isArray(telemetry)
        ? (telemetry as DeviceWorkingStatus)
        : null,
    });
  }
  return {
    records,
    total: isCount(body.total) ? body.total : records.length,
    filtered_total: isCount(body.filtered_total) ? body.filtered_total : records.length,
    offset: isCount(body.offset) ? body.offset : 0,
    limit: isCount(body.limit) ? body.limit : records.length,
    counts: {
      online: counters.online,
      offline: counters.offline,
      unknown: counters.unknown,
      total: counters.total,
    },
    timeout_seconds: isCount(body.timeout_seconds) ? body.timeout_seconds : 180,
    caliber: typeof body.caliber === "string" ? body.caliber : DEVICE_OVERVIEW_CALIBER,
    generated_at: typeof body.generated_at === "string" ? body.generated_at : null,
  };
}

/** 读不到时给一句能区分原因的话：没权限不等于服务挂了。 */
export function deviceOverviewMessage(httpStatus: number | undefined): string {
  if (httpStatus === 401) return "未登录或登录已过期，请重新登录";
  if (httpStatus === 403) return "当前账号没有「查看设备」权限（devices.read），页面只能显示已有数据";
  if (httpStatus === 503) return "台账暂不可用，设备总览读不到";
  return "设备总览暂时读不到";
}
