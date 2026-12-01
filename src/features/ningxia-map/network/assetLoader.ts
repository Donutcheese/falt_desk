import { Box3, Group, Mesh, MeshStandardMaterial, Object3D, Vector3, type WebGLRenderer } from "three";
import { GLTFLoader } from "three/examples/jsm/loaders/GLTFLoader.js";
import { MeshoptDecoder } from "three/examples/jsm/libs/meshopt_decoder.module.js";
import { KTX2Loader } from "three/examples/jsm/loaders/KTX2Loader.js";
import { MAP_THEME } from "../terrain/theme.ts";

const PUBLIC_BASE = import.meta.env?.BASE_URL ?? "/";
const BASE = `${PUBLIC_BASE}assets/ningxia-map/models/`;
const BASIS = `${PUBLIC_BASE}assets/ningxia-map/basis/`;
const loader = new GLTFLoader();
const cache = new Map<string, Promise<Group>>();
let loaderReady = false;
let ktx2Loader: KTX2Loader | null = null;

/** 绑定正在绘制沙盘的 WebGLRenderer，用于 Meshopt 与 KTX2。 */
export function configureAssetLoader(renderer: WebGLRenderer): void {
  if (loaderReady) return;
  loader.setMeshoptDecoder(MeshoptDecoder);
  ktx2Loader = new KTX2Loader().setTranscoderPath(BASIS).detectSupport(renderer);
  loader.setKTX2Loader(ktx2Loader);
  loaderReady = true;
}

function hideSpanWires(root: Object3D): void {
  root.traverse((object) => {
    const name = (object.name || "").toLowerCase();
    if (name.includes("wire") || name.includes("cable") || name.includes("conductor") || name.includes("span")) {
      object.visible = false;
    }
  });
}

async function loadClone(path: string, prepare?: (root: Group) => void): Promise<Group> {
  const gltf = await loader.loadAsync(path);
  const root = gltf.scene;
  prepare?.(root);
  root.updateMatrixWorld(true);
  return root;
}

function cached(key: string, path: string, prepare?: (root: Group) => void): Promise<Group> {
  if (!cache.has(key)) {
    cache.set(key, loadClone(path, prepare).catch((error) => {
      cache.delete(key);
      throw error;
    }));
  }
  return cache.get(key)!;
}

export function loadTransformerBox(): Promise<Group> {
  return cached("transformer", `${BASE}transformer-box.glb`);
}

export function loadUtilityCabinet(): Promise<Group> {
  return cached("cabinet", `${BASE}utility-cabinet.glb`);
}

export function loadManholeCover(): Promise<Group> {
  return cached("manhole", `${BASE}manhole-cover.glb`);
}

export function loadPowerPylon(): Promise<Group> {
  return cached("pylon", `${BASE}power-pylon-v2-lod1.glb`, (root) => {
    hideSpanWires(root);
    tunePylonSteel(root);
  });
}

/** 格构钢材反照率约 ×0.42，几何不变。 */
export function tunePylonSteel(root: Object3D): void {
  root.traverse((object) => {
    const mesh = object as Mesh;
    if (!mesh.isMesh) return;
    const materials = Array.isArray(mesh.material) ? mesh.material : [mesh.material];
    for (const raw of materials) {
      if (!(raw instanceof MeshStandardMaterial)) continue;
      raw.color.multiplyScalar(0.42);
      raw.metalness = Math.max(raw.metalness, 0.42);
      raw.roughness = Math.min(Math.max(raw.roughness, 0.48), 0.72);
    }
  });
}

export function normalizedClone(source: Group, targetHeight: number): Group {
  const clone = source.clone(true);
  const bounds = new Box3().setFromObject(clone);
  const size = bounds.getSize(new Vector3());
  const scale = targetHeight / Math.max(size.y, 1e-4);
  clone.scale.setScalar(scale);
  clone.updateMatrixWorld(true);
  const after = new Box3().setFromObject(clone);
  clone.position.set(-(after.min.x + after.max.x) / 2, -after.min.y, -(after.min.z + after.max.z) / 2);
  return clone;
}

export function brightenTransformer(root: Object3D): void {
  root.traverse((object) => {
    const mesh = object as Mesh;
    if (!mesh.isMesh) return;
    const materials = Array.isArray(mesh.material) ? mesh.material : [mesh.material];
    for (const raw of materials) {
      if (!(raw instanceof MeshStandardMaterial)) continue;
      const name = (mesh.name || "").toLowerCase();
      const isPorcelain = name.includes("bushing") || name.includes("insulator") || name.includes("porcelain");
      if (isPorcelain) {
        raw.color.set("#f4f8f4");
        raw.metalness = Math.min(raw.metalness, 0.05);
        raw.roughness = 0.55;
      } else {
        raw.color.multiplyScalar(1.45);
        raw.metalness = Math.min(raw.metalness, 0.16);
        raw.roughness = Math.max(raw.roughness, 0.48);
        const luminance = raw.color.r * 0.2126 + raw.color.g * 0.7152 + raw.color.b * 0.0722;
        if (luminance < 0.42) raw.color.set(MAP_THEME.transformerLit);
      }
      raw.emissive.set("#4a6a72");
      raw.emissiveIntensity = Math.min(raw.emissiveIntensity, 0.08);
    }
  });
}
