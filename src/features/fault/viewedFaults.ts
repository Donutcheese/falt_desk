import { useSyncExternalStore } from "react";

const key = "fl-viewed-map-faults";
function restore(): ReadonlySet<string> {
  try {
    const value: unknown = JSON.parse(localStorage.getItem(key) ?? "[]");
    return new Set(Array.isArray(value) ? value.filter((id): id is string => typeof id === "string") : []);
  } catch { return new Set(); }
}
let viewed = restore();
const listeners = new Set<() => void>();

export function markFaultViewed(recordId: string) {
  if (!recordId || viewed.has(recordId)) return;
  viewed = new Set([...viewed, recordId].slice(-2000));
  try { localStorage.setItem(key, JSON.stringify([...viewed])); } catch { /* 本窗口仍可消警 */ }
  for (const listener of listeners) listener();
}

function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => { listeners.delete(listener); };
}

export function useViewedFaults() {
  return useSyncExternalStore(subscribe, () => viewed);
}
