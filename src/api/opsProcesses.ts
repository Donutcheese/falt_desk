/**
 * 用户新增需求⑥「进程管理工具（独立弹窗）」：本机托管服务的状态与重启。
 *
 * 口径与后端 `rust_backend/crates/api/src/ops_processes.rs` 的 `PROCESS_CALIBER` 一致：
 * - 只管理本机 Windows 服务：`FaultLocation-API`、`FaultLocation-Ingest`、`FaultLocation-MariaDB`，
 *   以及可选的 `FaultLocation-FRPC`（未安装就显示「未安装」，不伪造运行中）；
 * - WinSW 是「包装进程 + 业务子进程」两层，状态与 pid 以服务状态里的 pid 为准；
 * - 普通重启 = `sc stop` → 等停止 → `sc start`；强制重启 = `taskkill /F /T` 后 `sc start`；
 * - 重启 API 自己先回 202，再由独立进程执行，界面约 20 秒后重连；
 * - 不提供「杀任意进程」与远程控制。
 */

import type { Tone } from "../state/operational";
import type { FetchResult } from "./legacy-fetch";

export const OPS_PROCESS_CALIBER =
  "只管本机这几个 Windows 后台服务（FaultLocation-API / Ingest / MariaDB，FRPC 可选）：运行状态和进程号取自系统服务查询（sc queryex）；普通重启 = 先停服务、等它停下、再启动（sc stop → sc start），强制重启 = 直接结束该服务的整棵进程树后再启动（taskkill /F /T → sc start）；不提供「结束任意进程」与远程控制。";

export const OPS_RESTART_HINT =
  "重启会中断正在处理的活：平台服务约 20 秒内恢复，采集服务在重启期间暂停收数，台账服务重启会断开所有连接。谁在什么时候重启了哪个服务，都会记进审计（ops.process.restart）。";

export const OPS_FORCE_HINT =
  "强制重启就是直接结束该服务的全部进程再启动（taskkill /F /T 之后 sc start），只在这个服务连普通重启都不响应时才用；正在进行的写操作会直接失败。";

export type OpsProcessState =
  | "running"
  | "stopped"
  | "start_pending"
  | "stop_pending"
  | "paused"
  | "unknown"
  | "not_installed";

export type OpsProcessRow = {
  name: string;
  label: string;
  role: string;
  required: boolean;
  installed: boolean;
  state: OpsProcessState;
  state_label: string;
  pid: number | null;
  reason: string | null;
};

export type OpsProcessList = {
  records: OpsProcessRow[];
  total: number;
  running: number;
  api_pid: number;
  platform: string;
  supported: boolean;
  stop_order: string[];
  generated_at: string;
  caliber: string;
};

export type OpsRestartOutcome = {
  accepted: boolean;
  deferred: boolean;
  force: boolean;
  service: string;
  status: number;
  message: string;
};

const STATES: readonly OpsProcessState[] = [
  "running",
  "stopped",
  "start_pending",
  "stop_pending",
  "paused",
  "unknown",
  "not_installed",
];

const STATE_LABELS: Record<OpsProcessState, string> = {
  running: "运行中",
  stopped: "已停止",
  start_pending: "启动中",
  stop_pending: "停止中",
  paused: "已暂停",
  unknown: "未知",
  not_installed: "未安装",
};

export function isOpsProcessState(value: unknown): value is OpsProcessState {
  return typeof value === "string" && (STATES as readonly string[]).includes(value);
}

export function opsStateLabel(state: OpsProcessState): string {
  return STATE_LABELS[state] ?? "未知";
}

/** 状态灯：运行中绿、过渡态黄、异常红、未安装/未知灰。 */
export function opsStateTone(state: OpsProcessState): Tone {
  if (state === "running") return "normal";
  if (state === "start_pending" || state === "stop_pending" || state === "paused") return "warning";
  if (state === "stopped") return "error";
  return "unknown";
}

function asRecord(value: unknown): Record<string, unknown> | null {
  return value && typeof value === "object" && !Array.isArray(value) ? (value as Record<string, unknown>) : null;
}

function asText(value: unknown): string {
  return typeof value === "string" ? value : "";
}

function asNumber(value: unknown): number | null {
  if (typeof value === "number" && Number.isFinite(value)) return Math.trunc(value);
  if (typeof value === "string" && value.trim() !== "") {
    const parsed = Number.parseInt(value, 10);
    if (Number.isFinite(parsed)) return parsed;
  }
  return null;
}

/** 单行解析：状态不认识就整行丢弃（宁可少画，不冒充已知状态）。 */
export function parseOpsProcessRow(raw: unknown): OpsProcessRow | null {
  const row = asRecord(raw);
  if (!row) return null;
  const name = asText(row.name).trim();
  if (!name) return null;
  if (!isOpsProcessState(row.state)) return null;
  const pid = asNumber(row.pid);
  return {
    name,
    label: asText(row.label).trim() || name,
    role: asText(row.role).trim(),
    required: row.required === true,
    installed: row.installed === true,
    state: row.state,
    state_label: asText(row.state_label).trim() || opsStateLabel(row.state),
    pid: pid !== null && pid > 0 ? pid : null,
    reason: asText(row.reason).trim() || null,
  };
}

export function parseOpsProcessList(raw: unknown): OpsProcessList | null {
  const body = asRecord(raw);
  if (!body) return null;
  const records = Array.isArray(body.records)
    ? body.records.map(parseOpsProcessRow).filter((row): row is OpsProcessRow => row !== null)
    : null;
  if (!records) return null;
  const stopOrder = Array.isArray(body.stop_order)
    ? body.stop_order.filter((item): item is string => typeof item === "string")
    : [];
  const apiPid = asNumber(body.api_pid) ?? 0;
  return {
    records,
    total: asNumber(body.total) ?? records.length,
    running: asNumber(body.running) ?? records.filter((row) => row.state === "running").length,
    api_pid: apiPid > 0 ? apiPid : 0,
    platform: asText(body.platform) || "unknown",
    supported: body.supported === true,
    stop_order: stopOrder,
    generated_at: asText(body.generated_at),
    caliber: asText(body.caliber) || OPS_PROCESS_CALIBER,
  };
}

export function formatOpsPid(pid: number | null): string {
  return pid === null ? "—" : `进程号 ${pid}`;
}

/** 抬头：几个服务、各自状态分布、当前 API pid。 */
export function opsProcessesHeadline(list: OpsProcessList): string {
  const parts = [`共 ${list.total} 个后台服务`, `运行中 ${list.running}`];
  const stopped = list.records.filter((row) => row.state === "stopped").length;
  const pending = list.records.filter(
    (row) => row.state === "start_pending" || row.state === "stop_pending" || row.state === "paused",
  ).length;
  const missing = list.records.filter((row) => row.state === "not_installed").length;
  const unknown = list.records.filter((row) => row.state === "unknown").length;
  if (stopped > 0) parts.push(`已停止 ${stopped}`);
  if (pending > 0) parts.push(`过渡中 ${pending}`);
  if (missing > 0) parts.push(`未安装 ${missing}`);
  if (unknown > 0) parts.push(`未知 ${unknown}`);
  parts.push(`平台服务进程号 ${list.api_pid > 0 ? list.api_pid : "未知"}`);
  if (!list.supported) parts.push("这台机器上不支持后台服务管理");
  return `${parts.join("、")}。`;
}

/** 重启结果文案：区分「同步完成」与「已受理、后台执行」（重启 API 自己）。 */
export function opsRestartMessage(outcome: OpsRestartOutcome): string {
  const action = outcome.force ? "强制重启" : "重启";
  if (outcome.deferred) {
    return `${outcome.service} 已受理${action}：命令已收下，随后由平台自己的后台任务执行「停 → 启」，本页约 20 秒自动重连。`;
  }
  const suffix = outcome.message ? `：${outcome.message}` : "。";
  return `${outcome.service} ${action}完成${suffix}`;
}

export async function fetchOpsProcesses(
  fetchJson: <T>(path: string, token: string, init?: RequestInit) => Promise<FetchResult<T>>,
  token: string,
): Promise<FetchResult<unknown>> {
  return fetchJson<unknown>("/api/v2/ops/processes", token);
}

/** POST /api/v2/ops/processes/{name}/restart：必须带 confirm:true，避免误点。 */
export async function restartOpsProcess(
  fetchJson: <T>(path: string, token: string, init?: RequestInit) => Promise<FetchResult<T>>,
  token: string,
  service: string,
  options: { force: boolean },
): Promise<FetchResult<unknown>> {
  return fetchJson<unknown>(`/api/v2/ops/processes/${encodeURIComponent(service)}/restart`, token, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ confirm: true, force: options.force }),
  });
}

export function parseOpsRestartOutcome(raw: unknown, service: string, force: boolean, status: number): OpsRestartOutcome {
  const body = asRecord(raw);
  const message = asText(body?.message).trim();
  return {
    accepted: body?.accepted === true,
    deferred: body?.deferred === true,
    force,
    service: asText(body?.service).trim() || service,
    status,
    message,
  };
}
