import { useCallback, useSyncExternalStore } from "react";
import { useAppSession, type PageSessionSlice } from "../../state/index.ts";
import { subscribeDatabase, viewDatabaseId } from "../../runtime/databaseContext.ts";

function applyPageSessionPatch(cur: PageSessionSlice, partial: Partial<PageSessionSlice>): PageSessionSlice {
  const next: PageSessionSlice = { ...cur, ...partial };
  if (partial.filters !== undefined) {
    next.filters = { ...(cur.filters ?? {}), ...partial.filters };
  }
  if (partial.formDrafts !== undefined) {
    next.formDrafts = { ...(cur.formDrafts ?? {}), ...partial.formDrafts };
  }
  return next;
}

/** 读取 linker 页内内存 store（G-07；不写 Web Storage）。 */
export function usePageSessionSlice(
  pageId: string,
): [PageSessionSlice, (patch: Partial<PageSessionSlice>) => void, () => PageSessionSlice] {
  const { pageSessions } = useAppSession();
  const databaseId = useSyncExternalStore(subscribeDatabase, viewDatabaseId, viewDatabaseId);
  const store = pageSessions.storeFor(pageId === "shell" ? pageId : `${pageId}:${databaseId ?? "unset"}`);
  const slice = useSyncExternalStore(store.subscribe, store.get, store.get);
  const readLatest = useCallback(() => store.get(), [store]);
  const patch = useCallback(
    (partial: Partial<PageSessionSlice>) => {
      store.set(applyPageSessionPatch(store.get(), partial));
    },
    [store],
  );
  return [slice, patch, readLatest];
}
