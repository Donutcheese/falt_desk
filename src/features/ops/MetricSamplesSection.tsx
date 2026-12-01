import { useCallback, useEffect, useState } from "react";
import { Activity, RefreshCw } from "lucide-react";

import {
  METRIC_HISTORY_CALIBER,
  METRIC_HISTORY_LIMIT,
  METRIC_HISTORY_MINUTES,
  METRIC_HISTORY_REFRESH_MS,
  fetchMetricHistory,
  formatMillis,
  formatSampleTime,
  formatUptime,
  metricHistoryHeadline,
  metricSampleAlertText,
  type MetricHistory,
} from "../../api/metricHistory.ts";
import { useAppSession } from "../../state/index.ts";
import { MetricTrendChart } from "./MetricTrend.tsx";
import type { TrendPick } from "../../api/metricTrend.ts";

// 三张图各自一个量纲：请求/连接、告警规则数、延迟毫秒。
// 同图多条线共用 y 轴才能比较；跨量纲混画会误导（18 个连接 vs 1800 ms）。
const TRAFFIC_PICKS: TrendPick[] = [
  { key: "inflight", label: "在途请求", unit: "", pick: (sample) => sample.inflight },
  { key: "connections", label: "入站连接", unit: "", pick: (sample) => sample.connectionsActive },
  { key: "pool", label: "连接池已用", unit: "", pick: (sample) => sample.poolSize },
];

const ALERT_PICKS: TrendPick[] = [
  { key: "warn", label: "warn 规则数", unit: "", pick: (sample) => sample.alertsWarn },
  { key: "critical", label: "critical 规则数", unit: "", pick: (sample) => sample.alertsCritical },
];

const LATENCY_PICKS: TrendPick[] = [
  { key: "upload", label: "上传 p95", unit: " ms", pick: (sample) => sample.latencyUploadP95Ms },
  { key: "process", label: "处理 p95", unit: " ms", pick: (sample) => sample.latencyProcessP95Ms },
];

/**
 * 需求①「指标自带回看」：把服务端按间隔落库的指标采样读出来。
 *
 * - 只走 `GET /api/v2/system/metrics/history`（权限 `ops.manage`）；
 * - 只读回看，不在这里改采样参数（env 归运维）；
 * - 读不到的计数显示「—」，不画成 0。
 */
export function MetricSamplesSection() {
  const { token, fetchJson, can } = useAppSession();
  const authToken = token ?? "";
  const allowed = can("ops.manage");

  const [history, setHistory] = useState<MetricHistory | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);

  const load = useCallback(async () => {
    if (!allowed) return;
    setLoading(true);
    try {
      setHistory(await fetchMetricHistory(fetchJson, authToken, METRIC_HISTORY_MINUTES, METRIC_HISTORY_LIMIT));
      setError(null);
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    } finally {
      setLoading(false);
    }
  }, [allowed, authToken, fetchJson]);

  useEffect(() => {
    void load();
    if (!allowed) return;
    const timer = window.setInterval(() => void load(), METRIC_HISTORY_REFRESH_MS);
    return () => window.clearInterval(timer);
  }, [allowed, load]);

  if (!allowed) {
    return (
      <section className="ops-notes" data-region="ops.samples" data-state="denied">
        <h4>
          <Activity size={15} aria-hidden="true" />
          运行指标回看（平台自己记的历史）
        </h4>
        <p className="small-label">当前账号没有「运维管理」权限，看不到运行指标回看。</p>
      </section>
    );
  }

  const rows = history ? history.samples.slice().reverse().slice(0, 12) : [];

  return (
    <section className="ops-samples" data-region="ops.samples" data-state={loading ? "loading" : error ? "error" : history ? "real" : "idle"}>
      <header className="ops-frp-head">
        <h4>
          <Activity size={15} aria-hidden="true" />
          运行指标回看（平台自己记的历史）
        </h4>
        <button type="button" data-region="ops.samples.refresh" disabled={loading} onClick={() => void load()}>
          <RefreshCw size={15} aria-hidden="true" />
          {loading ? "刷新中…" : "刷新"}
        </button>
      </header>

      {error ? (
        <p className="small-label" data-region="ops.samples.error">
          读取指标采样失败：{error}
        </p>
      ) : null}

      {history ? (
        <p className="small-label" data-region="ops.samples.headline">
          {metricHistoryHeadline(history)}
        </p>
      ) : null}

      {history && history.count === 0 ? (
        <p className="small-label" data-region="ops.samples.empty">
          平台启动约 60 秒后才会记下第一条；这里只能回看，改采样间隔要维护人员在平台配置里改，本页不开这个口子。
        </p>
      ) : null}

      {history && history.samples.length > 0 ? (
        <div className="ops-trends" data-region="ops.samples.trends">
          <MetricTrendChart
            samples={history.samples}
            picks={TRAFFIC_PICKS}
            title="请求与连接"
            region="ops.samples.trend.traffic"
          />
          <MetricTrendChart
            samples={history.samples}
            picks={ALERT_PICKS}
            title="告警规则数（黄 / 红）"
            region="ops.samples.trend.alerts"
          />
          <MetricTrendChart
            samples={history.samples}
            picks={LATENCY_PICKS}
            title="耗时 p95（95% 比它快）"
            region="ops.samples.trend.latency"
          />
        </div>
      ) : null}

      {rows.length > 0 ? (
        <div className="ops-samples-table-wrap">
          <table className="ops-samples-table" data-region="ops.samples.table">
            <thead>
              <tr>
                <th>采样时间</th>
                <th>运行时长</th>
                <th>正在处理</th>
                <th>连接池</th>
                <th>上传耗时 p95</th>
                <th>处理耗时 p95</th>
                <th>告警条数</th>
              </tr>
            </thead>
            <tbody>
              {rows.map((sample) => (
                <tr key={sample.sampledAt} data-region="ops.samples.row">
                  <td className="mono">{formatSampleTime(sample.sampledAt)}</td>
                  <td>{formatUptime(sample.uptimeSeconds)}</td>
                  <td>{sample.inflight}</td>
                  <td>
                    {sample.poolSize}/{sample.poolMax}
                  </td>
                  <td>{formatMillis(sample.latencyUploadP95Ms)}</td>
                  <td>{formatMillis(sample.latencyProcessP95Ms)}</td>
                  <td data-state={sample.alertsCritical > 0 ? "critical" : sample.alertsWarn > 0 ? "warn" : "ok"}>
                    {metricSampleAlertText(sample)}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      ) : null}

      <p className="small-label" data-region="ops.samples.caliber">
        {METRIC_HISTORY_CALIBER}
      </p>
    </section>
  );
}
