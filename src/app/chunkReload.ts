// 按需加载的失败兜底（轮 29 把页面拆成按需 chunk 之后新增的风险面）。
// 动态 import 拉不到 chunk 时 Promise 直接 reject，React.lazy 拿不到组件，整页白屏；
// 这里只做三件事：认出「这是资源没下全」、最多自动刷一次以免死循环、给出可读的中文处置提示。

export const CHUNK_RELOAD_KEY = "grok-ui.chunk-reload-at";
export const CHUNK_RELOAD_WINDOW_MS = 30_000;

// 浏览器与 Vite/Rollup 的报错文案各不相同，这里只收「资源没下全」这一类的原话。
const CHUNK_ERROR_NEEDLES = [
  "failed to fetch dynamically imported module",
  "error loading dynamically imported module",
  "importing a module script failed",
  "failed to load module script",
  "loading chunk",
  "chunkloaderror",
];

export function isChunkLoadError(error: unknown): boolean {
  const message = error instanceof Error ? error.message : typeof error === "string" ? error : "";
  const text = message.toLowerCase();
  return CHUNK_ERROR_NEEDLES.some((needle) => text.includes(needle));
}

export type ReloadStorage = {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
  removeItem(key: string): void;
};

export interface ChunkReloadOptions {
  storage: ReloadStorage;
  reload: () => void;
  now?: () => number;
}

export interface PreloadErrorTarget {
  addEventListener(type: string, listener: (event: Event) => void): void;
}

// 读不到或读数坏掉时按「第一次」处理：自动刷新只是替用户省一次点击，不该因为存储不可用就把页面卡死。
export function shouldAutoReload(storage: ReloadStorage, now: number = Date.now()): boolean {
  try {
    const raw = storage.getItem(CHUNK_RELOAD_KEY);
    if (!raw) return true;
    const last = Number.parseInt(raw, 10);
    if (!Number.isFinite(last)) return true;
    return now - last > CHUNK_RELOAD_WINDOW_MS;
  } catch {
    return true;
  }
}

export function markReloadAttempt(storage: ReloadStorage, now: number = Date.now()): void {
  try {
    storage.setItem(CHUNK_RELOAD_KEY, String(now));
  } catch {
    // 隐私模式或禁用存储：刷新本身仍能继续，标记写不进去只会让下次再自动刷一次。
  }
}

export function clearReloadAttempt(storage: ReloadStorage): void {
  try {
    storage.removeItem(CHUNK_RELOAD_KEY);
  } catch {
    // 同上，清不掉不影响功能。
  }
}

export function chunkRecoveryHint(isChunkError: boolean): string {
  return isChunkError
    ? "页面资源没有下载完整：通常是前端刚换过产物、浏览器还拿着旧的入口文件。重新加载一次就能拿到新产物。"
    : "页面在渲染时抛出了错误。可以先重新加载；如果反复出现，请保留下面的错误摘要并告知运维，后端日志里同一时间点的请求会对应上。";
}

// Vite 在 <link rel="modulepreload"> 失败时派发 vite:preloadError（动态 import 不走这条路，由 ErrorBoundary 兜）。
// 两条路径共用同一枚「30 秒内只自动刷一次」的标记，避免互相触发形成刷新死循环。
// 注意：这里**不能** event.preventDefault()。Vite 的预加载助手是 `a().catch(m)`：m 在 defaultPrevented 时
// 正常返回 undefined，会把本该 reject 的 chunk 错误吞成 resolve(undefined)，惰性工厂随即报
// 「Cannot read properties of undefined」这种与资源无关的 TypeError，失去分类依据（轮 30 的 e2e 抓到就是这一条）。
export function installChunkReloadHandlers(target: PreloadErrorTarget, options: ChunkReloadOptions): void {
  const now = options.now ?? (() => Date.now());
  target.addEventListener("vite:preloadError", () => {
    if (!shouldAutoReload(options.storage, now())) return;
    markReloadAttempt(options.storage, now());
    options.reload();
  });
}
