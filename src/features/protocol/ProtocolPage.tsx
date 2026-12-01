import { useCallback, useEffect, useState } from "react";
import { useFormDraftString, useSessionActiveTab, useSessionFilters } from "../shell/pageSessionHelpers.ts";
import { PageState } from "../shared/PageState";
import { useAppSession } from "../../state/index.ts";
import { OpsOverviewTab } from "./OpsOverviewTab";
import { CommLogsTab } from "./CommLogsTab";
import { QuarantinePanel } from "./QuarantinePanel";
import { ParseRulesTab } from "./ParseRulesTab";
import { ProtocolSendPanel } from "./ProtocolSendPanel";
import { DeviceDebugTab } from "./DeviceDebugTab";
import { copyToClipboard } from "../shared/copyToClipboard";
import { LINKS_MANAGE_READONLY_HINT, writePermissionHint } from "../shared/permissionUi.ts";
import { subscribeStreamItems } from "../../state/events-bus.ts";

export function ProtocolPage() {
  const { token, pushToast, fetchJson, can } = useAppSession();
  const authToken = token ?? "";
  const [tabRaw, setTabRaw] = useSessionActiveTab("proto", "hex");
  // docx 段 227：协议页第三个页签是通讯日志时间线；段 228：第四个页签是异常留存处置；
  // 段 79：第五个页签是自定义报文解析规则。
  const tab =
    tabRaw === "ops"
      ? "ops"
      : tabRaw === "logs"
        ? "logs"
        : tabRaw === "quarantine"
          ? "quarantine"
          : tabRaw === "rules"
            ? "rules"
            : tabRaw === "device-debug"
              ? "device-debug"
              : "hex";
  const setTab = (next: "hex" | "ops" | "logs" | "quarantine" | "rules" | "device-debug") => setTabRaw(next);
  const [hex, setHex] = useFormDraftString("proto", "hexInput", "");
  const [protoFilters, setProtoFilter] = useSessionFilters("proto", { logQuery: "", paused: false });
  const logQuery = String(protoFilters.logQuery);
  const paused = Boolean(protoFilters.paused);
  const [preview, setPreview] = useState("");
  const [state, setState] = useState<"empty" | "real" | "error">("empty");
  const [logLines, setLogLines] = useState<string[]>([]);
  const [hexError, setHexError] = useState<string | null>(null);

  const pushLine = useCallback((line: string) => {
    if (paused) return;
    setLogLines((current) => [line, ...current].slice(0, 300));
  }, [paused]);

  // 收包日志改为订阅 SSE 总线：/api/v2/events 已是 text/event-stream，
  // 按 5s 当 JSON 轮询会一直挂着不返回（P0 契约断裂的残留）。
  useEffect(() => {
    const offItems = subscribeStreamItems((item) => {
      if (item.type === "resync_required") return;
      pushLine(`RX ${item.type}: ${JSON.stringify(item.payload ?? {})}`);
    });
    return () => offItems();
  }, [pushLine]);

  async function parseHex(event: React.FormEvent) {
    event.preventDefault();
    setState("empty");
    setHexError(null);
    if (!/^[0-9a-fA-F\s]*$/.test(hex.trim())) {
      setHexError("报文内容只能填 0-9、A-F 和空格（每两个字符算一个字节）。");
      setState("error");
      return;
    }
    const result = await fetchJson<{ frames: unknown[] }>("/api/v2/protocol/preview", authToken, {
      method: "POST",
      body: JSON.stringify({ hex, now_ms: Date.now() }),
    });
    if (result.ok) {
      setPreview(JSON.stringify(result.data.frames, null, 2));
      setState("real");
      pushLine(`TX preview ${hex.slice(0, 32)}…`);
      return;
    }
    setState("error");
    pushToast("danger", result.failure.message);
  }

  return (
    <div>
      <div className="page-tabs">
        <button type="button" className={tab === "hex" ? "selected" : ""} onClick={() => setTab("hex")}>
          协议工作台
        </button>
        <button type="button" className={tab === "ops" ? "selected" : ""} onClick={() => setTab("ops")}>
          运行概况
        </button>
        <button type="button" className={tab === "logs" ? "selected" : ""} onClick={() => setTab("logs")}>
          通讯日志
        </button>
        <button
          type="button"
          className={tab === "quarantine" ? "selected" : ""}
          onClick={() => setTab("quarantine")}
        >
          异常留存
        </button>
        <button type="button" className={tab === "rules" ? "selected" : ""} onClick={() => setTab("rules")}>
          解析规则
        </button>
        <button
          type="button"
          className={tab === "device-debug" ? "selected" : ""}
          onClick={() => setTab("device-debug")}
        >
          设备调试
        </button>
      </div>

      {tab === "hex" ? (
        <>
          {!can("links.manage") ? <p className="small-label">{LINKS_MANAGE_READONLY_HINT}</p> : null}
          {!can("links.commands.debug_frame") ? (
            <p className="small-label">{writePermissionHint("links.commands.debug_frame")}</p>
          ) : null}
          <PageState region="device.manual" state={state === "error" ? "error" : preview ? "real" : "empty"}>
            <form className="filters" onSubmit={(e) => void parseHex(e)}>
              <label>
                HEX 报文
                <input value={hex} onChange={(e) => setHex(e.target.value)} className="mono" />
              </label>
              <button type="submit" className="primary">
                解析看看
              </button>
              <button
                type="button"
                onClick={() => {
                  void copyToClipboard(preview || hex).then((ok) =>
                    pushToast(ok ? "success" : "danger", ok ? "已复制。" : "复制失败。"),
                  );
                }}
              >
                复制
              </button>
            </form>
            {hexError ? <p className="badge danger">{hexError}</p> : null}
            <pre className="mono" style={{ maxHeight: 240, overflow: "auto" }}>
              {preview || "在上面填报文内容，点「解析看看」，这里会列出拆出来的每一帧。"}
            </pre>
          </PageState>
          <ProtocolSendPanel />
          <section>
            <h2>
              接收/发送日志
              <button type="button" onClick={() => setProtoFilter("paused", !paused)}>
                {paused ? "继续" : "暂停"}
              </button>
              <button type="button" onClick={() => setLogLines([])}>
                清空
              </button>
            </h2>
            <input value={logQuery} onChange={(e) => setProtoFilter("logQuery", e.target.value)} placeholder="过滤日志" />
            <div className="table-scroll" style={{ maxHeight: 200 }}>
              <pre className="mono">
                {logLines.filter((line) => line.toLowerCase().includes(logQuery.toLowerCase())).join("\n") || "—"}
              </pre>
            </div>
            <p className="small-label">十六进制区最多显示 300 行，超出的不再往下记。</p>
          </section>
        </>
      ) : null}

      {tab === "ops" ? <OpsOverviewTab /> : null}
      {tab === "logs" ? <CommLogsTab /> : null}
      {tab === "quarantine" ? <QuarantinePanel /> : null}
      {tab === "rules" ? <ParseRulesTab /> : null}
      {tab === "device-debug" ? <DeviceDebugTab /> : null}
    </div>
  );
}
