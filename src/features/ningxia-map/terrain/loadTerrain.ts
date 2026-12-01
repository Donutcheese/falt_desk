import {
  Box3,
  BufferGeometry,
  Material,
  Matrix4,
  Mesh,
  Object3D,
  Texture,
  Vector3,
} from "three";
import { GLTFLoader } from "three/examples/jsm/loaders/GLTFLoader.js";
import type { StageSession } from "../scene/stageLifecycle.ts";
import { clampSampleCount, createHeightCache, type HeightCache } from "./sampleHeight.ts";
import { processTerrainRoot } from "./processTerrain.ts";

export type TerrainView = {
  root: Object3D;
  box: Box3;
  shell: "hidden" | "visible" | "absent";
  samples: number;
  cache: HeightCache;
  heightAt: (x: number, z: number) => number;
  surface: Mesh | null;
};

const scratch = new Vector3();
const GRID_COLUMNS = 32;
const GRID_ROWS = 32;

export function disposeObjectTree(root: Object3D): void {
  const geometries = new Set<BufferGeometry>();
  const materials = new Set<Material>();
  root.traverse((object) => {
    const mesh = object as Mesh;
    if (mesh.geometry) geometries.add(mesh.geometry);
    const material = mesh.material;
    if (Array.isArray(material)) material.forEach((item) => materials.add(item));
    else if (material) materials.add(material);
  });
  geometries.forEach((geometry) => geometry.dispose());
  materials.forEach((material) => {
    for (const value of Object.values(material)) {
      if (value && typeof value === "object" && (value as Texture).isTexture) (value as Texture).dispose();
    }
    material.dispose();
  });
}

function cellIndex(box: Box3, x: number, z: number): number {
  const width = Math.max(box.max.x - box.min.x, 1e-4);
  const depth = Math.max(box.max.z - box.min.z, 1e-4);
  const column = Math.min(GRID_COLUMNS - 1, Math.max(0, Math.floor(((x - box.min.x) / width) * GRID_COLUMNS)));
  const row = Math.min(GRID_ROWS - 1, Math.max(0, Math.floor(((z - box.min.z) / depth) * GRID_ROWS)));
  return row * GRID_COLUMNS + column;
}

/** 用地表顶点做一次分箱。这是高度采样，不参与点击拾取。 */
function heightGrid(surface: Mesh, box: Box3): Float64Array {
  const grid = new Float64Array(GRID_COLUMNS * GRID_ROWS);
  grid.fill(Number.NaN);
  const position = surface.geometry.getAttribute("position");
  const matrix = new Matrix4().copy(surface.matrixWorld);
  for (let index = 0; index < position.count; index += 1) {
    scratch.fromBufferAttribute(position, index).applyMatrix4(matrix);
    const slot = cellIndex(box, scratch.x, scratch.z);
    const current = grid[slot];
    if (!Number.isFinite(current) || scratch.y > (current ?? 0)) grid[slot] = scratch.y;
  }
  return grid;
}

function storeSamples(grid: Float64Array, cache: HeightCache): number {
  const finite: number[] = [];
  for (let index = 0; index < grid.length; index += 1) {
    if (Number.isFinite(grid[index])) finite.push(index);
  }
  const count = clampSampleCount(Math.min(16, finite.length));
  if (!count) return 0;
  const step = Math.max(1, Math.floor(finite.length / count));
  for (let index = 0; index < count; index += 1) {
    const slot = finite[Math.min(finite.length - 1, index * step)] ?? finite[0];
    if (slot === undefined) break;
    cache.put(String(slot), grid[slot] ?? 0);
  }
  return count;
}

/**
 * 拉取本地 GLB。代次失效时不把模型留下，并释放已经解析出的资源。
 * 交互拾取不包含地形。高度只在加载后分箱采样一次。
 */
export async function loadTerrain(url: string, signal: AbortSignal, session: StageSession, generation: number): Promise<TerrainView | null> {
  const response = await fetch(url, { signal });
  if (session.decide(generation) !== "attach") return null;
  if (!response.ok) throw new Error(`地形文件加载失败（HTTP ${response.status}）`);
  const buffer = await response.arrayBuffer();
  if (session.decide(generation) !== "attach") return null;
  const loader = new GLTFLoader();
  let scene = await new Promise<Object3D>((resolve, reject) => {
    loader.parse(buffer, "", (gltf) => resolve(gltf.scene), (error) => reject(error instanceof Error ? error : new Error("地形解析失败")));
  });
  if (session.decide(generation) !== "attach") {
    disposeObjectTree(scene);
    return null;
  }
  const processed = processTerrainRoot(scene);
  scene = processed.root;
  const painted = processed.painted;
  const box = processed.box;
  const grid = painted.surface ? heightGrid(painted.surface, box) : null;
  // 网格 2 贴在地表上，显示时会变成深色边缘。阶段 1 保持隐藏。
  const shell: TerrainView["shell"] = painted.shell ? "hidden" : "absent";
  if (painted.shell) painted.shell.visible = false;
  if (session.decide(generation) !== "attach") {
    disposeObjectTree(scene);
    return null;
  }
  const cache = createHeightCache(generation);
  const samples = grid ? storeSamples(grid, cache) : 0;
  if (session.decide(generation) !== "attach") {
    cache.drop();
    disposeObjectTree(scene);
    return null;
  }
  const heightAt = processed.heightAt;
  return { root: scene, box, shell, samples, cache, heightAt, surface: painted.surface };
}
