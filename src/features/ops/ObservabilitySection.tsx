import { Radar } from "lucide-react";

import {
  OBSERVABILITY_ASSETS,
  OBSERVABILITY_AUTH,
  OBSERVABILITY_CALIBER,
  OBSERVABILITY_CHECK_COMMAND,
  OBSERVABILITY_ENDPOINT,
  OBSERVABILITY_LIMITS,
  OBSERVABILITY_METRIC_GROUPS,
  OBSERVABILITY_METRICS_BREAKDOWN,
  OBSERVABILITY_SCRAPE_INTERVAL,
  observabilityHeadline,
  observabilityMetricSummary,
} from "../../api/observability.ts";

/**
 * 需求①「外部监控接入」：把 Prometheus 端点与配套文件讲清楚。
 *
 * 纯静态事实（不发请求）：这里只负责可发现，认证与抓取都在外部监控系统那侧做。
 * 文案与 `database_gui/scripts/observability/` 的真实文件由单测交叉核对，防止说法漂移。
 */
export function ObservabilitySection() {
  return (
    <section className="ops-samples" data-region="ops.observability" data-state="real">
      <header className="ops-frp-head">
        <h4>
          <Radar size={15} aria-hidden="true" />
          外部监控接入（给 Prometheus / Grafana 这类监控看板取数）
        </h4>
      </header>

      <p className="small-label" data-region="ops.observability.headline">
        {observabilityHeadline()}
      </p>

      <div className="ops-observability-facts" data-region="ops.observability.facts">
        <div>
          <span className="small-label">取数地址</span>
          <code className="mono">{OBSERVABILITY_ENDPOINT}</code>
        </div>
        <div>
          <span className="small-label">怎么认证</span>
          <span>{OBSERVABILITY_AUTH}</span>
        </div>
        <div>
          <span className="small-label">建议多久抓一次</span>
          <span>{OBSERVABILITY_SCRAPE_INTERVAL}</span>
        </div>
        <div>
          <span className="small-label">指标数量</span>
          <span>{OBSERVABILITY_METRICS_BREAKDOWN}</span>
        </div>
      </div>

      <p className="small-label" data-region="ops.observability.metrics">
        {observabilityMetricSummary()}
      </p>
      <div className="ops-observability-metrics" data-region="ops.observability.metric-groups">
        {OBSERVABILITY_METRIC_GROUPS.map((group) => (
          <div key={group.key} data-region="ops.observability.metric-group">
            <span className="small-label">{group.label}</span>
            <ul className="ops-observability-metric-list">
              {group.metrics.map((metric) => (
                <li key={metric} className="mono">
                  {metric}
                </li>
              ))}
            </ul>
          </div>
        ))}
      </div>

      <div className="ops-samples-table-wrap">
        <table className="ops-samples-table" data-region="ops.observability.assets">
          <thead>
            <tr>
              <th>配套文件</th>
              <th>路径</th>
              <th>用途</th>
            </tr>
          </thead>
          <tbody>
            {OBSERVABILITY_ASSETS.map((asset) => (
              <tr key={asset.key} data-region={`ops.observability.asset.${asset.key}`}>
                <td>{asset.name}</td>
                <td className="mono">{asset.path}</td>
                <td>{asset.purpose}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>

      <p className="small-label" data-region="ops.observability.command-label">
        改完配置先自检：取数地址、看板、告警规则三处要互相对得上：
      </p>
      <pre className="ops-observability-command" data-region="ops.observability.command">
        <code>{OBSERVABILITY_CHECK_COMMAND}</code>
      </pre>

      <ul className="ops-observability-limits" data-region="ops.observability.limits">
        {OBSERVABILITY_LIMITS.map((line) => (
          <li key={line} className="small-label">
            {line}
          </li>
        ))}
      </ul>

      <p className="small-label" data-region="ops.observability.caliber">
        {OBSERVABILITY_CALIBER}
      </p>
    </section>
  );
}
