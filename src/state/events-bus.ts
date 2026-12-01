/** `/api/v2/events` 的浏览器侧事件总线：会话层把 SSE 帧转发进来，页面订阅后按事件重拉数据。
 *  不持有 token、不写存储，只做进程内转发（§14 会话约束不变）。 */
import type { EventStreamItem } from "../../../contracts/types/v2.ts";

export type StreamEventHandler = (item: EventStreamItem) => void;

/** 会改变列表内容的事件；进度类（wave.receiving）不触发整页重拉。
 *  `alarm.changed` 必须在这里登记，否则 useStreamRefresh 会先被 isRefreshEvent 拦掉。 */
const REFRESH_TYPES: ReadonlySet<string> = new Set([
  "wave.ready",
  "wave.failed",
  "review.changed",
  "job.changed",
  "alarm.changed",
]);

const itemListeners = new Set<StreamEventHandler>();
const resyncListeners = new Set<() => void>();

export function publishStreamItem(item: EventStreamItem): void {
  for (const listener of [...itemListeners]) listener(item);
}

export function notifyStreamResync(): void {
  for (const listener of [...resyncListeners]) listener();
}

export function subscribeStreamItems(listener: StreamEventHandler): () => void {
  itemListeners.add(listener);
  return () => {
    itemListeners.delete(listener);
  };
}

export function subscribeStreamResync(listener: () => void): () => void {
  resyncListeners.add(listener);
  return () => {
    resyncListeners.delete(listener);
  };
}

export function isRefreshEvent(item: EventStreamItem): boolean {
  return "type" in item && REFRESH_TYPES.has(item.type);
}
