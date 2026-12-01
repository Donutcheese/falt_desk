import { useCallback, useEffect, type RefObject } from "react";
import { usePageSessionSlice } from "./usePageSessionSlice.ts";

/** 页内筛选字段（G-07 内存）。 */
export function useSessionFilters<T extends Record<string, string | number | boolean | null | undefined>>(
  pageId: string,
  defaults: T,
): [T, (key: keyof T, value: string | number | boolean) => void] {
  const [slice, patch, readLatest] = usePageSessionSlice(pageId);
  const merged = { ...defaults, ...(slice.filters as Partial<T> | undefined) } as T;
  const setFilter = useCallback(
    (key: keyof T, value: string | number | boolean) => {
      const name = String(key);
      if (Object.is(readLatest().filters?.[name], value)) return;
      patch({ filters: { [name]: value } });
    },
    [patch, readLatest],
  );
  return [merged, setFilter];
}

export function useSessionSelectedId(pageId: string, defaultId = ""): [string, (id: string) => void] {
  const [slice, patch] = usePageSessionSlice(pageId);
  const id = slice.selectedId ?? defaultId;
  const setId = useCallback((v: string) => patch({ selectedId: v }), [patch]);
  return [id, setId];
}

export function useSessionOffset(pageId: string, defaultOffset = 0): [number, (n: number) => void] {
  const [slice, patch] = usePageSessionSlice(pageId);
  const offset = slice.offset ?? defaultOffset;
  const setOffset = useCallback((n: number) => patch({ offset: n }), [patch]);
  return [offset, setOffset];
}

export function useSessionActiveTab(pageId: string, defaultTab: string): [string, (tab: string) => void] {
  const [slice, patch] = usePageSessionSlice(pageId);
  const tab = slice.activeTab ?? defaultTab;
  const setTab = useCallback((next: string) => patch({ activeTab: next }), [patch]);
  return [tab, setTab];
}

/** 表单草稿（不含密码/token）。 */
export function useFormDraftString(
  pageId: string,
  draftKey: string,
  fallback = "",
): [string, (value: string) => void, () => void] {
  const [slice, patch, readLatest] = usePageSessionSlice(pageId);
  const drafts = (slice.formDrafts ?? {}) as Record<string, string>;
  const value = drafts[draftKey] ?? fallback;
  const setValue = useCallback(
    (next: string) => {
      const latestDrafts = (readLatest().formDrafts ?? {}) as Record<string, string>;
      patch({ formDrafts: { ...latestDrafts, [draftKey]: next } });
    },
    [patch, readLatest, draftKey],
  );
  const clear = useCallback(() => {
    const latestDrafts = { ...(readLatest().formDrafts ?? {}) } as Record<string, string>;
    delete latestDrafts[draftKey];
    patch({ formDrafts: latestDrafts });
  }, [patch, readLatest, draftKey]);
  return [value, setValue, clear];
}

export function useFormDraftJson<T>(
  pageId: string,
  draftKey: string,
  fallback: T,
): [T, (value: T) => void] {
  const [slice, patch, readLatest] = usePageSessionSlice(pageId);
  const drafts = (slice.formDrafts ?? {}) as Record<string, T>;
  const value = drafts[draftKey] ?? fallback;
  const setValue = useCallback(
    (next: T) => {
      const latestDrafts = (readLatest().formDrafts ?? {}) as Record<string, T>;
      patch({ formDrafts: { ...latestDrafts, [draftKey]: next } });
    },
    [patch, readLatest, draftKey],
  );
  return [value, setValue];
}

/** 列表区域滚动位置。 */
export function useSessionScroll(pageId: string, ref: RefObject<HTMLElement | null>) {
  const [slice, patch] = usePageSessionSlice(pageId);
  useEffect(() => {
    const el = ref.current;
    if (el && typeof slice.scrollTop === "number") el.scrollTop = slice.scrollTop;
  }, [ref, slice.scrollTop]);

  return useCallback(() => {
    const el = ref.current;
    if (el) patch({ scrollTop: el.scrollTop });
  }, [patch, ref]);
}
