import { useEffect, useState } from "react";
import {
  Activity,
  ArrowLeftRight,
  AudioLines,
  ChevronRight,
  ClipboardCheck,
  Database,
  ListFilter,
  Network,
  Ruler,
  Settings2,
  TriangleAlert,
  Upload,
} from "lucide-react";
import type { OperationalCheck, Tone } from "../../../state/operational";
import type { ViewId } from "../../../app/nav";
import type { OverviewData } from "../../home/useOverview";
import { useAppSession } from "../../../state/index.ts";
import { listRegions, readRuntimeDatabase, type RegionItem } from "../../../api/regionalDatabases.ts";
import { subscribeDatabase } from "../../../runtime/databaseContext.ts";
import { readTopologyDocument } from "../../topology/topologyDocument.ts";
import { WeatherCard } from "../../weather/WeatherCard.tsx";
import { usePageSessionSlice } from "../../shell/usePageSessionSlice.ts";
import { formatPercent, useAnimatedNumber } from "../../home/useAnimatedNumber.ts";
import { readableLineName } from "../../shared/displayNames.ts";

/** 宁夏轮廓（24×24 视框，由 640000_full.geojson 简化；5 个地市外环按 nonzero 填成省域剪影）。 */
const NINGXIA_OUTLINE =
  "M14.5 7.5 L12.7 6.6 L13.5 5.8 L13.3 4.7 L10.4 3.7 L9.6 4.1 L9.3 6.9 L11.3 7.6 L11.6 9.2 L12.9 10.2 L14.2 10.3ZM13.6 5.1 L15.3 2.9 L14.1 1.0 L11.6 1.6 L9.9 3.5ZM9.3 6.9 L9.1 9.1 L8.0 9.9 L9.6 9.7 L10.5 10.8 L8.9 12.6 L7.8 12.5 L9.3 13.8 L8.7 14.6 L9.7 14.0 L10.9 15.8 L12.6 15.7 L13.5 15.1 L13.4 12.9 L17.2 13.0 L17.1 10.4 L18.9 9.1 L16.4 7.5 L14.5 7.5 L14.2 10.3 L12.9 10.2 L11.6 9.2 L11.3 7.6ZM10.5 21.9 L12.0 23.0 L12.8 22.4 L12.4 20.6 L15.0 20.0 L15.1 18.3 L12.8 17.5 L12.4 16.2 L10.0 17.3 L10.1 17.9 L7.9 17.7 L6.6 18.8 L6.8 20.1 L8.8 20.4 L9.2 21.6ZM10.4 21.9 L9.5 21.9ZM10.5 22.0 L10.4 21.9ZM10.5 21.8 L10.5 21.9ZM12.3 16.2 L12.4 15.6 L10.9 15.8 L9.7 14.0 L8.7 14.6 L9.3 13.8 L7.8 12.5 L9.8 11.9 L9.3 11.5 L10.5 10.8 L9.6 9.7 L1.0 11.4 L3.1 11.5 L2.8 12.6 L5.7 13.7 L7.4 17.9 L9.1 18.3Z";

const REVIEW_TEXT: Record<string, string> = { pending: "待复核", confirmed: "已复核", error: "需检查" };

/** 首页卡片强调色：钢蓝在线率、青绿线路、朱红故障、金色待办、青色测距。 */
type CardTone = "steel" | "sage" | "fault" | "gold" | "cyan" | "violet";

function overallText(tone: Tone): string {
  if (tone === "unknown") return "待确认";
  if (tone === "normal") return "正常";
  if (tone === "warning") return "需关注";
  return "异常";
}

function clock(slotChecked?: number): string {
  if (!slotChecked) return "同步中";
  return `${new Date(slotChecked).toLocaleTimeString("zh-CN", { hour12: false })} 更新`;
}

function shortWhen(value?: string): string {
  if (!value) return "";
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return "";
  const pad = (part: number) => String(part).padStart(2, "0");
  return `${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${pad(date.getHours())}:${pad(date.getMinutes())}`;
}

/** 线路参数台账：长度与波速都登记了才算「参数齐备」，首页用它算线路健康度。 */
type LineHealth = { status: "idle" | "loading" | "ready" | "error"; total: number; complete: number };

type Shortcut = {
  key: string;
  label: string;
  hint: string;
  icon: typeof Settings2;
  tone: CardTone;
  run: () => void;
};

type Metric = {
  key: string;
  label: string;
  value: string;
  unit: string;
  note: string;
  tone: CardTone;
  icon: typeof Settings2;
  run: () => void;
};

export function OverviewCards({ data, checks, overall, navigate, selectFault, openOverview }: {
  data: OverviewData;
  checks: OperationalCheck[];
  overall: Tone;
  navigate: (view: ViewId) => void;
  selectFault: (id: string) => void;
  /** 打开完整总览面板（首页 nx-top 菜单里的同名入口）。 */
  openOverview: () => void;
}) {
  const { principal, token, apiBaseUrl, health, fetchJson } = useAppSession();
  const loggedIn = Boolean(principal);
  const [databaseName, setDatabaseName] = useState<string | null>(null);
  const [lineCount, setLineCount] = useState<number | null>(null);
  const [lineStatus, setLineStatus] = useState<"idle" | "loading" | "ready" | "error">("idle");
  const [lineHealth, setLineHealth] = useState<LineHealth>({ status: "idle", total: 0, complete: 0 });
  // 首页快捷入口复用页会话：先把目标页的 tab / 聚焦位置写好，再切视图。
  const [, patchResultSession] = usePageSessionSlice("manual");
  const [, patchWaveSession] = usePageSessionSlice("wave");

  // 当前地区库：接口拿不到就只显示「宁夏」，不猜库名。
  useEffect(() => {
    if (!token) {
      setDatabaseName(null);
      return;
    }
    let disposed = false;
    async function refresh() {
      try {
        const [active, regions] = await Promise.all([readRuntimeDatabase(apiBaseUrl), listRegions(apiBaseUrl)]);
        if (disposed) return;
        if (active.status !== 200 || regions.status !== 200) {
          setDatabaseName(null);
          return;
        }
        const databaseId = (active.body as { database_id?: string | null }).database_id;
        const items = (regions.body as { items?: RegionItem[] }).items ?? [];
        const name = items.find(item => item.database_id === databaseId)?.name?.trim();
        setDatabaseName(name ? name : null);
      } catch {
        if (!disposed) setDatabaseName(null);
      }
    }
    void refresh();
    const unsubscribe = subscribeDatabase(() => { void refresh(); });
    return () => {
      disposed = true;
      unsubscribe();
    };
  }, [apiBaseUrl, token, health.online]);

  // 线路数取线路拓扑的区段（edges）：links 是通信链路，不能当输电线路计数。
  useEffect(() => {
    if (!token || !principal || !health.online) {
      setLineCount(null);
      setLineStatus("idle");
      return;
    }
    let disposed = false;
    const controller = new AbortController();
    setLineStatus("loading");
    void (async () => {
      try {
        const result = await fetchJson<unknown>("/api/v2/topology", token, { signal: controller.signal });
        if (disposed) return;
        const document = result.ok ? readTopologyDocument(result.data) : null;
        setLineCount(document ? document.edges.length : null);
        setLineStatus(document ? "ready" : "error");
      } catch {
        if (disposed) return;
        setLineCount(null);
        setLineStatus("error");
      }
    })();
    return () => {
      disposed = true;
      controller.abort();
    };
  }, [token, principal, health.online, fetchJson]);

  // 线路健康度：读线路参数台账，长度和波速都登记了的线路才算健康。
  useEffect(() => {
    if (!token || !principal || !health.online) {
      setLineHealth({ status: "idle", total: 0, complete: 0 });
      return;
    }
    let disposed = false;
    const controller = new AbortController();
    setLineHealth(previous => ({ ...previous, status: "loading" }));
    void (async () => {
      try {
        const result = await fetchJson<unknown>("/api/v2/parameters/branches?limit=200", token, { signal: controller.signal });
        if (disposed) return;
        if (!result.ok) {
          setLineHealth({ status: "error", total: 0, complete: 0 });
          return;
        }
        const raw = result.data as unknown;
        const rows: Record<string, unknown>[] = Array.isArray(raw)
          ? (raw as Record<string, unknown>[])
          : Array.isArray((raw as { records?: unknown })?.records)
            ? ((raw as { records: Record<string, unknown>[] }).records)
            : [];
        const complete = rows.filter(row => {
          const length = Number(row.line_length_km ?? row.length_km);
          const speed = Number(row.wave_speed_km_per_ms ?? row.speed_km_per_ms);
          return Number.isFinite(length) && length > 0 && Number.isFinite(speed) && speed > 0;
        }).length;
        setLineHealth({ status: rows.length ? "ready" : "error", total: rows.length, complete });
      } catch {
        if (!disposed) setLineHealth({ status: "error", total: 0, complete: 0 });
      }
    })();
    return () => {
      disposed = true;
      controller.abort();
    };
  }, [token, principal, health.online, fetchJson]);

  const normalCount = checks.filter(check => check.tone === "normal").length;
  const latest = data.faults.value?.records?.[0];
  const recent = data.faults.value?.records?.slice(0, 2) ?? [];
  const devicePage = loggedIn ? data.devices.value : undefined;
  const deviceTotal = devicePage?.counts.total;
  const deviceOnline = devicePage?.counts.online;
  const onlineRate = loggedIn && typeof deviceTotal === "number" && deviceTotal > 0
    ? ((deviceOnline ?? 0) / deviceTotal) * 100
    : null;
  const lineRate = lineHealth.status === "ready" && lineHealth.total > 0
    ? (lineHealth.complete / lineHealth.total) * 100
    : null;
  const faultTotal = loggedIn ? data.faults.value?.total : undefined;
  const pendingTotal = loggedIn ? data.pending.value?.total : undefined;

  const animatedOnlineRate = useAnimatedNumber(onlineRate);
  const animatedLineRate = useAnimatedNumber(lineRate);
  const animatedFaultTotal = useAnimatedNumber(faultTotal ?? null);
  const animatedPendingTotal = useAnimatedNumber(pendingTotal ?? null);

  const loginHint = "登录后查看";
  const onlineNote = !loggedIn
    ? loginHint
    : onlineRate === null
      ? data.devices.status === "error" ? "台账待确认" : "读取中"
      : `${deviceOnline ?? 0} / ${deviceTotal ?? 0} 台在线`;
  const lineRateNote = !loggedIn
    ? loginHint
    : lineRate === null
      ? lineHealth.status === "error" ? "尚未登记参数" : "读取中"
      : `参数齐备 ${lineHealth.complete}/${lineHealth.total} 条`;
  const faultNote = !loggedIn
    ? loginHint
    : faultTotal === undefined
      ? data.faults.status === "error" ? "待确认" : "读取中"
      : latest
        ? `最近 ${shortWhen(latest.occurred_at) || "记录"}`
        : "暂无故障";
  const pendingNote = !loggedIn
    ? loginHint
    : pendingTotal === undefined
      ? data.pending.status === "error" ? "待确认" : "读取中"
      : pendingTotal === 0 ? "均已复核" : "等待人工核对";

  const openFault = () => {
    if (!loggedIn) { navigate("user"); return; }
    if (latest) selectFault(latest.record_id);
    else navigate("fault");
  };
  /** 直达手动测距的对应模式。 */
  const openLocation = (method: "double" | "single") => {
    if (!loggedIn) { navigate("user"); return; }
    patchResultSession({ filters: { mode: method } });
    navigate("result");
  };
  /** 直达波形工作台的指定页签（波形库 / 导入录波）。 */
  const openWave = (tab: "library" | "import") => {
    if (!loggedIn) { navigate("user"); return; }
    patchWaveSession({ activeTab: tab });
    navigate("wave");
  };

  const metrics: Metric[] = [
    {
      key: "online", label: "设备在线率", tone: "steel", icon: Settings2,
      value: formatPercent(animatedOnlineRate), unit: "%", note: onlineNote,
      run: () => navigate(loggedIn ? "device" : "user"),
    },
    {
      key: "health", label: "线路健康度", tone: "sage", icon: Network,
      value: formatPercent(animatedLineRate), unit: "%", note: lineRateNote,
      run: () => navigate(loggedIn ? "topo" : "user"),
    },
    {
      key: "fault", label: "故障记录", tone: "fault", icon: TriangleAlert,
      value: animatedFaultTotal === null ? "—" : String(Math.round(animatedFaultTotal)), unit: "起", note: faultNote,
      run: openFault,
    },
    {
      key: "pending", label: "待复核", tone: "gold", icon: ClipboardCheck,
      value: animatedPendingTotal === null ? "—" : String(Math.round(animatedPendingTotal)), unit: "项", note: pendingNote,
      run: () => navigate(loggedIn ? "admin" : "user"),
    },
  ];

  const shortcuts: Shortcut[] = [
    { key: "double", label: "双端测距", hint: "选择两端录波", icon: ArrowLeftRight, tone: "steel", run: () => openLocation("double") },
    { key: "single", label: "单端测距", hint: "单台装置反推", icon: Ruler, tone: "cyan", run: () => openLocation("single") },
    { key: "library", label: "波形数据", hint: "已入库录波", icon: AudioLines, tone: "sage", run: () => openWave("library") },
    { key: "import", label: "手动测距", hint: "本地录波分析", icon: Upload, tone: "violet", run: () => openLocation("single") },
    { key: "databases", label: "地区与建库", hint: "切换省级库", icon: Database, tone: "cyan", run: () => navigate("databases") },
    { key: "faults", label: "故障记录", hint: "按线路查看", icon: ListFilter, tone: "fault", run: () => navigate("fault") },
  ];

  return (
    <>
      <button type="button" className="nx-province" onClick={() => navigate("databases")} title="切换地区数据库" aria-label={`切换地区数据库：${databaseName ?? "宁夏"}`}>
        <svg className="nx-province-shape" viewBox="0 0 24 24" aria-hidden="true">
          <path d={NINGXIA_OUTLINE} />
        </svg>
        <span className="nx-province-text">
          {databaseName ? <><strong>宁夏 · 省级库</strong><small>{databaseName}</small></> : <strong>宁夏</strong>}
        </span>
        <span className={`nx-province-dot is-${overall}`} title={`运行状态：${overallText(overall)} · ${normalCount}/${checks.length} 项正常`} aria-hidden="true" />
        <ChevronRight className="nx-province-chevron" size={15} aria-hidden="true" />
      </button>
      <div className="nx-cards">
        <section className="nx-panel nx-radar" aria-label="运行概况">
          <header className="nx-panel-head">
            <span className="nx-panel-title"><span className="nx-panel-index">01</span><h2>运行概况</h2></span>
            <button type="button" className="nx-panel-link" onClick={openOverview} title="展开完整总览">
              完整总览
              <ChevronRight size={13} aria-hidden="true" />
            </button>
          </header>
          <div className="nx-metrics">
            {metrics.map(metric => {
              const Icon = metric.icon;
              return (
                <button
                  key={metric.key}
                  type="button"
                  className={`nx-metric is-${metric.tone}`}
                  onClick={metric.run}
                  aria-label={`${metric.label} ${metric.value}${metric.unit}，${metric.note}`}
                >
                  <span className="nx-metric-top">
                    <span className="nx-metric-label">{metric.label}</span>
                    <Icon size={14} strokeWidth={1.8} aria-hidden="true" />
                  </span>
                  <span className="nx-metric-value">{metric.value}<small>{metric.unit}</small></span>
                  <span className="nx-metric-note" title={metric.note}>{metric.note}</span>
                </button>
              );
            })}
          </div>
          <p className="nx-panel-foot">
            <span className={`nx-run-dot is-${overall}`} aria-hidden="true" />
            {overallText(overall)} · {normalCount}/{checks.length} 项检查通过
            <span className="nx-panel-clock">{clock(data.faults.checkedAt)}</span>
          </p>
        </section>

        <section className="nx-panel nx-shortcuts" aria-label="快捷入口">
          <header className="nx-panel-head">
            <span className="nx-panel-title"><span className="nx-panel-index">02</span><h2>快捷入口</h2></span>
            <span className="nx-panel-hint">一键直达</span>
          </header>
          <div className="nx-shortcut-grid">
            {shortcuts.map(item => {
              const Icon = item.icon;
              return (
                <button key={item.key} type="button" className={`nx-shortcut is-${item.tone}`} onClick={item.run} title={item.hint}>
                  <span className="nx-shortcut-icon"><Icon size={16} strokeWidth={1.7} aria-hidden="true" /></span>
                  <span className="nx-shortcut-text">
                    <strong>{item.label}</strong>
                    <small>{item.hint}</small>
                  </span>
                  <ChevronRight className="nx-shortcut-chevron" size={13} aria-hidden="true" />
                </button>
              );
            })}
          </div>
        </section>

        <section className="nx-panel nx-recent" aria-label="最近故障">
          <header className="nx-panel-head">
            <span className="nx-panel-title"><span className="nx-panel-index">03</span><h2>最近故障</h2></span>
            <button type="button" className="nx-panel-link" onClick={() => navigate(loggedIn ? "fault" : "user")}>
              全部
              <ChevronRight size={13} aria-hidden="true" />
            </button>
          </header>
          {recent.length ? (
            <ul className="nx-recent-list">
              {recent.map(record => (
                <li key={record.record_id}>
                  <button
                    type="button"
                    className="nx-recent-row"
                    onClick={() => selectFault(record.record_id)}
                    aria-label={`查看 ${readableLineName(record.line)} 的故障`}
                  >
                    <span className="nx-recent-main">
                      <strong>{readableLineName(record.line)}</strong>
                      <small>{shortWhen(record.occurred_at) || "时间待确认"}</small>
                    </span>
                    <span className={`nx-recent-chip is-${record.status}`}>{REVIEW_TEXT[record.status] ?? "待确认"}</span>
                  </button>
                </li>
              ))}
            </ul>
          ) : (
            <p className="nx-panel-empty">
              <Activity size={15} strokeWidth={1.6} aria-hidden="true" />
              {!loggedIn ? "登录后查看最近故障" : data.faults.status === "loading" ? "正在读取…" : "暂无故障记录"}
            </p>
          )}
          <p className="nx-panel-foot">
            共 {lineCount === null ? "—" : lineCount} 个线路区段
            {lineStatus === "error" ? " · 拓扑待确认" : ""}
          </p>
        </section>

        <WeatherCard />
      </div>
    </>
  );
}

