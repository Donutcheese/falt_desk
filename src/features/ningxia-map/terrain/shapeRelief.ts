import { BufferGeometry, Float32BufferAttribute, DoubleSide, MeshStandardMaterial, type Mesh, type Object3D } from "three";
import { MAP_THEME } from "./theme.ts";
import { collectOpenBoundarySegments } from "./terrainBoundary.ts";

/** 沿地表开放边向下的侧壁厚度。只加厚底座，不改地表高差。 */
export const SKIRT_DEPTH = 1.2;

function reshapeEdgePeaks(surface: Mesh, threshold: number, peakExtra: number): void {
  surface.geometry.computeBoundingBox();
  const bounds = surface.geometry.boundingBox!;
  const centerX = (bounds.min.x + bounds.max.x) / 2;
  const centerZ = (bounds.min.z + bounds.max.z) / 2;
  const halfW = Math.max((bounds.max.x - bounds.min.x) / 2, 1e-4);
  const halfD = Math.max((bounds.max.z - bounds.min.z) / 2, 1e-4);
  const positions = surface.geometry.getAttribute("position");
  for (let i = 0; i < positions.count; i += 1) {
    const y0 = positions.getY(i);
    if (y0 > threshold) positions.setY(i, y0 + (y0 - threshold) * peakExtra);
  }
  // 地图开口边缘的 XZ 内收会在视锥下角产生数百像素级拉伸三角（离线射线/投影已证实）。
  // 保留峰顶加高第一遍；禁用边缘 pull，避免棕楔/缺面，且不触碰 XZ 配准。
  positions.needsUpdate = true;
}

/** 以低地为零点放大地表高差，不把原始底座高度一并放大。 */
export function shapeRelief(root: Object3D, surface: Mesh, factor: number): void {
  surface.geometry.computeBoundingBox();
  const datum = surface.geometry.boundingBox!.min.y;
  const offset = .08 - datum * factor;
  const peakExtra = MAP_THEME.peakExtra;
  const peakThreshold = MAP_THEME.peakThreshold;
  root.traverse(object => {
    const mesh = object as Mesh;
    if (!mesh.isMesh) return;
    if (mesh.userData.role === "plinth") {
      mesh.visible = false;
      mesh.castShadow = false;
      return;
    }
    mesh.geometry.scale(1, factor, 1);
    mesh.geometry.translate(0, offset, 0);
    if (mesh === surface) {
      mesh.geometry.computeBoundingBox();
      const bounds = mesh.geometry.boundingBox!;
      const threshold = bounds.min.y + (bounds.max.y - bounds.min.y) * peakThreshold;
      reshapeEdgePeaks(mesh, threshold, peakExtra);
    }
    mesh.geometry.computeVertexNormals();
    mesh.geometry.computeBoundingBox();
    mesh.geometry.computeBoundingSphere();
    mesh.castShadow = false;
  });
  surface.geometry.computeBoundingBox();
  const edgeBounds = surface.geometry.boundingBox!;
  const skirtCx = (edgeBounds.min.x + edgeBounds.max.x) / 2;
  const skirtCz = (edgeBounds.min.z + edgeBounds.max.z) / 2;
  const weld = 0.014;
  const sealTop = (x: number, y: number, z: number): [number, number, number] => {
    const dx = x - skirtCx;
    const dz = z - skirtCz;
    const len = Math.hypot(dx, dz) || 1;
    return [x + (dx / len) * weld, y - 0.002, z + (dz / len) * weld];
  };
  const floor = .08 - SKIRT_DEPTH;
  const boundary = collectOpenBoundarySegments(surface.geometry);
  const vertices: number[] = [];
  for (const edge of boundary) {
    const a = sealTop(edge.ax, edge.ay, edge.az);
    const b = sealTop(edge.bx, edge.by, edge.bz);
    const c = [b[0], floor, b[2]];
    const d = [a[0], floor, a[2]];
    vertices.push(...a, ...b, ...c, ...a, ...c, ...d);
  }
  root.traverse(object => {
    const mesh = object as Mesh;
    if (!mesh.isMesh || mesh.userData.role !== "plinth") return;
    mesh.geometry.dispose();
    mesh.geometry = new BufferGeometry();
    mesh.geometry.setAttribute("position", new Float32BufferAttribute(vertices, 3));
    mesh.geometry.computeVertexNormals();
    mesh.geometry.computeBoundingBox();
    mesh.geometry.computeBoundingSphere();
    const previous = Array.isArray(mesh.material) ? mesh.material : mesh.material ? [mesh.material] : [];
    previous.forEach(material => material.dispose());
    mesh.material = new MeshStandardMaterial({
      color: MAP_THEME.pedestal,
      roughness: 0.95,
      metalness: 0,
      side: DoubleSide,
      polygonOffset: true,
      polygonOffsetFactor: 1,
      polygonOffsetUnits: 1,
    });
    mesh.visible = true;
    mesh.receiveShadow = true;
  });
  root.updateMatrixWorld(true);
}
