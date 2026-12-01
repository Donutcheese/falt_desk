import { projectAdministrative, type TerrainSpan } from "../labels/adminProjection.ts";

/**
 * 只描述宁明 II 线这一条。身份和长度来自
 * `data/sql/updated_ningxia_all/LineParaTable_ningxia_all_full.json`。
 * 厂站代码 YXS 是主站代码，不作为场站身份。
 * 经纬度是集中维护的演示锚点，不是测量坐标。
 */
export const NINGMING_II = {
  lineId: "line_033",
  name: "宁明II线",
  lengthKm: 100.728,
  lengthSource: "LineParaTable_ningxia_all_full.json",
  topologyLengthKm: 100.73,
  topologySource: "ningxia_topology_completed.json",
  typeCode: 0,
  typeLabel: "类型待确认",
  pathLabel: "路径示意",
  positionLabel: "位置示意",
  notMergedWith: "line_032",
  stations: [
    {
      rtu: "RTU13",
      name: "中宁站750kV1号",
      stationNo: 87,
      end: "M",
      lon: 105.68,
      lat: 37.49,
      lines: [
        { lineId: "line_032", name: "宁明I线" },
        { lineId: "line_033", name: "宁明II线" },
        { lineId: "line_034", name: "宁坡I线" },
        { lineId: "line_035", name: "宁坡II线" },
        { lineId: "line_036", name: "宁坡III线" },
      ],
    },
    {
      rtu: "RTU14",
      name: "明山变750kV1号",
      stationNo: 89,
      end: "N",
      lon: 106.42,
      lat: 37.78,
      lines: [
        { lineId: "line_032", name: "宁明I线" },
        { lineId: "line_033", name: "宁明II线" },
      ],
    },
  ],
} as const;

export type GroundPoint = { x: number; y: number; z: number };

/** 采样失败返回空，调用方不得用包围盒高度把对象悬空放上。就近命中仍标为位置示意。 */
export function settleOnSurface(x: number, z: number, heightAt: (x: number, z: number) => number): GroundPoint | null {
  const direct = heightAt(x, z);
  if (Number.isFinite(direct)) return { x, y: direct, z };
  for (let radius = 0.6; radius <= 4.2; radius += 0.6) {
    for (let step = 0; step < 8; step += 1) {
      const angle = step * Math.PI / 4;
      const nextX = x + Math.cos(angle) * radius;
      const nextZ = z + Math.sin(angle) * radius;
      const height = heightAt(nextX, nextZ);
      if (Number.isFinite(height)) return { x: nextX, y: height, z: nextZ };
    }
  }
  return null;
}

export type Corridor = {
  stations: Array<GroundPoint & { rtu: string }>;
  /** 命中地表的导线采样。未命中段不连到下一段。 */
  spans: GroundPoint[][];
  towers: GroundPoint[];
};

/** 业务长度不从这些采样点的间距换算。杆塔数是展示抽样上限。 */
export function buildCorridor(span: TerrainSpan, heightAt: (x: number, z: number) => number, samples = 24, towerCap = 8, endpoints: readonly {rtu: string; lon: number; lat: number}[] = NINGMING_II.stations, lane = 0): Corridor {
  const [from, to] = endpoints;
  if (!from || !to) return {stations: [], spans: [], towers: []};
  const start = projectAdministrative(from.lon, from.lat, span);
  const end = projectAdministrative(to.lon, to.lat, span);
  const stations: Corridor["stations"] = [];
  const grounded: GroundPoint[] = [];
  const at = (index: number): GroundPoint | null => {
    const t = index / samples;
    const length = Math.hypot(end.x-start.x, end.z-start.z) || 1;
    const offset = Math.sin(Math.PI*t) * lane;
    const x = start.x + (end.x - start.x) * t - (end.z-start.z)/length*offset;
    const z = start.z + (end.z - start.z) * t + (end.x-start.x)/length*offset;
    if (index === 0 || index === samples) return settleOnSurface(x, z, heightAt);
    const height = heightAt(x, z);
    return Number.isFinite(height) ? { x, y: height, z } : null;
  };
  for (let index = 0; index <= samples; index += 1) {
    const point = at(index);
    if (!point) continue;
    grounded.push(point);
    if (index === 0) stations.push({ ...point, rtu: from.rtu });
    if (index === samples) stations.push({ ...point, rtu: to.rtu });
  }
  const spans: GroundPoint[][] = [];
  let current: GroundPoint[] = [];
  for (let index = 0; index <= samples; index += 1) {
    const point = at(index);
    if (!point) {
      if (current.length >= 2) spans.push(current);
      current = [];
      continue;
    }
    current.push(point);
  }
  if (current.length >= 2) spans.push(current);
  const interior = grounded.slice(1, -1);
  const step = Math.max(1, Math.ceil(interior.length / towerCap));
  const towers = interior.filter((_, index) => index % step === 0).slice(0, towerCap);
  return { stations, spans, towers };
}
