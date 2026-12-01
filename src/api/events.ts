import type { EventStreamItem } from "../../../contracts/types/v2.ts";
import { subscribeDatabase } from "../runtime/databaseContext.ts";
import type { Clock } from "../runtime/deps.ts";
import { systemClock } from "../runtime/deps.ts";
import type { DataState, StateReason } from "../state/anchors.ts";
import { notifyMemorySessionUnauthorized } from "./memory-session.ts";
import { ApiError, isV2ErrorBody } from "./errors.ts";

export const EVENTS_BACKOFF_INITIAL_MS = 1_000;
export const EVENTS_BACKOFF_MAX_MS = 30_000;

export type EventsShellState = {
  state: DataState;
  reasons: StateReason[];
  message: string;
};

export type EventHandlers = {
  onItem?(item: EventStreamItem): void;
  onResyncRequired?(): void;
  onRevision?(entityId: string, revision: number): void;
};

export function parseSseChunks(buffer: string): { events: string[]; rest: string } {
  const parts = buffer.split("\n\n");
  const rest = parts.pop() ?? "";
  return { events: parts, rest };
}

export function parseSseEvent(raw: string): { data: string | null } {
  const lines = raw.split("\n");
  const dataLines: string[] = [];
  for (const line of lines) {
    if (line.startsWith(":")) continue;
    if (line.startsWith("data:")) {
      dataLines.push(line.slice(5).trimStart());
    }
  }
  if (!dataLines.length) return { data: null };
  return { data: dataLines.join("\n") };
}

export function createEventStream(cfg: {
  baseUrl: string;
  getToken: () => string | null;
  getDatabaseId?: () => string | null;
  getGeneration?: () => number;
  canReadEvents: () => boolean;
  fetch?: typeof fetch;
  clock?: Clock;
  handlers?: EventHandlers;
}): {
  start(): void;
  stop(): void;
  getShellState(): EventsShellState;
  subscribeShell(fn: (s: EventsShellState) => void): () => void;
} {
  const fetchFn = cfg.fetch ?? fetch;
  const clock = cfg.clock ?? systemClock;
  let cursor: string | null = null;
  const cursors = new Map<string, string | null>();
  let backoff = EVENTS_BACKOFF_INITIAL_MS;
  let stopped = true;
  let reconnectHandle: unknown = null;
  let cursorInvalidRetried = false;
  const revisions = new Map<string, Map<string, number>>();
  let activeController: AbortController | null = null;
  let activeReader: ReadableStreamDefaultReader<Uint8Array> | null = null;
  let unsubscribeDatabase: (() => void) | null = null;
  let loopGeneration = 0;

  let shell: EventsShellState = {
    state: "real",
    reasons: [],
    message: "",
  };
  const shellListeners = new Set<(s: EventsShellState) => void>();

  function setShell(next: EventsShellState) {
    shell = next;
    for (const l of shellListeners) l(shell);
  }

  function dispatchItem(item: EventStreamItem) {
    if ("type" in item && item.type === "resync_required") {
      cursor = null;
      cfg.handlers?.onResyncRequired?.();
      return;
    }
    if ("cursor" in item && typeof item.cursor === "string") {
      cursor = item.cursor;
      cursors.set(cfg.getDatabaseId?.() ?? "", item.cursor);
    }
    if ("entity_id" in item && typeof item.revision === "number") {
      const regionKey = cfg.getDatabaseId?.() ?? "";
      const regionRevisions = revisions.get(regionKey) ?? new Map<string, number>();
      revisions.set(regionKey, regionRevisions);
      const prev = regionRevisions.get(item.entity_id) ?? -1;
      if (item.revision <= prev) return;
      regionRevisions.set(item.entity_id, item.revision);
      cfg.handlers?.onRevision?.(item.entity_id, item.revision);
    }
    cfg.handlers?.onItem?.(item);
  }

  async function connectOnce(): Promise<"ok" | "auth" | "forbidden" | "cursor_invalid" | "error"> {
    if (!cfg.canReadEvents()) {
      setShell({ state: "denied", reasons: ["forbidden"], message: "无事件流权限" });
      return "forbidden";
    }
    const token = cfg.getToken();
    const regionKey = cfg.getDatabaseId?.() ?? "";
    const generation = cfg.getGeneration?.() ?? 0;
    cursor = cursors.get(regionKey) ?? null;
    const url = new URL(`${cfg.baseUrl.replace(/\/$/, "")}/api/v2/events`);
    if (cursor) url.searchParams.set("after", cursor);
    const headers = new Headers();
    if (token) headers.set("authorization", `Bearer ${token}`);
    if (regionKey) headers.set("X-Database-Id", regionKey);
    headers.set("accept", "text/event-stream");

    activeController?.abort();
    activeController = new AbortController();
    const res = await fetchFn(url.toString(), { headers, signal: activeController.signal });
    if (res.status === 401) {
      notifyMemorySessionUnauthorized();
      setShell({ state: "denied", reasons: ["unauthorized"], message: "会话已失效" });
      return "auth";
    }
    if (res.status === 403) {
      setShell({ state: "denied", reasons: ["forbidden"], message: "无事件流权限" });
      return "forbidden";
    }
    if (res.status === 422) {
      const text = await res.text();
      let code: string | null = null;
      try {
        const j = JSON.parse(text);
        if (isV2ErrorBody(j)) code = j.code;
      } catch {
        code = null;
      }
      if (code === "cursor_invalid") return "cursor_invalid";
      setShell({ state: "error", reasons: ["http_error"], message: "事件流请求失败" });
      return "error";
    }
    if (!res.ok || !res.body) {
      setShell({ state: "error", reasons: ["http_error"], message: "实时事件已断开，正在重连" });
      return "error";
    }

    backoff = EVENTS_BACKOFF_INITIAL_MS;
    setShell({ state: "real", reasons: [], message: "" });

    const reader = res.body.getReader();
    activeReader = reader;
    const decoder = new TextDecoder();
    let buf = "";
    while (true) {
      if ((cfg.getGeneration?.() ?? 0) !== generation || (cfg.getDatabaseId?.() ?? "") !== regionKey) {
        await reader.cancel();
        return "ok";
      }
      const { done, value } = await reader.read();
      if (done) {
        if ((cfg.getGeneration?.() ?? 0) !== generation || (cfg.getDatabaseId?.() ?? "") !== regionKey) {
          return "ok";
        }
        break;
      }
      buf += decoder.decode(value, { stream: true });
      const { events, rest } = parseSseChunks(buf);
      buf = rest;
      for (const ev of events) {
        if ((cfg.getGeneration?.() ?? 0) !== generation || (cfg.getDatabaseId?.() ?? "") !== regionKey) {
          return "ok";
        }
        const { data } = parseSseEvent(ev);
        if (!data) continue;
        try {
          dispatchItem(JSON.parse(data) as EventStreamItem);
        } catch {
          // 跳过坏帧
        }
      }
    }
    setShell({ state: "failed", reasons: ["network"], message: "实时事件已断开，正在重连" });
    return "error";
  }

  function scheduleReconnect(generation: number) {
    if (stopped || generation !== loopGeneration) return;
    reconnectHandle = clock.setTimeout(() => {
      reconnectHandle = null;
      if (!stopped && generation === loopGeneration) void runLoop(generation);
    }, backoff);
    backoff = Math.min(backoff * 2, EVENTS_BACKOFF_MAX_MS);
  }

  function beginGeneration() {
    loopGeneration += 1;
    const generation = loopGeneration;
    if (reconnectHandle !== null) {
      clock.clearTimeout(reconnectHandle);
      reconnectHandle = null;
    }
    activeController?.abort();
    void activeReader?.cancel();
    if (!stopped) void runLoop(generation);
  }

  async function runLoop(generation: number) {
    if (stopped || generation !== loopGeneration) return;
    try {
      const outcome = await connectOnce();
      if (stopped || generation !== loopGeneration) return;
      // 会话失效与权限不足属于「终止」状态：不再自动重连，但必须把 stopped 复位，
      // 否则外部再次 start() 会被当成「已经在跑」直接忽略——首屏未登录时开流被判
      // forbidden，登录成功后事件流就永久静默（轮 41 修复的产线缺陷）。
      if (outcome === "auth" || outcome === "forbidden") {
        stopped = true;
        return;
      }
      if (outcome === "cursor_invalid") {
        if (!cursorInvalidRetried) {
          cursor = null;
          cursors.set(cfg.getDatabaseId?.() ?? "", null);
          cursorInvalidRetried = true;
          void runLoop(generation);
          return;
        }
        setShell({ state: "error", reasons: ["http_error"], message: "事件游标无效" });
        return;
      }
      cursorInvalidRetried = false;
      if (outcome === "ok") {
        void runLoop(generation);
        return;
      }
      scheduleReconnect(generation);
    } catch (e) {
      if (stopped || generation !== loopGeneration) return;
      if (e instanceof ApiError && e.kind === "aborted") return;
      const aborted = (e instanceof DOMException && e.name === "AbortError") || (e instanceof Error && e.name === "AbortError");
      if (aborted) {
        if (generation === loopGeneration) void runLoop(generation);
        return;
      }
      setShell({ state: "failed", reasons: ["network"], message: "实时事件已断开，正在重连" });
      scheduleReconnect(generation);
    }
  }

  return {
    start() {
      if (!stopped) return;
      stopped = false;
      unsubscribeDatabase?.();
      unsubscribeDatabase = subscribeDatabase(() => {
        beginGeneration();
      });
      beginGeneration();
    },
    stop() {
      stopped = true;
      loopGeneration += 1;
      if (reconnectHandle !== null) clock.clearTimeout(reconnectHandle);
      unsubscribeDatabase?.();
      unsubscribeDatabase = null;
      activeController?.abort();
      void activeReader?.cancel();
    },
    getShellState: () => shell,
    subscribeShell(fn) {
      shellListeners.add(fn);
      fn(shell);
      return () => shellListeners.delete(fn);
    },
  };
}
