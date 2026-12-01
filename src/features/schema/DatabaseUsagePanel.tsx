import { useCallback, useEffect, useState } from "react";

import {
  DB_USAGE_ENDPOINT,
  DB_USAGE_REFRESH_MS,
  databaseUsageHeadline,
  disabledPolicyText,
  formatRows,
  growthRiskText,
  largestTablesText,
  parseDatabaseUsage,
  retentionLabel,
  type DatabaseUsage,
} from "../../api/dbUsage.ts";
import { useAppSession } from "../../state/index.ts";
import { PageState, type UiState } from "../shared/PageState";

/**
 * 库容与保留面板（需求①）：把「哪张表在长大、库有多大、哪些表有保留策略」摆出来。
 *
 * 只读：改保留策略走既有 PUT /api/v2/retention/policies/{table_name}，入口在「人工复核 → 审计 → 历史数据归档（冷热保留）」。
 * 没权限的账号看到的是拒绝态，不是空表——空表会让人以为库里没数据。
 */
export function DatabaseUsagePanel() {
  const { token, fetchJson, can } = useAppSession();
  const authToken = token ?? "";
  const canRead = can("ops.manage");

  const [usage, setUsage] = useState<DatabaseUsage | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [tick, setTick] = useState(0);

  useEffect(() => {
    if (!canRead) {
      setLoading(false);
      return;
    }
    let cancelled = false;
    setLoading(true);
    void fetchJson<unknown>(DB_USAGE_ENDPOINT, authToken).then((result) => {
      if (cancelled) return;
      setLoading(false);
      if (!result.ok) {
        setUsage(null);
        setError(result.failure.message || "库容读取失败");
        return;
      }
      const parsed = parseDatabaseUsage(result.data);
      if (!parsed) {
        setUsage(null);
        setError("平台返回的库容数据不完整，本页先不显示；点「刷新」重试。");
        return;
      }
      setError(null);
      setUsage(parsed);
    });
    return () => {
      cancelled = true;
    };
  }, [canRead, fetchJson, authToken, tick]);

  useEffect(() => {
    if (!canRead) return undefined;
    const timer = window.setInterval(() => setTick((value) => value + 1), DB_USAGE_REFRESH_MS);
    return () => window.clearInterval(timer);
  }, [canRead]);

  const state: UiState = !canRead ? "denied" : loading && !usage ? "loading" : !usage ? "failed" : "real";

  return (
    <section className="panel" data-region="schema.usage">
      <h3>库容与保留</h3>
      <p className="small-label long-zh" data-region="schema.usage.caliber">
        这一栏回答「库会不会撑满」：每张台账表有多少条记录、哪几张长得最快、哪些表配了自动清理。
        每月交运行报表、或平台变慢、备份变大时先看这里；记录数是逐表实数，容量是按库自身统计估算（含索引），只作趋势参考。
        本页只读，不会替你改保留天数——要改请到「人工复核 → 审计 → 历史数据归档（冷热保留）」。每 30 秒自动刷新。
      </p>
      <div className="filters">
        <button type="button" data-region="schema.usage.refresh" onClick={() => setTick((value) => value + 1)}>
          刷新
        </button>
        {usage ? <span className="small-label" data-region="schema.usage.generated">{usage.generated_at}</span> : null}
      </div>
      <PageState
        region="schema.usage.state"
        state={state}
        detail={error ?? undefined}
        title={state === "denied" ? "当前账号没有运维权限" : undefined}
      >
        {usage ? (
          <>
            <p className="small-label long-zh" data-region="schema.usage.headline">
              {databaseUsageHeadline(usage)}
            </p>
            <p className="small-label long-zh" data-region="schema.usage.largest">
              记录最多的表：{largestTablesText(usage)}
            </p>
            <p className="small-label long-zh" data-region="schema.usage.risks">
              {growthRiskText(usage)}
            </p>
            <p className="small-label long-zh" data-region="schema.usage.disabled">
              {disabledPolicyText(usage)}
            </p>

            <h4>各表记录数</h4>
            <div className="table-scroll">
              <table>
                <thead>
                  <tr>
                    <th>数据表</th>
                    <th>记录数</th>
                  </tr>
                </thead>
                <tbody>
                  {usage.tables.map((row) => (
                    <tr key={row.table} data-region={`schema.usage.table.${row.table}`}>
                      <td className="mono">{row.table}</td>
                      <td className="mono">{formatRows(row.rows)}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>

            <h4>保留策略</h4>
            {usage.retention.length > 0 ? (
              <div className="table-scroll">
                <table>
                  <thead>
                    <tr>
                      <th>数据表</th>
                      <th>保留天数</th>
                      <th>状态</th>
                      <th>最后修改</th>
                    </tr>
                  </thead>
                  <tbody>
                    {usage.retention.map((policy) => (
                      <tr key={policy.table_name}>
                        <td className="mono">{policy.table_name}</td>
                        <td className="mono">{policy.hot_days} 天</td>
                        <td data-state={retentionLabel(policy.enabled) === "已启用" ? "normal" : "warning"}>{retentionLabel(policy.enabled)}</td>
                        <td className="mono">{policy.updated_at ?? "—"}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            ) : (
              <details className="operator-help"><summary>操作说明</summary><p className="small-label long-zh">还没有任何台账表配自动清理：会一直变多的数据现在只能人工清理，建议到「人工复核 → 审计 → 历史数据归档」给它们配上保留天数。</p></details>
            )}
            <p className="small-label long-zh" data-region="schema.usage.note">
              {usage.bytes_note}
              {usage.schema_revision ? ` · 数据结构版本 ${usage.schema_revision}` : ""}
            </p>
          </>
        ) : null}
      </PageState>
    </section>
  );
}
