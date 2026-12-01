import {
  Box3,
  CatmullRomCurve3,
  Group,
  Mesh,
  MeshToonMaterial,
  TubeGeometry,
  Vector3,
} from "three";
import { MAP_THEME } from "../terrain/theme.ts";
import { sandboxGradientMap } from "../terrain/toonGradient.ts";
import { dashSegments } from "./cableDash.ts";
import type { GroundPoint } from "./ningmingLine.ts";
import { cloneKit } from "./toonKit.ts";

/**
 * 走廊渲染：输电塔与地缆工井直接取科技卡通资产包，
 * 线体用与资产包同一套 toon 材质（金色导线、青绿地缆），不再出现写实 PBR 高光。
 */

const LIFT = MAP_THEME.cableChannelLift + 1.35;
const GHOST_OPACITY = MAP_THEME.cableGhostOpacity;
/** 单根粗导线：沙盘尺度下要能一眼读出“有电在流”，太细会糊成一条灰线。 */
const OVERHEAD_RADIUS = 0.062;
const CABLE_RADIUS = 0.22;
const CABLE_FLATTEN = 1.0;
/** 导线挂点高度：取塔身上层横担（0.78 × 2.15），避免导线贴着塔尖飞过。 */
const WIRE_ATTACH = 1.81;
const WIRE_SAG = 0.38;

/** 架空导线：金铜色 + 轻微自发光，与资产包 TC/Gold 对齐。 */
const WIRE = new MeshToonMaterial({
  color: MAP_THEME.overheadWire,
  gradientMap: sandboxGradientMap(),
  emissive: MAP_THEME.overheadWire,
  emissiveIntensity: 0.22,
});

function cableMaterial(ghost: boolean, opacity: number = GHOST_OPACITY): MeshToonMaterial {
  const material = new MeshToonMaterial({
    color: MAP_THEME.cableChannel,
    gradientMap: sandboxGradientMap(),
    emissive: MAP_THEME.cableChannel,
    emissiveIntensity: ghost ? 0.40 : 0.60,
  });
  if (ghost) {
    material.transparent = true;
    material.opacity = opacity;
    material.depthWrite = false;
    material.polygonOffset = true;
    material.polygonOffsetFactor = -1;
    material.polygonOffsetUnits = -1;
  }
  return material;
}

/** 走廊资产统一由 preloadToonKit 预载，这里保留空实现兼容旧调用。 */
export async function prepareCorridorAssets(): Promise<void> {
  return Promise.resolve();
}

type HeightFn = (x: number, z: number) => number;

function terrainPoint(x: number, z: number, heightAt: HeightFn): Vector3 {
  return new Vector3(x, heightAt(x, z) + LIFT, z);
}

/** 槽道贴着高度场走，不用端点线性内插高度。 */
function groundedSamples(a: GroundPoint, b: GroundPoint, heightAt: HeightFn, steps = 10): Vector3[] {
  const curve: Vector3[] = [];
  for (let i = 0; i <= steps; i += 1) {
    const t = i / steps;
    const x = a.x + (b.x - a.x) * t;
    const z = a.z + (b.z - a.z) * t;
    curve.push(terrainPoint(x, z, heightAt));
  }
  return curve;
}

/** 端点连线若低于当地高度场 + 离地间隙，则该跨段穿山，用半透明槽道。 */
function segmentCrossesRidge(a: GroundPoint, b: GroundPoint, heightAt: HeightFn): boolean {
  const steps = 14;
  for (let i = 0; i <= steps; i += 1) {
    const t = i / steps;
    const x = a.x + (b.x - a.x) * t;
    const z = a.z + (b.z - a.z) * t;
    const allowed = heightAt(x, z) + LIFT;
    const chordY = a.y + (b.y - a.y) * t;
    if (chordY < allowed - 0.05) return true;
  }
  return false;
}

/** 地缆沟：压扁的 toon 管体，贴地后像一条发光槽道。 */
function addCableTube(group: Group, points: Vector3[], material: MeshToonMaterial): void {
  if (points.length < 2) return;
  const curve = new CatmullRomCurve3(points);
  const mesh = new Mesh(
    new TubeGeometry(curve, Math.max(points.length * 2, 8), CABLE_RADIUS, 6, false),
    material,
  );
  mesh.scale.y = CABLE_FLATTEN;
  mesh.userData.conductor = "cable";
  group.add(mesh);
}

/** 虚线光段：整段走廊共用一份材质，避免每个 dash 各建一份。 */
function addCableDashes(group: Group, points: Vector3[], material: MeshToonMaterial): void {
  for (const segment of dashSegments(points)) addCableTube(group, segment, material);
}

/** 电缆井盖间距（世界单位）与单走廊上限，避免 draw call 失控。 */
const MANHOLE_SPACING = 2.6;
const MANHOLE_LIMIT = 16;

function transitionTube(group: Group, points: Vector3[], fromOpacity: number, toOpacity: number): void {
  if (points.length < 2) return;
  const steps = points.length - 1;
  for (let i = 0; i < steps; i += 1) {
    const slice = [points[i]!, points[i + 1]!];
    const t = (i + 0.5) / steps;
    const opacity = fromOpacity + (toOpacity - fromOpacity) * t;
    addCableTube(group, slice, cableMaterial(true, opacity));
  }
}

export function buildOverheadSpan(
  group: Group,
  points: GroundPoint[],
  towerCandidates: GroundPoint[],
  heightAt: HeightFn,
  stationBounds: Box3[],
  minClearance: number,
): Vector3[] {
  const yaws = points.map((point, index) => {
    const a = points[Math.max(0, index - 1)]!;
    const b = points[Math.min(points.length - 1, index + 1)]!;
    const dx = b.x - a.x;
    const dz = b.z - a.z;
    return Math.hypot(dx, dz) < 1e-6 ? 0 : Math.atan2(dx, dz);
  });
  const center = points.map((point, index) => {
    const t = points.length <= 1 ? 0 : index / (points.length - 1);
    const sag = 4 * t * (1 - t) * WIRE_SAG;
    return new Vector3(point.x, point.y + WIRE_ATTACH - sag, point.z);
  });
  // 单根粗导线：沙盘尺度下三相并排会糊成一团，一根明确的粗线 + 沿线电流光点更易读。
  const curve = new CatmullRomCurve3(center);
  const spanMesh = new Mesh(new TubeGeometry(curve, center.length * 2, OVERHEAD_RADIUS, 6, false), WIRE);
  spanMesh.userData.conductor = "overhead";
  group.add(spanMesh);
  for (const point of filterTowerPoints(towerCandidates, stationBounds, minClearance)) {
    const pylon = cloneKit("pylon", { height: 2.15 });
    if (!pylon) break;
    pylon.position.set(point.x, point.y, point.z);
    // 横担垂直于走廊方向，否则塔看起来是随手摆的
    pylon.rotation.y = towerYaw(point, points);
    group.add(pylon);
  }
  // 走廊折线留给故障点按比例取位（不能用包围盒中点）。
  group.userData.path = center;
  return center;
}

/** 取离该塔最近的走廊段方向，换算成让横担垂直于线路的 Y 轴旋转。 */
function towerYaw(point: GroundPoint, path: GroundPoint[]): number {
  let best = Infinity;
  let yaw = 0;
  for (let i = 0; i < path.length - 1; i += 1) {
    const a = path[i]!;
    const b = path[i + 1]!;
    const distance = Math.hypot((a.x + b.x) / 2 - point.x, (a.z + b.z) / 2 - point.z);
    if (distance >= best) continue;
    const dx = b.x - a.x;
    const dz = b.z - a.z;
    if (Math.hypot(dx, dz) < 1e-6) continue;
    best = distance;
    yaw = Math.atan2(dx, dz);
  }
  return yaw;
}

function filterTowerPoints(points: GroundPoint[], stationBounds: Box3[], minClearance: number): GroundPoint[] {
  const kept: GroundPoint[] = [];
  for (const point of points) {
    const xz = new Vector3(point.x, 0, point.z);
    if (stationBounds.some((box) => distanceXZToBox(xz, box) < minClearance)) continue;
    if (kept.some((prev) => Math.hypot(prev.x - point.x, prev.z - point.z) < minClearance)) continue;
    kept.push(point);
  }
  return kept;
}

function distanceXZToBox(point: Vector3, box: Box3): number {
  const dx = Math.max(box.min.x - point.x, 0, point.x - box.max.x);
  const dz = Math.max(box.min.z - point.z, 0, point.z - box.max.z);
  return Math.hypot(dx, dz);
}

export function buildCableSpan(group: Group, points: GroundPoint[], heightAt: HeightFn): Vector3[] {
  const world: Vector3[] = [];
  let prevGhost: boolean | null = null;
  let sinceManhole = MANHOLE_SPACING;
  let manholes = 0;
  for (let i = 0; i < points.length - 1; i += 1) {
    const a = points[i]!;
    const b = points[i + 1]!;
    const samples = groundedSamples(a, b, heightAt, 12);
    const ghost = segmentCrossesRidge(a, b, heightAt);
    if (ghost) {
      // 穿山段保持连续半透明，语义是"走向推测"，不画虚线避免误读成断线。
      if (prevGhost === false) {
        transitionTube(group, samples.slice(0, 3), 1, GHOST_OPACITY);
        addCableTube(group, samples.slice(2), cableMaterial(true));
      } else {
        addCableTube(group, samples, cableMaterial(true));
      }
    } else {
      if (prevGhost === true) {
        transitionTube(group, samples.slice(0, 3), GHOST_OPACITY, 1);
        addCableDashes(group, samples.slice(2), cableMaterial(false));
      } else {
        addCableDashes(group, samples, cableMaterial(false));
      }
    }
    // 井盖沿整条走廊按弧长均匀落；实段才放，穿山段不放。
    for (let index = 0; index < samples.length - 1; index += 1) {
      const from = samples[index]!;
      const step = samples[index + 1]!;
      sinceManhole += from.distanceTo(step);
      if (!ghost && sinceManhole >= MANHOLE_SPACING && manholes < MANHOLE_LIMIT) {
        const cover = cloneKit("cable_manhole", { width: 0.52 });
        if (cover) {
          cover.position.set(step.x, heightAt(step.x, step.z) + 0.02, step.z);
          group.add(cover);
          manholes += 1;
        }
        sinceManhole = 0;
      }
    }
    world.push(...samples);
    prevGhost = ghost;
  }
  if (!world.length && points.length) {
    for (const p of points) world.push(terrainPoint(p.x, p.z, heightAt));
  }
  group.userData.path = world;
  return world;
}

export function towerCapForCorridor(dense: boolean): number {
  return dense ? 4 : 6;
}


