import { Box3, Mesh, Vector3 } from "three";

/** 三角形空间分箱；查询时用重心坐标，地图外或孔洞返回NaN，不借最高点悬空补线。 */
export function createSurfaceSampler(surface: Mesh): (x: number, z: number) => number {
  surface.updateWorldMatrix(true, false);
  const geometry = surface.geometry;
  const positions = geometry.getAttribute("position");
  const vertices = new Float64Array(positions.count * 3);
  const point = new Vector3();
  const box = new Box3();
  for (let i = 0; i < positions.count; i++) {
    point.fromBufferAttribute(positions, i).applyMatrix4(surface.matrixWorld);
    vertices.set([point.x, point.y, point.z], i * 3);
    box.expandByPoint(point);
  }
  const columns = 128;
  const bins: number[][] = Array.from({ length: columns * columns }, () => []);
  const width = Math.max(box.max.x - box.min.x, 1e-6);
  const depth = Math.max(box.max.z - box.min.z, 1e-6);
  const cellX = (x: number) => Math.min(columns - 1, Math.max(0, Math.floor((x - box.min.x) / width * columns)));
  const cellZ = (z: number) => Math.min(columns - 1, Math.max(0, Math.floor((z - box.min.z) / depth * columns)));
  const index = geometry.index;
  const count = index ? index.count : positions.count;
  const at = (i: number) => (index ? index.getX(i) : i) * 3;
  for (let i = 0; i < count; i += 3) {
    const a = at(i), b = at(i + 1), c = at(i + 2);
    const x0 = cellX(Math.min(vertices[a]!, vertices[b]!, vertices[c]!));
    const x1 = cellX(Math.max(vertices[a]!, vertices[b]!, vertices[c]!));
    const z0 = cellZ(Math.min(vertices[a + 2]!, vertices[b + 2]!, vertices[c + 2]!));
    const z1 = cellZ(Math.max(vertices[a + 2]!, vertices[b + 2]!, vertices[c + 2]!));
    for (let z = z0; z <= z1; z++) for (let x = x0; x <= x1; x++) bins[z * columns + x]!.push(i);
  }
  return (x, z) => {
    if (!Number.isFinite(x) || !Number.isFinite(z) || x < box.min.x || x > box.max.x || z < box.min.z || z > box.max.z) return NaN;
    let height = -Infinity;
    for (const i of bins[cellZ(z) * columns + cellX(x)]!) {
      const a = at(i), b = at(i + 1), c = at(i + 2);
      const ax = vertices[a]!, az = vertices[a + 2]!;
      const bx = vertices[b]!, bz = vertices[b + 2]!;
      const cx = vertices[c]!, cz = vertices[c + 2]!;
      const denominator = (bz - cz) * (ax - cx) + (cx - bx) * (az - cz);
      if (Math.abs(denominator) < 1e-14) continue;
      const u = ((bz - cz) * (x - cx) + (cx - bx) * (z - cz)) / denominator;
      const v = ((cz - az) * (x - cx) + (ax - cx) * (z - cz)) / denominator;
      const w = 1 - u - v;
      if (u >= -1e-7 && v >= -1e-7 && w >= -1e-7) height = Math.max(height, u * vertices[a + 1]! + v * vertices[b + 1]! + w * vertices[c + 1]!);
    }
    return Number.isFinite(height) ? height : NaN;
  };
}
