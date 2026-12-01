import type { WeatherKindOrUnknown } from "../../../api/weather";
import type { TopoBody } from "../../topology/topologyDocument";
import { ACTIVE_LINES, ACTIVE_STATIONS } from "../network/activeNetwork";
import { displayCorridors } from "../network/displayCorridors";
import { corridorDisplayKind } from "../network/lineDisplayKind";
import { isActiveRealFault, type MapFaultRecord } from "../network/faultHighlight";
import { isInsideNingxia } from "./terrainWebglUtils";

export type WeatherMode = "sunny" | "cloudy" | "rain_storm" | "sandstorm" | "snow" | "fog";

export interface StudioSubstationNode {
  id: string;
  /** 对应仓库真实场站 RTU 编号或拓扑节点 ID（点击后联动打开真实场站详情卡片） */
  rtu: string;
  name: string;
  shortName: string;
  city: "石嘴山" | "银川" | "吴忠" | "中卫" | "固原";
  voltageKv: 750 | 330;
  kind: "substation" | "powerplant";
  x: number;
  z: number;
  online: boolean;
}

export interface StudioCorridor {
  id: string;
  name: string;
  fromId: string;
  toId: string;
  type: "overhead" | "cable";
  voltageKv: 750 | 330;
  lengthKm: number;
  /** 覆盖的仓库真实数据库线路 ID（line_001 ~ line_041 等），用于精确标红真实故障线路 */
  memberLineIds: readonly string[];
}

export interface StudioActiveFaultPin {
  recordId: string;
  corridorId: string;
  lineId: string;
  lineName: string;
  distanceAKm: number;
  totalLengthKm: number;
  ratio: number;
  nearestTower: string;
}

export interface BranchTopologyRow {
  branch_id?: string;
  line_id?: string;
  name?: string;
  m_station?: string;
  n_station?: string;
  length_km?: number | null;
  type_code?: number | null;
  line_type?: string | null;
}

export const STUDIO_NINGXIA_CITIES = [
  { name: "石嘴山", x: 3.1, z: -9.8 },
  { name: "银川", x: 1.8, z: -5.4 },
  { name: "吴忠", x: 1.4, z: -1.1 },
  { name: "中卫", x: -3.2, z: -0.4 },
  { name: "固原", x: -1.3, z: 8.6 },
] as const;

const LINE_META_BY_ID = new Map(ACTIVE_LINES.map((l) => [l.lineId, l]));

function inferCityFromLatLon(lat: number, lon: number): StudioSubstationNode["city"] {
  if (lat >= 38.68) return "石嘴山";
  if (lat >= 37.85) return "银川";
  if (lat <= 36.6) return "固原";
  if (lon <= 105.85) return "中卫";
  return "吴忠";
}

function isPowerPlantName(name: string): boolean {
  return /电厂|发电厂|火电|热电|风电|光伏/.test(name);
}

function shortenStationName(name: string): string {
  return name
    .replace(/\s+6\/7串/g, "")
    .replace(/750kV\d号/g, "750kV")
    .replace(/330kV\d/g, "330kV")
    .trim();
}

/**
 * 将宁夏经纬度投影到 Studio 3D 地形坐标 (x, z)，并确保所有场站安全落在宁夏省界内。
 */
export function projectLonLatToStudio(lon: number, lat: number): { x: number; z: number } {
  // 对齐五大城市锚点：银川(106.27,38.47)->(1.8,-5.4)、固原(106.24,36.01)->(-1.3,8.6)、中卫(105.19,37.51)->(-3.2,-0.4)
  const rawX = (lon - 105.92) * 5.05 + (lat - 37.45) * 0.65;
  const rawZ = (37.55 - lat) * 6.05;
  let x = Math.max(-5.1, Math.min(5.2, rawX));
  let z = Math.max(-10.1, Math.min(10.0, rawZ));

  // 若邻省联络站（如白银、平凉）落在宁夏轮廓外，沿朝向地形中心 (0.6, 0.2) 收拢至省界内侧
  if (!isInsideNingxia(x, z)) {
    const cx = 0.6;
    const cz = 0.2;
    for (let step = 1; step <= 24; step++) {
      const t = step / 24;
      const nx = x + (cx - x) * t;
      const nz = z + (cz - z) * t;
      if (isInsideNingxia(nx, nz)) {
        // 再向内微缩 0.25 避开悬崖边缘
        x = nx + (cx - nx) * 0.08;
        z = nz + (cz - nz) * 0.08;
        break;
      }
    }
  }
  return { x, z };
}

/**
 * 轻量斥力分离：避免邻近站群（如宁东、银川东）在 3D 沙盘中模型重叠穿模。
 */
function declusterStations(nodes: StudioSubstationNode[]): StudioSubstationNode[] {
  const cloned = nodes.map((n) => ({ ...n }));
  const minGap = 1.05;
  for (let iter = 0; iter < 10; iter++) {
    for (let i = 0; i < cloned.length; i++) {
      for (let j = i + 1; j < cloned.length; j++) {
        const a = cloned[i]!;
        const b = cloned[j]!;
        const dx = b.x - a.x;
        const dz = b.z - a.z;
        const dist = Math.hypot(dx, dz);
        if (dist < minGap) {
          const safeDist = Math.max(0.01, dist);
          const push = (minGap - dist) * 0.35;
          const ux = dx / safeDist;
          const uz = dz / safeDist;
          const ax = a.x - ux * push;
          const az = a.z - uz * push;
          const bx = b.x + ux * push;
          const bz = b.z + uz * push;
          if (isInsideNingxia(ax, az)) {
            a.x = ax;
            a.z = az;
          }
          if (isInsideNingxia(bx, bz)) {
            b.x = bx;
            b.z = bz;
          }
        }
      }
    }
  }
  return cloned;
}

/**
 * 基于仓库完整 23 座真实场站（ACTIVE_STATIONS）与归并走廊（displayCorridors）生成的默认 Studio 网架。
 */
export function buildDefaultStudioNetwork(): {
  stations: StudioSubstationNode[];
  corridors: StudioCorridor[];
  sourceLabel: string;
} {
  const rawStations: StudioSubstationNode[] = ACTIVE_STATIONS.map((s) => {
    const { x, z } = projectLonLatToStudio(s.lon, s.lat);
    return {
      id: s.rtu,
      rtu: s.rtu,
      name: s.name,
      shortName: shortenStationName(s.name),
      city: inferCityFromLatLon(s.lat, s.lon),
      voltageKv: s.name.includes("330") ? 330 : 750,
      kind: isPowerPlantName(s.name) ? "powerplant" : "substation",
      x,
      z,
      online: true,
    };
  });

  const stations = declusterStations(rawStations);
  const stationIds = new Set(stations.map((s) => s.id));
  const corridors: StudioCorridor[] = [];
  const seenPairs = new Set<string>();

  for (const members of displayCorridors()) {
    const primary = members[0];
    if (!primary) continue;
    if (!stationIds.has(primary.m) || !stationIds.has(primary.n)) continue;
    if (primary.m === primary.n) continue;
    const pairKey = [primary.m, primary.n].sort().join("--");
    if (seenPairs.has(pairKey)) {
      // 同两端走廊自动归并，保留所有 memberLineIds 供真实故障标红
      const existing = corridors.find(
        (c) => [c.fromId, c.toId].sort().join("--") === pairKey,
      );
      if (existing) {
        const merged = new Set([...existing.memberLineIds, ...members.map((m) => m.lineId)]);
        existing.memberLineIds = [...merged];
      }
      continue;
    }
    seenPairs.add(pairKey);
    const kind = corridorDisplayKind(members.map((m) => m.lineId));
    const names = members.slice(0, 2).map((m) => m.name);
    corridors.push({
      id: `cor_${primary.lineId}`,
      name: members.length > 2 ? `${names.join(" / ")} 等${members.length}回` : names.join(" / "),
      fromId: primary.m,
      toId: primary.n,
      type: kind,
      voltageKv: primary.name.includes("330") ? 330 : 750,
      lengthKm: primary.lengthKm,
      memberLineIds: members.map((m) => m.lineId),
    });
  }

  return {
    stations,
    corridors,
    sourceLabel: `宁夏电网标准拓扑 · ${stations.length}场站 / ${ACTIVE_LINES.length}线路`,
  };
}

const DEFAULT_NETWORK = buildDefaultStudioNetwork();

export const STUDIO_SUBSTATIONS: StudioSubstationNode[] = DEFAULT_NETWORK.stations;
export const STUDIO_CORRIDORS: StudioCorridor[] = DEFAULT_NETWORK.corridors;

function normalizeKey(value: string): string {
  return value
    .trim()
    .toLowerCase()
    .replace(/\s+/g, "")
    .replace(/750kv|330kv|变电站|变电所|变|站|\d+号/g, "");
}

function matchKnownStation(
  idOrName: string,
  displayName?: string,
): StudioSubstationNode | undefined {
  const candidates = [idOrName, displayName ?? ""].filter(Boolean);
  for (const raw of candidates) {
    const exact = STUDIO_SUBSTATIONS.find(
      (s) => s.rtu.toLowerCase() === raw.trim().toLowerCase() || s.name === raw.trim(),
    );
    if (exact) return exact;
  }
  for (const raw of candidates) {
    const norm = normalizeKey(raw);
    if (!norm) continue;
    const fuzzy = STUDIO_SUBSTATIONS.find((s) => {
      const sNorm = normalizeKey(s.name);
      return sNorm === norm || sNorm.includes(norm) || norm.includes(sNorm);
    });
    if (fuzzy) return fuzzy;
  }
  return undefined;
}

/**
 * 结合数据库 `/api/v2/topology` 与 `/api/v2/parameters/branches` 动态生成 3D 沙盘的场站与单线走廊；
 * 当数据库拓扑为空或尚未加载时，优雅回落到仓库 23 场站标准网架。
 */
export function buildDynamicStudioTopology(
  topoDoc: TopoBody | null,
  branches: readonly BranchTopologyRow[] = [],
): {
  stations: StudioSubstationNode[];
  corridors: StudioCorridor[];
  sourceLabel: string;
  fromDatabase: boolean;
} {
  const hasTopo = Boolean(topoDoc && topoDoc.nodes.length >= 2 && topoDoc.edges.length >= 1);
  const validBranches = branches.filter(
    (b) => b.m_station?.trim() && b.n_station?.trim() && b.m_station.trim() !== b.n_station.trim(),
  );

  if (!hasTopo && validBranches.length === 0) {
    return { ...DEFAULT_NETWORK, fromDatabase: false };
  }

  // 1. 汇总数据库节点与边
  const nodeMap = new Map<string, { id: string; name: string }>();
  const rawEdges: { from: string; to: string; lengthKm: number; lineId: string; name: string; isCable: boolean }[] = [];

  if (hasTopo && topoDoc) {
    for (const n of topoDoc.nodes) {
      const id = n.id.trim();
      if (!id) continue;
      nodeMap.set(id, { id, name: (n.name ?? id).trim() });
    }
    topoDoc.edges.forEach((edge, idx) => {
      const from = edge.from.trim();
      const to = edge.to.trim();
      if (!from || !to || from === to) return;
      if (!nodeMap.has(from)) nodeMap.set(from, { id: from, name: from });
      if (!nodeMap.has(to)) nodeMap.set(to, { id: to, name: to });
      rawEdges.push({
        from,
        to,
        lengthKm: Number.isFinite(edge.length_km) && edge.length_km > 0 ? edge.length_km : 80,
        lineId: `topo_edge_${idx + 1}`,
        name: `${nodeMap.get(from)?.name ?? from}—${nodeMap.get(to)?.name ?? to}`,
        isCable: false,
      });
    });
  }

  // 将数据库 branches 补充进边映射（附带真实 branch_id / line_id 与名称）
  for (const br of validBranches) {
    const m = br.m_station!.trim();
    const n = br.n_station!.trim();
    const bid = (br.branch_id || br.line_id || br.name || `${m}-${n}`).trim();
    const bName = (br.name || bid).trim();
    const isCable =
      br.type_code === 3 ||
      /缆|cable/i.test(br.line_type ?? "") ||
      /缆/.test(bName) ||
      corridorDisplayKind([bid]) === "cable";
    if (!nodeMap.has(m)) nodeMap.set(m, { id: m, name: m });
    if (!nodeMap.has(n)) nodeMap.set(n, { id: n, name: n });
    rawEdges.push({
      from: m,
      to: n,
      lengthKm: br.length_km && br.length_km > 0 ? br.length_km : 80,
      lineId: bid,
      name: bName,
      isCable,
    });
  }

  if (nodeMap.size < 2 || rawEdges.length === 0) {
    return { ...DEFAULT_NETWORK, fromDatabase: false };
  }

  // 2. 将数据库节点映射到 3D 地形坐标（优先复用宁夏已知真实场站坐标与 RTU）
  const idToStationId = new Map<string, string>();
  const stationById = new Map<string, StudioSubstationNode>();
  const unmapped: { id: string; name: string }[] = [];

  for (const node of nodeMap.values()) {
    const matched = matchKnownStation(node.id, node.name);
    if (matched) {
      idToStationId.set(node.id, matched.id);
      if (!stationById.has(matched.id)) {
        stationById.set(matched.id, { ...matched });
      }
    } else {
      unmapped.push(node);
    }
  }

  // 若数据库节点能匹配到真实宁夏场站过少（例如仅 1 个），为未知节点在宁夏境内生成稳定坐标
  unmapped.forEach((node, idx) => {
    const angle = (idx * 2.39996) % (Math.PI * 2);
    const radius = 1.8 + (idx % 4) * 1.1;
    let x = 1.0 + Math.cos(angle) * radius;
    let z = -1.5 + Math.sin(angle) * radius * 1.5;
    if (!isInsideNingxia(x, z)) {
      const projected = projectLonLatToStudio(106.0 + Math.cos(angle) * 0.4, 37.6 + Math.sin(angle) * 0.9);
      x = projected.x;
      z = projected.z;
    }
    const sid = node.id;
    idToStationId.set(node.id, sid);
    stationById.set(sid, {
      id: sid,
      rtu: sid,
      name: node.name,
      shortName: shortenStationName(node.name),
      city: z < -7.5 ? "石嘴山" : z < -2.2 ? "银川" : z > 4.2 ? "固原" : x < -1.2 ? "中卫" : "吴忠",
      voltageKv: node.name.includes("330") ? 330 : 750,
      kind: isPowerPlantName(node.name) ? "powerplant" : "substation",
      x,
      z,
      online: true,
    });
  });

  // 3. 按相同两端合并为单线走廊（避免多回并行叠线显得杂乱）
  const corridorByPair = new Map<string, StudioCorridor>();
  for (const edge of rawEdges) {
    const fromId = idToStationId.get(edge.from);
    const toId = idToStationId.get(edge.to);
    if (!fromId || !toId || fromId === toId) continue;
    const pairKey = [fromId, toId].sort().join("--");
    const existing = corridorByPair.get(pairKey);
    // 尝试补充匹配的仓库标准线路 ID（方便 faultRecords 按 line_001 等标红）
    const matchedStandardIds = ACTIVE_LINES.filter(
      (l) =>
        (l.m === fromId && l.n === toId) ||
        (l.m === toId && l.n === fromId) ||
        l.name === edge.name ||
        l.lineId === edge.lineId,
    ).map((l) => l.lineId);

    if (existing) {
      const mergedIds = new Set([...existing.memberLineIds, edge.lineId, ...matchedStandardIds]);
      existing.memberLineIds = [...mergedIds];
      if (edge.isCable) existing.type = "cable";
      continue;
    }
    const standardCable = matchedStandardIds.length > 0 && corridorDisplayKind(matchedStandardIds) === "cable";
    corridorByPair.set(pairKey, {
      id: `db_${pairKey}`,
      name: edge.name,
      fromId,
      toId,
      type: edge.isCable || standardCable ? "cable" : "overhead",
      voltageKv: edge.name.includes("330") ? 330 : 750,
      lengthKm: edge.lengthKm,
      memberLineIds: [...new Set([edge.lineId, ...matchedStandardIds])],
    });
  }

  const stations = declusterStations([...stationById.values()]);
  const corridors = [...corridorByPair.values()];
  if (stations.length < 2 || corridors.length === 0) {
    return { ...DEFAULT_NETWORK, fromDatabase: false };
  }

  return {
    stations,
    corridors,
    sourceLabel: `数据库线路拓扑 · ${stations.length}场站 / ${corridors.length}走廊`,
    fromDatabase: true,
  };
}

/**
 * 将天气卡片获取的真实天气类型与风速自动映射为 Studio 3D 沉浸式天气渲染模式（无需人工按钮点击）。
 */
export function mapRealWeatherToStudioMode(
  kind: WeatherKindOrUnknown,
  windSpeedKph?: number | null,
): WeatherMode {
  switch (kind) {
    case "clear":
      return "sunny";
    case "partly":
    case "overcast":
      if (typeof windSpeedKph === "number" && windSpeedKph >= 36) {
        return "sandstorm";
      }
      return "cloudy";
    case "rain":
    case "thunder":
      return "rain_storm";
    case "snow":
      return "snow";
    case "mist":
      return "fog";
    case "unknown":
    default:
      return "sunny";
  }
}

/**
 * 根据数据库真实未查看故障记录解析需要标红的走廊与主故障落点。
 */
export function resolveStudioFaultOverlay(
  records: readonly MapFaultRecord[] | undefined,
  showNingxiaFault: boolean,
  corridors: readonly StudioCorridor[] = STUDIO_CORRIDORS,
): {
  faultedCorridorIds: Set<string>;
  primaryFault: StudioActiveFaultPin | null;
} {
  const faultedCorridorIds = new Set<string>();
  let primaryFault: StudioActiveFaultPin | null = null;
  if (!showNingxiaFault || !records || records.length === 0) {
    return { faultedCorridorIds, primaryFault };
  }

  for (const rec of records) {
    if (!isActiveRealFault(rec)) continue;
    const lineId = rec.line_id!.trim();
    const lineMeta = LINE_META_BY_ID.get(lineId);
    const corridor = corridors.find(
      (c) =>
        c.id === lineId ||
        c.memberLineIds.includes(lineId) ||
        (lineMeta && c.name.includes(lineMeta.name)),
    );
    if (!corridor) continue;
    faultedCorridorIds.add(corridor.id);

    if (!primaryFault) {
      const m = rec.distance_a_km;
      const n = rec.distance_b_km;
      const totalKm =
        m != null && n != null && m + n > 0
          ? m + n
          : (lineMeta?.lengthKm ?? corridor.lengthKm);
      const distAKm = m != null && Number.isFinite(m) && m >= 0 ? m : totalKm * 0.45;
      const ratio = totalKm > 0 ? Math.max(0.05, Math.min(0.95, distAKm / totalKm)) : 0.45;
      const towerNo = Math.max(1, Math.round(distAKm / 0.45));
      primaryFault = {
        recordId: rec.record_id,
        corridorId: corridor.id,
        lineId,
        lineName: lineMeta?.name ?? corridor.name,
        distanceAKm: distAKm,
        totalLengthKm: totalKm,
        ratio,
        nearestTower: `#${towerNo} 号杆塔`,
      };
    }
  }

  return { faultedCorridorIds, primaryFault };
}
