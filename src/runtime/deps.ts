/** 生产默认实现；单测注入假 Clock / IdGen / Visibility（T07-0 §4.3）。 */

export interface Clock {
  now(): number;
  setTimeout(fn: () => void, ms: number): unknown;
  clearTimeout(handle: unknown): void;
}

export interface IdGen {
  newId(): string;
}

export const systemClock: Clock = {
  now: () => Date.now(),
  setTimeout: (fn, ms) => globalThis.setTimeout(fn, ms),
  clearTimeout: (h) => globalThis.clearTimeout(h as ReturnType<typeof setTimeout>),
};

export const systemIdGen: IdGen = {
  newId: () => crypto.randomUUID(),
};

export interface Visibility {
  isHidden(): boolean;
  onChange(cb: () => void): () => void;
}

export const documentVisibility: Visibility = {
  isHidden: () => document.visibilityState === "hidden",
  onChange: (cb) => {
    document.addEventListener("visibilitychange", cb);
    return () => document.removeEventListener("visibilitychange", cb);
  },
};
