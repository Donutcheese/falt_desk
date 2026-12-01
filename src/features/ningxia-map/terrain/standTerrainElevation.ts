import type { BufferGeometry, Mesh, Object3D } from "three";

/**
 * GLB 父级 -X90° 烘焙后，未置换前 Y 为薄壳、Z 携带起伏与共面水平跨度。
 * 映射：(x, y, z) → (x, -z, y) 会破坏 register-terrain 的 modelXZ（水平 Z±72），
 * 导致辖区标签/线路 heightAt 全面 NaN。**禁止**接入 loadTerrain / processTerrainRoot。
 * 仅供几何实验与反例测试。
 */
export function remapBakedElevationToYUp(geometry: BufferGeometry): void {
  const position = geometry.getAttribute("position");
  if (!position) return;
  for (let index = 0; index < position.count; index += 1) {
    const x = position.getX(index);
    const y = position.getY(index);
    const z = position.getZ(index);
    position.setXYZ(index, x, -z, y);
  }
  position.needsUpdate = true;
  geometry.computeBoundingBox();
  geometry.computeBoundingSphere();
  const normal = geometry.getAttribute("normal");
  if (normal) geometry.deleteAttribute("normal");
}

/** 烘焙后是否高程仍躺在 Z 轴（薄 Y、厚 Z）。 */
export function needsElevationStandUp(geometry: BufferGeometry): boolean {
  geometry.computeBoundingBox();
  const box = geometry.boundingBox;
  if (!box) return false;
  const spanY = box.max.y - box.min.y;
  const spanZ = box.max.z - box.min.z;
  if (spanZ < 12) return false;
  return spanZ > spanY * 6 && spanY < 8;
}

export function standTerrainElevationOnY(root: Object3D, surfaceNameHint = "-1-"): boolean {
  let surface: Mesh | null = null;
  root.traverse((object) => {
    const mesh = object as Mesh;
    if (!mesh.isMesh) return;
    if (mesh.name.includes(surfaceNameHint) || mesh.userData.role === "surface") surface = mesh;
  });
  if (!surface) return false;
  const surfaceMesh = surface as Mesh;
  if (!needsElevationStandUp(surfaceMesh.geometry)) return false;
  root.traverse((object) => {
    const mesh = object as Mesh;
    if (!mesh.isMesh) return;
    remapBakedElevationToYUp(mesh.geometry);
  });
  return true;
}
