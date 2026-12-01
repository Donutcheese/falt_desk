import { useCallback, useEffect, useRef, useState } from "react";

import { useAppSession } from "../../state/index.ts";
import { PageState, type UiState } from "../shared/PageState";
import {
  buildDebugFrameCommand,
  buildParamSetCommand,
  buildResetCommand,
  COMMAND_POLL_MS,
  commandCancelPath,
  commandKindText,
  commandPath,
  commandStatusText,
  linkCommandsPath,
  linkErrorText,
  LINKS_PATH,
  PARAMETER_CODES,
  parameterCodeText,
  PROTOCOL_SEND_CALIBER,
  PROTOCOL_SEND_PERMISSION,
  PROTOCOL_SEND_TEXT,
  type ProtocolSendKind,
  type CommandReceipt,
  type LinkConfig,
  receiptTerminal,
  receiptText,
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

const KINDS: ProtocolSendKind[] = ["param_set", "reset", "debug_frame"];

function failureReason(failure: { code?: string; details?: Record<string, unknown> | null }): string | null {
  if (typeof failure.details?.reason === "string") return failure.details.reason;
  return failure.code ?? null;
}

function newIdempotencyKey(): string {
  const cryptoApi = globalThis.crypto as Crypto | undefined;
  if (cryptoApi && typeof cryptoApi.randomUUID === "function") return cryptoApi.randomUUID();
  return `cmd-${Date.now()}-${Math.random().toString(16).slice(2, 10)}`;
}

/** 轮询上限：2 秒一次、最多 30 次（约 60 秒），到点停下等人工刷新，不把页面挂在轮询里。 */
const MAX_POLLS = 30;

/**
 * 协议发送（迁移 parity，补齐 `capability.protocol.send`）：链路选择 + 授权 + 受控命令 + 回包确认。
 *
 * 参数整定（param_set，十项 0x0001–0x000A）、装置复位（reset，等 0x01 控制应答）、
 * 调试试发帧（debug_frame，要 `links.commands.debug_frame`，admin 默认没有）都走既有受控命令路由；
 * 202 只代表已受理，装置有没有回包看回执：queued → sent → succeeded / failed / timed_out / cancelled。
 */
export function ProtocolSendPanel() {
  const { token, fetchJson, can, pushToast } = useAppSession();
  const authToken = token ?? "";
  const canRead = can("links.read");
  const canSubmit = can("links.commands.submit");
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [linkOffline, setLinkOffline] = useState(false);
  const [links, setLinks] = useState<LinkRecord[]>([]);
  const [linkId, setLinkId] = useState("");
  const [hex, setHex] = useState("");
  const [kind, setKind] = useState<ProtocolSendKind>("param_set");
  const [values, setValues] = useState<string[]>(() => PARAMETER_CODES.map(() => ""));
  const [frameHex, setFrameHex] = useState("");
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
    void fetchJson<LinkListBody>(`${LINKS_PATH}?offset=0&limit=1000`, authToken).then((result) => {
      if (cancelled) return;
      setLoading(false);
      if (!result.ok) {
        // 控制面未配置（link_unavailable）不是页面出错，而是本机采集端没接上：
        // 按「服务未连接」呈现，避免巡检和现场把它误读成前端故障。
        setLinkOffline(result.failure.code === "link_unavailable");
        setError(linkErrorText(failureReason(result.failure), result.failure.message || "链路列表读取失败"));
        return;
      }
      setError(null);
      setLinkOffline(false);
      const records = result.data.records ?? [];
      setLinks(records);
      setLinkId((current) => (current || records[0]?.link_id || ""));
    });
    return () => {
      cancelled = true;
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
        setHint(result.data.status === "succeeded" ? "装置已回包，这条命令走完流程。" : `命令已收尾：${commandStatusText(result.data.status)}`);
      }
    },
    [authToken, fetchJson],
  );

  useEffect(() => {
    if (!receipt || receiptTerminal(receipt.status)) return;
    if (polls >= MAX_POLLS) {
      setHint("等了约 60 秒还没等到装置回包：可以点「刷新回执」再看，也可以直接取消。");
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
  const kindAllowed = can(PROTOCOL_SEND_PERMISSION[kind]);

  async function submit() {
    if (!linkId) {
      setFormError("先选一条链路：命令是沿这条通道发给装置的");
      return;
    }
    const built =
      kind === "param_set"
        ? buildParamSetCommand(deviceId, hex, values)
        : kind === "reset"
          ? buildResetCommand(deviceId, hex)
          : buildDebugFrameCommand(deviceId, hex, frameHex);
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
      const message = linkErrorText(failureReason(result.failure), result.failure.message || "协议发送失败");
      setFormError(message);
      pushToast("danger", message);
      return;
    }
    setReceipt(result.data);
    setHint(`平台已收下这条命令：${commandStatusText(result.data.status)}；接着等装置回包。`);
    pushToast("success", `命令已提交给平台（${result.data.command_id.slice(0, 8)}），等装置回包。`);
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
    return <p className="small-label long-zh">当前账号没有「链路只读」权限，看不到链路，也就发不出命令。</p>;
  }

  const state: UiState = loading
    ? "loading"
    : error
      ? linkOffline
        ? "offline"
        : "error"
      : links.length === 0
        ? "empty"
        : "real";

  return (
    <section className="panel" data-region="protocol.send">
      <h3>向装置发命令（受控命令）</h3>
      <details className="operator-help"><summary>操作说明</summary><p className="small-label long-zh">
        选链路 → 选命令类型 → 填参数 → 提交。这里回答的是「怎么把一条命令送到装置、怎么知道装置收没收到」：平台收下只说明命令排上队了，装置有没有回包、超时还是失败，都以回执为准。
        参数整定要把十项参数填齐；复位要等装置回一条控制应答；试发报文要单独有调试权限。
      </p></details>
      {!canSubmit ? (
        <p className="small-label long-zh">当前账号没有「命令提交」权限，只能查看回执。</p>
      ) : null}
      <PageState
        region="protocol.send.links"
        state={state}
        detail={error ?? undefined}
        title={
          state === "empty"
            ? "还没有登记任何链路：先到「设备配置 → 链路管理」里新建一条"
            : state === "offline"
              ? "本机采集程序没连上：链路台账读不到。请先确认本机采集程序已启动，再回来刷新。"
              : undefined
        }
      >
        {state === "real" ? (
          <div className="filters" data-region="protocol.send.form">
            <label>
              链路
              <select
                data-region="protocol.send.link"
                value={linkId}
                onChange={(event) => {
                  setLinkId(event.target.value);
                  setReceipt(null);
                  setHint(null);
                }}
              >
                {links.map((link) => (
                  <option key={link.link_id} value={link.link_id}>
                    {link.config?.device_id || link.link_id.slice(0, 8)}（{link.link_id.slice(0, 8)}）
                  </option>
                ))}
              </select>
            </label>
            <label>
              装置地址（17 个字节，按十六进制填）
              <input
                data-region="protocol.send.hex"
                value={hex}
                onChange={(event) => setHex(event.target.value)}
                placeholder="34 个十六进制字符（17 字节）"
                className="mono"
              />
            </label>
            <label>
              命令类型
              <select
                data-region="protocol.send.kind"
                value={kind}
                onChange={(event) => {
                  setKind(event.target.value as ProtocolSendKind);
                  setFormError(null);
                  setReceipt(null);
                  setHint(null);
                }}
              >
                {KINDS.map((item) => (
                  <option key={item} value={item} disabled={!can(PROTOCOL_SEND_PERMISSION[item])}>
                    {PROTOCOL_SEND_TEXT[item]}
                    {can(PROTOCOL_SEND_PERMISSION[item]) ? "" : "（当前账号没有这项权限）"}
                  </option>
                ))}
              </select>
            </label>
          </div>
        ) : null}
      </PageState>

      {state === "real" ? (
        <div data-region="protocol.send.parameters">
          {kind === "param_set" ? (
            <div className="filters">
              {PARAMETER_CODES.map((code, index) => (
                <label key={code}>
                  {parameterCodeText(code)}
                  <input
                    data-region="protocol.send.param"
                    value={values[index]}
                    onChange={(event) => {
                      const next = values.slice();
                      next[index] = event.target.value;
                      setValues(next);
                    }}
                    placeholder="数值"
                  />
                </label>
              ))}
            </div>
          ) : null}
          {kind === "debug_frame" ? (
            <div className="filters">
              <label>
                试发报文（十六进制）
                <input
                  data-region="protocol.send.frame-hex"
                  value={frameHex}
                  onChange={(event) => setFrameHex(event.target.value)}
                  placeholder="例如 55 66 …（每个字节两位）"
                />
              </label>
            </div>
          ) : null}
          <p className="small-label long-zh">
            {kind === "param_set"
              ? "这十项参数编号是固定的（0x0001 到 0x000A，对应验收文档表 G.21）；每项具体代表什么，要看这台装置的现场点表，按点表填值。"
              : kind === "reset"
                ? "复位要等装置回一条 0x01 控制应答：第一个字节是 0x00 算成功、0xFF 算失败；装置一直不回就一直在等，可以点「取消」。"
                : "试发报文按你填的内容原样下发，成不成同样看装置应答。注意这项要单独开通「调试试发」权限，管理员账号默认也没有。"}
          </p>
          <div className="filters">
            <button
              type="button"
              className="primary"
              data-region="protocol.send.submit"
              disabled={busy || !canSubmit || !kindAllowed}
              onClick={() => void submit()}
            >
              提交命令
            </button>
            {receipt && !receiptTerminal(receipt.status) ? (
              <button type="button" data-region="protocol.send.cancel" onClick={() => void cancel()}>
                取消
              </button>
            ) : null}
            {receipt && !receiptTerminal(receipt.status) ? (
              <button type="button" data-region="protocol.send.refresh" onClick={() => void refreshReceipt(receipt.command_id)}>
                刷新回执
              </button>
            ) : null}
          </div>
          {!kindAllowed ? (
            <p className="small-label long-zh" data-region="protocol.send.error">
              当前账号没有这类命令的权限，发不出去；按钮会提前置灰，不会等你点下去才报错。需要的话请管理员开通对应权限。
            </p>
          ) : null}
        </div>
      ) : null}

      {formError ? (
        <p className="badge danger" data-region="protocol.send.error">
          {formError}
        </p>
      ) : null}

      {receipt ? (
        <div className="panel" data-region="protocol.send.receipt" data-status={receipt.status}>
          <h3>回执</h3>
          <p className="long-zh">{receiptText(receipt)}</p>
          <dl className="kv">
            <dt>命令</dt>
            <dd className="mono">{receipt.command_id}</dd>
            <dt>链路</dt>
            <dd className="mono">{receipt.link_id}</dd>
            <dt>命令类型</dt>
            <dd>{commandKindText(receipt.kind)}</dd>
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
        <p className="small-label long-zh" data-region="protocol.send.hint">
          {hint}
        </p>
      ) : null}

      <details className="caliber" data-region="protocol.send.caliber">
        <summary>查看口径</summary>
        <p className="small-label long-zh">{PROTOCOL_SEND_CALIBER}</p>
      </details>
    </section>
  );
}
