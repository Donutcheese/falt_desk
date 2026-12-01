import { Box3, BoxGeometry, Group, Mesh, MeshStandardMaterial, MeshToonMaterial, Object3D, SphereGeometry, Vector3 } from "three";
import { LABEL_STYLES } from "../labels/labelStyles.ts";
import { buildCorridor, NINGMING_II, type GroundPoint } from "./ningmingLine.ts";
import type { TerrainSpan } from "../labels/adminProjection.ts";
import { ACTIVE_LINES as NETWORK_LINES, ACTIVE_STATIONS as NETWORK_STATIONS } from "./activeNetwork.ts";
import { createGameMarker } from "./gameVisuals.ts";
import { displayCorridors } from "./displayCorridors.ts";
import { corridorDisplayKind } from "./lineDisplayKind.ts";
import { buildCableSpan, buildOverheadSpan, towerCapForCorridor } from "./corridorRender.ts";
import { createStationYard, stationIconAnchor } from "./stationYard.ts";
import { MAP_THEME } from "../terrain/theme.ts";

export type SceneLabel = {
  key: string;
  text: string;
  position: Vector3;
  kind: "station" | "line";
  anchor?: "station" | "line";
};

export type NingmingScene = {
  group: Group;
  pickables: Object3D[];
  labels: SceneLabel[];
  flow: Object3D[];
  wire: Vector3[][];
};

// 塔是沙盘里的"标点符号"，太密会把线路压成一串铁架子；净距放大后视觉重心回到导线与厂站。
const MIN_TOWER_CLEARANCE = 5.2;
const MIN_LINE_ICON_GAP = 2.2;

function stationMesh(point: GroundPoint, rtu: string): Group {
  const spec = NETWORK_STATIONS.find((s) => s.rtu === rtu);
  const nearest = spec ? Math.min(...NETWORK_STATIONS.filter((s) => s.rtu !== rtu).map((s) => Math.hypot(s.lon - spec.lon, s.lat - spec.lat))) : 1;
  const group = createStationYard(rtu, spec?.name ?? rtu, nearest < 0.2);
  group.position.set(point.x, point.y, point.z);
  return group;
}

function stationBounds(group: Object3D): Box3 {
  const box = new Box3().setFromObject(group);
  box.expandByScalar(0.35);
  return box;
}

function pickLineLabelPosition(path: Vector3[], existing: Vector3[]): Vector3 | null {
  if (!path.length) return null;
  const mid = path[Math.floor(path.length / 2)]!;
  const candidates = [mid, ...path.filter((_, i) => i % 3 === 0)];
  for (const point of candidates) {
    if (existing.every((prev) => Math.hypot(prev.x - point.x, prev.z - point.z) >= MIN_LINE_ICON_GAP)) {
      return point.clone().add(new Vector3(0, 0.55, 0));
    }
  }
  return mid.clone().add(new Vector3(0, 0.55, 0));
}

export function createNingmingScene(
  span: TerrainSpan,
  heightAt: (x: number, z: number) => number,
  spec: { lineId: string; memberLineIds?: readonly string[]; name: string; lane?: number; displayKind: "overhead" | "cable"; stations: readonly { rtu: string; name: string; lon: number; lat: number }[] },
  dense = false,
): NingmingScene {
  const towerCap = towerCapForCorridor(dense);
  const corridor = buildCorridor(span, heightAt, 24, towerCap, spec.stations, spec.lane ?? 0);
  const group = new Group();
  group.name = `corridor-${spec.lineId}`;
  // 供拾取样式与验收探针判断这条走廊走的是架空还是地缆，并记录多回成员线路供真实故障精准匹配。
  group.userData.displayKind = spec.displayKind;
  group.userData.lineId = spec.lineId;
  group.userData.memberLineIds = spec.memberLineIds ? [...spec.memberLineIds] : [spec.lineId];
  const pickables: Object3D[] = [];
  const labels: SceneLabel[] = [];
  const wire: Vector3[][] = [];
  const stationBoxes: Box3[] = [];
  for (const station of corridor.stations) {
    const stationSpec = spec.stations.find((item) => item.rtu === station.rtu);
    const mesh = stationMesh(station, station.rtu);
    group.add(mesh);
    pickables.push(mesh);
    stationBoxes.push(stationBounds(mesh));
    if (stationSpec) {
      const anchor = stationIconAnchor(mesh);
      labels.push({
        key: station.rtu,
        text: stationSpec.name,
        position: anchor,
        kind: "station",
        anchor: "station",
      });
    }
  }
  const lineIconPositions: Vector3[] = [];
  corridor.spans.forEach((spanPoints) => {
    if (spanPoints.length < 2) return;
    const world = spec.displayKind === "cable"
      ? buildCableSpan(group, spanPoints, heightAt)
      : buildOverheadSpan(group, spanPoints, corridor.towers, heightAt, stationBoxes, MIN_TOWER_CLEARANCE);
  wire.push(world);
    const proxy = new Mesh(
      new BoxGeometry(0.9, 0.35, 0.9),
      new MeshStandardMaterial({ color: "#000000", transparent: true, opacity: 0, depthWrite: false }),
    );
    proxy.userData.pick = { kind: "line", id: spec.lineId };
    pickables.push(proxy);
    const mid = pickLineLabelPosition(world, lineIconPositions);
    if (mid) {
      lineIconPositions.push(mid);
      proxy.position.copy(mid);
      group.add(proxy);
      labels.push({
        key: spec.lineId,
        text: spec.name,
        position: mid,
        kind: "line",
        anchor: "line",
      });
    }
  });
  const flow: Object3D[] = [];
  if (wire.some((path) => path.length > 1)) {
    // 架空线用金色电流点、地缆用青色电流点：动效本身就能区分两类线路。
    const isCable = spec.displayKind === "cable";
    const beadColor = isCable ? MAP_THEME.cableChannel : MAP_THEME.overheadWire;
    const bead = new SphereGeometry(isCable ? 0.20 : 0.23, 10, 8);
    const beadMaterial = new MeshToonMaterial({
      color: beadColor,
      emissive: beadColor,
      emissiveIntensity: 0.95,
      transparent: true,
      opacity: 0.95,
    });
    for (let index = 0; index < 4; index += 1) {
      const mesh = new Mesh(bead, beadMaterial);
      mesh.name = isCable ? "ningming-flow-cable" : "ningming-flow";
      mesh.userData.flowIndex = index;
      if (isCable) mesh.scale.y = 0.6;
      mesh.frustumCulled = false;
      group.add(mesh);
      flow.push(mesh);
    }
  }
  // 缓存每段导体原始材质，供真实故障高亮结束后完整恢复常态配色。
  group.traverse((object) => {
    const mesh = object as Mesh;
    if (mesh.isMesh && mesh.userData.conductor && !mesh.userData.baseMaterial) {
      mesh.userData.baseMaterial = mesh.material;
    }
  });
  return { group, pickables, labels, flow, wire };
}

/** 全部参数线路独立保留，多回线采用平行偏移的展示路径。 */
export function createFullNetworkScene(span: TerrainSpan, heightAt: (x: number, z: number) => number): NingmingScene {
  const result: NingmingScene = { group: new Group(), pickables: [], labels: [], flow: [], wire: [] };
  const seen = new Set<string>();
  const pairs = new Map<string, number>();
  for (const members of displayCorridors()) {
    const line = members[0]!;
    const key = [line.m, line.n].sort().join("/");
    if (pairs.has(key)) continue;
    pairs.set(key, pairs.get(key) ?? 0);
    const displayKind = corridorDisplayKind(members.map((item) => item.lineId));
    const stations = [line.m, line.n].map((rtu) => NETWORK_STATIONS.find((s) => s.rtu === rtu)).filter((s): s is typeof NETWORK_STATIONS[number] => !!s);
    const total = members.length;
    const dense = total >= 3;
    let lane = 0;
    let best = Infinity;
    const cross = (a: GroundPoint, b: GroundPoint, c: Vector3, d: Vector3) => {
      const side = (p: { x: number; z: number }, q: { x: number; z: number }, r: { x: number; z: number }) => (q.x - p.x) * (r.z - p.z) - (q.z - p.z) * (r.x - p.x);
      return side(a, b, c) * side(a, b, d) < -0.0001 && side(c, d, a) * side(c, d, b) < -0.0001;
    };
    for (const bend of [0, 4, -4, 8, -8]) {
      const candidate = bend;
      const corridor = buildCorridor(span, heightAt, 16, towerCapForCorridor(dense), stations, candidate);
      let cost = Math.abs(bend) * 0.1;
      for (const path of corridor.spans) {
        for (let i = 1; i < path.length; i++) {
          for (const previous of result.wire) {
            for (let j = 1; j < previous.length; j++) {
              const prevA = previous[j - 1]!;
              const prevB = previous[j]!;
              if (cross(path[i - 1]!, path[i]!, prevA, prevB)) cost += 10;
            }
          }
        }
      }
      if (cost < best) {
        best = cost;
        lane = candidate;
      }
    }
    const part = createNingmingScene(
      span,
      heightAt,
      { ...line, memberLineIds: members.map((item) => item.lineId), stations, lane, displayKind },
      dense,
    );
    for (const label of part.labels) if (label.kind === "line") label.text = `${total} 回线路`;
    for (const station of stations) {
      const mesh = part.group.getObjectByName(`station-${station.rtu}`);
      if (seen.has(station.rtu)) {
        if (mesh) {
          part.group.remove(mesh);
          part.pickables = part.pickables.filter((p) => p !== mesh);
        }
        part.labels = part.labels.filter((l) => l.key !== station.rtu);
      } else seen.add(station.rtu);
    }
    const base = result.wire.length;
    result.wire.push(...part.wire);
    part.flow.forEach((p) => {
      p.userData.wireIndex = base;
      result.flow.push(p);
    });
    result.group.add(part.group);
    result.pickables.push(...part.pickables);
    result.labels.push(...part.labels);
  }
  for (const station of NETWORK_STATIONS.filter((s) => !seen.has(s.rtu))) {
    const corridor = buildCorridor(span, heightAt, 1, 0, [station, station]);
    const point = corridor.stations[0];
    if (!point) continue;
    const mesh = stationMesh(point, station.rtu);
    result.group.add(mesh);
    result.pickables.push(mesh);
    const anchor = stationIconAnchor(mesh);
    result.labels.push({
      key: station.rtu,
      text: station.name,
      position: anchor,
      kind: "station",
      anchor: "station",
    });
  }
  result.group.name = "ningxia-full-network";
  const lineIconPositions = result.labels.filter((l) => l.kind === "line").map((l) => l.position);
  for (const label of result.labels) {
    // 厂站文字里带“电厂”的用冷却塔图标，其余用变电站厂房图标，运维一眼能分出电源点。
    const variant = label.kind === "station" && label.text.includes("电厂") ? "plant" : "station";
    const marker = createGameMarker(label.kind, label.key, label.position, variant);
    result.group.add(marker);
    result.pickables.push(marker);
    if (label.kind === "line") lineIconPositions.push(label.position);
  }
  return result;
}
