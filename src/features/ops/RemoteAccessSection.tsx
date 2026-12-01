import { useCallback, useEffect, useState } from "react";
import { Cable, RefreshCw, ShieldAlert } from "lucide-react";

import {
  REMOTE_ACCESS_REFRESH_MS,
  fetchRemoteAccess,
  remoteAccessBlocker,
  remoteAccessHeadline,
  legacyExitLabel,
  legacyExitTone,
  remoteAccessReady,
  tunnelTone,
  type RemoteAccessStatus,
} from "../../api/remoteAccess.ts";
import { useAppSession } from "../../state/index.ts";
import { StatusDot } from "../home/HomePage";

/**
 * 需求②「frp 到阿里云 ECS」的 Windows 侧面板：只读诊断本机 frp 客户端。
 *
 * - 只走 `GET /api/v2/ops/frp`（权限 `ops.manage`），不显示 token 明文，也没有改 token 的入口；
 * - 启停隧道统一走进程管理里 `FaultLocation-FRPC` 那一行的「重启」，这里不重复造控制接口；
 * - `port_rejected`（ECS 侧 allowPorts 没放行）如实展示成异常灯，并写清下一步，不假装已连通。
 */
export function RemoteAccessSection() {
  const { token, fetchJson, can } = useAppSession();
  const authToken = token ?? "";
  const allowed = can("ops.manage");

  const [status, setStatus] = useState<RemoteAccessStatus | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);

  const load = useCallback(async () => {
    if (!allowed) return;
    setLoading(true);
    try {
      setStatus(await fetchRemoteAccess(fetchJson, authToken));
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
    const timer = window.setInterval(() => void load(), REMOTE_ACCESS_REFRESH_MS);
    return () => window.clearInterval(timer);
  }, [allowed, load]);

  if (!allowed) {
    return (
      <section className="ops-notes" data-region="ops.frp" data-state="denied">
        <h4>
          <Cable size={15} aria-hidden="true" />
          远程接入（frp 隧道：把本机服务经云服务器转出去）
        </h4>
        <p className="small-label">当前账号没有「运维管理」权限，看不到远程接入诊断。</p>
      </section>
    );
  }

  const blocker = remoteAccessBlocker(status);
  const tone = status ? tunnelTone(status.log.status) : "unknown";
  const ready = remoteAccessReady(status);

  return (
    <section className="ops-frp" data-region="ops.frp" data-state={status?.log.status ?? "loading"}>
      <header className="ops-frp-head">
        <h4>
          <Cable size={15} aria-hidden="true" />
          远程接入（frp 隧道：把本机服务经云服务器转出去）
        </h4>
        <button type="button" data-region="ops.frp.refresh" disabled={loading} onClick={() => void load()}>
          <RefreshCw size={15} aria-hidden="true" />
          {loading ? "刷新中…" : "刷新"}
        </button>
      </header>

      {error ? (
        <p className="ops-frp-error" data-region="ops.frp.error" role="alert">
          读取远程接入失败：{error}
        </p>
      ) : null}

      <p className="ops-headline" data-region="ops.frp.headline">
        <StatusDot tone={tone} /> {remoteAccessHeadline(status)}
      </p>

      {blocker ? (
        <p className="ops-frp-blocker" data-region="ops.frp.blocker" role="alert">
          {blocker}
        </p>
      ) : null}

      {status ? (
        <>
          <dl className="ops-frp-facts">
            <div>
              <dt>frp 目录</dt>
              <dd>
                <code>{status.dir}</code> {status.dir_exists ? "已就绪" : "不存在"}
              </dd>
            </div>
            <div>
              <dt>frpc.exe</dt>
              <dd>
                {status.executable.present
                  ? `${status.executable.bytes ?? 0} 字节`
                  : "缺失"}
              </dd>
            </div>
            <div>
              <dt>配置</dt>
              <dd>
                <code>{status.config.path}</code> {status.config.present ? "已读到" : "缺失"}
              </dd>
            </div>
            <div>
              <dt>frps</dt>
              <dd>
                {status.config.server_addr
                  ? `${status.config.server_addr}:${status.config.server_port ?? 0}`
                  : "未配置"}
                {status.config.tls === null ? "" : status.config.tls ? " · TLS 开" : " · TLS 关"}
              </dd>
            </div>
            <div>
              <dt>认证方式</dt>
              <dd>
                {status.config.auth_method || "—"} · 访问凭证
                {status.config.token_configured === true ? "已配置" : "未配置"}
              </dd>
            </div>
            <div>
              <dt>FRPC 服务</dt>
              <dd data-region="ops.frp.service">
                {status.service.state_label}
                {status.service.pid === null ? "" : ` · 进程号 ${status.service.pid}`}
              </dd>
            </div>
            <div>
              <dt>配置就绪</dt>
              <dd>{ready ? "已就绪" : "未就绪"}</dd>
            </div>
            <div>
              <dt>隧道</dt>
              <dd data-region="ops.frp.tunnel">{status.log.status_label}</dd>
            </div>
            <div>
              <dt>9002 后台出口</dt>
              <dd data-region="ops.frp.legacy" data-state={legacyExitTone(status)}>
                <StatusDot tone={legacyExitTone(status)} />
                {legacyExitLabel(status)}
              </dd>
            </div>
          </dl>

          {status.legacy_exit ? (
            <p className="small-label" data-region="ops.frp.legacy-note">
              {status.legacy_exit.note}
              {status.legacy_exit.listening || !status.legacy_exit.reason
                ? ""
                : `（探测失败：${status.legacy_exit.reason}）`}
            </p>
          ) : null}

          <table className="ops-frp-proxies" data-region="ops.frp.proxies">
            <thead>
              <tr>
                <th>通道名</th>
                <th>类型</th>
                <th>本机地址</th>
                <th>云上端口</th>
              </tr>
            </thead>
            <tbody>
              {status.config.proxies.length === 0 ? (
                <tr>
                  <td colSpan={4}>配置里还没有设置要转发的通道。</td>
                </tr>
              ) : (
                status.config.proxies.map((proxy) => (
                  <tr key={proxy.name}>
                    <td>{proxy.name}</td>
                    <td>{proxy.type || "—"}</td>
                    <td>
                      {proxy.local_ip || "127.0.0.1"}:{proxy.local_port}
                    </td>
                    <td>{proxy.remote_port}</td>
                  </tr>
                ))
              )}
            </tbody>
          </table>

          <div className="ops-frp-log" data-region="ops.frp.log">
            <p className="small-label">
              日志末尾（文件：<code>{status.log.path}</code>）
            </p>
            {status.log.lines.length === 0 ? (
              <p className="small-label">还没有日志：FRPC 后台服务跑起来后，这里会显示它的输出。</p>
            ) : (
              <pre>{status.log.lines.join("\n")}</pre>
            )}
            {status.log.hint ? <p className="small-label">{status.log.hint}</p> : null}
          </div>
        </>
      ) : null}

      <section className="ops-notes" data-region="ops.frp.notes">
        <h4>
          <ShieldAlert size={15} aria-hidden="true" />
          能力与边界
        </h4>
        <ul>
          <li>{status?.caliber ?? "只读查看本机 frp 客户端状态，不回显访问凭证（token）明文。"}</li>
          <li>
            要启停这条隧道别在这里点：到上面 <code>FaultLocation-FRPC</code> 那一行点「重启」（没装这项服务时按钮是灰的）。
          </li>
          <li>
            云上端口通不通取决于云服务器那侧：云服务器上 frps 的 <code>allowPorts</code> 和云安全组都要放行；本机没法自己放行。
          </li>
          <li>
            9002 后台出口（<code>FaultLocation-Ingest-Legacy</code>）只接收原始报文、解析后回包，
            <strong>不存文件、不进台账</strong>；这一块只当场探一下有没有在监听，启停要回到上面进程管理那一行。
          </li>
          <li>对外访问请先在云服务器那侧做 TLS 加密，否则登录口令和访问凭证会以明文经过公网。</li>
          <li>每 15 秒自动刷新；{status ? `读数时间 ${status.generated_at}` : "读数时间 —"}。</li>
        </ul>
      </section>
    </section>
  );
}
