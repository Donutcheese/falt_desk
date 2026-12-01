// 需求①（工业级稳定性）：指标采样历史的前端解析与展示口径。
//
// 后端按固定间隔把系统指标落一行标量（默认 60 秒），读不到的计数是 null——这里必须
// 保留 null 语义，不能把 null 画成 0（0 会被读成「真的很低」）。

export type MetricHistoryFetch = <T>(
  path: string,
  token: string,
  init?: RequestInit,
) => Promise<{
  ok: boolean;
  data?: T;
  failure?: { status: number; message: string };
}>;

export const METRIC_HISTORY_CALIBER =
  "指标由服务端按固定间隔采样落库（默认 60 秒一条、保留 7 天），这里只读回看最近窗口。读不到的计数显示为「—」，不写成 0。告警状态跳变会写一条审计（action=system.alert），可在审计日志里追溯。";

export const METRIC_HISTORY_REFRESH_MS = 30_000;
export const METRIC_HISTORY_MINUTES = 60;
export const METRIC_HISTORY_LIMIT = 120;

export interface MetricSample {
  sampledAt: string;
  uptimeSeconds: number;
  inflight: number;
  poolSize: number;
  poolIdle: number;
  poolMax: number;
  faultsTotal: number | null;
  quarantinePending: number | null;
  latencyUploadP95Ms: number | null;
  latencyProcessP95Ms: number | null;
  timeoutTotal: number;
  rejectedTotal: number;
  rateLimitedTotal: number;
  connectionsActive: number;
  alertsWarn: number;
  alertsCritical: number;
}

export interface MetricHistory {
  samples: MetricSample[];
  count: number;
  minutes: number;
  limit: number;
  generatedAt: string;
}

function numberOrNull(value: unknown): number | null {
  if (typeof value === "number" && Number.isFinite(value)) return value;
  if (typeof value === "string" && value.trim() !== "") {
    const parsed = Number(value);
    if (Number.isFinite(parsed)) return parsed;
  }
  return null;
}

function numberOrZero(value: unknown): number {
  return numberOrNull(value) ?? 0;
}

/** 一条采样：时间与标量缺失就丢掉整行（不猜），可选计数缺失保留 null。 */
export function parseMetricSample(raw: unknown): MetricSample | null {
  if (!raw || typeof raw !== "object") return null;
  const row = raw as Record<string, unknown>;
  const sampledAt = typeof row.sampled_at === "string" ? row.sampled_at : "";
  if (!sampledAt) return null;
  return {
    sampledAt,
    uptimeSeconds: numberOrZero(row.uptime_seconds),
    inflight: numberOrZero(row.inflight),
    poolSize: numberOrZero(row.pool_size),
    poolIdle: numberOrZero(row.pool_idle),
    poolMax: numberOrZero(row.pool_max),
    faultsTotal: numberOrNull(row.faults_total),
    quarantinePending: numberOrNull(row.quarantine_pending),
    latencyUploadP95Ms: numberOrNull(row.latency_upload_p95_ms),
    latencyProcessP95Ms: numberOrNull(row.latency_process_p95_ms),
    timeoutTotal: numberOrZero(row.timeout_total),
    rejectedTotal: numberOrZero(row.rejected_total),
    rateLimitedTotal: numberOrZero(row.rate_limited_total),
    connectionsActive: numberOrZero(row.connections_active),
    alertsWarn: numberOrZero(row.alerts_warn),
    alertsCritical: numberOrZero(row.alerts_critical),
  };
}

export function parseMetricHistory(raw: unknown): MetricHistory | null {
  if (!raw || typeof raw !== "object") return null;
  const body = raw as Record<string, unknown>;
  if (!Array.isArray(body.samples)) return null;
  const samples: MetricSample[] = [];
  for (const item of body.samples) {
    const parsed = parseMetricSample(item);
    if (parsed) samples.push(parsed);
  }
  return {
    samples,
    count: numberOrZero(body.count) || samples.length,
    minutes: numberOrZero(body.minutes) || METRIC_HISTORY_MINUTES,
    limit: numberOrZero(body.limit) || METRIC_HISTORY_LIMIT,
    generatedAt: typeof body.generated_at === "string" ? body.generated_at : "",
  };
}

/** 采样时间只显示到秒（UTC 原样），前端不做本地时区换算以免与后端口径打架。 */
export function formatSampleTime(sampledAt: string): string {
  if (!sampledAt) return "—";
  const match = sampledAt.match(/^(\d{4}-\d{2}-\d{2})T(\d{2}:\d{2}:\d{2})/);
  if (match) return `${match[1]} ${match[2]}`;
  return sampledAt;
}

/** 运行时长给人看：不到 1 小时显示分钟，超过 1 天显示天+小时。 */
export function formatUptime(seconds: number): string {
  if (!Number.isFinite(seconds) || seconds <= 0) return "—";
  const total = Math.floor(seconds);
  if (total < 60) return `${total} 秒`;
  if (total < 3_600) return `${Math.floor(total / 60)} 分钟`;
  if (total < 86_400) {
    const hours = Math.floor(total / 3_600);
    const minutes = Math.floor((total % 3_600) / 60);
    return `${hours} 小时 ${minutes} 分`;
  }
  const days = Math.floor(total / 86_400);
  const hours = Math.floor((total % 86_400) / 3_600);
  return `${days} 天 ${hours} 小时`;
}

export function formatMillis(value: number | null): string {
  if (value === null) return "—";
  return `${value.toFixed(1)} ms`;
}

export function metricSampleAlertText(sample: MetricSample): string {
  if (sample.alertsCritical > 0) return `critical ${sample.alertsCritical}`;
  if (sample.alertsWarn > 0) return `warn ${sample.alertsWarn}`;
  return "ok";
}

export function metricHistoryHeadline(history: MetricHistory): string {
  if (history.count === 0) {
    return `最近 ${history.minutes} 分钟还没有采样：采样器每 60 秒落一条，稍等再刷新（保留 7 天）。`;
  }
  const latest = history.samples[history.samples.length - 1];
  const span = `${formatSampleTime(history.samples[0].sampledAt)} → ${formatSampleTime(latest.sampledAt)}`;
  return `最近 ${history.minutes} 分钟共 ${history.count} 条采样（${span}）；最新一条运行 ${formatUptime(latest.uptimeSeconds)}、在途 ${latest.inflight}、连接池 ${latest.poolSize}/${latest.poolMax}。`;
}

export async function fetchMetricHistory(
  fetchJson: MetricHistoryFetch,
  token: string,
  minutes: number = METRIC_HISTORY_MINUTES,
  limit: number = METRIC_HISTORY_LIMIT,
): Promise<MetricHistory> {
  const path = `/api/v2/system/metrics/history?minutes=${minutes}&limit=${limit}`;
  const result = await fetchJson<unknown>(path, token);
  if (!result.ok) {
    throw new Error(
      result.failure?.message || `读取指标采样失败（HTTP ${result.failure?.status ?? 0}）`,
    );
  }
  const parsed = parseMetricHistory(result.data);
  if (!parsed) throw new Error("指标采样返回结构不符合契约");
  return parsed;
}
