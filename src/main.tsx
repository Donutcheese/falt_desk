import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { App } from "./App";
import { ErrorBoundary } from "./app/ErrorBoundary";
import { CHUNK_RELOAD_WINDOW_MS, clearReloadAttempt, installChunkReloadHandlers } from "./app/chunkReload";
import "./styles-shell.css";
import "./styles-workstation.css";
import "./styles-overview.css";
import "./styles-precision.css";
import "./styles-glass-instrument.css";
import "./styles-adaptive.css";
import "./styles-operations.css";
// 液态玻璃材质必须在最后 import：它靠源顺序覆盖前六个文件里的面板底色。
import "./styles-liquid-glass.css";
import "./styles-controls.css";
import "./styles-cepri-studio.css";
import { readUiPrefs } from "./features/desktop/uiPrefs";
import { IntroSplash } from "./features/intro/IntroSplash";
import { ensureNingxiaRuntime } from "./runtime/ningxiaRegion";
import { installDesktopViewportFit } from "./runtime/desktopViewport";
import { applyGlassMode, installLiquidGlass } from "./runtime/liquidGlass";
import { LINX_LITE } from "./features/ningxia-map/perf";

// React 首次渲染之前应用已保存主题，避免先浅后深。
document.body.classList.toggle("dark", readUiPrefs().dark);
if (LINX_LITE) document.documentElement.classList.add("low-fx", "linx-lite");

// 再定玻璃档位：同样要在首屏之前，否则面板会先实色、后补模糊。
if (LINX_LITE) applyGlassMode("off");
else installLiquidGlass();

// 高 DPI 屏（225% 缩放）下把 CSS 视口补到 1440 设计宽，避免三栏布局被挤爆。
if (!LINX_LITE) installDesktopViewportFit();

// modulepreload 失败（换过前端产物后旧入口仍指向已删掉的 chunk）时只自动刷一次，见 app/chunkReload.ts。
if (typeof window !== "undefined") {
  installChunkReloadHandlers(window, {
    storage: window.sessionStorage,
    reload: () => window.location.reload(),
  });
}

const root = document.getElementById("root");
if (root) {
  const reactRoot = createRoot(root);
  reactRoot.render(
    <StrictMode>
      <ErrorBoundary resetKey="shell">
        <IntroSplash>
          <App />
        </IntroSplash>
      </ErrorBoundary>
    </StrictMode>,
  );
  // 挂载成功只说明「这一屏」渲染出来了，不能当作「chunk 都在」：如果某页的 chunk 真的缺，
  // 挂载就清标记会退化成「点一次刷一次」的死循环（轮 30 的 e2e 就是这么抓到的）。
  // 因此等满一个节流窗口再清：窗口内用户再点到坏页面时看到的是兜底卡片，而不是无限刷新。
  window.setTimeout(() => clearReloadAttempt(window.sessionStorage), CHUNK_RELOAD_WINDOW_MS);
  // 本系统以宁夏省级库为准：启动后若运行库不是宁夏，尝试切回宁夏；失败静默，不阻塞首屏。
  void ensureNingxiaRuntime();
  if (import.meta.env.DEV) {
    (window as Window & { __unmountApp?: () => void }).__unmountApp = () => reactRoot.unmount();
  }
}
