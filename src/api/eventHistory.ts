// 轮 55：事件历史回放（补 capability.events.replay 缺口）。
//
// SSE /api/v2/events 只推订阅之后的增量；这个模块补「打开页面之前发生了什么」：
// 一次性 JSON 快照、按 id 倒序、可用事件游标向更旧翻页。
import type { EventHistoryResponse, EventStreamItem } from "../../../contracts/types/v2.ts";

export type { EventHistoryResponse, EventStreamItem };

export const EVENT_HISTORY_PATH = "/api/v2/events/history";
export const EVENT_HISTORY_PAGE_SIZE = 50;

export type EventHistoryItem = EventStreamItem;
export type EventTypeCount = EventHistoryResponse["types"][number];

export function eventHistoryPath(options: {
  limit?: number;
  before?: string | null;
  type?: string | null;
} = {}): string {
  const params = new URLSearchParams();
  params.set("limit", String(options.limit ?? EVENT_HISTORY_PAGE_SIZE));
  if (options.before) params.set("before", options.before);
  if (options.type) params.set("type", options.type);
  return `${EVENT_HISTORY_PATH}?${params.toString()}`;
}

/** 已知事件类型的中文名；未知类型原样带出，不猜。 */
const TYPE_LABEL: Record<string, string> = {
  "wave.receiving": "波形接收中",
  "wave.ready": "波形就绪",
  "wave.failed": "波形失败",
  "job.changed": "任务状态变化",
  "review.changed": "人工复核变化",
  "resync_required": "需要重新同步",
  "link.changed": "链路状态变化",
};

export function typeLabel(type: string): string {
  return TYPE_LABEL[type] ?? type;
}

/** 「共 N 条事件（wave.ready 3 条）…」——总数按当前过滤口径说清楚。 */
export function historyTotalText(response: EventHistoryResponse, shown: number): string {
  const total = response.total;
  const scope = response.items.length !== total ? `，当前显示 ${shown} 条` : "";
  return `共 ${total} 条事件${scope}`;
}

/** 类型下拉的选项文案：全部事件 + 每种类型带条数。 */
export function typeOptions(response: EventHistoryResponse | null): Array<{ value: string; text: string }> {
  const options = [{ value: "", text: "全部事件" }];
  for (const item of response?.types ?? []) {
    options.push({ value: item.type, text: `${typeLabel(item.type)}（${item.type}） · ${item.count} 条` });
  }
  return options;
}

/** 事件时间统一显示成香港时间 `YYYY-MM-DD HH:mm:ss`；解析不了就原样带出，不吞数据。 */
export function formatOccurredAt(value: string): string {
  if (!value) return "—";
  const ms = Date.parse(value);
  if (Number.isNaN(ms)) return value;
  // sv-SE 的格式天然是 `YYYY-MM-DD HH:mm:ss`，不需要手工拼补零。
  return new Intl.DateTimeFormat("sv-SE", {
    timeZone: "Asia/Hong_Kong",
    year: "numeric",
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
    hour12: false,
  }).format(new Date(ms));
}

/** 单行摘要：类型中文名、实体、时间。 */
export function rowText(item: EventHistoryItem): { type: string; entity: string; occurredAt: string } {
  if (!("type" in item)) {
    return { type: "未知事件", entity: "—", occurredAt: "—" };
  }
  const raw = item as { type?: string; entity_id?: string; occurred_at?: string };
  return {
    type: typeLabel(String(raw.type ?? "")),
    entity: String(raw.entity_id ?? "—"),
    occurredAt: formatOccurredAt(String(raw.occurred_at ?? "")),
  };
}

/** payload 只做只读展示：折叠成一行，最多 200 字符，不展开原始采样。 */
export function payloadPreview(item: EventHistoryItem): string {
  if (!("payload" in item) || item.payload === undefined) return "—";
  const text = JSON.stringify(item.payload);
  if (!text || text === "{}") return "—";
  return text.length > 200 ? `${text.slice(0, 200)}…` : text;
}

/** 下一页提示：没有游标说明已经到最早一页。 */
export function nextPageHint(response: EventHistoryResponse | null): string {
  if (!response) return "";
  return response.next_cursor ? "还有更早的事件" : "已经到最早一页";
}

const REASON_TEXT: Record<string, string> = {
  cursor_invalid: "翻页游标格式不对：请刷新列表后重新加载",
  cursor_expired: "游标已过期或被清理：请从最新一页重新加载",
  invalid_type: "事件类型写法不合法",
  unauthorized: "登录已失效，请重新登录",
  forbidden: "当前账号没有事件读取权限",
};

export function eventHistoryErrorText(reason: string | undefined, fallback: string): string {
  if (!reason) return fallback;
  return REASON_TEXT[reason] ?? fallback;
}

export const EVENT_HISTORY_CALIBER =
  "历史与实时流读同一张事件表，游标同源；历史按时间倒序分页，翻页游标取上一页最后一条。" +
  "可读范围受事件保留策略约束（至少最近 10000 条或 24 小时，以先到者为准），被清理的游标会要求从最新一页重来。" +
  "事件是通知，不是数据库提交证据。";
