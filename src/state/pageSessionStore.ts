import { createPageStateStore, type PageStateStore } from "./store.ts";

/**
 * CTO 11:46 + G-07（front-designer，**CTO 已采纳**）：筛选、排序、选中、分页、滚动、
 * **页内 tab**、**未提交表单草稿**、**壳层主导航视图** — 均仅进程内存；
 * 禁止 localStorage / sessionStorage / IndexedDB；登出或切换账号清空。
 *
 * `viewGeneration` / `lastFetchedGeneration`：回到页面时 bump，配合 RequestScope 代际防护重拉数据。
 */

/** 壳层当前九页导航（对应 #84 `App.tsx` 的 `grok-ui.view`，仅存内存）。 */
export const SHELL_NAV_PAGE_ID = "shell.nav" as const;

export type PageSessionSlice = {
  filters?: Record<string, unknown>;
  sort?: string;
  selectedId?: string;
  offset?: number;
  limit?: number;
  scrollTop?: number;
  /** 壳层主导航 `ViewId`（仅 `pageId === SHELL_NAV_PAGE_ID` 使用） */
  activeView?: string;
  /** G-07：页内 tab（如 fault list|alarms） */
  activeTab?: string;
  /** G-07：未提交表单草稿，键为区域 id（如 fault.review） */
  formDrafts?: Record<string, unknown>;
  /** 页面进入/回到前台时递增，触发重拉判定 */
  viewGeneration?: number;
  /** 已成功提交到 UI 的数据代际（≤ viewGeneration 时仍可能需重拉） */
  lastFetchedGeneration?: number;
};

const EMPTY: PageSessionSlice = {
  viewGeneration: 0,
  lastFetchedGeneration: 0,
};

type Bucket = Map<string, PageStateStore<PageSessionSlice>>;

export function createPageSessionRegistry() {
  let accountKey = "";
  const buckets: Bucket = new Map();

  function resetForAccount(nextAccountKey: string) {
    if (nextAccountKey === accountKey) return;
    accountKey = nextAccountKey;
    buckets.clear();
  }

  function clearAll() {
    accountKey = "";
    buckets.clear();
  }

  function storeFor(pageId: string): PageStateStore<PageSessionSlice> {
    let store = buckets.get(pageId);
    if (!store) {
      const initial: PageSessionSlice =
        pageId === SHELL_NAV_PAGE_ID ? { ...EMPTY, activeView: "fault" } : { ...EMPTY };
      store = createPageStateStore(initial);
      buckets.set(pageId, store);
    }
    return store;
  }

  /** 路由/tab 再次可见时调用：bump 代际，页面应比对并重拉。 */
  function notifyPageEntered(pageId: string) {
    const s = storeFor(pageId);
    const cur = s.get();
    s.set({ viewGeneration: (cur.viewGeneration ?? 0) + 1 });
  }

  /** 某区域 fetch 成功后标记，避免重复重拉。 */
  function markFetched(pageId: string, generation: number) {
    const s = storeFor(pageId);
    const cur = s.get();
    const last = cur.lastFetchedGeneration ?? 0;
    if (generation > last) {
      s.set({ lastFetchedGeneration: generation });
    }
  }

  function shouldRefetch(pageId: string): boolean {
    const { viewGeneration = 0, lastFetchedGeneration = 0 } = storeFor(pageId).get();
    return viewGeneration > lastFetchedGeneration;
  }

  return {
    storeFor,
    resetForAccount,
    clearAll,
    getAccountKey: () => accountKey,
    notifyPageEntered,
    markFetched,
    shouldRefetch,
  };
}

export type PageSessionRegistry = ReturnType<typeof createPageSessionRegistry>;
