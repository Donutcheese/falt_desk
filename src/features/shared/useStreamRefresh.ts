/**
 * 事件驱动的轻量刷新：订阅 SSE 总线，命中指定事件类型时去抖调用 `refresh`。
 * 只做“重新取数”，不做本地状态合并——列表/详情仍以自己的加载函数为准，
 * 避免事件乱序把界面改脏。默认只认数据变更事件（见 events-bus.isRefreshEvent）。
 */
import { useEffect, useRef } from "react";
import { isRefreshEvent, subscribeStreamItems, subscribeStreamResync } from "../../state/events-bus.ts";

export function useStreamRefresh(
  refresh: () => void,
  types?: readonly string[],
  debounceMs = 400,
) {
  const latest = useRef(refresh);
  latest.current = refresh;

  useEffect(() => {
    let timer: number | null = null;
    const schedule = () => {
      if (timer !== null) return;
      timer = window.setTimeout(() => {
        timer = null;
        latest.current();
      }, debounceMs);
    };
    const offItems = subscribeStreamItems((item) => {
      if (!isRefreshEvent(item)) return;
      if (types && !types.includes(item.type)) return;
      schedule();
    });
    const offResync = subscribeStreamResync(schedule);
    return () => {
      offItems();
      offResync();
      if (timer !== null) window.clearTimeout(timer);
    };
  }, [types, debounceMs]);
}
