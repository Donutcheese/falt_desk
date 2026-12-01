/**
 * 宁夏优先：本系统当前以宁夏省级库为准。
 *
 * 启动时读后端运行库，如果不是宁夏库而地区列表里有宁夏，就激活并切换前端视图。
 * 全流程失败都静默降级——没登录、后台没起、只有一个库时，首屏必须照常渲染。
 */
import { apiBase } from "../api.ts";
import {
  activateRuntimeDatabase,
  listRegions,
  readRuntimeDatabase,
} from "../api/regionalDatabases.ts";
import { switchDatabase, viewDatabaseId } from "./databaseContext.ts";

export type RegionSummary = {
  database_id: string;
  code?: string;
  name?: string;
  database_name?: string;
  state?: string;
  is_default?: boolean;
};

export type NingxiaEnsureResult = {
  databaseId: string | null;
  changed: boolean;
  reason: "already" | "activated" | "unavailable" | "no-region" | "failed";
};

const NINGXIA_HINTS = ["宁夏", "ningxia", "nxs", "nx-", "nx_"];

/** code/name/database_name 任一命中宁夏特征即认为是宁夏库。 */
export function looksLikeNingxia(region: RegionSummary): boolean {
  const haystack = [region.code, region.name, region.database_name]
    .filter((value): value is string => typeof value === "string")
    .map((value) => value.toLowerCase());
  return haystack.some((value) => NINGXIA_HINTS.some((hint) => value.includes(hint)));
}

/** 只挑就绪的宁夏库；多个时优先 is_default。 */
export function pickNingxiaRegion(items: readonly RegionSummary[]): RegionSummary | null {
  const ningxia = items.filter((item) => looksLikeNingxia(item) && (item.state ?? "ready") === "ready");
  if (ningxia.length === 0) return null;
  return ningxia.find((item) => item.is_default) ?? ningxia[0]!;
}

function itemsOf(body: unknown): RegionSummary[] {
  if (!body || typeof body !== "object") return [];
  const items = (body as { items?: unknown }).items;
  return Array.isArray(items) ? (items as RegionSummary[]) : [];
}

let pending: Promise<NingxiaEnsureResult> | null = null;

/** 幂等：并发调用共享同一个 Promise，失败也不会反复重试。 */
export function ensureNingxiaRuntime(baseUrl = apiBase()): Promise<NingxiaEnsureResult> {
  pending ??= run(baseUrl).catch((): NingxiaEnsureResult => ({
    databaseId: null,
    changed: false,
    reason: "failed",
  }));
  return pending;
}

async function run(baseUrl: string): Promise<NingxiaEnsureResult> {
  const runtime = await readRuntimeDatabase(baseUrl);
  if (runtime.status !== 200) {
    return { databaseId: null, changed: false, reason: "unavailable" };
  }
  const body = runtime.body as { database_id?: string | null; generation?: number };
  const activeId = body.database_id ?? null;
  const generation = body.generation ?? 0;

  const regionsResult = await listRegions(baseUrl);
  if (regionsResult.status !== 200) {
    return { databaseId: activeId, changed: false, reason: "unavailable" };
  }
  const regions = itemsOf(regionsResult.body);
  const current = regions.find((item) => item.database_id === activeId) ?? null;
  if (current && looksLikeNingxia(current)) {
    if (!viewDatabaseId()) switchDatabase(current.database_id);
    return { databaseId: current.database_id, changed: false, reason: "already" };
  }
  const target = pickNingxiaRegion(regions);
  if (!target) {
    return { databaseId: activeId, changed: false, reason: "no-region" };
  }
  const activated = await activateRuntimeDatabase(baseUrl, target.database_id, generation);
  if (activated.status !== 200) {
    return { databaseId: activeId, changed: false, reason: "failed" };
  }
  // 以后台第二次读回为准，前端状态不抢先。
  const confirmed = await readRuntimeDatabase(baseUrl);
  const confirmedId = (confirmed.body as { database_id?: string | null } | null)?.database_id ?? null;
  if (confirmed.status !== 200 || confirmedId !== target.database_id) {
    return { databaseId: confirmedId ?? activeId, changed: false, reason: "failed" };
  }
  switchDatabase(target.database_id);
  return { databaseId: target.database_id, changed: true, reason: "activated" };
}

/** 测试用：清掉幂等缓存。 */
export function resetNingxiaEnsure(): void {
  pending = null;
}
