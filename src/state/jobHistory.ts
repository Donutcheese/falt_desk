/**
 * 异步任务最近记录（进程内存，G-07 同类约束：不写 localStorage/sessionStorage/IndexedDB）。
 * 接口形状对齐 `origin/cursor/grok-ui-front-p1` 的 `features/shared/jobHistory.ts`，供 front-code 迁移。
 * 后端任务历史 HTTP 就绪后改为接口拉取（API-GAP needs_backend）。
 */

import { viewDatabaseId } from "../runtime/databaseContext.ts";

export type JobHistoryEntry = {
  job_id: string;
  kind: string;
  status: string;
  created_at: string;
};

const MAX_ENTRIES = 50;

export type JobHistoryStore = {
  pushJobHistory(entry: JobHistoryEntry): void;
  readJobHistory(): JobHistoryEntry[];
  clear(): void;
};

export function createJobHistoryStore(): JobHistoryStore {
  const buckets = new Map<string, JobHistoryEntry[]>();
  const currentKey = () => viewDatabaseId() ?? "unset";

  return {
    pushJobHistory(entry) {
      const key = currentKey();
      const list = buckets.get(key) ?? [];
      buckets.set(key, [entry, ...list.filter((item) => item.job_id !== entry.job_id)].slice(0, MAX_ENTRIES));
    },
    readJobHistory() {
      return [...(buckets.get(currentKey()) ?? [])];
    },
    clear() {
      buckets.clear();
    },
  };
}
