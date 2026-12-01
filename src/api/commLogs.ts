import type { Tone } from "../state/operational.ts";

/**
 * docx 817 段 227「通讯异常容错」的前端读法。
 *
 * 采集端把链路事件（连接、断开、重连安排、重连成功、报文过滤、命令丢弃）实时上报，
 * 平台只追加不改写。时间以采集端上报的时刻为准，服务端另记入库时刻。
 */
export type CommLog = {
  log_id: string;
  link_id: string;
  device_id: string | null;
  transport: string;
  event: string;
  phase: string | null;
  reason: string | null;
  detail: string | null;
  occurred_at: string;
  recorded_at: string;
};

export type CommLogSummary = {
  total: number;
  by_event: Record<string, number>;
  latest_occurred_at: string | null;
};

export type CommLogList = {
  records: CommLog[];
  total: number;
  summary: CommLogSummary | null;
  caliber: string | null;
};

/** 事件名 → 中文标签与语气，界面不直接展示英文事件码。 */
const EVENT_LABELS: Record<string, { text: string; tone: Tone }> = {
  connected: { text: "链路连接", tone: "normal" },
  disconnected: { text: "链路断开", tone: "warning" },
  connect_failed: { text: "连接失败", tone: "error" },
  reconnect_scheduled: { text: "安排重连", tone: "warning" },
  reconnect_succeeded: { text: "重连成功", tone: "normal" },
  closed: { text: "链路关闭", tone: "unknown" },
  frame_filtered: { text: "报文过滤", tone: "warning" },
  // docx 段 42：帧级接收校验计数（累计快照，非故障事件）。
  frame_stats: { text: "帧级计数", tone: "normal" },
  command_discarded: { text: "命令丢弃", tone: "warning" },
};

/** 事件名 → 中文标签与语气；未知事件按「未知事件」展示，不猜语气。 */
export function commEventLabel(event: string): { text: string; tone: Tone } {
  return EVENT_LABELS[event] ?? { text: `未知事件（${event}）`, tone: "unknown" };
}

/** 传输类型 → 中文名。 */
export function transportLabel(transport: string): string {
  if (transport === "serial") return "串口";
  if (transport === "tcp") return "TCP";
  return "未知";
}

export type CommLogFilters = { linkId: string; event: string };

/** 按界面筛选条件拼查询串：空值不发，保持服务端默认分页。 */
export function commLogQueryPath(filters: CommLogFilters, limit = 20): string {
  const params = new URLSearchParams();
  params.set("limit", String(limit));
  const linkId = filters.linkId.trim();
  if (linkId) params.set("link_id", linkId);
  const event = filters.event.trim();
  if (event) params.set("event", event);
  return `/api/v2/links/comm-logs?${params.toString()}`;
}

/** 一条事件是否算「需要关注的通讯故障」。帧级计数是周期快照，不算故障。 */
export function isCommFault(log: CommLog): boolean {
  if (log.event === "frame_stats") return false;
  return log.event !== "connected" && log.event !== "reconnect_succeeded";
}

/** 列表摘要 → 一句中文概述，供页面顶部提示。 */
export function commLogHeadline(list: CommLogList | null): string {
  if (!list) return "通讯日志尚未加载";
  if (list.total === 0) return "暂无通讯日志：采集端尚无链路事件上报";
  const faults = list.records.filter(isCommFault).length;
  const latest = list.summary?.latest_occurred_at ?? list.records[0]?.occurred_at ?? "—";
  return `共 ${list.total} 条链路事件，当前页故障类 ${faults} 条；最近 ${latest}`;
}
