import { Box3, Group, type Mesh, type Object3D } from "three";
import { paintTerrain, type TerrainMeshes } from "./colorTerrain.ts";
import { normalizeTerrain } from "./normalizeTerrain.ts";
import { MAP_THEME } from "./theme.ts";
import { shapeRelief } from "./shapeRelief.ts";
import { recolorSurfaceByAltitude } from "./terrainAltitudeColor.ts";
import { prepareStationPads } from "./prepareStationPads.ts";
import { createSurfaceSampler } from "./surfaceSampler.ts";

export type ProcessedTerrain = {
  root: Object3D;
  box: Box3;
  heightAt: (x: number, z: number) => number;
  surface: Mesh | null;
  painted: TerrainMeshes;
};

/**
 * GLB 烘焙后的模型坐标与 register-terrain 配准一致：
 * - 水平面：X、Z（宁夏东西/南北跨度，Z 约 ±72 几何单位）
 * - 地表起伏：normalize 后由 shapeRelief 沿 Y 放大
 * 全域 (x,y,z)→(x,-z,y) 置换会破坏 modelXZ，导致辖区标签与线路采样全部未命中。
 */
export function processTerrainRoot(rawScene: Object3D): ProcessedTerrain {
  const painted = paintTerrain(rawScene);
  const root = normalizeTerrain(rawScene);
  if (painted.surface) {
    shapeRelief(root, painted.surface, MAP_THEME.heightExaggeration);
    prepareStationPads(painted.surface);
    recolorSurfaceByAltitude(painted.surface);
  }
  root.updateMatrixWorld(true);
  const box = new Box3().setFromObject(painted.surface ?? root);
  const heightAt = painted.surface ? createSurfaceSampler(painted.surface) : () => Number.NaN;
  return { root, box, heightAt, surface: painted.surface, painted };
}
