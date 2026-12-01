/** 展示划分：冻结名单，禁止运行时随机。 */

export const CABLE_LINE_IDS = [
  "line_007",
  "line_014",
  "line_017",
  "line_020",
  "line_023",
  "line_024",
  "line_025",
] as const;

const CABLE_SET = new Set<string>(CABLE_LINE_IDS);

export type LineDisplayKind = "overhead" | "cable";

export function displayKindForLine(lineId: string): LineDisplayKind {
  return CABLE_SET.has(lineId) ? "cable" : "overhead";
}

/** 同走廊多回线展示类型一致；几何按组内代表线绘制，类型取组内冻结值（任一地为缆则整条走廊按地缆）。 */
export function corridorDisplayKind(lineIds: readonly string[]): LineDisplayKind {
  if (!lineIds.length) return "overhead";
  return lineIds.some((id) => displayKindForLine(id) === "cable") ? "cable" : "overhead";
}
