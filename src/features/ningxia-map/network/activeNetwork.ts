import { NETWORK_LINES, NETWORK_STATIONS } from "./fullNetworkData.ts";
import { displayKindForLine } from "./lineDisplayKind.ts";

export function validLine(line: { name: string; lengthKm: number; m: string; n: string }, stationIds: ReadonlySet<string>): boolean {
  return !!line.name.trim() && Number.isFinite(line.lengthKm) && line.lengthKm > 0 && stationIds.has(line.m) && stationIds.has(line.n);
}
const ids = new Set(NETWORK_STATIONS.map((s) => s.rtu));
/** 仅保留资料具备名称、有效长度及可识别两端的线路与关联终端。 */
export const ACTIVE_LINES = NETWORK_LINES.filter((line) => validLine(line, ids)).map((line) => ({
  ...line,
  displayKind: displayKindForLine(line.lineId),
}));
/** 电厂在示意数据里不一定挂线路，但必须显示出来：先按线路端点筛，再补回电厂类站点。 */
export const ACTIVE_STATIONS = NETWORK_STATIONS.filter((s) => /电厂|发电厂|火电|热电|风电|光伏/.test(s.name) || ACTIVE_LINES.some((l) => l.m === s.rtu || l.n === s.rtu)).map((s) => ({
  ...s,
  lines: ACTIVE_LINES.filter((l) => l.m === s.rtu || l.n === s.rtu).map((l) => ({ lineId: l.lineId, name: l.name })),
}));
