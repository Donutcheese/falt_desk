import { useCallback, useEffect, useRef, useState } from "react";

import { useAppSession } from "../../state/index.ts";
import { PageState, type UiState } from "../shared/PageState";
import {
  buildManualCommand,
  COMMAND_POLL_MS,
  commandCancelPath,
  commandPath,
  commandStatusText,
  LINK_ADMIN_CALIBER,
  LINKS_PATH,
  MANUAL_COMMAND_TEXT,
  MANUAL_PACKET_TYPES,
  type ManualCommandKind,
  linkCommandsPath,
  linkErrorText,
  receiptTerminal,
  receiptText,
  type CommandReceipt,
  type LinkConfig,
} from "../../api/linkAdmin.ts";

type LinkRecord = {
  link_id: string;
  phase: string;
  config?: LinkConfig;
};

type LinkListBody = {
  records?: LinkRecord[];
  total?: number;
};

function failureReason(failure: { code?: string; details?: Record<string, unknown> | null }): string | null {
  if (typeof failure.details?.reason === "string") return failure.details.reason;
  return failure.code ?? null;
}

function newIdempotencyKey(): string {
  const cryptoApi = globalThis.crypto as Crypto | undefined;
  if (cryptoApi && typeof cryptoApi.randomUUID === "function") return cryptoApi.randomUUID();
  return `cmd-${Date.now()}-${Math.random().toString(16).slice(2, 10)}`;
}

/** 轮询上限：2 秒一次、最多 30 次（约 60 秒），到点就停并提示手动刷新，不把页面挂死在轮询里。 */
const MAX_POLLS = 30;

/**
 * 手动召测：受控命令（param_read）的提交、回执与取消（迁移 parity，补齐 `capability.device.manual`）。
 *
 * 202 只是「命令已受理」，装置有没有回包看回执：queued → sent → succeeded / failed / timed_out / cancelled。
 * 平台不把受理当成功，也不替装置补结论。
 */
export function ManualCommandPanel() {
  const { token, fetchJson, can, pushToast } = useAppSession();
  const authToken = token ?? "";
  const canRead = can("links.read");
  const canSubmit = can("links.commands.submit");
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [links, setLinks] = useState<LinkRecord[]>([]);
  const [observedIds, setObservedIds] = useState<Set<string>>(new Set());
  const [linkId, setLinkId] = useState("");
  const [hex, setHex] = useState("");
  const [kind, setKind] = useState<ManualCommandKind>("param_read");
  const [packetType, setPacketType] = useState(11);
  const [busy, setBusy] = useState(false);
  const [formError, setFormError] = useState<string | null>(null);
  const [receipt, setReceipt] = useState<CommandReceipt | null>(null);
  const [hint, setHint] = useState<string | null>(null);
  const pollCount = useRef(0);
  const [polls, setPolls] = useState(0);

  useEffect(() => {
    if (!canRead) {
      setLoading(false);
      return;
    }
    let cancelled = false;
    const refreshObserved = () => void fetchJson<{ records: { device_id: string; last_seen_at?: string }[] }>(
      "/api/v2/devices/overview?limit=1000", authToken,
    ).then(result => {
      if (!cancelled && result.ok) {
        setObservedIds(new Set(result.data.records.filter(row => row.last_seen_at).map(row => row.device_id)));
      }
    });
    refreshObserved();
    const timer = window.setInterval(refreshObserved, 15000);
    void fetchJson<LinkListBody>(`${LINKS_PATH}?offset=0&limit=1000`, authToken).then((result) => {
      if (cancelled) return;
      setLoading(false);
      if (!result.ok) {
        setError(linkErrorText(failureReason(result.failure), result.failure.message || "链路列表读取失败"));
        return;
      }
      setError(null);
      const records = result.data.records ?? [];
      setLinks(records);
      setLinkId((current) => (current || records[0]?.link_id || ""));
    });
    return () => {
      cancelled = true;
      window.clearInterval(timer);
    };
  }, [canRead, fetchJson, authToken]);

  const refreshReceipt = useCallback(
    async (commandId: string) => {
      const result = await fetchJson<CommandReceipt>(commandPath(commandId), authToken);
      if (!result.ok) {
        setHint(linkErrorText(failureReason(result.failure), result.failure.message || "回执刷新失败"));
        return;
      }
      setReceipt(result.data);
      if (receiptTerminal(result.data.status)) {
        setHint(result.data.status === "succeeded" ? "装置已回包，这条命令走完了。" : `命令已收尾：${commandStatusText(result.data.status)}`);
      }
    },
    [authToken, fetchJson],
  );

  useEffect(() => {
    if (!receipt || receiptTerminal(receipt.status)) return;
    if (polls >= MAX_POLLS) {
      setHint("等了约 60 秒还没等到装置的结论：可以点「刷新回执」继续看，或直接取消这条命令。");
      return;
    }
    const timer = window.setTimeout(() => {
      pollCount.current += 1;
      setPolls(pollCount.current);
      void refreshReceipt(receipt.command_id);
    }, COMMAND_POLL_MS);
    return () => window.clearTimeout(timer);
  }, [receipt, polls, refreshReceipt]);

  const selected = links.find((item) => item.link_id === linkId) ?? null;
  const deviceId = selected?.config?.device_id ?? "";

  async function submit() {
    if (!linkId) {
      setFormError("先选一条链路：召测命令是挂在线路上发的");
      return;
    }
    const built = buildManualCommand(kind, deviceId, hex, packetType);
    if (!built.ok) {
      setFormError(built.error);
      return;
    }
    setFormError(null);
    setBusy(true);
    setHint(null);
    pollCount.current = 0;
    setPolls(0);
    const result = await fetchJson<CommandReceipt>(linkCommandsPath(linkId), authToken, {
      method: "POST",
      headers: { "Idempotency-Key": newIdempotencyKey() },
      body: JSON.stringify(built.command),
    });
    setBusy(false);
    if (!result.ok) {
      const message = linkErrorText(failureReason(result.failure), result.failure.message || "召测命令提交失败");
      setFormError(message);
      pushToast("danger", message);
      return;
    }
    setReceipt(result.data);
    setHint(`命令已受理：${commandStatusText(result.data.status)}；等装置回包。`);
    pushToast("success", `召测已受理（${result.data.command_id.slice(0, 8)}）`);
  }

  async function cancel() {
    if (!receipt) return;
    const result = await fetchJson<CommandReceipt>(commandCancelPath(receipt.command_id), authToken, { method: "POST" });
    if (!result.ok) {
      const message = linkErrorText(failureReason(result.failure), result.failure.message || "取消失败");
      pushToast("danger", message);
      return;
    }
    setReceipt(result.data);
    setHint(`已取消：${commandStatusText(result.data.status)}`);
  }

  if (!canRead) {
    return <p className="small-label long-zh">当前账号没有「链路只读」权限，不能召测。需要的话请管理员开通。</p>;
  }

  const state: UiState = loading ? "loading" : error ? "error" : links.length === 0 ? "empty" : "real";

  return (
    <section className="panel" data-region="device.manual">
      <h3>装置召测（参数读取）</h3>
      <details className="operator-help"><summary>操作说明</summary><p className="small-label long-zh">
        选链路 → 选命令类型 → 填装置地址 → 提交命令。平台提示「已受理」只说明命令收到了，装置到底回没回包、超时还是失败，以下面「回执」为准；
        人工报文 10 秒内没收到装置确认就记为超时，参数召测要等装置回参数应答。
      </p></details>
      {!canSubmit ? (
        <p className="small-label long-zh">当前账号没有「命令提交」权限，只能查看回执。</p>
      ) : null}
      <PageState
        region="device.manual.links"
        state={state}
        detail={error ?? undefined}
        title={state === "empty" ? "还没有登记任何链路：先到「链路管理」里新建一条" : undefined}
      >
        {state === "real" ? (
          <div className="filters" data-region="device.manual.form">
            <label>
              设备 ID / 可下行链路
              <select
                data-region="device.manual.link"
                value={linkId}
                onChange={(event) => {
                  setLinkId(event.target.value);
                  setHex("");
                  setReceipt(null);
                  setHint(null);
                }}
              >
                {links.map((link) => (
                  <option key={link.link_id} value={link.link_id}>
                    {link.config?.device_id || link.link_id.slice(0, 8)}（{link.config?.device_id && observedIds.has(link.config.device_id) ? "已上报" : "未确认上报"}）
                  </option>
                ))}
              </select>
            </label>
            <label>
              命令类型
              <select
                data-region="device.manual.kind"
                value={kind}
                onChange={(event) => {
                  setKind(event.target.value as ManualCommandKind);
                  setReceipt(null);
                  setHint(null);
                }}
              >
                {(Object.keys(MANUAL_COMMAND_TEXT) as ManualCommandKind[]).map((value) => (
                  <option key={value} value={value}>
                    {MANUAL_COMMAND_TEXT[value]}
                  </option>
                ))}
              </select>
            </label>
            {kind === "manual" ? (
              <label>
                报文类型
                <select
                  data-region="device.manual.packet-type"
                  value={packetType}
                  onChange={(event) => setPacketType(Number(event.target.value))}
                >
                  {MANUAL_PACKET_TYPES.map((value) => (
                    <option key={value} value={value}>
                      {value === 9 ? "高速 CH1 行波电流" : value === 10 ? "高速 CH2 隐患电流" : "低速工频电流"}
                    </option>
                  ))}
                </select>
              </label>
            ) : null}
            <label>
              装置地址（17 个字节，按十六进制填）
              <input
                data-region="device.manual.hex"
                value={hex}
                placeholder="34 个十六进制字符（17 字节）"
                onChange={(event) => setHex(event.target.value)}
              />
            </label>
            <button
              type="button"
              data-region="device.manual.submit"
              disabled={!canSubmit || busy}
              onClick={() => void submit()}
            >
              {busy ? "提交中…" : kind === "manual" ? "提交人工报文" : "提交召测（读参数）"}
            </button>
            {receipt && !receiptTerminal(receipt.status) ? (
              <button type="button" className="ghost" data-region="device.manual.cancel" onClick={() => void cancel()}>
                取消命令
              </button>
            ) : null}
            {receipt ? (
              <button
                type="button"
                className="ghost"
                data-region="device.manual.refresh"
                onClick={() => void refreshReceipt(receipt.command_id)}
              >
                刷新回执
              </button>
            ) : null}
          </div>
        ) : null}
      </PageState>

      {formError ? (
        <p className="small-label long-zh" data-tone="danger" data-region="device.manual.error">
          {formError}
        </p>
      ) : null}

      {receipt ? (
        <div className="panel" data-region="device.manual.receipt" data-status={receipt.status}>
          <h4>回执</h4>
          <p className="small-label long-zh" data-region="device.manual.status">
            {receiptText(receipt)}
          </p>
          <dl>
            <dt>命令</dt>
            <dd className="mono">{receipt.command_id}</dd>
            <dt>链路</dt>
            <dd className="mono">{receipt.link_id}</dd>
            <dt>受理时间</dt>
            <dd className="mono">{receipt.created_at}</dd>
            <dt>下发时间</dt>
            <dd className="mono">{receipt.sent_at ?? "—"}</dd>
            <dt>结束时间</dt>
            <dd className="mono">{receipt.finished_at ?? "—"}</dd>
            <dt>装置确认</dt>
            <dd className="mono">
              {receipt.confirmation ? `${receipt.confirmation.device_id} @ ${receipt.confirmation.observed_at}` : "—"}
            </dd>
          </dl>
        </div>
      ) : null}

      {hint ? (
        <p className="small-label long-zh" data-region="device.manual.hint">
          {hint}
        </p>
      ) : null}

      <details className="caliber" data-region="device.manual.caliber">
        <summary>查看口径</summary>
        <p className="small-label long-zh">{LINK_ADMIN_CALIBER}</p>
      </details>
    </section>
  );
}
