/** 每个浏览器标签页自己的地区。不写入跨窗口共享存储，也不保存数据库口令。 */

const KEY = "fl-view-database-id";
let generation = 0;
const listeners = new Set<() => void>();

function memoryStore() {
  const memory = new Map<string, string>();
  return {
    getItem: (key: string) => memory.get(key) ?? null,
    setItem: (key: string, value: string) => {
      memory.set(key, value);
    },
    removeItem: (key: string) => {
      memory.delete(key);
    },
  };
}

const fallback = memoryStore();

function storage() {
  if (typeof sessionStorage === "undefined") return fallback;
  return sessionStorage;
}

export function viewDatabaseId(): string | null {
  return storage().getItem(KEY);
}

export function databaseGeneration(): number {
  return generation;
}

export function subscribeDatabase(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

/** 切换地区时递增代次。旧请求和旧事件必须用返回前的代次判断，迟到则丢弃。 */
export function switchDatabase(databaseId: string | null): number {
  generation += 1;
  if (databaseId) storage().setItem(KEY, databaseId);
  else storage().removeItem(KEY);
  for (const listener of listeners) listener();
  return generation;
}

export function sameView(generationAtStart: number, databaseId: string | null): boolean {
  return generationAtStart === generation && viewDatabaseId() === databaseId;
}
