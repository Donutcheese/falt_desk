import { useCallback, useState } from "react";
import { createRoot } from "react-dom/client";
import { AppShell } from "../app/AppShell";
import { isViewId, NAV, type ViewId } from "../app/nav";
import { VIEW_PANS } from "../background/motion";
import "../styles-shell.css";
import { drawSpecimenCharts } from "./specimen-charts";

const faultHtml = `
  <div class="filters">
    <label>线路 / ID<input disabled placeholder="线路 / ID"></label>
    <label>复核状态<select disabled><option>全部状态</option></select></label>
    <label>故障类型<select disabled><option>全部类型</option></select></label>
    <label>开始 ISO<input disabled placeholder="开始 ISO"></label>
    <label>结束 ISO<input disabled placeholder="结束 ISO"></label>
    <button disabled class="primary">筛选</button><button disabled>刷新</button><button disabled>导出</button>
  </div>
  <div class="table-scroll"><table aria-label="故障记录示例"><thead><tr><th>ID</th><th>时间</th><th>线路</th><th>类型</th><th>测距</th><th>置信度</th><th>复核</th><th>组包</th></tr></thead><tbody>
  <tr><td>1</td><td class="mono">09-14 07:06:55</td><td>固原-银川7I</td><td><span class="badge info">单相接地</span></td><td>—</td><td>—</td><td><span class="badge success">已确认</span></td><td>—</td></tr>
  <tr><td>2</td><td class="mono">09-14 07:05:55</td><td>银川东330kV</td><td><span class="badge info">两相短路</span></td><td>—</td><td>—</td><td><span class="badge warning">待确认</span></td><td>—</td></tr>
  <tr class="selected"><td>3</td><td class="mono">09-14 07:04:55</td><td>大坝220kV</td><td><span class="badge info">两相接地</span></td><td>—</td><td>—</td><td><span class="badge danger">异常</span></td><td><span class="badge danger">组包失败</span></td></tr>
  </tbody></table></div>`;

const waveHtml = `
  <div class="filters"><label>滤波<select disabled><option>原始算法待对齐</option></select></label><label>相位<select disabled><option>A 相 · 示例</option></select></label><button disabled>标定</button><button disabled>响应</button><button disabled class="primary">打开波形</button></div>
  <section class="chart-panel"><h2>原始波形<span class="small-label">示意数据 · 与当前故障未关联</span></h2><canvas id="raw-chart" aria-label="原始波形示意图，不能用于测量"></canvas></section>
  <section class="chart-panel"><h2>滤波波形<span class="small-label">示意数据 · 不表示真实滤波输出</span></h2><canvas id="filtered-chart" aria-label="滤波波形示意图，不能用于测量"></canvas></section>`;

const inspectorHtml = `<div class="record-head"><span class="mono">3</span><span class="badge danger">异常</span><span class="badge info">两相接地</span><span class="badge danger">组包失败</span></div>
    <section><h2>波形预览</h2><div class="wave-empty"><span>暂无可用波形</span><small>组包失败 · 样稿状态展示</small></div></section>
    <section><h2>测距参数</h2><div class="parameter-grid"><div><span>测距</span><strong>—</strong></div><div><span>置信度</span><strong>—</strong></div><div><span>A侧</span><strong>—</strong></div><div><span>B侧</span><strong>—</strong></div><div><span>波速</span><strong>—</strong></div><div><span>算法</span><strong>—</strong></div></div></section>
    <section><h2>历程</h2><div class="timeline"><span>故障发生</span><time class="mono">09-14 07:04:55</time></div></section>`;

function Fixture() {
  const params = new URLSearchParams(window.location.search);
  const requested = params.get("view") ?? "fault";
  const initial = isViewId(requested) && (requested === "fault" || requested === "wave") ? requested : "fault";
  const [view, setView] = useState<ViewId>(initial);
  const initialDark = params.get("dark") === "1";
  const paint = useCallback((dark: boolean) => {
    window.requestAnimationFrame(() => drawSpecimenCharts(dark));
  }, []);
  const title = NAV.find((item) => item.id === view)?.label ?? "";
  const group = NAV.find((item) => item.id === view)?.group ?? "";
  const pan = VIEW_PANS[view];
  const caption = view === "fault" ? "三个示例记录" : "原始与滤波对照";
  const summary = view === "fault" ? "已选 1 · 共 3 条 · 示例数据" : "本地示例文件 · 示意数据";
  return (
    <AppShell
      initialDark={initialDark}
      view={view}
      setView={setView}
      brand="行波测距数据库管理系统"
      version="V2.1"
      brandTag={<span className="prototype-tag">动效样稿</span>}
      headerTrailing={(
        <>
          <span className="connection">未连接后台</span>
          <span className="user">运维工程师</span>
        </>
      )}
      searchLabel="搜索页面"
      searchPlaceholder="搜索模块"
      navNote={(
        <div className="nav-note">
          <span className="small-label">连续渐变取景</span>
          <p>一张背景，九处视野。</p>
          <p>点击页面，观察渐变平移。</p>
        </div>
      )}
      toolbar={(
        <>
          <span className="small-label">数据源</span>
          <strong>CEPRI_DB01</strong>
          <span className="separator" />
          <span className="small-label">采样</span>
          <span className="mono">1000 kHz · 示例</span>
          <span className="toolbar-space" />
          <span className="prototype-tag">功能展示，不发送业务请求</span>
        </>
      )}
      workspaceHead={(
        <div className="workspace-head">
          <div>
            <span className="small-label" id="page-group">{group}</span>
            <h1 id="page-title" tabIndex={-1}>{title}</h1>
          </div>
          <span className="small-label" id="page-caption">{caption}</span>
        </div>
      )}
      workspaceFoot={(
        <div className="workspace-bottom">
          <span id="summary">{summary}</span>
          <span className="mono" id="view-coordinate">取景 ({pan[0].toFixed(1)}, {pan[1].toFixed(1)})</span>
        </div>
      )}
      inspector={<div dangerouslySetInnerHTML={{ __html: inspectorHtml }} />}
      footerLeading="Three.js GPU · 单平面 · 空闲已停帧"
      footerTrailing={`${title} · 视觉样稿`}
      onPaint={paint}
    >
      <div dangerouslySetInnerHTML={{ __html: view === "wave" ? waveHtml : faultHtml }} />
    </AppShell>
  );
}

const root = document.getElementById("root");
if (root) createRoot(root).render(<Fixture />);
