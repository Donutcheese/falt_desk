import { useEffect, useState } from "react";

import { useAppSession } from "../../state/index.ts";
import { PageState, type UiState } from "../shared/PageState";
import {
  HA_CALIBER,
  HA_PATH,
  HA_PERMISSION,
  HA_SWITCHOVER_PATH,
  haCheck,
  haErrorText,
  haModeText,
  haRoleText,
  heartbeatAgeText,
  readHa,
  switchoverAvailability,
  type HaStatus,
} from "../../api/ha.ts";

type Failure = { code?: string; message: string; details?: Record<string, unknown> | null };

function reasonOf(failure: Failure): string | null {
  if (typeof failure.details?.reason === "string") return failure.details.reason;
  return failure.code ?? null;
}

/**
 * 主备状态与切换（docx 段 238 / 段 13，轮 59 起真实可用）。
 *
 * 只显示后端真实返回的租约状态：单机模式下如实写「未启用」并禁用切换按钮；
 * 租约模式下备机可接管、主机可交棒。切不切换由后端裁决，页面不假装成功。
 */
export function HaPanel() {
  const { token, fetchJson, can, pushToast } = useAppSession();
  const authToken = token ?? "";
  const canSwitch = can(HA_PERMISSION);
  const canRead = can("audit.read");
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [denied, setDenied] = useState(false);
  const [status, setStatus] = useState<HaStatus | null>(null);
  const [reloadAt, setReloadAt] = useState(0);
  const [busy, setBusy] = useState(false);
  const [target, setTarget] = useState("");
  const [force, setForce] = useState(false);
  const [hint, setHint] = useState<string | null>(null);

  useEffect(() => {
    if (!canRead) {
      setDenied(true);
      setLoading(false);
      return;
    }
    let cancelled = false;
    setLoading(true);
    void fetchJson<unknown>(HA_PATH, authToken).then((result) => {
      if (cancelled) return;
      setLoading(false);
      if (!result.ok) {
        setDenied(result.failure.code === "forbidden" || result.failure.code === "unauthorized");
        setError(haErrorText(reasonOf(result.failure) ?? undefined, result.failure.message || "主备状态读取失败"));
        return;
      }
      const parsed = readHa(result.data);
      setDenied(false);
      setError(parsed ? null : "主备状态读取不完整：平台没有给出运行模式与切换能力信息。");
      setStatus(parsed ?? null);
    });
    return () => {
      cancelled = true;
    };
  }, [canRead, fetchJson, authToken, reloadAt]);

  const check = haCheck(status);
  const availability = switchoverAvailability(status, canSwitch);

  async function switchover(kind: "takeover" | "handover") {
    setHint(null);
    setBusy(true);
    const body = kind === "handover"
      ? { target_node: target.trim() }
      : force
        ? { force: true }
        : {};
    const result = await fetchJson<unknown>(HA_SWITCHOVER_PATH, authToken, {
      method: "POST",
      body: JSON.stringify(body),
    });
    setBusy(false);
    if (!result.ok) {
      const message = haErrorText(reasonOf(result.failure) ?? undefined, result.failure.message || "主备切换失败");
      setHint(message);
      pushToast("danger", message);
      return;
    }
    const parsed = readHa(result.data);
    if (parsed) setStatus(parsed);
    setForce(false);
    setHint(kind === "handover" ? `已把主机交给 ${target.trim()}，本机转为备机。` : "本机已接管为主机，可以继续录入和修改。");
    pushToast("success", kind === "handover" ? "已交棒" : "已接管");
    setReloadAt((value) => value + 1);
  }

  const uiState: UiState = loading ? "loading" : denied ? "denied" : error ? "error" : "real";

  return (
    <section className="overview-panel ha-panel" data-region="home.ha">
      <div className="panel-heading">
        <div>
          <span className="eyebrow">主备运行</span>
          <h2>主备状态</h2>
        </div>
        <button
          type="button"
          className="text-action"
          data-region="home.ha.refresh"
          onClick={() => setReloadAt((value) => value + 1)}
          disabled={loading}
        >
          刷新
        </button>
      </div>
      <p className="chart-caption">{check.detail}</p>
      <PageState region="home.ha.state" state={uiState} title={denied ? "需要访问权限" : undefined} detail={error ?? undefined}>
        {status ? (
          <>
            <dl className="kv">
              <dt>运行模式</dt>
              <dd>{haModeText(status.mode)}</dd>
              <dt>本机节点</dt>
              <dd className="mono">{status.node_id}</dd>
              <dt>角色</dt>
              <dd>{haRoleText(status.role)}</dd>
              <dt>当前主机</dt>
              <dd className="mono">{status.holder_node ?? "无人持有"}</dd>
              <dt>换主轮次</dt>
              <dd className="mono">{status.epoch}</dd>
              <dt>心跳</dt>
              <dd>
                {status.mode === "lease"
                  ? `${heartbeatAgeText(status.heartbeat_age_ms)}${status.lease_ttl_ms ? ` / 过期 ${(status.lease_ttl_ms / 1000).toFixed(0)} 秒` : ""}`
                  : "—（单机部署没有主备心跳）"}
              </dd>
              <dt>最近错误</dt>
              <dd>{status.last_error ?? "—"}</dd>
            </dl>
            {status.mode === "lease" ? (
              <div className="filters">
                {status.role === "standby" ? (
                  <>
                    <label className="checkline">
                      <input
                        type="checkbox"
                        data-region="home.ha.force"
                        checked={force}
                        onChange={(event) => setForce(event.target.checked)}
                      />
                      确认主机已停机，强制接管
                    </label>
                    <button
                      type="button"
                      className="primary"
                      data-region="home.ha.takeover"
                      disabled={busy || !availability.enabled}
                      onClick={() => void switchover("takeover")}
                    >
                      {busy ? "处理中…" : force ? "强制接管" : "接管为主机"}
                    </button>
                  </>
                ) : (
                  <>
                    <label>
                      交棒给节点
                      <input
                        data-region="home.ha.handover-target"
                        value={target}
                        onChange={(event) => setTarget(event.target.value)}
                        placeholder="目标节点名，例如 node-b"
                      />
                    </label>
                    <button
                      type="button"
                      data-region="home.ha.handover"
                      disabled={busy || !availability.enabled || target.trim() === ""}
                      onClick={() => void switchover("handover")}
                    >
                      {busy ? "处理中…" : "交棒并转备机"}
                    </button>
                  </>
                )}
              </div>
            ) : null}
          </>
        ) : null}
      </PageState>
      {availability.reason ? (
        <p className="small-label long-zh" data-region="home.ha.error">
          {availability.reason}
        </p>
      ) : null}
      {hint ? (
        <p className="small-label long-zh" data-region="home.ha.hint">
          {hint}
        </p>
      ) : null}
      <details className="caliber" data-region="home.ha.caliber">
        <summary>查看口径</summary>
        <p className="small-label long-zh">{HA_CALIBER}</p>
      </details>
    </section>
  );
}
