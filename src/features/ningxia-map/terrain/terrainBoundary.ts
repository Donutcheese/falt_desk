import type { BufferGeometry } from "three";

/** 长度低于该值的开放边不生成裙边三角，避免微边裙片重叠造成 Z-fighting 与“条纹撕裂”。 */
export const MIN_SKIRT_EDGE_LENGTH = 0.02;
/** 边端点量化小数位：合并重复顶点造成的同位置分裂开放边（GLB 内约 1.6k 组重复坐标）。 */
export const BOUNDARY_WELD_PRECISION = 3;

export type BoundarySegment3 = {
  ax: number;
  ay: number;
  az: number;
  bx: number;
  by: number;
  bz: number;
};

function weldCoord(value: number): string {
  return value.toFixed(BOUNDARY_WELD_PRECISION);
}

function edgeKey(ax: number, ay: number, az: number, bx: number, by: number, bz: number): string {
  const left = `${weldCoord(ax)},${weldCoord(ay)},${weldCoord(az)}`;
  const right = `${weldCoord(bx)},${weldCoord(by)},${weldCoord(bz)}`;
  return left < right ? `${left}|${right}` : `${right}|${left}`;
}

function edgeLength(ax: number, ay: number, az: number, bx: number, by: number, bz: number): number {
  return Math.hypot(bx - ax, by - ay, bz - az);
}

/**
 * 仅收集拓扑开放边（只被一个三角形使用），并按最小边长过滤。
 * 不用 EdgesGeometry：其会混入约 480 条内部锐棱，且无法区分微边噪声。
 */
export function collectOpenBoundarySegments(
  geometry: BufferGeometry,
  minLength = MIN_SKIRT_EDGE_LENGTH,
): BoundarySegment3[] {
  const index = geometry.getIndex();
  const position = geometry.getAttribute("position");
  if (!position) return [];

  const counts = new Map<string, number>();
  const endpoints = new Map<string, { ia: number; ib: number }>();

  const note = (ia: number, ib: number): void => {
    const ax = position.getX(ia);
    const ay = position.getY(ia);
    const az = position.getZ(ia);
    const bx = position.getX(ib);
    const by = position.getY(ib);
    const bz = position.getZ(ib);
    const key = edgeKey(ax, ay, az, bx, by, bz);
    counts.set(key, (counts.get(key) ?? 0) + 1);
    if (!endpoints.has(key)) endpoints.set(key, { ia, ib });
  };

  if (index) {
    for (let tri = 0; tri < index.count; tri += 3) {
      const ia = index.getX(tri);
      const ib = index.getX(tri + 1);
      const ic = index.getX(tri + 2);
      note(ia, ib);
      note(ib, ic);
      note(ic, ia);
    }
  } else {
    for (let tri = 0; tri < position.count; tri += 3) {
      note(tri, tri + 1);
      note(tri + 1, tri + 2);
      note(tri + 2, tri);
    }
  }

  const segments: BoundarySegment3[] = [];
  for (const [key, count] of counts) {
    if (count !== 1) continue;
    const { ia, ib } = endpoints.get(key)!;
    const ax = position.getX(ia);
    const ay = position.getY(ia);
    const az = position.getZ(ia);
    const bx = position.getX(ib);
    const by = position.getY(ib);
    const bz = position.getZ(ib);
    if (edgeLength(ax, ay, az, bx, by, bz) < minLength) continue;
    segments.push({ ax, ay, az, bx, by, bz });
  }
  return segments;
}

/** 不过滤短边，供空隙与重复顶点分析。 */
export function collectAllOpenBoundarySegments(geometry: BufferGeometry): BoundarySegment3[] {
  return collectOpenBoundarySegments(geometry, 0);
}

/** 按三角索引统计开放边数量（重复顶点会产生额外观测边）。 */
export function countTopologicalOpenEdges(geometry: BufferGeometry): number {
  const index = geometry.getIndex();
  const position = geometry.getAttribute("position");
  if (!index) return 0;
  const counts = new Map<string, number>();
  const note = (ia: number, ib: number): void => {
    const key = ia < ib ? `${ia}|${ib}` : `${ib}|${ia}`;
    counts.set(key, (counts.get(key) ?? 0) + 1);
  };
  for (let tri = 0; tri < index.count; tri += 3) {
    note(index.getX(tri), index.getX(tri + 1));
    note(index.getX(tri + 1), index.getX(tri + 2));
    note(index.getX(tri + 2), index.getX(tri));
  }
  let open = 0;
  for (const count of counts.values()) if (count === 1) open += 1;
  return open;
}
