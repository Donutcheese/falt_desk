import { useCallback, useEffect, useState } from "react";
import { RefreshCw, ShieldAlert } from "lucide-react";

import {
  SYSTEM_ALERTS_CALIBER,
  SYSTEM_ALERTS_REFRESH_MS,
  alertStateLabel,
  alertTone,
  fetchSystemAlerts,
  sortAlerts,
  systemAlertsHeadline,
  type SystemAlerts,
} from "../../api/systemAlerts.ts";
import { useAppSession } from "../../state/index.ts";
import { StatusDot } from "../home/HomePage";

/**
 * 需求①「可观测」的界面侧：把服务端现算的 10 条阈值规则摆出来。
 *
 * - 只走 `GET /api/v2/system/alerts`（权限 `ops.manage`）；
 * - 阈值在服务端，前端不重算、也改不了阈值；
 * - 三档灯：critical 红、warn 黄、ok 绿；detail 原样展示，让值班能看到具体数字。
 */
export function SystemAlertsSection() {
  const { token, fetchJson, can } = useAppSession();
  const authToken = token ?? "";
  const allowed = can("ops.manage");

  const [alerts, setAlerts] = useState<SystemAlerts | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);

  const load = useCallback(async () => {
    if (!allowed) return;
    setLoading(true);
    try {
      setAlerts(await fetchSystemAlerts(fetchJson, authToken));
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
    const timer = window.setInterval(() => void load(), SYSTEM_ALERTS_REFRESH_MS);
    return () => window.clearInterval(timer);
  }, [allowed, load]);

  if (!allowed) {
    return (
      <section className="ops-notes" data-region="ops.alerts" data-state="denied">
        <h4>
          <ShieldAlert size={15} aria-hidden="true" />
          系统告警（按门限判定）
        </h4>
        <p className="small-label">当前账号没有「运维管理」权限，看不到系统告警。</p>
      </section>
    );
  }

  const state = loading ? "loading" : error ? "error" : alerts ? "real" : "idle";
  const rows = alerts ? sortAlerts(alerts.alerts) : [];

  return (
    <section className="ops-alerts" data-region="ops.alerts" data-state={state}>
      <header className="ops-frp-head">
        <h4>
          <ShieldAlert size={15} aria-hidden="true" />
          系统告警（按门限判定）
        </h4>
        <button type="button" data-region="ops.alerts.refresh" disabled={loading} onClick={() => void load()}>
          <RefreshCw size={15} aria-hidden="true" />
          {loading ? "刷新中…" : "刷新"}
        </button>
      </header>

      {error ? (
        <p className="small-label" data-region="ops.alerts.error">
          读取系统告警失败：{error}
        </p>
      ) : null}

      {alerts ? (
        <p className="small-label" data-region="ops.alerts.headline">
          {systemAlertsHeadline(alerts)}
        </p>
      ) : null}

      {rows.length > 0 ? (
        <ul className="ops-alert-list" data-region="ops.alerts.list">
          {rows.map((alert) => (
            <li
              key={alert.code}
              className="ops-alert-item"
              data-region={`ops.alerts.item.${alert.code}`}
              data-state={alert.state}
            >
              <span className="ops-alert-state">
                <StatusDot tone={alertTone(alert.state)} />
                {alertStateLabel(alert.state)}
              </span>
              <span className="ops-alert-label">{alert.label}</span>
              <span className="ops-alert-detail">{alert.detail}</span>
              <code className="ops-alert-metric">{alert.metric}</code>
            </li>
          ))}
        </ul>
      ) : null}

      <p className="small-label" data-region="ops.alerts.caliber">
        {SYSTEM_ALERTS_CALIBER}
      </p>
    </section>
  );
}
