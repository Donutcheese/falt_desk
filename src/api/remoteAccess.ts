// 远程接入（frp 隧道）的诊断数据：只读解析后端 `GET /api/v2/ops/frp`。
//
// 口径与后端一致：配置里的 token 只报「是否配置」，本模块不接收也不显示 token 值；
// 状态里 `port_rejected` 表示 ECS 侧 frps 的 allowPorts 没放行远端端口，本机无法自行放行。

import type { FetchResult } from "./index.ts";
import type { Tone } from "../state/operational.ts";

/** 与 `useAppSession().fetchJson` 同形：`(path, token, init?)`。 */
export type RemoteAccessFetch = <T>(
  path: string,
  token: string,
  init?: RequestInit,
) => Promise<FetchResult<T>>;

export const REMOTE_ACCESS_CALIBER =
  "只读诊断本机 frp 客户端：目录、frpc.exe、配置摘要（token 只报是否配置）、FaultLocation-FRPC 服务状态、frpc 日志尾部。远端 frps 的 allowPorts 与云安全组放行属于 ECS 侧，本机无法自行放行。";

export const REMOTE_ACCESS_REFRESH_MS = 15_000;

export type TunnelState =
  | "no_log"
  | "connected"
  | "port_rejected"
  | "proxy_error"
  | "login_failed"
  | "unknown";

export interface RemoteAccessProxy {
  name: string;
  type: string;
  local_ip: string;
  local_port: number;
  remote_port: number;
}

export interface RemoteAccessLegacyExit {
  service: {
    name: string;
    installed: boolean;
    state: string;
    state_label: string;
    pid: number | null;
    reason?: string;
  };
  listen: string;
  listening: boolean;
  reason: string | null;
  note: string;
}

export interface RemoteAccessStatus {
  dir: string;
  dir_exists: boolean;
  executable: { path: string; present: boolean; bytes: number | null };
  config: {
    path: string;
    present: boolean;
    server_addr: string | null;
    server_port: number | null;
    tls: boolean | null;
    auth_method: string | null;
    token_configured: boolean | null;
    proxies: RemoteAccessProxy[];
  };
  service: {
    name: string;
    installed: boolean;
    state: string;
    state_label: string;
    pid: number | null;
    reason?: string;
  };
  log: {
    path: string;
    present: boolean;
    status: TunnelState;
    status_label: string;
    detail: string | null;
    hint: string;
    lines: string[];
  };
  legacy_exit: RemoteAccessLegacyExit | null;
  generated_at: string;
  caliber: string;
}

function asRecord(value: unknown): Record<string, unknown> | null {
  if (value === null || typeof value !== "object" || Array.isArray(value)) return null;
  return value as Record<string, unknown>;
}

function asString(value: unknown): string | null {
  return typeof value === "string" ? value : null;
}

function asNumber(value: unknown): number | null {
  return typeof value === "number" && Number.isFinite(value) ? value : null;
}

function asBoolean(value: unknown): boolean | null {
  return typeof value === "boolean" ? value : null;
}

const TUNNEL_STATES: TunnelState[] = [
  "no_log",
  "connected",
  "port_rejected",
  "proxy_error",
  "login_failed",
  "unknown",
];

/** 只认后端给的状态；认不出就按 unknown，不编造「已连接」。 */
export function isTunnelState(value: unknown): value is TunnelState {
  return typeof value === "string" && (TUNNEL_STATES as string[]).includes(value);
}

/** 解析一条代理；名字与远端端口缺一不可，否则整条丢弃。 */
export function parseRemoteAccessProxy(raw: unknown): RemoteAccessProxy | null {
  const row = asRecord(raw);
  if (!row) return null;
  const name = asString(row.name);
  const remotePort = asNumber(row.remote_port);
  if (!name || remotePort === null) return null;
  return {
    name,
    type: asString(row.type) ?? "",
    local_ip: asString(row.local_ip) ?? "",
    local_port: asNumber(row.local_port) ?? 0,
    remote_port: remotePort,
  };
}

function parseLegacyService(raw: unknown): RemoteAccessLegacyExit["service"] | null {
  const row = asRecord(raw);
  if (!row) return null;
  const name = asString(row.name);
  if (!name) return null;
  return {
    name,
    installed: asBoolean(row.installed) === true,
    state: asString(row.state) ?? "unknown",
    state_label: asString(row.state_label) ?? "未知",
    pid: asNumber(row.pid),
    reason: asString(row.reason) ?? undefined,
  };
}

/** 解析 9002 出口；结构不全就当没有（页面显示「没读到出口状态」，不编造「已监听」）。 */
export function parseLegacyExit(raw: unknown): RemoteAccessLegacyExit | null {
  const row = asRecord(raw);
  if (!row) return null;
  const service = parseLegacyService(row.service);
  const listen = asString(row.listen);
  if (!service || !listen) return null;
  return {
    service,
    listen,
    listening: asBoolean(row.listening) === true,
    reason: asString(row.reason),
    note: asString(row.note) ?? "",
  };
}

/** 解析诊断响应；结构不对返回 null（页面走「读取失败」分支，不显示半截数据）。 */
export function parseRemoteAccess(raw: unknown): RemoteAccessStatus | null {
  const root = asRecord(raw);
  if (!root) return null;
  const executable = asRecord(root.executable);
  const config = asRecord(root.config);
  const service = asRecord(root.service);
  const log = asRecord(root.log);
  if (!executable || !config || !service || !log) return null;
  const dir = asString(root.dir);
  const status = log.status;
  if (!dir || !isTunnelState(status)) return null;
  const proxyRows = Array.isArray(config.proxies) ? config.proxies : [];
  const proxies = proxyRows
    .map(parseRemoteAccessProxy)
    .filter((row): row is RemoteAccessProxy => row !== null);
  const logLines = Array.isArray(log.lines)
    ? log.lines.filter((line): line is string => typeof line === "string")
    : [];
  return {
    dir,
    dir_exists: asBoolean(root.dir_exists) === true,
    executable: {
      path: asString(executable.path) ?? "",
      present: asBoolean(executable.present) === true,
      bytes: asNumber(executable.bytes),
    },
    config: {
      path: asString(config.path) ?? "",
      present: asBoolean(config.present) === true,
      server_addr: asString(config.server_addr),
      server_port: asNumber(config.server_port),
      tls: asBoolean(config.tls),
      auth_method: asString(config.auth_method),
      token_configured: asBoolean(config.token_configured),
      proxies,
    },
    service: {
      name: asString(service.name) ?? "FaultLocation-FRPC",
      installed: asBoolean(service.installed) === true,
      state: asString(service.state) ?? "unknown",
      state_label: asString(service.state_label) ?? "未知",
      pid: asNumber(service.pid),
      reason: asString(service.reason) ?? undefined,
    },
    log: {
      path: asString(log.path) ?? "",
      present: asBoolean(log.present) === true,
      status,
      status_label: asString(log.status_label) ?? "状态未知",
      detail: asString(log.detail),
      hint: asString(log.hint) ?? "",
      lines: logLines,
    },
    legacy_exit: parseLegacyExit(root.legacy_exit),
    generated_at: asString(root.generated_at) ?? "",
    caliber: asString(root.caliber) ?? REMOTE_ACCESS_CALIBER,
  };
}

/** 隧道状态的灯色。 */
export function tunnelTone(status: TunnelState): Tone {
  switch (status) {
    case "connected":
      return "normal";
    case "port_rejected":
      return "error";
    case "proxy_error":
    case "login_failed":
      return "warning";
    default:
      return "unknown";
  }
}

/** 9002 出口的灯色：在听就正常，没在听但服务没装是未知，装了就报错。 */
export function legacyExitTone(status: RemoteAccessStatus | null): Tone {
  const exit = status?.legacy_exit;
  if (!exit) return "unknown";
  if (exit.listening) return "normal";
  return exit.service.installed ? "error" : "unknown";
}

/** 9002 出口的一句话：监听地址 + 在不在听 + 出口服务状态。 */
export function legacyExitLabel(status: RemoteAccessStatus | null): string {
  const exit = status?.legacy_exit;
  if (!exit) return "没读到出口状态";
  const listening = exit.listening ? "已监听" : "未监听";
  return `${exit.listen} ${listening} · 出口服务 ${exit.service.state_label}`;
}

/** 一段话总结：卡在哪一步。 */
export function remoteAccessHeadline(status: RemoteAccessStatus | null): string {
  if (!status) return "还没读到远程接入状态。";
  if (!status.dir_exists) return `frp 目录不存在：${status.dir}`;
  if (!status.executable.present) return `目录里没有 frpc.exe：${status.executable.path}`;
  if (!status.config.present) return `没有平台自用配置：${status.config.path}`;
  const target = status.config.server_addr
    ? `${status.config.server_addr}:${status.config.server_port ?? 0}`
    : "frps 地址未配置";
  const proxies = status.config.proxies.length;
  const service = status.service.installed
    ? `服务 ${status.service.state_label}`
    : "FRPC 服务未安装";
  return `${target} · ${proxies} 条代理 · ${service} · ${status.log.status_label}`;
}

/** 需要 ECS 侧放行时给出一句明确提示；其它状态返回 null。 */
export function remoteAccessBlocker(status: RemoteAccessStatus | null): string | null {
  if (!status) return null;
  if (status.log.status !== "port_rejected") return null;
  const ports = status.config.proxies.map((proxy) => proxy.remote_port).filter((port) => port > 0);
  const portText = ports.length > 0 ? ports.join(" / ") : "remotePort";
  return `ECS 上的 frps 没放行远端端口 ${portText}：把端口加进 frps 的 allowPorts、放行安全组，再重启 FaultLocation-FRPC 服务。`;
}

/** 配置是否已就绪（目录 + 可执行 + 配置 + token + 代理）。 */
export function remoteAccessReady(status: RemoteAccessStatus | null): boolean {
  if (!status) return false;
  return (
    status.dir_exists &&
    status.executable.present &&
    status.config.present &&
    status.config.token_configured === true &&
    status.config.proxies.length > 0
  );
}

/** 读取诊断。 */
export async function fetchRemoteAccess(
  fetchJson: RemoteAccessFetch,
  token: string,
): Promise<RemoteAccessStatus> {
  const result = await fetchJson<unknown>("/api/v2/ops/frp", token);
  if (!result.ok) {
    throw new Error(
      result.failure?.message || `读取远程接入失败（HTTP ${result.failure?.status ?? 0}）`,
    );
  }
  const parsed = parseRemoteAccess(result.data);
  if (!parsed) throw new Error("远程接入返回结构不符合契约");
  return parsed;
}
