import { Activity, ArrowUpRight, AudioLines, Cable, CircleAlert, ClipboardCheck, FolderOpen, Network, Radio, RefreshCw, ShieldCheck } from "lucide-react";
import { useAppSession } from "../../state/index.ts";
import { linkTone, TONE_LABELS, type OperationalCheck, type Tone } from "../../state/operational";
import type { ViewId } from "../../app/nav";
import type { OverviewData, Slot } from "./useOverview";
import { formatDistanceKm, formatTimestamp } from "../shared/format";
import { readableLineName } from "../shared/displayNames";
import { FAULT_STATS_CALIBER, recentUtcDays } from "../../api/faultStats.ts";
import { StatusDot } from "./StatusDot.tsx";
import { LINX_LITE } from "../ningxia-map/perf";

const phaseText: Record<string, string> = { configured: "尚未连接", opening: "正在连接", transport_open: "通道已连通", closing: "正在断开", disconnected: "连接已断开", fault: "通道通信异常" };
const reviewText: Record<string, string> = { pending: "待复核", confirmed: "已复核", error: "需检查" };

function slotNote(slot: Slot<unknown>) {
  return slot.status === "error" ? slot.message : slot.status === "loading" ? "正在更新" : slot.checkedAt ? `更新于 ${new Date(slot.checkedAt).toLocaleTimeString("zh-CN", { hour12: false })}` : "登录后读取真实数据";
}

function overallText(tone: Tone): string {
  if (tone === "unknown") return "核心运行待确认";
  if (tone === "normal") return "核心运行正常";
  if (tone === "warning") return "运行正常 · 需关注";
  return "核心运行异常";
}

/** 改造前首页里的统计、分布、链路、近期记录和待办。不含装饰性三维雕塑。 */
export function HomeClassicPanels({ data, checks, overall, busy, refresh, navigate, selectFault }: { data: OverviewData; checks: OperationalCheck[]; overall: Tone; busy: boolean; refresh: () => void; navigate: (view: ViewId) => void; selectFault: (id: string) => void }) {
  const { principal } = useAppSession();
  const records = data.faults.value?.records ?? [];
  const links = data.links.value?.records ?? [];
  const linksFresh = data.links.status !== "error" && data.links.httpStatus !== 503 && (data.links.checkedAt ?? 0) + 45000 >= Date.now();
  const stats = data.stats.value;
  const days = recentUtcDays(stats?.daily ?? [], 7, Date.now());
  const windowCount = days.reduce((sum, day) => sum + day.count, 0);
  const max = Math.max(1, ...days.map((day) => day.count));
  const metrics = [
    { title: "故障记录", slot: data.faults, value: data.faults.value?.total, Icon: Activity, view: "fault" },
    { title: "入库录波", slot: data.waves, value: data.waves.value?.total, Icon: AudioLines, view: "wave" },
    { title: "已配置链路", slot: data.links, value: data.links.value?.total, Icon: Cable, view: "device" },
    { title: "待复核记录", slot: data.pending, value: data.pending.value?.total, Icon: ClipboardCheck, view: "admin" },
  ] as const;
  return (
    <div className="home-summary">
      {LINX_LITE ? (
        <section className="linx-overview-heading" aria-label="运行概况">
          <h1>运行工作台</h1>
          <span className={`status-chip signal-${overall}`}><StatusDot tone={overall} />{overallText(overall)}</span>
          <button type="button" className="hero-refresh" aria-label="刷新总览数据" onClick={refresh} disabled={busy || !principal}><RefreshCw size={16} aria-hidden="true" />{busy ? "更新中" : "刷新"}</button>
        </section>
      ) : <section className="overview-hero" aria-label="运行概况">
        <article className="hero-command glass-module">
          <div className="hero-label"><span className="hero-emblem"><Network size={20} strokeWidth={1.5} aria-hidden="true" /></span><span>运行工作台<small>采集 · 分析 · 复核</small></span></div>
          <h1>运行总览</h1><p>采集连接 · 数据分析 · 故障复核</p>
        </article>
        <article className="hero-health glass-module">
          <span className="eyebrow">运行检查</span>
          <div className="hero-health-main"><strong>{checks.filter((check) => check.tone === "normal").length}<small> / {checks.length}</small></strong><span>已验证正常<small>未确认项保留灰色</small></span></div>
          <div className="health-segments" role="img" aria-label={checks.map((check) => `${check.label}：${TONE_LABELS[check.tone]}`).join("；")}>{checks.map((check) => <span className={`segment-${check.tone}`} key={check.id} title={`${check.label}：${TONE_LABELS[check.tone]}`} />)}</div>
          <div className={`hero-health-caption status-chip signal-${overall}`}><StatusDot tone={overall} />{overallText(overall)}</div>
        </article>
        <article className="hero-actions glass-module">
          <div className="hero-actions-head"><span className="eyebrow">快捷工作流</span><button type="button" className="hero-refresh" aria-label="刷新总览数据" onClick={refresh} disabled={busy || !principal}><RefreshCw size={16} aria-hidden="true" />{busy ? "更新中" : "刷新"}</button></div>
          <button type="button" className="workflow-shortcut" onClick={() => navigate("wave")}><AudioLines size={20} strokeWidth={1.5} aria-hidden="true" /><span>录波工作台<small>查看入库采样</small></span><ArrowUpRight size={16} aria-hidden="true" /></button>
          <button type="button" className="workflow-shortcut" onClick={() => navigate("admin")}><ClipboardCheck size={20} strokeWidth={1.5} aria-hidden="true" /><span>故障复核<small>核验测距依据</small></span><ArrowUpRight size={16} aria-hidden="true" /></button>
        </article>
      </section>}
      {!principal && <div className="home-login-note"><ShieldCheck size={20} aria-hidden="true" /><span>登录后查看真实运行数据。后台采集独立运行。</span><button type="button" onClick={() => navigate("user")}>前往登录<ArrowUpRight size={15} aria-hidden="true" /></button></div>}
      <section className="overview-metrics" aria-label="整体统计">
        {metrics.map(({ title, slot, value, Icon, view }) => (
          <button type="button" className={`metric-card ${slot.status === "error" ? "metric-stale" : ""}`} key={title} onClick={() => navigate(view)}>
            <span className="metric-top"><span>{title}</span><Icon size={19} strokeWidth={1.5} aria-hidden="true" /></span>
            <strong>{value === undefined ? "—" : value.toLocaleString("zh-CN")}<small>{value === undefined ? "" : "条"}</small></strong>
            <span className="metric-note">{slotNote(slot)}</span>
          </button>
        ))}
      </section>
      <div className="overview-columns">
        <section className="overview-panel trend-panel">
          <div className="panel-heading"><div><span className="eyebrow">近期数据</span><h2>故障事件分布</h2></div><span className="mini-tag">近 7 天</span></div>
          {stats ? <div className="trend-chart" role="img" aria-label={`近 7 天全库 ${stats.total} 条故障记录按世界时日期的分布：${days.map((day) => `${day.day} ${day.count}条`).join("；")}`} data-region="home.daily-stats" data-total={stats.total}>
            <div className="trend-bars">{days.map((day) => <div className="trend-day" key={day.day}><span className="trend-count">{day.count}</span><div className="bar-track"><i style={{ height: `${day.count ? Math.max(5, day.count / max * 100) : 0}%` }} /></div><time>{day.day.slice(5).replace("-", "/")}</time></div>)}</div>
          </div> : <div className="home-empty"><Activity size={30} strokeWidth={1.2} aria-hidden="true" /><p>{data.stats.message ?? (data.stats.status === "loading" ? "正在读取全库统计" : "登录后显示全库故障分布")}</p></div>}
          <p className="chart-caption" title={FAULT_STATS_CALIBER}>近 7 天 {windowCount} 条 · 累计 {stats?.total ?? 0} 条{data.stats.status === "error" ? " · 上次数据" : ""}</p>
        </section>
        <section className="overview-panel equipment-panel">
          <div className="panel-heading"><div><span className="eyebrow">连通与运行</span><h2>链路与装置状态</h2></div><Radio size={20} strokeWidth={1.5} aria-hidden="true" /></div>
          <div className={`runtime-summary signal-${overall}`}><StatusDot tone={overall} /><strong>{overallText(overall)}</strong><span>{checks.filter((check) => check.tone === "normal").length}/{checks.length} 项正常</span></div>
          <div className="runtime-checks">{checks.map((check) => <div className={`signal-${check.tone}`} key={check.id} title={check.detail}><span><StatusDot tone={check.tone} />{check.label}</span><span className="status-chip">{TONE_LABELS[check.tone]}</span></div>)}</div>
          <div className="device-matrix">{links.slice(0, 4).map((link, index) => <div className={`device-cell signal-${linksFresh ? linkTone(link.phase) : "unknown"}`} key={link.link_id} title={link.link_id}><span><StatusDot tone={linksFresh ? linkTone(link.phase) : "unknown"} /><strong>链路 {index + 1}</strong></span><small>{linksFresh ? phaseText[link.phase] ?? "状态待确认" : "状态待刷新"}</small></div>)}</div>
          {!links.length && <p className="chart-caption">{data.links.value ? "尚无配置链路。添加链路并收到装置回传数据后，再看装置状态。" : data.links.message ?? "登录后检查链路；装置是否在线、对时是否正常，要另看「设备配置」和录波里的 GPS 标记。"}</p>}
          {links.length > 4 && <p className="chart-caption">显示前 4 条链路；已读取 {links.length}/{data.links.value?.total} 条。</p>}
        </section>
        <section className="overview-panel recent-panel">
          <div className="panel-heading"><div><span className="eyebrow">最近发生</span><h2>近期故障记录</h2></div><button type="button" className="text-action" onClick={() => navigate("fault")}>查看全部<ArrowUpRight size={15} aria-hidden="true" /></button></div>
          {records.length ? <div className="table-scroll"><table><thead><tr><th>发生时间</th><th>线路</th><th>距 A 端 / km</th><th>复核</th><th>详情</th></tr></thead><tbody>{records.slice(0, 5).map((record) => <tr key={record.record_id}><td>{formatTimestamp(record.occurred_at)}</td><td>{readableLineName(record.line)}</td><td>{formatDistanceKm(record.distance_a_km)}</td><td>{reviewText[record.status] ?? "待确认"}</td><td><button type="button" className="text-action" aria-label={`查看 ${readableLineName(record.line)} 的故障`} onClick={() => selectFault(record.record_id)}>查看<ArrowUpRight size={14} aria-hidden="true" /></button></td></tr>)}</tbody></table></div> : <div className="home-empty compact"><FolderOpen size={26} strokeWidth={1.3} aria-hidden="true" /><p>{data.faults.status === "ready" ? "尚无故障记录" : data.faults.message ?? "登录后查看最近发生的故障"}</p></div>}
        </section>
        <section className="overview-panel todo-panel">
          <div className="panel-heading"><div><span className="eyebrow">下一步</span><h2>待处理与提示</h2></div><ClipboardCheck size={20} strokeWidth={1.5} aria-hidden="true" /></div>
          {checks.filter((check) => check.tone === "error" || check.tone === "warning").map((check) => <div className={`todo-item signal-${check.tone}`} key={check.id}><StatusDot tone={check.tone} /><div><strong>{check.label}{TONE_LABELS[check.tone]}</strong><p>{check.detail}</p></div></div>)}
          <button type="button" className="todo-item" onClick={() => navigate("admin")}><ClipboardCheck size={19} aria-hidden="true" /><div><strong>{data.pending.value ? `${data.pending.value.total} 条记录待复核` : "复核工作台"}</strong><p>核对波形、测距依据与复核说明</p></div><ArrowUpRight size={16} aria-hidden="true" /></button>
          <div className="todo-item"><CircleAlert size={19} aria-hidden="true" /><div><strong>采集与装置质量待确认</strong><p>能连上不等于对时正常：还要看装置时钟与录波里的 GPS 标记。</p></div></div>
          <p className="chart-caption">故障记录与平台运行状态分开展示，不能互相替代。</p>
        </section>
      </div>
    </div>
  );
}

