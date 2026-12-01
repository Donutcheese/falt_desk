/**
 * 运行总览的「故障事件分布」数据源。
 *
 * 后端 `GET /api/v2/reports/faults`（docx 817 §4.6 数据统计，权限 `reports.create`）
 * 已经提供全库按日聚合 `daily: [{day, count}]`，与「报表 → 线路故障统计」页同口径。
 * 这里做两件事：把响应校验收窄成前端能信的形态；把后端给出的 UTC 日序列切成最近 N 天并补零。
 *
 * 口径：后端用 `substr(occurred_at, 1, 10)` 聚合，日界是 **UTC**。这里不做 +8 平移——
 * 只有按日计数、没有当日时刻，平移会把「UTC 某日 20:00 之后的事件」错算到次日，
 * 页面照实标「UTC 日」。
 */

/** 单日桶：`day` 为 `YYYY-MM-DD`（UTC 日界），`count` 为该日故障条数。 */
export type FaultDayBucket = { day: string; count: number };

export type FaultStats = {
  total: number;
  daily: FaultDayBucket[];
  generated_at: string | null;
};

const DAY_MS = 86_400_000;
const DAY_PATTERN = /^\d{4}-\d{2}-\d{2}$/;

function isCount(value: unknown): value is number {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
}

/** 总览图的说明口径，页面与测试共用一份，避免两处文案漂移。 */
export const FAULT_STATS_CALIBER = "在全库上按故障发生时间汇总（日界用 UTC，页面标注「UTC 日」），不是从最近 100 条记录推算；与「报表 → 线路故障统计」是同一口径。";

/** 只接受契约里承诺的形状：`total` 非负整数、`daily` 数组；脏条目丢弃而不是整份作废。 */
export function parseFaultStats(raw: unknown): FaultStats | null {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
  const body = raw as Record<string, unknown>;
  if (!isCount(body.total) || !Array.isArray(body.daily)) return null;
  const daily: FaultDayBucket[] = [];
  for (const item of body.daily) {
    if (!item || typeof item !== "object" || Array.isArray(item)) continue;
    const entry = item as Record<string, unknown>;
    if (typeof entry.day !== "string" || !DAY_PATTERN.test(entry.day)) continue;
    if (!isCount(entry.count)) continue;
    daily.push({ day: entry.day, count: entry.count });
  }
  daily.sort((left, right) => left.day.localeCompare(right.day));
  return {
    total: body.total,
    daily,
    generated_at: typeof body.generated_at === "string" ? body.generated_at : null,
  };
}

/**
 * 取最近 `days` 个 UTC 日（含今天），缺失日补零。
 *
 * 后端只返回「有故障的日」，图上要看到空档，所以按日期键补齐；窗口外更早或更晚的桶丢弃。
 */
export function recentUtcDays(daily: readonly FaultDayBucket[], days: number, nowMs: number): FaultDayBucket[] {
  if (!Number.isSafeInteger(days) || days <= 0 || !Number.isFinite(nowMs)) return [];
  const counts = new Map<string, number>();
  for (const bucket of daily) {
    if (!DAY_PATTERN.test(bucket.day) || !isCount(bucket.count)) continue;
    counts.set(bucket.day, (counts.get(bucket.day) ?? 0) + bucket.count);
  }
  const today = new Date(nowMs).toISOString().slice(0, 10);
  const todayMs = Date.parse(`${today}T00:00:00Z`);
  if (!Number.isFinite(todayMs)) return [];
  return Array.from({ length: days }, (_, index) => {
    const date = new Date(todayMs - (days - 1 - index) * DAY_MS).toISOString().slice(0, 10);
    return { day: date, count: counts.get(date) ?? 0 };
  });
}

/** 统计读不到时给一句能区分原因的话，不把权限问题说成服务故障。 */
export function faultStatsMessage(httpStatus: number | undefined): string {
  if (httpStatus === 403) return "当前账号无权查看全库统计（需要「生成报表」权限 reports.create）";
  if (httpStatus === 422) return "统计的时间窗不合法（起止时间填错了），请重选时间范围";
  if (httpStatus === 503) return "报表统计暂不可用，请稍后刷新";
  return "全库统计暂时无法读取";
}
