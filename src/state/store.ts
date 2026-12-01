/**
 * 跨页保留与账号隔离：供 front-code 迁移后注入各页 store。
 * 不读写 localStorage 存 token（T07-0）。
 */

export type PageStateStore<T> = {
  get(): T;
  set(partial: Partial<T>): void;
  subscribe(fn: (value: T) => void): () => void;
  reset(): void;
};

function deepFreeze<T>(value: T): T {
  if (value === null || typeof value !== "object") {
    return value;
  }
  Object.freeze(value);
  if (Array.isArray(value)) {
    for (const item of value) {
      deepFreeze(item);
    }
    return value;
  }
  for (const key of Object.keys(value as object)) {
    const child = (value as Record<string, unknown>)[key];
    if (child !== null && typeof child === "object" && !Object.isFrozen(child)) {
      deepFreeze(child);
    }
  }
  return value;
}

function freezeSnapshot<T>(source: T): T {
  return deepFreeze(structuredClone(source) as T);
}

export function createPageStateStore<T>(initial: T): PageStateStore<T> {
  let value = structuredClone(initial) as T;
  let cachedSnapshot = freezeSnapshot(value);
  const listeners = new Set<(v: T) => void>();

  const notify = () => {
    for (const l of listeners) l(cachedSnapshot);
  };

  return {
    get() {
      return cachedSnapshot;
    },
    set(partial) {
      value = { ...value, ...partial };
      cachedSnapshot = freezeSnapshot(value);
      notify();
    },
    subscribe(fn) {
      listeners.add(fn);
      return () => listeners.delete(fn);
    },
    reset() {
      value = structuredClone(initial) as T;
      cachedSnapshot = freezeSnapshot(value);
      notify();
    },
  };
}

/** 登出或切换账号时清空命名空间缓存（波形列表、故障选中等）。 */
export function createAccountCache() {
  const buckets = new Map<string, unknown>();

  return {
    set<T>(key: string, value: T) {
      buckets.set(key, value);
    },
    get<T>(key: string): T | undefined {
      return buckets.get(key) as T | undefined;
    },
    clearAll() {
      buckets.clear();
    },
    clearPrefix(prefix: string) {
      for (const key of [...buckets.keys()]) {
        if (key.startsWith(prefix)) buckets.delete(key);
      }
    },
  };
}

export type AccountCache = ReturnType<typeof createAccountCache>;
