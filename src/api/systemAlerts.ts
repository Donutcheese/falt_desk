// 需求①（工业级稳定性）：系统阈值告警的前端解析与展示口径。
//
// 后端按快照现算全部阈值规则（目前 13 条，ok / warn / critical），这里只读展示，不在前端重算阈值——
// 阈值以服务端为准，前端只负责把「哪条红了、具体数字是什么」摆清楚。

export type SystemAlertsFetch = <T>(
  path: string,
  token: string,
  init?: RequestInit,
) => Promise<{
  ok: boolean;
  data?: T;
  failure?: { status: number; message: string };
}>;

export const SYSTEM_ALERTS_CALIBER =
  "告警按阈值现算，state 只有 ok / warn / critical；阈值与判定都在服务端，这里只读展示、不发通知、也不能在这里改阈值。规则变化会写审计（action=system.alert），可在「运行采样」或审计日志里追溯。";

export const SYSTEM_ALERTS_REFRESH_MS = 15_000;

export type AlertState = "ok" | "warn" | "critical";

export interface SystemAlert {
  code: string;
  label: string;
  state: AlertState;
  detail: string;
  metric: string;
}

export interface SystemAlerts {
  alerts: SystemAlert[];
  critical: number;
  warn: number;
  ok: number;
  generatedAt: string;
}

export function isAlertState(value: unknown): value is AlertState {
  return value === "ok" || value === "warn" || value === "critical";
}

/** 一条告警：机器码与状态缺一整条丢弃（不猜状态）。 */
export function parseSystemAlert(raw: unknown): SystemAlert | null {
  if (!raw || typeof raw !== "object") return null;
  const row = raw as Record<string, unknown>;
  const code = typeof row.code === "string" ? row.code : "";
  if (!code || !isAlertState(row.state)) return null;
  return {
    code,
    label: typeof row.label === "string" && row.label ? row.label : code,
    state: row.state,
    detail: typeof row.detail === "string" ? row.detail : "",
    metric: typeof row.metric === "string" ? row.metric : "",
  };
}

export function parseSystemAlerts(raw: unknown): SystemAlerts | null {
  if (!raw || typeof raw !== "object") return null;
  const body = raw as Record<string, unknown>;
  if (!Array.isArray(body.alerts)) return null;
  const alerts: SystemAlert[] = [];
  for (const item of body.alerts) {
    const parsed = parseSystemAlert(item);
    if (parsed) alerts.push(parsed);
  }
  const count = (value: unknown, fallback: number) =>
    typeof value === "number" && Number.isFinite(value) ? value : fallback;
  const critical = alerts.filter((alert) => alert.state === "critical").length;
  const warn = alerts.filter((alert) => alert.state === "warn").length;
  return {
    alerts,
    critical: count(body.critical, critical),
    warn: count(body.warn, warn),
    ok: count(body.ok, alerts.length - critical - warn),
    generatedAt: typeof body.generated_at === "string" ? body.generated_at : "",
  };
}

/** 排序：critical → warn → ok；同档按机器码稳定排序（刷新时不跳动）。 */
export function sortAlerts(alerts: SystemAlert[]): SystemAlert[] {
  const rank: Record<AlertState, number> = { critical: 0, warn: 1, ok: 2 };
  return [...alerts].sort((left, right) => {
    const byState = rank[left.state] - rank[right.state];
    if (byState !== 0) return byState;
    return left.code.localeCompare(right.code);
  });
}

export function alertTone(state: AlertState): "normal" | "warning" | "error" | "unknown" {
  if (state === "ok") return "normal";
  if (state === "warn") return "warning";
  return "error";
}

export function alertStateLabel(state: AlertState): string {
  if (state === "ok") return "正常";
  if (state === "warn") return "警告";
  return "严重";
}

export function systemAlertsHeadline(alerts: SystemAlerts): string {
  const total = alerts.alerts.length;
  if (total === 0) return "服务端没有返回任何告警规则：先确认 api 版本是否带阈值判定。";
  return `共 ${total} 条规则：严重 ${alerts.critical}、警告 ${alerts.warn}、正常 ${alerts.ok}。阈值在服务端现算，本页只读。`;
}

/** 只把「不正常的」挑出来，给首页/角标用。 */
export function activeAlerts(alerts: SystemAlerts): SystemAlert[] {
  return sortAlerts(alerts.alerts.filter((alert) => alert.state !== "ok"));
}

export async function fetchSystemAlerts(
  fetchJson: SystemAlertsFetch,
  token: string,
): Promise<SystemAlerts> {
  const result = await fetchJson<unknown>("/api/v2/system/alerts", token);
  if (!result.ok) {
    throw new Error(
      result.failure?.message || `读取系统告警失败（HTTP ${result.failure?.status ?? 0}）`,
    );
  }
  const parsed = parseSystemAlerts(result.data);
  if (!parsed) throw new Error("系统告警返回结构不符合契约");
  return parsed;
}
