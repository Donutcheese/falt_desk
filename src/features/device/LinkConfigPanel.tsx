import { useEffect, useMemo, useState } from "react";

import { useAppSession } from "../../state/index.ts";
import { PageState, type UiState } from "../shared/PageState";
import { readableDeviceName } from "../shared/displayNames";
import { LINKS_MANAGE_READONLY_HINT } from "../shared/permissionUi.ts";
import { capacityCaption, capacityWarning } from "./linkCapacity.ts";
import {
  BAUD_RATES,
  buildLinkConfig,
  closeOutcomeText,
  defaultLinkForm,
  FLOW_CONTROL_TEXT,
  generationText,
  LINK_ADMIN_CALIBER,
  LINK_RUNTIME_CALIBER,
  LINK_ENCODINGS,
  LINK_ENCODING_TEXT,
  LINK_PORTS_PATH,
  LINK_PROFILES,
  LINK_PROFILE_TEXT,
  LINKS_PATH,
  linkErrorText,
  linkOpenPath,
  linkPath,
  linkTransitionPending,
  PARITY_TEXT,
  phaseText,
  type LinkForm,
  type LinkPort,
  type LinkPortList,
  type LinkRecord,
} from "../../api/linkAdmin.ts";

// 过渡阶段的自动刷新预算：每次点打开/关闭或点「刷新台账」给 20 次机会（约 24 秒）。
const AUTO_REFRESH_TICKS = 20;
const AUTO_REFRESH_INTERVAL_MS = 1200;

type LinkListBody = {
  records?: LinkRecord[];
  total?: number;
  max_links?: number | null;
};

function failureReason(failure: { code?: string; details?: Record<string, unknown> | null }): string | null {
  if (typeof failure.details?.reason === "string") return failure.details.reason;
  return failure.code ?? null;
}

/**
 * 链路配置：台账 + 新建 + 关闭（迁移 parity，补齐 `capability.device.links`）。
 *
 * 只写采集端控制面，不落本平台数据库：链路是采集端的运行态，这里只负责把配置送进去、
 * 把阶段与错误原样摆出来。新建成功后由采集端自己打开传输，阶段会从「已配置」走到「传输已打开」。
 */
export function LinkConfigPanel() {
  const { token, fetchJson, can, pushToast } = useAppSession();
  const authToken = token ?? "";
  const canRead = can("links.read");
  const canManage = can("links.manage");
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [records, setRecords] = useState<LinkRecord[]>([]);
  const [total, setTotal] = useState(0);
  const [maxLinks, setMaxLinks] = useState<number | null>(null);
  const [reloadAt, setReloadAt] = useState(0);
  const [form, setForm] = useState<LinkForm>(defaultLinkForm);
  const [busy, setBusy] = useState(false);
  const [formError, setFormError] = useState<string | null>(null);
  const [created, setCreated] = useState<string | null>(null);
  const [ports, setPorts] = useState<LinkPort[]>([]);
  const [portsHint, setPortsHint] = useState<string | null>(null);
  const [closing, setClosing] = useState<string | null>(null);
  const [opening, setOpening] = useState<string | null>(null);
  const [refreshBudget, setRefreshBudget] = useState(0);

  useEffect(() => {
    if (!canRead) {
      setLoading(false);
      return;
    }
    let cancelled = false;
    setLoading(true);
    void fetchJson<LinkListBody>(`${LINKS_PATH}?offset=0&limit=1000`, authToken).then((result) => {
      if (cancelled) return;
      setLoading(false);
      if (!result.ok) {
        setError(linkErrorText(failureReason(result.failure), result.failure.message || "链路列表读取失败"));
        return;
      }
      setError(null);
      setRecords(result.data.records ?? []);
      setTotal(result.data.total ?? (result.data.records ?? []).length);
      setMaxLinks(typeof result.data.max_links === "number" ? result.data.max_links : null);
    });
    return () => {
      cancelled = true;
    };
  }, [canRead, fetchJson, authToken, reloadAt]);

  // 「打开中」「关闭中」只是采集端的过渡阶段：预算内自动刷新台账，阶段停稳后自然收手。
  useEffect(() => {
    if (refreshBudget <= 0 || !linkTransitionPending(records)) return;
    const timer = window.setTimeout(() => {
      setRefreshBudget((rest) => rest - 1);
      setReloadAt((value) => value + 1);
    }, AUTO_REFRESH_INTERVAL_MS);
    return () => window.clearTimeout(timer);
  }, [refreshBudget, records]);

  const state: UiState = loading ? "loading" : error ? "error" : records.length === 0 ? "empty" : "real";
  const warning = capacityWarning(total, maxLinks);

  const summary = useMemo(() => buildLinkConfig(form), [form]);

  const set = <K extends keyof LinkForm>(key: K, value: LinkForm[K]) => {
    setForm((prev) => ({ ...prev, [key]: value }));
    setCreated(null);
  };

  async function detectPorts() {
    setPortsHint(null);
    const result = await fetchJson<LinkPortList>(LINK_PORTS_PATH, authToken);
    if (!result.ok) {
      setPortsHint(linkErrorText(failureReason(result.failure), result.failure.message || "端口枚举失败"));
      return;
    }
    const list = result.data.ports ?? [];
    setPorts(list);
    setPortsHint(
      list.length === 0
        ? "本机没找到串口：请确认采集程序跑在有串口的那台机器上，或改用网络直连（tcp）接采集终端。"
        : `找到 ${list.length} 个串口；点下面的名字直接填进设备节点。`,
    );
  }

  async function submit() {
    if (!summary.ok) {
      setFormError(summary.error);
      return;
    }
    setFormError(null);
    setBusy(true);
    const result = await fetchJson<{ link_id: string; phase: string }>(LINKS_PATH, authToken, {
      method: "POST",
      body: JSON.stringify(summary.config),
    });
    setBusy(false);
    if (!result.ok) {
      const message = linkErrorText(failureReason(result.failure), result.failure.message || "新建链路失败");
      setFormError(message);
      pushToast("danger", message);
      return;
    }
    setCreated(result.data.link_id ?? "");
    setForm((prev) => ({ ...prev, device_id: "" }));
    pushToast("success", `已登记链路（${phaseText(result.data.phase)}）。在台账里点「打开链路」开始传输。`);
    setReloadAt((value) => value + 1);
  }

  async function open(row: LinkRecord) {
    setOpening(row.link_id);
    const result = await fetchJson<{ link_id: string; phase: string }>(linkOpenPath(row.link_id), authToken, {
      method: "POST",
    });
    setOpening(null);
    if (!result.ok) {
      const message = linkErrorText(failureReason(result.failure), result.failure.message || "打开链路失败");
      pushToast("danger", message);
      return;
    }
    pushToast("success", `已请求打开链路（${phaseText(result.data.phase)}）`);
    setRefreshBudget(AUTO_REFRESH_TICKS);
    setReloadAt((value) => value + 1);
  }

  async function close(row: LinkRecord) {
    setClosing(row.link_id);
    const result = await fetchJson<{ link_id: string; phase: string }>(linkPath(row.link_id), authToken, {
      method: "DELETE",
    });
    setClosing(null);
    if (!result.ok) {
      const message = linkErrorText(failureReason(result.failure), result.failure.message || "关闭链路失败");
      pushToast("danger", message);
      return;
    }
    pushToast("success", `已关闭链路（${phaseText(result.data.phase)}）`);
    setRefreshBudget(AUTO_REFRESH_TICKS);
    setReloadAt((value) => value + 1);
  }

  if (!canRead) {
    return <p className="small-label long-zh">当前账号缺少「链路只读」权限，看不到链路台账。</p>;
  }

  return (
    <section className="panel" data-region="device.links.panel">
      <h3>链路台账与配置</h3>
      <p className="small-label long-zh">{capacityCaption(total, maxLinks)}</p>
      <p className="small-label long-zh">{LINK_RUNTIME_CALIBER}</p>
      <div className="filters">
        <button
          type="button"
          className="ghost"
          data-region="device.links.refresh"
          disabled={loading}
          onClick={() => {
            setRefreshBudget(AUTO_REFRESH_TICKS);
            setReloadAt((value) => value + 1);
          }}
        >
          {loading ? "刷新中…" : "刷新台账"}
        </button>
      </div>
      {warning ? (
        <p className="small-label long-zh" data-tone="warn">
          {warning}
        </p>
      ) : null}
      {!canManage ? <p className="small-label long-zh">{LINKS_MANAGE_READONLY_HINT}</p> : null}

      <PageState
        region="device.links.table"
        state={state}
        detail={error ?? undefined}
        title={state === "empty" ? "还没有登记任何链路" : undefined}
      >
        {state === "real" ? (
          <table>
            <thead>
              <tr>
                <th>装置</th>
                <th>传输</th>
                <th>装置地址</th>
                <th>状态</th>
                <th>打开次数</th>
                <th>关闭结果</th>
                <th>操作</th>
              </tr>
            </thead>
            <tbody>
              {records.map((row) => {
                const config = row.config;
                const endpoint =
                  config && config.transport === "tcp"
                    ? `${config.host}:${config.port}`
                    : config && config.transport === "serial"
                      ? config.endpoint
                      : "—";
                const closable = canManage && row.phase !== "closing";
                return (
                  <tr key={row.link_id} data-region="device.links.row" data-link={row.link_id} data-phase={row.phase}>
                    <td title={row.link_id}>{config?.device_id ? readableDeviceName(config.device_id) : "未登记装置"}</td>
                    <td>{config?.transport || "—"}</td>
                    <td className="mono">{endpoint}</td>
                    <td>{phaseText(row.phase)}</td>
                    <td data-region="device.links.generation" data-generation={row.generation ?? ""}>
                      {generationText(row)}
                    </td>
                    <td data-region="device.links.close-outcome" data-close-outcome={row.close_outcome ?? ""}>
                      {closeOutcomeText(row.close_outcome)}
                    </td>
                    <td>
                      <button
                        type="button"
                        className="ghost"
                        data-region="device.links.open"
                        disabled={opening === row.link_id || row.phase === "opening" || row.phase === "transport_open" || row.phase === "closing"}
                        onClick={() => void open(row)}
                      >
                        {opening === row.link_id ? "打开中…" : "打开链路"}
                      </button>
                      <button
                        type="button"
                        className="ghost"
                        data-region="device.links.close"
                        disabled={!closable || closing === row.link_id}
                        onClick={() => void close(row)}
                      >
                        {closing === row.link_id ? "关闭中…" : "关闭链路"}
                      </button>
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        ) : null}
      </PageState>

      <h4>新建链路</h4>
      <details className="operator-help"><summary>操作说明</summary><p className="small-label long-zh">
        这里的配置只送到采集程序，不写本平台台账。新建只是先登记（阶段「已配置」），要在上面台账里点「打开链路」才真正开始传输；
        打开和关闭由采集程序在后台推进，刚点完可能还显示「打开中」「关闭中」，这段时间页面会自动刷新，也可以点「刷新台账」手动确认。
      </p></details>
      <div className="filters" data-region="device.links.form">
        <label>
          传输
          <select value={form.transport} onChange={(event) => set("transport", event.target.value as LinkForm["transport"])}>
            <option value="tcp">网络直连（tcp，接采集终端）</option>
            <option value="serial">本机串口（serial）</option>
          </select>
        </label>
        <label>
          装置标识
          <input
            value={form.device_id}
            placeholder="YM-01"
            onChange={(event) => set("device_id", event.target.value)}
          />
        </label>
        <label>
          报文规约
          <select value={form.profile} onChange={(event) => set("profile", event.target.value as LinkForm["profile"])}>
            {LINK_PROFILES.map((profile) => (
              <option key={profile} value={profile}>
                {LINK_PROFILE_TEXT[profile]}
              </option>
            ))}
          </select>
        </label>
        <label>
          采样编码
          <select value={form.encoding} onChange={(event) => set("encoding", event.target.value as LinkForm["encoding"])}>
            {LINK_ENCODINGS.map((encoding) => (
              <option key={encoding} value={encoding}>
                {LINK_ENCODING_TEXT[encoding]}
              </option>
            ))}
          </select>
        </label>
        <label>
          手动采样率（Hz，留空跟随报文）
          <input
            value={form.manual_rate_hz}
            placeholder="留空"
            onChange={(event) => set("manual_rate_hz", event.target.value)}
          />
        </label>
        <label>
          断线自动重连
          <select
            value={form.auto_reconnect ? "yes" : "no"}
            onChange={(event) => set("auto_reconnect", event.target.value === "yes")}
          >
            <option value="yes">重连</option>
            <option value="no">不重连</option>
          </select>
        </label>
        {form.transport === "tcp" ? (
          <>
            <label>
              主机
              <input value={form.host} placeholder="127.0.0.1" onChange={(event) => set("host", event.target.value)} />
            </label>
            <label>
              端口
              <input value={form.port} placeholder="9000" onChange={(event) => set("port", event.target.value)} />
            </label>
          </>
        ) : (
          <>
            <label>
              设备节点
              <input
                value={form.endpoint}
                placeholder="COM3 或 /dev/ttyS0"
                onChange={(event) => set("endpoint", event.target.value)}
              />
            </label>
            <label>
              波特率
              <select value={form.baud_rate} onChange={(event) => set("baud_rate", event.target.value)}>
                {BAUD_RATES.map((rate) => (
                  <option key={rate} value={String(rate)}>
                    {rate}
                  </option>
                ))}
              </select>
            </label>
            <label>
              校验位
              <select value={form.parity} onChange={(event) => set("parity", event.target.value)}>
                {Object.entries(PARITY_TEXT).map(([value, text]) => (
                  <option key={value} value={value}>
                    {text}
                  </option>
                ))}
              </select>
            </label>
            <label>
              流控
              <select value={form.flow_control} onChange={(event) => set("flow_control", event.target.value)}>
                {Object.entries(FLOW_CONTROL_TEXT).map(([value, text]) => (
                  <option key={value} value={value}>
                    {text}
                  </option>
                ))}
              </select>
            </label>
          </>
        )}
      </div>

      <div className="filters">
        <button type="button" data-region="device.links.create" disabled={!canManage || busy} onClick={() => void submit()}>
          {busy ? "提交中…" : "新建链路（登记）"}
        </button>
        {form.transport === "serial" ? (
          <button type="button" className="ghost" data-region="device.links.ports" onClick={() => void detectPorts()}>
            查找本机串口
          </button>
        ) : null}
      </div>

      {portsHint ? (
        <p className="small-label long-zh" data-region="device.links.ports-hint">
          {portsHint}
        </p>
      ) : null}
      {ports.length > 0 ? (
        <p className="small-label long-zh">
          {ports.map((port) => (
            <button
              key={port.name}
              type="button"
              className="chip"
              disabled={!port.available}
              onClick={() => set("endpoint", port.name)}
            >
              {port.name}
              {port.available ? "" : "（占用）"}
            </button>
          ))}
        </p>
      ) : null}

      {created ? (
        <p className="small-label long-zh" data-region="device.links.created">
          链路已登记：在台账里点「打开链路」才会打开传输。
        </p>
      ) : null}
      {formError ? (
        <p className="small-label long-zh" data-tone="danger" data-region="device.links.error">
          {formError}
        </p>
      ) : null}

      <details className="caliber" data-region="device.links.caliber">
        <summary>查看口径</summary>
        <p className="small-label long-zh">{LINK_ADMIN_CALIBER}</p>
      </details>
    </section>
  );
}



