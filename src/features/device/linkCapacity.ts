/**
 * docx 段 78「支持多终端接入，最大终端数可配置」的界面口径：
 * 上限由采集端按 FAULT_PLATFORM_MAX_LINKS 决定，界面只读展示「已登记多少 / 上限多少」。
 */

export type LinkPhaseLabel = "已配置" | "打开中" | "传输已打开" | "关闭中" | "已断开" | "故障";

const PHASE_LABELS: Record<string, LinkPhaseLabel> = {
  configured: "已配置",
  opening: "打开中",
  transport_open: "传输已打开",
  closing: "关闭中",
  disconnected: "已断开",
  fault: "故障",
};

export function linkPhaseLabel(phase: string): string {
  return PHASE_LABELS[phase] ?? phase;
}

/** 「已登记 3 / 上限 16」；上限缺失时说明是采集端旧版本，而不是显示 0。 */
export function capacityCaption(used: number, maxLinks: number | null | undefined): string {
  const count = Number.isFinite(used) && used >= 0 ? Math.trunc(used) : 0;
  if (maxLinks === null || maxLinks === undefined || !Number.isFinite(maxLinks) || maxLinks <= 0) {
    return `已登记 ${count} 条链路；采集端未上报上限（旧版本采集端不返回 max_links）`;
  }
  const limit = Math.trunc(maxLinks);
  const left = Math.max(limit - count, 0);
  return `已登记 ${count} 条链路，上限 ${limit} 条，还可登记 ${left} 条`;
}

/** 接近上限时才提醒，避免正常状态也刷黄条。 */
export function capacityWarning(used: number, maxLinks: number | null | undefined): string | null {
  if (maxLinks === null || maxLinks === undefined || !Number.isFinite(maxLinks) || maxLinks <= 0) return null;
  const limit = Math.trunc(maxLinks);
  if (used >= limit) return `已达上限 ${limit} 条，新建链路会被拒绝（link_capacity_exhausted）`;
  if (limit >= 5 && used >= limit - 1) return `仅剩 ${limit - used} 条名额，接近上限 ${limit} 条`;
  return null;
}
