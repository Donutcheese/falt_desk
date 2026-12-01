/**
 * 低性能模式开关。
 *
 * 判定顺序：
 * 1. `localStorage["fault:lowfx"]` 显式 "1" / "0"，现场可临时切换（"0" 优先，用于强制关闭）；
 * 2. 虚拟机专用构建通过 VITE_LOWFX 或 VITE_LINX_LITE 开启。
 * 3. 普通桌面客户端默认使用完整视觉，普通浏览器逻辑核数 ≤ 2 时降级。
 *
 * 开启后：保留静态天气色调，CSS 动画与毛玻璃关闭，地图渲染降级、
 * 画布按 0.6 倍分辨率渲染、场站标签不做逐帧避让重排、画面静止时停止渲染循环。
 * 目的：无 GPU 加速的老机器（凝思虚拟机跑 llvmpipe）能正常操作，画面质感让位于响应速度。
 */
export const LINX_LITE = import.meta.env.VITE_LINX_LITE === "1";

export function lowPerfEnabled(): boolean {
  if (LINX_LITE) return true;
  if (typeof window === "undefined") return false;
  try {
    const flag = window.localStorage.getItem("fault:lowfx");
    if (flag === "1") return true;
    if (flag === "0") return false;
  } catch {
    // 隐私模式或存储被禁用时忽略，继续按运行环境判断。
  }
  // 构建期开关：`VITE_LOWFX=1 npm run build` 产出的包默认就是低性能模式。
  // 凝思虚拟机上的客户端用的就是这一份，Windows 上浏览器访问的 Web 平台用普通构建。
  if (import.meta.env.VITE_LOWFX === "1") return true;
  const isDesktop = window.location.protocol === "tauri:" || "__TAURI_INTERNALS__" in window;
  if (isDesktop) return false;
  return (navigator.hardwareConcurrency || 8) <= 2;
}

export const LOW_PERF = lowPerfEnabled();

/** 地图渲染的最小帧间隔（毫秒）：低性能模式 12fps，正常 30fps。 */
export const FRAME_MIN_MS = LOW_PERF ? 1000 / 12 : 1000 / 30;

/** 画布像素倍率：低性能模式按 0.6 倍渲染再放大，显著减少软件光栅化开销。 */
export const RENDER_SCALE = LOW_PERF ? 0.6 : Math.min(window.devicePixelRatio || 1, 2);
