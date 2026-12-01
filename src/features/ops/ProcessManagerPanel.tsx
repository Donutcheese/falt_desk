import { useCallback, useEffect, useMemo, useState } from "react";
import { ExternalLink, RefreshCw, RotateCcw, ShieldAlert, Zap } from "lucide-react";

import {
  OPS_FORCE_HINT,
  OPS_PROCESS_CALIBER,
  OPS_RESTART_HINT,
  fetchOpsProcesses,
  opsProcessesHeadline,
  opsRestartMessage,
  opsStateLabel,
  opsStateTone,
  parseOpsProcessList,
  parseOpsRestartOutcome,
  restartOpsProcess,
  type OpsProcessList,
  type OpsProcessRow,
} from "../../api/opsProcesses.ts";
import { useAppSession } from "../../state/index.ts";
import { StatusDot } from "../home/HomePage";
import { PageState } from "../shared/PageState";
import { RemoteAccessSection } from "./RemoteAccessSection";
import { MetricSamplesSection } from "./MetricSamplesSection";
import { ObservabilitySection } from "./ObservabilitySection";
import { SystemAlertsSection } from "./SystemAlertsSection";
import { TOOL_WINDOW_HINT, desktopToolWindowAvailable, openProcessToolWindow } from "../../api/desktopTools.ts";
import "./ops-processes.css";

const AUTO_REFRESH_MS = 10_000;
const RECONNECT_WAIT_MS = 30_000;

/**
 * 需求⑥ 进程管理面板：本机 Windows 服务的状态灯与普通/强制重启。
 *
 * - 只走 `GET /api/v2/ops/processes` 与 `POST .../{name}/restart`，权限 `ops.manage`；
 * - 重启前必须二次确认（请求体 `confirm: true`），预览里写明会中断什么；
 * - 重启 API 自己时后端回 202（响应写回后由独立进程执行），本面板在此后 30 秒内轮询重连；
 * - 不做「杀任意进程」，也不尝试在没有 WinSW 的平台上冒充能力。
 */
export function ProcessManagerPanel() {
  const { token, fetchJson, can, pushToast } = useAppSession();
  const authToken = token ?? "";
  const allowed = can("ops.manage");

  const [list, setList] = useState<OpsProcessList | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [busyName, setBusyName] = useState("");
  const [reconnecting, setReconnecting] = useState(false);
  // 需求⑥：独立工具窗口只在桌面壳里可用（浏览器没有壳层命令），按钮按能力置灰。
  const [toolWindowReady] = useState(() => desktopToolWindowAvailable());

  const openToolWindow = useCallback(async () => {
    const result = await openProcessToolWindow();
    if (result.ok) {
      pushToast("success", "已在独立窗口打开后台服务管理：关掉那个窗口不影响本页使用。");
      return;
    }
    pushToast("danger", result.message);
  }, [pushToast]);

  const load = useCallback(
    async (quiet: boolean) => {
      if (!allowed) {
        setLoading(false);
        return;
      }
      if (!quiet) setLoading(true);
      const result = await fetchOpsProcesses(fetchJson, authToken);
      if (!result.ok) {
        setError(result.failure.message || "后台服务状态读取失败");
        setLoading(false);
        return;
      }
      const parsed = parseOpsProcessList(result.data);
      if (!parsed) {
        setError("平台返回的服务状态格式不对，本页先不显示；点「刷新状态」重试，仍不行请联系平台维护人员。");
        setLoading(false);
        return;
      }
      setError(null);
      setList(parsed);
      setLoading(false);
    },
    [allowed, authToken, fetchJson],
  );

  useEffect(() => {
    void load(false);
  }, [load]);

  useEffect(() => {
    if (!allowed) return;
    const timer = window.setInterval(() => void load(true), AUTO_REFRESH_MS);
    return () => window.clearInterval(timer);
  }, [allowed, load]);

  const runRestart = useCallback(
    async (row: OpsProcessRow, force: boolean) => {
      const action = force ? "强制重启" : "重启";
      const extra = force ? OPS_FORCE_HINT : OPS_RESTART_HINT;
      const confirmed = window.confirm(`${action} ${row.label}（${row.name}）？\n\n${extra}`);
      if (!confirmed) return;
      setBusyName(row.name);
      const result = await restartOpsProcess(fetchJson, authToken, row.name, { force });
      setBusyName("");
      if (!result.ok) {
        pushToast("danger", `${action}失败：${result.failure.message}`);
        void load(true);
        return;
      }
      const outcome = parseOpsRestartOutcome(result.data, row.name, force, result.status);
      pushToast("success", opsRestartMessage(outcome));
      void load(true);
      if (outcome.deferred) {
        setReconnecting(true);
        const startedAt = Date.now();
        const timer = window.setInterval(() => {
          if (Date.now() - startedAt > RECONNECT_WAIT_MS) {
            window.clearInterval(timer);
            setReconnecting(false);
            void load(true);
            return;
          }
          void fetchOpsProcesses(fetchJson, authToken).then((probe) => {
            if (!probe.ok) return;
            window.clearInterval(timer);
            setReconnecting(false);
            void load(true);
            pushToast("success", "平台服务已恢复，可以继续操作。");
          });
        }, 2000);
      }
    },
    [authToken, fetchJson, load, pushToast],
  );

  const headline = useMemo(() => (list ? opsProcessesHeadline(list) : ""), [list]);

  if (!allowed) {
    return (
      <PageState
        region="ops.processes"
        state="denied"
        reason="missing_permission"
        title="需要「运维管理」权限"
        detail="当前账号没有「运维管理」权限：看不到本机各后台服务的运行状态，也不能重启服务。请换有该权限的账号登录。"
      />
    );
  }

  const state = loading && !list ? "loading" : error ? "error" : "real";

  return (
    <PageState
      region="ops.processes"
      state={state}
      reason={error ? "read_failed" : undefined}
      title={loading && !list ? "正在读取本机服务状态…" : undefined}
      detail={error ?? undefined}
    >
      <div className="ops-actions">
        <button type="button" className="ops-refresh" data-region="ops.process.refresh" onClick={() => void load(false)}>
          <RefreshCw size={15} aria-hidden="true" />
          刷新状态
        </button>
        <button
          type="button"
          className="ops-popup"
          data-region="ops.processes.popup"
          data-state={toolWindowReady ? "available" : "browser_only"}
          disabled={!toolWindowReady}
          title={toolWindowReady ? TOOL_WINDOW_HINT : "网页版打不开独立窗口：这一项只在桌面客户端可用"}
          onClick={() => void openToolWindow()}
        >
          <ExternalLink size={15} aria-hidden="true" />
          在独立窗口打开
        </button>
      </div>

      <div className="ops-summary">
        <p className="ops-headline" data-region="ops.process.headline">
          {headline}
        </p>
        <p className="small-label">
          巡检本机后台服务（数据接收、诊断、平台接口等）时看这一栏：每 10 秒自动刷新，「运行中」表示服务在跑，进程号是它在本机的编号。
          状态直接向本机服务查询（<code>sc queryex</code>），不经过业务台账；平台必需的服务出现「已停止」，先点「重启」，仍起不来再看「系统告警」。
        </p>
        <p className="small-label" data-region="ops.processes.popup.hint" data-state={toolWindowReady ? "available" : "browser_only"}>
          {toolWindowReady
            ? TOOL_WINDOW_HINT
            : "网页版没有独立窗口能力：请在桌面客户端里点这个按钮（现在置灰）。"}
        </p>
        {reconnecting ? (
          <p className="ops-reconnect" data-region="ops.process.reconnecting">
            平台服务正在重启，正在等它恢复（最多 30 秒）…
          </p>
        ) : null}
      </div>

      <div className="ops-cards">
        {list?.records.map((row) => {
          const busy = busyName === row.name;
          return (
            <article
              key={row.name}
              className={`ops-card state-${row.state}`}
              data-region={`ops.process.card.${row.name}`}
              data-state={row.state}
            >
              <header className="ops-card-head">
                <StatusDot tone={opsStateTone(row.state)} />
                <div>
                  <h3>{row.label}</h3>
                  <code className="ops-service-name">{row.name}</code>
                </div>
                <span className="ops-state-label">{opsStateLabel(row.state)}</span>
              </header>
              <dl className="ops-card-facts">
                <div>
                  <dt>进程号</dt>
                  <dd>{row.pid === null ? "—" : row.pid}</dd>
                </div>
                <div>
                  <dt>职责</dt>
                  <dd>{row.role || "—"}</dd>
                </div>
                <div>
                  <dt>必需</dt>
                  <dd>{row.required ? "平台必需" : "可选"}</dd>
                </div>
              </dl>
              {row.reason ? <p className="ops-card-reason">{row.reason}</p> : null}
              <div className="ops-card-actions">
                <button
                  type="button"
                  data-region="ops.process.restart"
                  disabled={busy || !row.installed || !list?.supported}
                  onClick={() => void runRestart(row, false)}
                >
                  <RotateCcw size={15} aria-hidden="true" />
                  {busy ? "重启中…" : "重启"}
                </button>
                <button
                  type="button"
                  className="ops-danger"
                  data-region="ops.process.force"
                  disabled={busy || !row.installed || !list?.supported}
                  onClick={() => void runRestart(row, true)}
                >
                  <Zap size={15} aria-hidden="true" />
                  强制重启
                </button>
              </div>
            </article>
          );
        })}
      </div>

      <SystemAlertsSection />

      <RemoteAccessSection />

      <MetricSamplesSection />

      <ObservabilitySection />

      <section className="ops-notes" data-region="ops.process.notes">
        <h4>
          <ShieldAlert size={15} aria-hidden="true" />
          能力与边界
        </h4>
        <ul>
          <li>{OPS_PROCESS_CALIBER}</li>
          <li>{OPS_RESTART_HINT}</li>
          <li>{OPS_FORCE_HINT}</li>
          <li>
            重启「平台接口」这一项时，页面会先显示「已受理」，再由本机后台执行停止→启动，因此本页会短暂连不上、随后自动恢复；这段时间不要重复点重启。
          </li>
          <li>停机顺序（按依赖关系）：{list?.stop_order.join(" → ") || "—"}；开机按相反顺序。</li>
        </ul>
      </section>
    </PageState>
  );
}
