import { useEffect, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore, type ReactNode } from "react";
import { getUiScale, setUiScale, subscribeUiScale, UI_SCALE_DEFAULT, UI_SCALE_MAX, UI_SCALE_MIN, UI_SCALE_STEP } from "../runtime/desktopViewport";
// 与首屏同步准备背景，避免工作台显示后再换成另一套色场。
import { GradientBackground } from "../background/GradientBackground";
import { VIEW_PANS } from "../background/motion";
import { NAV, NAV_GROUPS, type ViewId } from "./nav";
import { APP_NAME_EN, APP_VERSION_LABEL } from "./appVersion";
import { readUiPrefs, writeUiPrefs } from "../features/desktop/uiPrefs";
import { LINX_LITE } from "../features/ningxia-map/perf";
import { Activity, ChevronRight, Moon, Search, Sun } from "lucide-react";
import { NAV_ICONS } from "./icons";
import puruiWordmark from "./purui-wordmark.svg?raw";

/** 界面缩放控件：A− / 当前百分比（点击恢复 110%）/ A+。 */
function UiScaleControl() {
  const scale = useSyncExternalStore(subscribeUiScale, getUiScale, () => UI_SCALE_DEFAULT);
  return (
    <div className="ui-scale-control" role="group" aria-label="界面缩放">
      <button type="button" className="theme-control" aria-label="缩小界面" title="缩小界面" disabled={scale <= UI_SCALE_MIN + 1e-6} onClick={() => setUiScale(scale - UI_SCALE_STEP)}>A−</button>
      <button type="button" className="theme-control ui-scale-value" aria-label="界面缩放，点击恢复默认" title="界面缩放，点击恢复默认 110%" onClick={() => setUiScale(UI_SCALE_DEFAULT)}>{Math.round(scale * 100)}%</button>
      <button type="button" className="theme-control" aria-label="放大界面" title="放大界面" disabled={scale >= UI_SCALE_MAX - 1e-6} onClick={() => setUiScale(scale + UI_SCALE_STEP)}>A+</button>
    </div>
  );
}

type Props = {
  view: ViewId;
  setView: (viewId: ViewId) => void;
  brand: string;
  version: string;
  brandTag?: ReactNode;
  headerTrailing: ReactNode;
  searchLabel: string;
  searchPlaceholder?: string;
  navNote?: ReactNode;
  toolbar: ReactNode;
  workspaceHead?: ReactNode;
  workspaceFoot?: ReactNode;
  inspector?: ReactNode;
  footerLeading: ReactNode;
  footerTrailing: ReactNode;
  showDrawer?: boolean;
  suspendBackground?: boolean;
  initialDark?: boolean;
  onPaint?: (dark: boolean) => void;
  children: ReactNode;
};

export function AppShell({
  view,
  setView,
  brand,
  version,
  brandTag,
  headerTrailing,
  searchLabel,
  searchPlaceholder,
  navNote,
  toolbar,
  workspaceHead,
  workspaceFoot,
  inspector,
  footerLeading,
  footerTrailing,
  showDrawer = false,
  suspendBackground = false,
  initialDark = false,
  onPaint,
  children,
}: Props) {
  const [query, setQuery] = useState("");
  const [dark, setDark] = useState(() => readUiPrefs().dark ?? initialDark);
  const [motion, setMotion] = useState(() => readUiPrefs().motion);
  const [motionMode, setMotionMode] = useState(() => readUiPrefs().motionMode);
  const [reduced, setReduced] = useState(() => window.matchMedia("(prefers-reduced-motion: reduce)").matches);
  const [drawer, setDrawer] = useState(false);
  const [pendingView, setPendingView] = useState<ViewId | null>(null);
  const navigationFrame = useRef(0);

  useLayoutEffect(() => {
    setPendingView(null);
    return () => window.cancelAnimationFrame(navigationFrame.current);
  }, [view]);

  function navigateFromSidebar(next: ViewId) {
    if (!LINX_LITE) {
      setView(next);
      return;
    }
    window.cancelAnimationFrame(navigationFrame.current);
    setPendingView(next === view ? null : next);
    if (next === view) return;
    // 让侧栏先绘制反馈，再在下一帧换页。
    navigationFrame.current = window.requestAnimationFrame(() => {
      navigationFrame.current = window.requestAnimationFrame(() => {
        setPendingView(null);
        setView(next);
      });
    });
  }

  useEffect(() => {
    const media = window.matchMedia("(prefers-reduced-motion: reduce)");
    const apply = () => setReduced(media.matches);
    apply();
    media.addEventListener("change", apply);
    return () => media.removeEventListener("change", apply);
  }, []);

  useEffect(() => {
    if (LINX_LITE) return;
    // 关闭动效或系统要求减少动效时，只留 CSS 渐变兜底，不下载 WebGL 背景。
    const fallback = document.getElementById("gradient-fallback");
    if (!fallback) return;
    fallback.style.setProperty("--pan-x", String(VIEW_PANS[view][0]));
    fallback.style.setProperty("--pan-y", String(VIEW_PANS[view][1]));
    fallback.dataset.motion = motion && !reduced ? "1" : "0";
  }, [view, motion, reduced]);

  useLayoutEffect(() => {
    document.body.classList.toggle("dark", dark);
  }, [dark]);

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "k") {
        event.preventDefault();
        document.getElementById("nav-search")?.focus();
      }
      if (!LINX_LITE && (event.ctrlKey || event.metaKey) && (event.key === "=" || event.key === "+")) {
        event.preventDefault();
        setUiScale(getUiScale() + UI_SCALE_STEP);
      }
      if (!LINX_LITE && (event.ctrlKey || event.metaKey) && event.key === "-") {
        event.preventDefault();
        setUiScale(getUiScale() - UI_SCALE_STEP);
      }
      if (!LINX_LITE && (event.ctrlKey || event.metaKey) && event.key === "0") {
        event.preventDefault();
        setUiScale(UI_SCALE_DEFAULT);
      }
      if (event.key === "Escape") setDrawer(false);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  const visible = useMemo(
    () => NAV.filter((item) => item.label.includes(query.trim())),
    [query],
  );
  useEffect(() => {
    onPaint?.(dark);
  }, [dark, view, onPaint]);

  const navigation = (
    <nav id="navigation" aria-label="主导航">
      {NAV_GROUPS.map((name) => (
        <div className="nav-group" key={name}>
          <h2>{name}</h2>
          {visible.filter((item) => item.group === name).map((item) => {
            const Icon = NAV_ICONS[item.id];
            return (
            <button
              key={item.id}
              type="button"
              data-view={item.id}
              className={view === item.id ? "nav-button active" : "nav-button"}
              aria-current={view === item.id ? "page" : undefined}
              aria-busy={pendingView === item.id || undefined}
              onClick={() => navigateFromSidebar(item.id)}
            >
              <Icon size={19} strokeWidth={1.6} aria-hidden="true" /><span>{item.label}</span><ChevronRight className="nav-chevron" size={14} aria-hidden="true" />
            </button>
          ); })}
        </div>
      ))}
    </nav>
  );

  return (
    <>
      {!LINX_LITE && motion && !reduced && !suspendBackground ? <GradientBackground pan={VIEW_PANS[view]} dark={dark} motion={motion} reduced={reduced} idleMotion={motionMode === "full"} /> : null}
      <a className="skip-link" href="#content">跳到内容</a>
      <div className={inspector ? "shell" : "shell wide"}>
        <header className="glass topbar">
          {/* 行波图形与中文名称组成紧凑品牌标识；软件图形已并入字标，不再重复一个独立图标。 */}
          <div className="brand">
            <span className="purui-logo" role="img" aria-label="中电普瑞" dangerouslySetInnerHTML={{ __html: puruiWordmark }} />
            <span className="brand-text">
              <strong>{brand}</strong>
              <small>{APP_NAME_EN}</small>
            </span>
            {/* 标题与版本号之间的 10px 渐变发丝线 */}
            <span className="brand-sep" aria-hidden="true" />
            <span className="brand-version" title={`产品版本号取自 package.json；后端地址 ${version}`}>{APP_VERSION_LABEL}</span>
            {brandTag}
          </div>
          <div className="header-actions">
            {!LINX_LITE && <select
              aria-label="背景动效"
              className="theme-control"
              title={reduced ? "遵循系统减少动效设置" : "切换背景动效"}
              disabled={reduced}
              value={reduced ? "off" : motion ? motionMode : "off"}
              onChange={event => { const value = event.target.value; const next = value !== "off"; setMotion(next); if (value === "full" || value === "transition") setMotionMode(value); writeUiPrefs({ motion: next, ...(value === "full" || value === "transition" ? { motionMode: value } : {}) }); }}
            >
              <option value="full">完整动效</option><option value="transition">仅切页</option><option value="off">关闭动效</option>
            </select>}
            <button
              type="button"
              className="theme-control"
              title="切换深浅主题"
              aria-pressed={dark}
              onClick={() =>
                setDark((value) => {
                  const next = !value;
                  writeUiPrefs({ dark: next });
                  return next;
                })
              }
            >
              {dark ? <Moon size={17} aria-hidden="true" /> : <Sun size={17} aria-hidden="true" />}<span>{dark ? "深色" : "浅色"}</span>
            </button>
            {!LINX_LITE && <UiScaleControl />}
            {headerTrailing}
          </div>
        </header>
        <aside className="glass sidebar">
          <label className="nav-search">
            <span>{searchLabel}</span>
            <Search className="search-icon" size={16} aria-hidden="true" /><input id="nav-search" aria-label="导航搜索" placeholder={searchPlaceholder ?? "搜索功能"} autoComplete="off" value={query} onChange={(event) => setQuery(event.target.value)} />
            <kbd>Ctrl K</kbd>
          </label>
          {navigation}
          {visible.length === 0 && <p className="small-label">没有匹配的功能</p>}
          {navNote ?? <div className="nav-note"><Activity size={22} aria-hidden="true" /><strong>行波测距</strong><p>数据 · 定位 · 复核</p></div>}
        </aside>
        <main id="main" className={view === "home" ? "home-main" : undefined} tabIndex={-1}>
          <section className="glass toolbar">
            {showDrawer && inspector ? (
              <button type="button" className="drawer-toggle" aria-expanded={drawer} onClick={() => setDrawer((value) => !value)}>详情</button>
            ) : null}
            {toolbar}
          </section>
          <section className="glass workspace">
            {workspaceHead}
            <div id="content" key={view}>{children}</div>
            {workspaceFoot}
          </section>
        </main>
        {inspector ? <aside className={drawer ? "inspector glass drawer-open" : "inspector glass"} id="inspector">{inspector}</aside> : null}
        <footer className="glass footer">
          <span id="renderer-state" role="status">{footerLeading}</span>
          <span id="footer-title">{footerTrailing}</span>
        </footer>
      </div>
    </>
  );
}
