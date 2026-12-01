import { useCallback, useEffect, useMemo, useRef, useState } from "react";

/**
 * 设备调试（协议直连观测 + 下发）。
 *
 * 数据不经过平台 API，而是直连本机「设备调试桥」（`database_gui/scripts/device-debug-bridge.py`）：
 *
 *     装置 → 4G → ECS:9000 → 分流中继 → ECS:9003 → frpc → 127.0.0.1:18446 → 本页
 *
 * 与「通讯日志」页签的区别：那边记录的是平台链路事件（连上/断开/命令回执），
 * 这边是设备真实的字节流，RX 是装置发上来的原始帧，TX 是从这里写回装置的字节。
 * 9003 在分流中继里是「可回写」通道，所以下发能力与 gbt 上位机一致。
 */

const BRIDGE_BASE = "http://127.0.0.1:18447";
const MAX_LINES = 500;

type BridgeStatus = {
  connected: boolean;
  peer: string | null;
  connected_at: number | null;
  rx_frames: number;
  tx_frames: number;
  rx_chunks: number;
  tx_chunks: number;
  rx_bytes: number;
  tx_bytes: number;
  last_rx_at: number | null;
  listen: string;
};

type Line = {
  seq: number;
  time: string;
  direction: "rx" | "tx";
  hex: string;
  size: number;
  kind: "chunk" | "frame";
};

type StreamEvent =
  | { type: "status"; status: BridgeStatus }
  | { type: "chunk"; chunk: { time: string; direction: "rx" | "tx"; hex: string; size: number } }
  | { type: "frame"; frame: { time: string; direction: "rx" | "tx"; hex: string; size: number } };

/** 上位机常用的固定帧：心跳（无载荷，25 字节）与「只发帧头」的连通性测试。 */
const TEMPLATES: { label: string; hex: string; hint: string }[] = [
  {
    label: "心跳帧（WFL25-20260705001）",
    hex: "55 66 57 46 4C 32 35 2D 32 30 32 36 30 37 30 35 30 30 31 05 01 00 00 04 65",
    hint: "帧类型 0x05、报文类型 0x01、载荷长度 0，末尾 0x0465 是累加校验。",
  },
  { label: "只发帧头", hex: "55 66", hint: "只验证链路是否通，装置不会回，上位机也解析不了。" },
];

function formatBytes(value: number): string {
  if (value < 1024) return `${value} B`;
  if (value < 1024 * 1024) return `${(value / 1024).toFixed(1)} KB`;
  return `${(value / 1024 / 1024).toFixed(2)} MB`;
}

export function DeviceDebugTab() {
  const [status, setStatus] = useState<BridgeStatus | null>(null);
  const [lines, setLines] = useState<Line[]>([]);
  const [bridgeUp, setBridgeUp] = useState(false);
  const [paused, setPaused] = useState(false);
  const [filter, setFilter] = useState("");
  const [hexInput, setHexInput] = useState("");
  const [sending, setSending] = useState(false);
  const [message, setMessage] = useState<{ kind: "ok" | "err"; text: string } | null>(null);
  const seqRef = useRef(0);
  const pausedRef = useRef(false);
  const listRef = useRef<HTMLDivElement | null>(null);
  const autoScrollRef = useRef(true);

  useEffect(() => {
    pausedRef.current = paused;
  }, [paused]);

  const append = useCallback((line: Line) => {
    setLines((current) => {
      const next = [...current, line];
      return next.length > MAX_LINES ? next.slice(next.length - MAX_LINES) : next;
    });
  }, []);

  useEffect(() => {
    const source = new EventSource(`${BRIDGE_BASE}/api/debug/stream`);
    source.onopen = () => setBridgeUp(true);
    source.onmessage = (event) => {
      setBridgeUp(true);
      let data: StreamEvent;
      try {
        data = JSON.parse(event.data) as StreamEvent;
      } catch {
        return;
      }
      if (data.type === "status") {
        setStatus(data.status);
        return;
      }
      if (pausedRef.current) return;
      const item = data.type === "chunk" ? data.chunk : data.type === "frame" ? data.frame : null;
      if (!item) return;
      seqRef.current += 1;
      append({
        seq: seqRef.current,
        time: item.time,
        direction: item.direction,
        hex: item.hex,
        size: item.size,
        kind: data.type,
      });
    };
    source.onerror = () => setBridgeUp(false);
    return () => source.close();
  }, [append]);

  // 新数据到达时贴到底部，手动往上翻就不再抢滚动条。
  useEffect(() => {
    const node = listRef.current;
    if (node && autoScrollRef.current) node.scrollTop = node.scrollHeight;
  }, [lines]);

  const visible = useMemo(() => {
    const needle = filter.trim().toLowerCase();
    if (!needle) return lines;
    return lines.filter((line) => line.hex.toLowerCase().includes(needle) || line.time.includes(needle));
  }, [lines, filter]);

  async function send() {
    const cleaned = hexInput.replace(/\s+/g, "");
    if (!cleaned) {
      setMessage({ kind: "err", text: "先在报文框里填十六进制内容。" });
      return;
    }
    if (!/^[0-9a-fA-F]+$/.test(cleaned) || cleaned.length % 2 !== 0) {
      setMessage({ kind: "err", text: "只能填 0-9、A-F 和空格，每个字节两位。" });
      return;
    }
    setSending(true);
    setMessage(null);
    try {
      const response = await fetch(`${BRIDGE_BASE}/api/debug/send`, {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ hex: cleaned }),
      });
      const body = (await response.json()) as { detail?: string; bytes?: number };
      if (!response.ok) {
        setMessage({ kind: "err", text: body.detail ?? `发送失败（HTTP ${response.status}）` });
        return;
      }
      setMessage({ kind: "ok", text: `已下发 ${body.bytes ?? cleaned.length / 2} 字节。` });
    } catch (error) {
      setMessage({ kind: "err", text: `连不上调试桥：${error instanceof Error ? error.message : String(error)}` });
    } finally {
      setSending(false);
    }
  }

  const connected = status?.connected ?? false;

  return (
    <div data-region="protocol.device-debug">
      <section className="panel">
        <h3>设备通讯（直连调试通道）</h3>
        <details className="operator-help"><summary>操作说明</summary><p className="small-label long-zh">
          这里看的是装置发上来的原始字节，和上位机「通信日志（HEX）」一致；下发的内容会沿同一条通道写回装置。
          这一页依赖本机的设备调试桥（127.0.0.1:18447），调试桥没启动时页面会提示连不上。
        </p></details>

        <div className="filters">
          <span className={`badge ${connected ? "success" : "danger"}`} data-region="protocol.device-debug.state">
            {connected ? "设备在线" : "设备未连接"}
          </span>
          <span className={`badge ${bridgeUp ? "success" : "danger"}`}>调试桥{bridgeUp ? "已连接" : "未连接"}</span>
          <span className="small-label mono">对端 {status?.peer ?? "—"}</span>
          <span className="small-label mono">收 {status ? formatBytes(status.rx_bytes) : "—"}</span>
          <span className="small-label mono">发 {status ? formatBytes(status.tx_bytes) : "—"}</span>
          <span className="small-label mono">帧 {status ? `${status.rx_frames} / ${status.tx_frames}` : "—"}</span>
          <button
            type="button"
            onClick={() => {
              const next = !paused;
              setPaused(next);
              setMessage({ kind: "ok", text: next ? "已暂停刷新，数据仍在后台接收。" : "继续刷新。" });
            }}
          >
            {paused ? "继续" : "暂停"}
          </button>
          <button
            type="button"
            onClick={() => {
              setLines([]);
              seqRef.current = 0;
            }}
          >
            清空
          </button>
          <button
            type="button"
            onClick={() => {
              autoScrollRef.current = true;
              const node = listRef.current;
              if (node) node.scrollTop = node.scrollHeight;
            }}
          >
            滚到底部
          </button>
          <input value={filter} onChange={(event) => setFilter(event.target.value)} placeholder="过滤（HEX 片段或时间）" />
        </div>

        {!bridgeUp ? (
          <details className="operator-help"><summary>操作说明</summary><p className="badge danger long-zh">
            连不上设备调试桥：先确认 `device-debug-bridge.py` 在跑（127.0.0.1:18447），并且 frpc 的 faultdebug 隧道已连上。
          </p></details>
        ) : null}

        <div
          ref={listRef}
          className="table-scroll"
          data-region="protocol.device-debug.log"
          style={{ maxHeight: 420, overflow: "auto", fontFamily: "var(--font-mono, monospace)", fontSize: 12.5 }}
          onScroll={(event) => {
            const node = event.currentTarget;
            autoScrollRef.current = node.scrollHeight - node.scrollTop - node.clientHeight < 24;
          }}
        >
          {visible.length === 0 ? (
            <p className="small-label">还没有数据：设备接入后会在这里逐条出现。</p>
          ) : (
            visible.map((line) => (
              <div
                key={`${line.seq}-${line.kind}`}
                data-kind={line.kind}
                style={{
                  display: "grid",
                  gridTemplateColumns: "42px 88px 34px 1fr 54px",
                  gap: 8,
                  padding: "3px 6px",
                  borderBottom: "1px solid rgba(127,127,127,0.16)",
                  color: line.direction === "rx" ? "#2563eb" : "#15803d",
                  whiteSpace: "pre-wrap",
                  wordBreak: "break-all",
                }}
              >
                <span style={{ opacity: 0.55 }}>{String(line.seq).padStart(3, "0")}</span>
                <span>{line.time}</span>
                <span>{line.direction === "rx" ? "RX" : "TX"}</span>
                <span>{line.hex}</span>
                <span style={{ opacity: 0.7 }}>{line.size} B</span>
              </div>
            ))
          )}
        </div>
        <p className="small-label">
          最多保留 {MAX_LINES} 条。RX 是设备发上来的原始字节块，TX 是从本页下发的内容；同一段数据既会作为字节块出现，凑成完整帧时还会再标一次帧。
        </p>
      </section>

      <section className="panel" data-region="protocol.device-debug.send">
        <h3>向设备下发</h3>
        <div className="filters">
          <label>
            报文（十六进制）
            <input
              value={hexInput}
              onChange={(event) => setHexInput(event.target.value)}
              className="mono"
              placeholder="例如 55 66 …"
              style={{ minWidth: 420 }}
            />
          </label>
          <button type="button" className="primary" disabled={sending || !connected} onClick={() => void send()}>
            {sending ? "发送中…" : "下发"}
          </button>
        </div>
        <div className="filters">
          {TEMPLATES.map((item) => (
            <button
              key={item.label}
              type="button"
              title={item.hint}
              onClick={() => {
                setHexInput(item.hex);
                setMessage({ kind: "ok", text: `已填入「${item.label}」。` });
              }}
            >
              {item.label}
            </button>
          ))}
        </div>
        {message ? (
          <p className={`badge ${message.kind === "ok" ? "success" : "danger"}`} data-region="protocol.device-debug.message">
            {message.text}
          </p>
        ) : null}
        <details className="operator-help"><summary>操作说明</summary><p className="small-label long-zh">
          下发是原样透传，不做校验补全与帧合法性检查：填什么就发什么。设备未连接时按钮置灰，消息不会排队等重连。
        </p></details>
      </section>
    </div>
  );
}
