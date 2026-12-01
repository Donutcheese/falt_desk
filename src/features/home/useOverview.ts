import { useCallback, useEffect, useRef, useState } from "react";
import { useAppSession } from "../../state/index.ts";
import { isRefreshEvent, subscribeStreamItems, subscribeStreamResync } from "../../state/events-bus.ts";
import type { FaultRecord, WaveRecord, PageResult } from "../shared/types";
import { faultStatsMessage, parseFaultStats, type FaultStats } from "../../api/faultStats.ts";
import { deviceOverviewMessage, parseDeviceOverview, type DeviceOverviewPage } from "../../api/deviceOverview.ts";
import { subscribeDatabase, viewDatabaseId } from "../../runtime/databaseContext.ts";
import { faultSourceQuery } from "../fault/faultSource.ts";

export type LinkRecord = { link_id: string; phase: string; configured_at?: string; last_error?: unknown; config?: { transport?: string } };
export type Slot<T> = { value?: T; status: "idle" | "loading" | "ready" | "error"; checkedAt?: number; observedAt?: number; message?: string; httpStatus?: number };
export type OverviewData = { faults: Slot<PageResult<FaultRecord>>; waves: Slot<PageResult<WaveRecord>>; pending: Slot<PageResult<FaultRecord>>; links: Slot<PageResult<LinkRecord>>; stats: Slot<FaultStats>; devices: Slot<DeviceOverviewPage> };
const empty = (): OverviewData => ({ faults: { status: "idle" }, waves: { status: "idle" }, pending: { status: "idle" }, links: { status: "idle" }, stats: { status: "idle" }, devices: { status: "idle" } });

/** 只读、限量、按会话隔离。隐藏页面停止刷新；迟到响应不能污染新会话。 */
export function useOverview() {
  const { token, principal, health, fetchJson } = useAppSession();
  const [data, setData] = useState<OverviewData>(empty);
  const [busy, setBusy] = useState(false);
  const generation = useRef(0);
  const controller = useRef<AbortController>();
  const refresh = useCallback(async () => {
    if (!token || !principal || document.hidden) return;
    if (!health.online) {
      setBusy(false);
      setData(previous => Object.fromEntries(Object.entries(previous).map(([key, slot]) => [key, slot.value ? { ...slot, status: "error", message: "服务不可用，保留上次结果" } : slot])) as OverviewData);
      return;
    }
    const current = ++generation.current;
    controller.current?.abort();
    const scope = new AbortController(); controller.current = scope;
    setBusy(true);
    const tasks = [
      ["faults", `/api/v1/operations/fault-records?${faultSourceQuery("realtime", viewDatabaseId())}`, "record_id"],
      ["waves", "/api/v2/waves?offset=0&limit=1", "wave_id"],
      ["pending", "/api/v1/operations/fault-records?offset=0&limit=1&status=pending", "record_id"],
      ["links", "/api/v2/links?offset=0&limit=1000", "link_id"],
    ] as const;
    await Promise.allSettled(tasks.map(async ([key, url, id]) => {
      setData(previous => ({ ...previous, [key]: { ...previous[key], status: "loading" } }));
      try {
        const result = await fetchJson<PageResult<Record<string, unknown>>>(url, token, { signal: scope.signal });
        if (scope.signal.aborted || current !== generation.current) return;
        const valid = result.ok && Number.isSafeInteger(result.data?.total) && result.data.total >= 0 && Array.isArray(result.data.records) && result.data.records.every(record => record && typeof record[id] === "string") && result.data.total >= result.data.records.length;
        setData(previous => ({ ...previous, [key]: valid ? { status: "ready", value: result.ok ? result.data : undefined, checkedAt: Date.now(), observedAt: Date.now() } : { ...previous[key], status: "error", observedAt: Date.now(), message: !result.ok && result.failure.status === 403 ? "当前账户无权查看" : !result.ok && result.failure.status === 503 ? "服务暂不可用" : "数据暂时无法更新", httpStatus: result.ok ? 200 : result.failure.status } } as OverviewData));
      } catch {
        if (!scope.signal.aborted && current === generation.current) setData(previous => ({ ...previous, [key]: { ...previous[key], status: "error", observedAt: Date.now(), httpStatus: 0, message: "连接检查失败，请重试" } }));
      }
    }));
    // 全库按日聚合：GET /api/v2/reports/faults（docx 817 §4.6，权限 reports.create）。
    // 与上面四份列表分开取，是因为它要按契约形状校验；权限不足时如实报「无权查看全库统计」。
    setData(previous => ({ ...previous, stats: { ...previous.stats, status: "loading" } }));
    try {
      const result = await fetchJson<unknown>("/api/v2/reports/faults", token, { signal: scope.signal });
      if (!scope.signal.aborted && current === generation.current) {
        const stats = result.ok ? parseFaultStats(result.data) : null;
        setData(previous => ({
          ...previous,
          stats: stats
            ? { status: "ready", value: stats, checkedAt: Date.now(), observedAt: Date.now() }
            : { status: "error", observedAt: Date.now(), httpStatus: result.ok ? 0 : result.failure.status, message: result.ok ? "全库统计暂时读不到，请稍后刷新" : faultStatsMessage(result.failure.status) },
        }));
      }
    } catch {
      if (!scope.signal.aborted && current === generation.current) setData(previous => ({ ...previous, stats: { status: "error", observedAt: Date.now(), httpStatus: 0, message: "连接检查失败，请重试" } }));
    }
    // 装置在线率：GET /api/v2/devices/overview（需求④，权限 devices.read）。
    // 首页「运行检查」的装置项必须读真实口径，不能再写死 unknown；只取 1 行，计数在 counts 里。
    setData(previous => ({ ...previous, devices: { ...previous.devices, status: "loading" } }));
    try {
      const result = await fetchJson<unknown>("/api/v2/devices/overview?offset=0&limit=1", token, { signal: scope.signal });
      if (!scope.signal.aborted && current === generation.current) {
        const page = result.ok ? parseDeviceOverview(result.data) : null;
        setData(previous => ({
          ...previous,
          devices: page
            ? { status: "ready", value: page, checkedAt: Date.now(), observedAt: Date.now() }
            : { status: "error", observedAt: Date.now(), httpStatus: result.ok ? 0 : result.failure.status, message: result.ok ? "装置台账读到的内容不完整" : deviceOverviewMessage(result.failure.status) },
        }));
      }
    } catch {
      if (!scope.signal.aborted && current === generation.current) setData(previous => ({ ...previous, devices: { status: "error", observedAt: Date.now(), httpStatus: 0, message: "连接检查失败，请重试" } }));
    }
    if (current === generation.current) setBusy(false);
  }, [token, principal, health.online, fetchJson]);
  useEffect(() => {
    generation.current++; controller.current?.abort(); setData(empty()); setBusy(false);
    return () => { generation.current++; controller.current?.abort(); };
  }, [token]);
  useEffect(() => {
    void refresh();
    const interval = window.setInterval(() => void refresh(), 30000);
    const visible = () => { if (!document.hidden) void refresh(); };
    document.addEventListener("visibilitychange", visible);
    return () => { window.clearInterval(interval); document.removeEventListener("visibilitychange", visible); generation.current++; controller.current?.abort(); };
  }, [refresh]);
  useEffect(() => subscribeDatabase(() => {
    generation.current++;
    controller.current?.abort();
    setData(empty());
    void refresh();
  }), [refresh]);
  // SSE 事件驱动重拉：wave.ready / review.changed / job.changed 等数据变更事件带到时，
  // 不再等 30s 轮询。同批事件合并成一次刷新，避免突发流量打爆接口。
  useEffect(() => {
    let pending: number | null = null;
    const schedule = () => {
      if (pending !== null) return;
      pending = window.setTimeout(() => { pending = null; void refresh(); }, 400);
    };
    const offItems = subscribeStreamItems((item) => { if (isRefreshEvent(item)) schedule(); });
    const offResync = subscribeStreamResync(schedule);
    return () => {
      offItems();
      offResync();
      if (pending !== null) window.clearTimeout(pending);
    };
  }, [refresh]);
  return { data, busy, refresh };
}
