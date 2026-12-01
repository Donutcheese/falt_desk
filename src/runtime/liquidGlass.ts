/**
 * 液态玻璃（liquid glass）渲染开关与首帧装配。
 *
 * 三条渲染路径共用同一份 CSS（`styles-liquid-glass.css`），区别只在 `<html>` 上的开关：
 * - `dynamic`：桌面端现代浏览器。`backdrop-filter` 真模糊 + 高饱和 + 渐变描边；
 * - `static`：WebKitGTK（Tauri Linux / 麒麟）与系统「降低透明度」偏好。保留玻璃材质，
 *   去掉 `backdrop-filter`，靠提高填充不透明度保证文字对比度；
 * - `off`：浏览器不支持 `backdrop-filter`，或用户显式关闭。页面与改造前完全一致。
 *
 * 为什么 WebKitGTK 走静态：它的 `backdrop-filter` 是 CPU 合成路径，压不住本系统
 * 60fps 的 three.js 背景动画；WebGPU 在 WebKitGTK 里默认也不开放。
 * 见 https://mathstruct.org/Moonkale/decisions/ADR-0011-Desktop-graph-surface-strategy
 *
 * 关闭方式（优先级从高到低）：
 * 1. URL 参数 `?lg=off`（也接受 `dynamic` / `static`，只影响本次会话，方便现场排查与截图对比）；
 * 2. `localStorage` 的 `fault-platform.lg-mode`；
 * 3. 自动探测。
 *
 * 不复用 `features/desktop/uiPrefs.ts`：那是 G-07 白名单契约，加字段要同步改白名单与迁移
 * 逻辑；而这里只需要一个逃生口，独立 key 更省事，也不会污染用户主题偏好。
 */

export type GlassMode = "dynamic" | "static" | "off";

/** 本地覆盖项；注意不要和 uiPrefs 的键混用。 */
const STORAGE_KEY = "fault-platform.lg-mode";
const URL_PARAM = "lg";

function asMode(value: string | null | undefined): GlassMode | null {
  return value === "dynamic" || value === "static" || value === "off" ? value : null;
}

function readUrlMode(): GlassMode | null {
  try {
    return asMode(new URLSearchParams(window.location.search).get(URL_PARAM));
  } catch {
    return null;
  }
}

function readStoredMode(): GlassMode | null {
  try {
    return asMode(window.localStorage.getItem(STORAGE_KEY));
  } catch {
    // 隐私模式 / 禁写 localStorage 时退化为自动探测，不影响首屏。
    return null;
  }
}

/** 是否支持 `backdrop-filter`；`CSS.supports` 缺失（极老引擎）时按不支持处理。 */
export function supportsBackdropFilter(): boolean {
  if (typeof CSS === "undefined" || typeof CSS.supports !== "function") return false;
  return CSS.supports("backdrop-filter", "blur(1px)") || CSS.supports("-webkit-backdrop-filter", "blur(1px)");
}

/** 系统「降低透明度」偏好（iOS/macOS 17+、Windows 11 对比度主题、Chrome 118+）。 */
export function prefersReducedTransparency(): boolean {
  try {
    return window.matchMedia("(prefers-reduced-transparency: reduce)").matches;
  } catch {
    return false;
  }
}

/**
 * 是否为 WebKitGTK。Tauri 2 在 Linux 上用 WebKitGTK 承载前端，UA 形如
 * `Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.0 Safari/605.1.15`：
 * 有 AppleWebKit，但没有 Chromium 系的品牌串。
 */
export function isWebKitGtk(userAgent: string): boolean {
  if (!/AppleWebKit/i.test(userAgent)) return false;
  if (/Chrome|Chromium|Edg\/|OPR\//i.test(userAgent)) return false;
  return /Linux|X11|FreeBSD/i.test(userAgent);
}

/** 自动探测的档位（不含用户覆盖）。 */
export function detectGlassMode(): GlassMode {
  if (!supportsBackdropFilter()) return "off";
  if (prefersReducedTransparency()) return "static";
  if (isWebKitGtk(navigator.userAgent)) return "static";
  return "dynamic";
}

/** 最终档位：URL > localStorage > 自动探测。 */
export function resolveGlassMode(): GlassMode {
  return readUrlMode() ?? readStoredMode() ?? detectGlassMode();
}

/**
 * 把档位写到 `<html>`：`data-lg-mode` 供调试与 e2e 断言，`lg-on` / `lg-static`
 * 是 CSS 的唯一入口。`off` 时三个类/属性都不留悬念地清掉。
 */
export function applyGlassMode(mode: GlassMode = resolveGlassMode()): GlassMode {
  if (typeof document === "undefined") return mode;
  const root = document.documentElement;
  root.dataset.lgMode = mode;
  root.classList.toggle("lg-on", mode !== "off");
  root.classList.toggle("lg-static", mode === "static");
  return mode;
}

/**
 * 首帧装配：在 React 首次渲染前调用，避免面板先实色后变玻璃。
 * 返回卸载函数，供测试与热重载使用。
 */
export function installLiquidGlass(): () => void {
  applyGlassMode();
  if (typeof window === "undefined") return () => {};

  const cleanups: Array<() => void> = [];
  // 系统偏好可能在会话中途改变（用户在设置里关掉「透明效果」），跟着重算。
  try {
    const query = window.matchMedia("(prefers-reduced-transparency: reduce)");
    const onChange = () => applyGlassMode();
    query.addEventListener("change", onChange);
    cleanups.push(() => query.removeEventListener("change", onChange));
  } catch {
    // 没有 matchMedia 事件接口的老引擎：只在启动时定档。
  }
  // 同一浏览器另开标签改了 localStorage 时同步过来。
  const onStorage = (event: StorageEvent) => {
    if (event.key === STORAGE_KEY) applyGlassMode();
  };
  window.addEventListener("storage", onStorage);
  cleanups.push(() => window.removeEventListener("storage", onStorage));

  return () => {
    for (const cleanup of cleanups) cleanup();
  };
}
