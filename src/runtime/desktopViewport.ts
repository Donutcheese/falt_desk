/**
 * 桌面壳视口适配（在原版基准视口上按 uiScale 等比缩放，默认 1.1 倍）。
 *
 * 原版基准视口 `baseW`：
 * - 当未缩放自然宽度 `naturalW < 1440 * 0.94`（如 225% DPI 窄视口 ~728px）时，原版补到 `1440`；
 * - 当大屏自然宽度 `naturalW >= 1440 * 0.94`（如 2K/4K 屏 ~2400px）时，原版不缩，即 `baseW = naturalW`。
 *
 * 在原版基础上放大 `uiScale`（默认 1.1 倍）等价于令目标布局宽 `target = max(1200, baseW / uiScale)`，
 * 通过自校正迭代测量 `documentElement.clientWidth`，无论 WebView2 指数为 1 还是 2 均精确收敛到 1.1 倍。
 */
const BASE_VIEWPORT = 1440;
const TOLERANCE = 0.94;
const MIN_SAFE_LAYOUT_WIDTH = 1200;

export const UI_SCALE_MIN = 0.9;
export const UI_SCALE_MAX = 1.6;
export const UI_SCALE_STEP = 0.05;
export const UI_SCALE_DEFAULT = 1.1;
const UI_SCALE_KEY = "fl.ui-scale.v3";

const DEAD_BAND = 0.015;
const MAX_ITERATIONS = 4;
const SETTLE_MS = 100;
const FACTOR_MIN = 0.5;
const FACTOR_MAX = 2.4;
const DEFAULT_EXPONENT = 2;

/** 系统 DPI（施加缩放后 devicePixelRatio 会变，首次测到就记住）。 */
let systemDpr = 0;
/** 上一次施加的 WebView 缩放比例。 */
let appliedFactor = 1;
/** 实测到的当前环境 WebView 缩放指数（w ∝ f^-e）。 */
let observedExponent = DEFAULT_EXPONENT;

/** innerWidth 可能是物理像素的桌面壳环境。 */
export function isPhysicalViewport(width: number, dpr: number, screenWidth: number): boolean {
  if (dpr <= 1.4 || screenWidth <= 0) return false;
  return Math.abs(width - screenWidth) < screenWidth * 0.12;
}

/** 物理 CSS 视口宽（未施加缩放时应有的视口，不受当前 zoom 影响）。 */
export function cssViewportWidth(): number {
  if (typeof window === "undefined") return 0;
  const inner = window.innerWidth || 0;
  const dpr = window.devicePixelRatio || 1;
  if (!systemDpr) systemDpr = dpr * appliedFactor;
  const physical = inner * appliedFactor;
  return physical / (systemDpr || dpr);
}

// ---------- 纯函数 ----------

function clamp(value: number, min: number, max: number): number {
  return Math.max(min, Math.min(max, value));
}

/** 把任意输入规整为合法 uiScale（0.9~1.6，步长 0.05）。 */
export function normalizeUiScale(value: number): number {
  if (!Number.isFinite(value)) return UI_SCALE_DEFAULT;
  const stepped = Math.round(value / UI_SCALE_STEP) * UI_SCALE_STEP;
  return Math.round(clamp(stepped, UI_SCALE_MIN, UI_SCALE_MAX) * 100) / 100;
}

/** 计算在原版基准宽度上施加 uiScale 后的目标布局宽。 */
export function computeScaledTargetWidth(naturalWidth: number, uiScale: number): number {
  const safeScale = normalizeUiScale(uiScale);
  const baseWidth = naturalWidth > 0 && naturalWidth < BASE_VIEWPORT * TOLERANCE ? BASE_VIEWPORT : Math.max(BASE_VIEWPORT, naturalWidth);
  return Math.max(MIN_SAFE_LAYOUT_WIDTH, baseWidth / safeScale);
}

/** 自校正一步：布局宽 w 偏离目标 T 时，返回新的缩放因子（限制在 [0.5, 2.4]）。 */
export function nextZoomFactor(f: number, w: number, target: number, exponent = DEFAULT_EXPONENT): number {
  if (!(f > 0) || !(w > 0) || !(target > 0)) return clamp(Number.isFinite(f) && f > 0 ? f : 1, FACTOR_MIN, FACTOR_MAX);
  const e = Number.isFinite(exponent) && exponent > 0 ? exponent : DEFAULT_EXPONENT;
  return clamp(f * Math.pow(w / target, 1 / e), FACTOR_MIN, FACTOR_MAX);
}

/** 由两次 (f,w) 观测估计指数 e = -ln(w1/w0)/ln(f1/f0)；限制 [0.5,3]，不合法回退 2。 */
export function estimateExponent(f0: number, w0: number, f1: number, w1: number): number {
  if (!(f0 > 0 && w0 > 0 && f1 > 0 && w1 > 0)) return DEFAULT_EXPONENT;
  const df = Math.log(f1 / f0);
  if (Math.abs(df) < 1e-3) return DEFAULT_EXPONENT;
  const e = -Math.log(w1 / w0) / df;
  if (!Number.isFinite(e) || e <= 0) return DEFAULT_EXPONENT;
  return clamp(e, 0.5, 3);
}

/** 布局宽是否已在目标死区内。 */
export function isWithinDeadBand(w: number, target: number): boolean {
  return Math.abs(w - target) / target < DEAD_BAND;
}

// ---------- uiScale 偏好 ----------

const listeners = new Set<() => void>();

export function getUiScale(): number {
  try {
    const raw = typeof localStorage !== "undefined" ? localStorage.getItem(UI_SCALE_KEY) : null;
    if (raw === null) return UI_SCALE_DEFAULT;
    return normalizeUiScale(Number(raw));
  } catch {
    return UI_SCALE_DEFAULT;
  }
}

export function subscribeUiScale(cb: () => void): () => void {
  listeners.add(cb);
  return () => {
    listeners.delete(cb);
  };
}

/** 写入偏好并立即重算缩放。 */
export function setUiScale(next: number): void {
  const value = normalizeUiScale(next);
  try {
    localStorage.setItem(UI_SCALE_KEY, String(value));
  } catch {
    // 存储不可用时仅本次会话生效。
  }
  listeners.forEach((cb) => cb());
  scheduleFit(0);
}

// ---------- 缩放执行 ----------

type ZoomInvoker = (factor: number) => Promise<boolean>;

function desktopZoomInvoker(): ZoomInvoker | null {
  const tauri = (window as Window & { __TAURI__?: { core?: { invoke?: (cmd: string, args?: unknown) => Promise<unknown> } } }).__TAURI__;
  const invoke = tauri?.core?.invoke;
  if (!invoke) return null;
  return async (factor: number) => Boolean(await invoke("desktop_set_zoom", { factor }));
}

function applyCssZoom(zoom: number): void {
  document.documentElement.style.zoom = String(zoom);
  const body = document.body.style;
  body.width = `${Math.round(100 / zoom)}vw`;
  body.height = `${Math.round(100 / zoom)}vh`;
  body.overflow = "hidden";
  const mount = document.getElementById("root");
  if (mount) {
    mount.style.width = "100%";
    mount.style.height = "100%";
  }
}

function wait(ms: number): Promise<void> {
  return new Promise((resolve) => window.setTimeout(resolve, ms));
}

function layoutWidth(): number {
  return document.documentElement.clientWidth || 0;
}

/** 估算当前窗口在 f=1（未缩放）时的自然 CSS 布局宽。 */
function currentNaturalLayoutWidth(): number {
  const w = layoutWidth();
  if (!w) return 0;
  if (Math.abs(appliedFactor - 1) < 1e-3) return w;
  return w * Math.pow(appliedFactor, observedExponent);
}

/** 纯浏览器：只缩小，不放大。 */
function fitBrowserShrinkOnly(): number {
  const viewport = cssViewportWidth();
  if (!viewport || viewport >= BASE_VIEWPORT * TOLERANCE) {
    if (appliedFactor !== 1) {
      appliedFactor = 1;
      document.documentElement.style.zoom = "";
      window.dispatchEvent(new Event("resize"));
    }
    return 1;
  }
  const zoom = Math.round(clamp(Math.sqrt(viewport / BASE_VIEWPORT), FACTOR_MIN, 1) * 1000) / 1000;
  if (Math.abs(zoom - appliedFactor) < 0.004) return appliedFactor;
  appliedFactor = zoom;
  applyCssZoom(zoom);
  window.dispatchEvent(new Event("resize"));
  return zoom;
}

/** 返回实际采用的比例。缺省按原版基准视口放大 `getUiScale()` 倍（默认 1.2 倍）。 */
export async function fitDesktopViewport(explicitTarget?: number): Promise<number> {
  if (typeof window === "undefined" || typeof document === "undefined") return 1;
  const invoker = desktopZoomInvoker();
  if (!invoker) return fitBrowserShrinkOnly();

  const naturalW = currentNaturalLayoutWidth();
  if (!naturalW) return appliedFactor;
  const target = explicitTarget ?? computeScaledTargetWidth(naturalW, getUiScale());

  let prev: { f: number; w: number } | null = null;
  let changed = false;
  for (let i = 0; i < MAX_ITERATIONS; i += 1) {
    const w = layoutWidth();
    if (!w || isWithinDeadBand(w, target)) break;
    if (prev && Math.abs(Math.log(appliedFactor / prev.f)) > 1e-3) {
      observedExponent = estimateExponent(prev.f, prev.w, appliedFactor, w);
    }
    const next = Math.round(nextZoomFactor(appliedFactor, w, target, observedExponent) * 1000) / 1000;
    if (Math.abs(next - appliedFactor) < 0.003) break;
    prev = { f: appliedFactor, w };
    if (!(await invoker(next))) break;
    appliedFactor = next;
    changed = true;
    await wait(SETTLE_MS);
    if (Math.abs(layoutWidth() - w) < 1) break;
  }
  if (changed) window.dispatchEvent(new Event("resize"));
  return appliedFactor;
}

let timer = 0;
let running = false;
let pending = false;

function runFit(): void {
  if (running) {
    pending = true;
    return;
  }
  running = true;
  void fitDesktopViewport().finally(() => {
    running = false;
    if (pending) {
      pending = false;
      runFit();
    }
  });
}

function scheduleFit(delay: number): void {
  if (typeof window === "undefined") return;
  window.clearTimeout(timer);
  timer = window.setTimeout(runFit, delay);
}

/** 启动时挂一次；窗口尺寸/DPI 变化时去抖重算。 */
export function installDesktopViewportFit(): void {
  if (typeof window === "undefined") return;
  if (document.readyState === "complete") runFit();
  else window.addEventListener("load", runFit, { once: true });
  window.addEventListener("resize", () => scheduleFit(220));
}
