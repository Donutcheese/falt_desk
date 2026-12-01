import type { Clock } from "../runtime/deps.ts";
import { systemClock } from "../runtime/deps.ts";
import type { ToastKind } from "./anchors.ts";

export type { ToastKind };

export type ToastItem = {
  id: string;
  kind: ToastKind;
  text: string;
};

type PauseSource = "hover" | "focus";

type InternalToast = ToastItem & {
  remainingMs: number;
  paused: Set<PauseSource>;
  timer: unknown | null;
};

export function createToastQueue(cfg: { clock: Clock; maxVisible?: number }) {
  const clock = cfg.clock;
  const maxVisible = cfg.maxVisible ?? 3;
  let items: InternalToast[] = [];
  const listeners = new Set<(list: ToastItem[]) => void>();

  function emit() {
    const snapshot = items.map(({ id, kind, text }) => ({ id, kind, text }));
    for (const l of listeners) l(snapshot);
  }

  function duration(kind: ToastKind) {
    return kind === "danger" ? 8000 : 4000;
  }

  function schedule(item: InternalToast) {
    if (item.paused.size > 0) return;
    if (item.timer !== null) clock.clearTimeout(item.timer);
    item.timer = clock.setTimeout(() => dismiss(item.id), item.remainingMs);
  }

  function push(kind: ToastKind, text: string, id = crypto.randomUUID()) {
    const item: InternalToast = {
      id,
      kind,
      text,
      remainingMs: duration(kind),
      paused: new Set(),
      timer: null,
    };
    items = [item, ...items].slice(0, maxVisible);
    emit();
    schedule(item);
  }

  function pause(id: string, source: PauseSource) {
    const item = items.find((t) => t.id === id);
    if (!item || item.paused.has(source)) return;
    item.paused.add(source);
    if (item.timer !== null) {
      clock.clearTimeout(item.timer);
      item.timer = null;
    }
  }

  function resume(id: string, source: PauseSource) {
    const item = items.find((t) => t.id === id);
    if (!item || !item.paused.has(source)) return;
    item.paused.delete(source);
    if (item.paused.size === 0) schedule(item);
  }

  function dismiss(id: string) {
    const item = items.find((t) => t.id === id);
    if (item && item.timer !== null) clock.clearTimeout(item.timer);
    items = items.filter((t) => t.id !== id);
    emit();
  }

  return {
    push,
    pause,
    resume,
    dismiss,
    subscribe(fn: (list: ToastItem[]) => void) {
      listeners.add(fn);
      fn(items.map(({ id, kind, text }) => ({ id, kind, text })));
      return () => {
        listeners.delete(fn);
      };
    },
  };
}

export type ToastQueue = ReturnType<typeof createToastQueue>;

export const defaultToastQueue = createToastQueue({ clock: systemClock });
