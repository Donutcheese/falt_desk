import { CapabilityNotice } from "../shared/CapabilityNotice";
import { EventsHistoryPanel } from "./EventsHistoryPanel";
import { useCallback, useEffect, useRef, useState } from "react";
import { useSessionFilters } from "../shell/pageSessionHelpers.ts";
import { PageState } from "../shared/PageState";
import { useAppSession } from "../../state/index.ts";
import { subscribeStreamItems, subscribeStreamResync } from "../../state/events-bus.ts";
import {
  channelGapText,
  channelStateBadge,
  channelsHeadline,
  emailChannelStatus,
  emailEnqueueHint,
  gatewayEnqueueHint,
  gatewayStatus,
  type PushChannels,
} from "../../api/pushChannels.ts";

const MAX_EVENTS = 50;
/** 队列面板只展示最近这些条，完整列表在服务端分页。 */
const OUTBOX_ROWS = 10;

type PushRecord = {
  id: number;
  target: string;
  payload: string;
  status: string;
  attempt: number;
  last_error: string | null;
  channel: string;
};


type PushDispatcher = {
  enabled: boolean;
  interval_s: number;
  max_attempts: number;
  timeout_ms: number;
  batch_limit: number;
  last_run_at: string | null;
  last_sent: number;
  last_failed: number;
  runs: number;
};

type PushOutbox = {
  records: PushRecord[];
  total: number;
  stats: { pending: number; sent: number; failed: number; tries: number };
  dispatcher: PushDispatcher;
};

type PushFlushResult = {
  attempted: number;
  sent: number;
  failed: number;
  dead: number;
  max_attempts: number;
  queue?: { pending: number; failed: number };
};

function pushStatusBadge(status: string): { text: string; tone: string } {
  if (status === "sent") return { text: "已发送", tone: "success" };
  if (status === "failed") return { text: "发不出去", tone: "danger" };
  return { text: "待发送", tone: "warning" };
}

export function OpsOverviewTab() {
  const { token, can, health, fetchJson, pushToast } = useAppSession();
  const authToken = token ?? "";
  const [summary, setSummary] = useState<Record<string, unknown> | null>(null);
  const [healthV1, setHealthV1] = useState<string>("—");
  const [events, setEvents] = useState<unknown[]>([]);
  const [outbox, setOutbox] = useState<PushOutbox | null>(null);
  const [channels, setChannels] = useState<PushChannels | null>(null);
  const [flushing, setFlushing] = useState(false);
  const [opsFilters, setOpsFilter] = useSessionFilters("proto-ops", { eventFilter: "" });
  const eventFilter = opsFilters.eventFilter;
  const snapshotRef = useRef<unknown[]>([]);

  const loadOutbox = useCallback(async () => {
    const result = await fetchJson<PushOutbox>(`/api/v2/push/outbox?limit=${OUTBOX_ROWS}`, authToken);
    if (result.ok) setOutbox(result.data);
    else setOutbox(null);
  }, [authToken, fetchJson]);

  const loadChannels = useCallback(async () => {
    const result = await fetchJson<PushChannels>("/api/v2/push/channels", authToken);
    if (result.ok) setChannels(result.data);
    else setChannels(null);
  }, [authToken, fetchJson]);


  const load = useCallback(async () => {
    const dash = await fetchJson<Record<string, unknown>>("/api/v1/dashboard/summary", authToken);
    if (dash.ok) setSummary(dash.data);
    const h = await fetchJson<{ status?: string }>("/api/v1/health", authToken);
    if (h.ok) setHealthV1(String(h.data.status ?? "ok"));
    await loadOutbox();
    await loadChannels();
  }, [authToken, fetchJson, loadOutbox, loadChannels]);

  useEffect(() => {
    void load();
    const timer = window.setInterval(() => void load(), 10000);
    return () => window.clearInterval(timer);
  }, [load]);

  // 事件改为订阅会话层的 SSE 总线：原来这里把 /api/v2/events 当 JSON 轮询，
  // 契约改成 text/event-stream 后该请求会一直挂着不返回。
  useEffect(() => {
    const offItems = subscribeStreamItems((item) => {
      const next = [item, ...snapshotRef.current].slice(0, MAX_EVENTS);
      snapshotRef.current = next;
      setEvents(next);
    });
    const offResync = subscribeStreamResync(() => {
      snapshotRef.current = [];
      setEvents([]);
    });
    return () => {
      offItems();
      offResync();
    };
  }, []);

  async function flushOutbox() {
    setFlushing(true);
    const result = await fetchJson<PushFlushResult>("/api/v2/push/outbox/flush", authToken, {
      method: "POST",
    });
    setFlushing(false);
    if (!result.ok) {
      pushToast("danger", result.failure.message);
      return;
    }
    const data = result.data;
    pushToast(
      data.failed > 0 ? "warning" : "success",
      `补发完成：试了 ${data.attempted} 条，成功 ${data.sent} 条，失败 ${data.failed} 条，其中 ${data.dead} 条已停止重试。`,
    );
    void loadOutbox();
  }

  async function rearmPush(record: PushRecord) {
    const result = await fetchJson(`/api/v2/push/outbox/${record.id}/rearm`, authToken, {
      method: "POST",
    });
    if (result.ok) {
      pushToast("success", `推送 ${record.id} 已重新入队。`);
      void loadOutbox();
    } else {
      pushToast("danger", result.failure.message);
    }
  }

  const filteredEvents = events.filter((row) => JSON.stringify(row).toLowerCase().includes(eventFilter.toLowerCase()));
  const dispatcher = outbox?.dispatcher;
  const canWrite = can("notifications.write");
  const emailStatus = emailChannelStatus(channels);
  const smsStatus = gatewayStatus(channels, "sms");
  const appStatus = gatewayStatus(channels, "app");
  const ftpStatus = gatewayStatus(channels, "ftp");

  return (
    <PageState region="shell.health" state="real">
      <div className="parameter-grid">
        <div>
          <span className="small-label">页面与平台的连通检查</span>
          <p className={health.online ? "badge success" : "badge danger"}>{health.message}</p>
        </div>
        <div>
          <span className="small-label">平台自检结果（原始返回）</span>
          <p className="mono">{healthV1}</p>
        </div>
        <div>
          <span className="small-label">数据结构版本 / 汇总</span>
          <p className="mono">{summary ? JSON.stringify(summary) : "—"}</p>
        </div>
        <div>
          <span className="small-label">推送队列</span>
          <p>
            {outbox
              ? `待发送 ${outbox.stats.pending} 条 · 发不出去 ${outbox.stats.failed} 条`
              : "—"}
          </p>
        </div>
      </div>

      <section className="push-outbox">
        <div className="push-head">
          <strong>通知渠道台账</strong>
          <span className="hint">
            {channelsHeadline(channels)}
            没接上的渠道不会假装发出去：往它推会直接被拒绝，并说明还缺什么。
          </span>
        </div>
        <div className="table-scroll channel-table">
          <table>
            <thead>
              <tr>
                <th>渠道</th>
                <th>状态</th>
                <th>缺口 / 前置配置</th>
                <th>验收文档出处</th>
              </tr>
            </thead>
            <tbody>
              {(channels?.channels ?? []).map((channel) => {
                const badge = channelStateBadge(channel);
                return (
                  <tr key={channel.channel}>
                    <td className="channel-cell">
                      <span className="mono">{channel.channel}</span> {channel.label}
                      <p className="small-label">{channel.delivery}</p>
                    </td>
                    <td>
                      <span className={`badge ${badge.tone}`}>{badge.text}</span>
                    </td>
                    <td className="channel-gap">{channelGapText(channel)}</td>
                    <td className="small-label">{channel.docx}</td>
                  </tr>
                );
              })}
              {channels && channels.channels.length === 0 ? (
                <tr>
                  <td colSpan={4}>暂无渠道信息。</td>
                </tr>
              ) : null}
            </tbody>
          </table>
        </div>
        <p className="small-label">{channels?.caliber ?? ""}</p>
        <p className="small-label" data-region="push.email" data-tone={emailStatus.tone}>
          <span className={`badge ${emailStatus.tone}`}>邮件</span> {emailStatus.text}
        </p>
        <p className="small-label" data-region="push.sms" data-tone={smsStatus.tone}>
          <span className={`badge ${smsStatus.tone}`}>短信</span> {smsStatus.text}
        </p>
        <p className="small-label">{gatewayEnqueueHint("sms")}</p>
        <p className="small-label" data-region="push.app" data-tone={appStatus.tone}>
          <span className={`badge ${appStatus.tone}`}>APP</span> {appStatus.text}
        </p>
        <p className="small-label">{gatewayEnqueueHint("app")}</p>
        <p className="small-label" data-region="push.ftp" data-tone={ftpStatus.tone}>
          <span className={`badge ${ftpStatus.tone}`}>FTP</span> {ftpStatus.text}
        </p>
        <p className="small-label">{gatewayEnqueueHint("ftp")}</p>
      </section>

      <section className="push-outbox">
        <div className="push-head">
          <strong>结果推送队列（断网先存，联网后补发）</strong>
          <span className="hint">
            推送先把结果存在本机队列里，网络恢复后自动发出；失败只会累加尝试次数，次数用完就停下来标成「发不出去」，可以人工点「重新入队」再试。
          </span>
        </div>
        <div className="push-stats">
          <div>
            <span className="small-label">待发送</span>
            <p className="mono">{outbox?.stats.pending ?? "—"}</p>
          </div>
          <div>
            <span className="small-label">已发送</span>
            <p className="mono">{outbox?.stats.sent ?? "—"}</p>
          </div>
          <div>
            <span className="small-label">发不出去</span>
            <p className="mono">{outbox?.stats.failed ?? "—"}</p>
          </div>
          <div>
            <span className="small-label">累计尝试次数</span>
            <p className="mono">{outbox?.stats.tries ?? "—"}</p>
          </div>
        </div>
        <div className="push-actions">
          <span className="small-label">
            {dispatcher
              ? dispatcher.enabled
                ? `自动补发：每 ${dispatcher.interval_s} 秒一次，单条最多试 ${dispatcher.max_attempts} 次，每次最多等 ${dispatcher.timeout_ms} 毫秒；已运行 ${dispatcher.runs} 次`
                : "自动补发：已关闭（FAULT_PLATFORM_PUSH_INTERVAL_SECONDS=0）"
              : "自动补发：状态未知"}
            {dispatcher?.last_run_at ? `；最近 ${dispatcher.last_run_at}` : ""}
          </span>
          <button
            type="button"
            onClick={() => void flushOutbox()}
            disabled={flushing || !canWrite}
            title={canWrite ? "马上把待发送队列投递一遍" : "缺少「通知推送」权限，无法补发"}
          >
            {flushing ? "补发中…" : "立即补发"}
          </button>
          <button type="button" onClick={() => void loadOutbox()}>
            刷新队列
          </button>
        </div>
        <div className="table-scroll">
          <table>
            <thead>
              <tr>
                <th>ID</th>
                <th>渠道</th>
                <th>目标</th>
                <th>状态</th>
                <th>尝试</th>
                <th>最近错误</th>
                <th>操作</th>
              </tr>
            </thead>
            <tbody>
              {(outbox?.records ?? []).map((record) => {
                const badge = pushStatusBadge(record.status);
                return (
                  <tr key={record.id}>
                    <td className="mono">{record.id}</td>
                    <td className="mono">{record.channel}</td>
                    <td className="mono">{record.target}</td>
                    <td>
                      <span className={`badge ${badge.tone}`}>{badge.text}</span>
                    </td>
                    <td className="mono">{record.attempt}</td>
                    <td>{record.last_error ?? "—"}</td>
                    <td>
                      {record.status === "failed" ? (
                        <button
                          type="button"
                          onClick={() => void rearmPush(record)}
                          disabled={!canWrite}
                          title={canWrite ? "把这条发不出去的记录放回待发送队列" : "缺少「通知推送」权限，无法重新入队"}
                        >
                          重新入队
                        </button>
                      ) : (
                        "—"
                      )}
                    </td>
                  </tr>
                );
              })}
              {outbox && outbox.records.length === 0 ? (
                <tr>
                  <td colSpan={7}>队列是空的：现在没有待发送或刚发完的推送。</td>
                </tr>
              ) : null}
            </tbody>
          </table>
        </div>
        <p className="small-label">
          共 {outbox?.total ?? 0} 条推送；列表按状态筛选，由平台分页给出。
          发往 http:// 地址的推送是明文发送（不经加密通道），邮件也走明文 SMTP：涉及敏感内容时请只配内网地址或经前置代理。
        </p>
      </section>

      <div className="filters">
        <label>
          事件过滤
          <input value={eventFilter} onChange={(e) => setOpsFilter("eventFilter", e.target.value)} />
        </label>
        <button type="button" onClick={() => void load()}>
          刷新
        </button>
      </div>
      <div className="table-scroll" style={{ maxHeight: 220 }}>
        <pre className="mono">{JSON.stringify(filteredEvents, null, 2) || "—"}</pre>
      </div>
      <EventsHistoryPanel />
      <CapabilityNotice
        region="capability.push.channels"
        title="推送渠道：网页推送（HTTP）、邮件、短信、APP 已接入；FTP 配好可上传；61850 只在台账登记"
        description="推送由采集和诊断结果写进队列，断网时先存本机、联网后自动补发。想让某个渠道真能发出去，得先配好它的前提：网页推送填一个内网 http:// 地址（明文发送）；邮件配 SMTP 环境变量；短信配短信平台网关；APP 配推送网关；FTP 配服务器与环境变量。配好后由同一个补发任务真实投递，失败一样累加次数、次数用完就停下。FTP 配好但服务器拒收时，对方的原文会写进「最近错误」；61850 未接入前，往它推会被直接拒绝并说明缺什么。"
        technical="投递器使用标准库 TCP（--offline 构建无 reqwest/TLS）：HTTP 走明文 POST，邮件走明文 SMTP（EHLO/AUTH PLAIN/MAIL FROM/RCPT TO/DATA），短信走网关表单 POST（字段按 FAULT_PLATFORM_SMS_BODY 模板拼），APP 走网关 JSON POST（Authorization: Bearer），FTP 走被动模式（USER/PASS/TYPE I/CWD/PASV/STOR，以 226/250 为成功）；HTTP、SMTP、FTP 均不支持 https 与 TLS/SSL，由前置代理终结。"
      />
    </PageState>
  );
}
