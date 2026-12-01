// 杆塔台账批量导入：把 CSV 文本解析成杆塔记录。与 UI 组件分离，便于单元测试。
//
// 口径：distance_km 以 A 端变电站为 0，单位 km，必须严格递增；tower_no 为正整数且不重复。
export type TowerDraft = {
  tower_no: number;
  name: string;
  distance_km: number;
};

export type TowerCsvResult = {
  towers: TowerDraft[];
  issues: string[];
};

const HEADER_HINTS = ["杆塔号", "塔号", "tower_no", "tower"];

function isHeader(cells: string[]): boolean {
  const first = (cells[0] ?? "").trim().replace(/^\uFEFF/, "").toLowerCase();
  if (!first) return false;
  if (HEADER_HINTS.some((hint) => first === hint || first.includes(hint))) return true;
  // 首列不是数字就按表头处理，避免把「编号」当塔号。
  return !Number.isFinite(Number(first));
}

/**
 * 解析 `杆塔号,名称,距A端km` 形式的 CSV：
 * - 容忍 UTF-8 BOM、CRLF、空行、表头行；
 * - 名称可省略（`3#,40`）；
 * - 逐行给出行号错误，便于用户定位。
 */
export function parseTowerCsv(text: string): TowerCsvResult {
  const lines = text
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter((line) => line.length > 0);
  const towers: TowerDraft[] = [];
  const issues: string[] = [];
  if (lines.length === 0) return { towers, issues };

  const start = isHeader(lines[0].split(",")) ? 1 : 0;
  const seen = new Map<number, number>();
  let previousDistance: number | undefined;

  for (let index = start; index < lines.length; index += 1) {
    const lineNo = index + 1;
    const cells = lines[index].split(",").map((cell) => cell.trim());
    const towerRaw = cells[0] ?? "";
    const distanceRaw = cells.length >= 3 ? cells[2] : cells[1] ?? "";
    const nameRaw = cells.length >= 3 ? (cells[1] ?? "") : "";

    const towerNo = Number(towerRaw);
    if (!Number.isInteger(towerNo) || towerNo <= 0) {
      issues.push(`第 ${lineNo} 行：杆塔号「${towerRaw}」不是正整数。`);
      continue;
    }
    const distance = Number(distanceRaw);
    if (!Number.isFinite(distance) || distance < 0) {
      issues.push(`第 ${lineNo} 行：距 A 端「${distanceRaw}」不是合法的非负数。`);
      continue;
    }
    if (seen.has(towerNo)) {
      issues.push(`第 ${lineNo} 行：杆塔号 ${towerNo} 与第 ${seen.get(towerNo)} 行重复。`);
      continue;
    }
    if (previousDistance !== undefined && distance <= previousDistance) {
      issues.push(`第 ${lineNo} 行：距 A 端 ${distance} km 未严格递增（上一基为 ${previousDistance} km）。`);
      continue;
    }
    seen.set(towerNo, lineNo);
    previousDistance = distance;
    towers.push({ tower_no: towerNo, name: nameRaw, distance_km: distance });
  }

  if (towers.length > 0 && towers.length < 2) {
    issues.push("台账至少需要 2 基杆塔才能定位故障区间。");
  }
  return { towers, issues };
}
