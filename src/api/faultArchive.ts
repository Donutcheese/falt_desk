//! 故障事件自动归档（需求③ 后半）的接口封装。
//!
//! 服务端由后台循环扫描故障记录并落盘归档包；这里只做三件事：
//! 读状态、触发（或复用）任务、下载已归档的 ZIP。202 表示「已受理」，不是「已完成」，
//! 所以界面必须按状态轮询，不能点完就当成功。

import type { FetchResult } from "./index.ts";

/** 与 `useAppSession().fetchJson` 同形：`(path, token, init?)`，返回带 ok 的包装结果。 */
export type FaultArchiveFetch = <T>(
  path: string,
  token: string,
  init?: RequestInit,
) => Promise<FetchResult<T>>;

export const FAULT_ARCHIVE_CALIBER =
  "平台按固定间隔自动检查故障记录，为每个还没归档的故障生成一份归档包（ZIP）存到本机，内容与「下载故障归档包」一致。同一故障只保留最新一次成功的结果；失败的包不会保存，原因写进任务记录。";

export const FAULT_ARCHIVE_POLL_MS = 3000;

export type FaultArchiveState = "none" | "queued" | "running" | "succeeded" | "failed" | "cancelled";

export type FaultArchiveStatus = {
  recordId: string;
  jobId: string | null;
  state: FaultArchiveState;
  fileName: string | null;
  bytes: number | null;
  digest: string | null;
  entries: number | null;
  finishedAt: string | null;
  reason: string | null;
};

const STATES: FaultArchiveState[] = [
  "none",
  "queued",
  "running",
  "succeeded",
  "failed",
  "cancelled",
];

function text(value: unknown): string | null {
  return typeof value === "string" && value.length > 0 ? value : null;
}

function number(value: unknown): number | null {
  return typeof value === "number" && Number.isFinite(value) ? value : null;
}

export function archiveStateLabel(state: FaultArchiveState): string {
  switch (state) {
    case "none":
      return "尚未归档";
    case "queued":
      return "排队中";
    case "running":
      return "归档中";
    case "succeeded":
      return "已归档";
    case "failed":
      return "归档失败";
    case "cancelled":
      return "已取消";
  }
}

export function archiveStatePending(state: FaultArchiveState): boolean {
  return state === "queued" || state === "running";
}

/** 解析 `GET /api/v2/faults/{id}/archive` 的响应；状态不认识时按 none 处理，不编造成功。 */
export function parseFaultArchiveStatus(raw: unknown, faultId: string): FaultArchiveStatus | null {
  if (!raw || typeof raw !== "object") return null;
  const body = raw as Record<string, unknown>;
  const state = text(body.status) as FaultArchiveState | null;
  if (!state || !STATES.includes(state)) {
    return {
      recordId: faultId,
      jobId: text(body.job_id),
      state: "none",
      fileName: null,
      bytes: null,
      digest: null,
      entries: null,
      finishedAt: null,
      reason: null,
    };
  }
  return {
    recordId: text(body.record_id) ?? faultId,
    jobId: text(body.job_id),
    state,
    fileName: text(body.file_name),
    bytes: number(body.bytes),
    digest: text(body.digest),
    entries: number(body.entries),
    finishedAt: text(body.finished_at),
    reason: text(body.reason),
  };
}

export function formatArchiveBytes(bytes: number | null): string {
  if (bytes === null) return "—";
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

export function faultArchiveHeadline(status: FaultArchiveStatus | null): string {
  if (!status) return "归档状态：读取中…";
  const label = archiveStateLabel(status.state);
  if (status.state === "succeeded") {
    const name = status.fileName ?? "归档包";
    const digest = status.digest ? ` · 校验摘要 ${status.digest.slice(0, 16)}` : "";
    return `归档状态：${label} · ${name} · ${formatArchiveBytes(status.bytes)} · 包内 ${status.entries ?? 0} 个文件${digest}`;
  }
  if (status.state === "failed") {
    return `归档状态：${label}${status.reason ? ` · ${status.reason}` : ""}`;
  }
  if (status.state === "none") {
    return "归档状态：尚未归档（平台后台会定时自动补，也可以现在触发一次）";
  }
  return `归档状态：${label}（平台后台正在打包，完成后本页自动刷新）`;
}

export type TriggerFaultArchiveResult = {
  jobId: string | null;
  state: FaultArchiveState;
  existing: boolean;
};

export function parseTriggerResult(raw: unknown): TriggerFaultArchiveResult | null {
  if (!raw || typeof raw !== "object") return null;
  const body = raw as Record<string, unknown>;
  const state = (text(body.status) ?? "queued") as FaultArchiveState;
  return {
    jobId: text(body.job_id),
    state: STATES.includes(state) ? state : "queued",
    existing: body.existing === true,
  };
}

/** 读归档状态；接口本身只读，失败抛出由界面显示错误态。 */
export async function fetchFaultArchive(
  fetchJson: FaultArchiveFetch,
  token: string | null,
  faultId: string,
): Promise<FaultArchiveStatus | null> {
  if (!token) return null;
  const result = await fetchJson<unknown>(
    `/api/v2/faults/${encodeURIComponent(faultId)}/archive`,
    token,
  );
  if (!result.ok) throw new Error(`HTTP ${result.failure.code ?? "错误"}`);
  return parseFaultArchiveStatus(result.data, faultId);
}

/** 触发（或复用）归档任务；202 与 200 都算受理成功。 */
export async function triggerFaultArchive(
  fetchJson: FaultArchiveFetch,
  token: string | null,
  faultId: string,
): Promise<TriggerFaultArchiveResult | null> {
  if (!token) return null;
  const result = await fetchJson<unknown>(
    `/api/v2/faults/${encodeURIComponent(faultId)}/archive`,
    token,
    { method: "POST" },
  );
  if (!result.ok) throw new Error(`HTTP ${result.failure.code ?? "错误"}`);
  return parseTriggerResult(result.data);
}

export function faultArchiveDownloadPath(faultId: string): string {
  return `/api/v2/faults/${encodeURIComponent(faultId)}/archive/file`;
}
