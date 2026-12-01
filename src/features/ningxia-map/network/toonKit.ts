import { Box3, Color, DoubleSide, Group, Mesh, MeshStandardMaterial, MeshToonMaterial, Object3D, Vector3 } from "three";
import { GLTFLoader } from "three/examples/jsm/loaders/GLTFLoader.js";
import { MeshoptDecoder } from "three/examples/jsm/libs/meshopt_decoder.module.js";
import { MAP_THEME } from "../terrain/theme.ts";
import { sandboxGradientMap } from "../terrain/toonGradient.ts";

/**
 * 科技卡通资产包（3d/style-unify 程序化生成）。
 *
 * 这批 glb 与地形共用一套色板与 4 阶 toon 梯度：材质名以 `TC/` 开头，
 * 加载后统一替换成 MeshToonMaterial，避免再出现写实 PBR 与卡通混搭。
 */
const PUBLIC_BASE = import.meta.env?.BASE_URL ?? "/";
export const TOON_BASE = `${PUBLIC_BASE}assets/ningxia-map/toon/`;

export type KitId =
  | "substation_750kv"
  | "substation_compact"
  | "power_plant"
  | "pylon"
  | "pylon_span"
  | "pylon_small"
  | "overhead_span"
  | "cable_trench"
  | "cable_manhole"
  | "transformer_unit"
  | "gantry_unit"
  | "hall_unit"
  | "cooling_tower_unit"
  | "chimney_unit"
  | "marker_station"
  | "marker_generator"
  | "marker_line"
  | "marker_fault";

export interface ToonRecipe {
  color: string;
  emissive?: string;
  emissiveIntensity?: number;
}

/** 材质名 → toon 配方，与 3d/style-unify/kit/materials.py 的 PALETTE 对齐。 */
export const TOON_RECIPES: Record<string, ToonRecipe> = {
  "TC/Enamel": { color: MAP_THEME.enamel },
  "TC/White": { color: MAP_THEME.iconRim },
  "TC/Steel": { color: MAP_THEME.steelBlue },
  "TC/SteelDark": { color: "#1a547a" },
  "TC/Roof": { color: "#3a7498" },
  "TC/Glass": { color: "#20445c", emissive: MAP_THEME.cableChannel, emissiveIntensity: 0.24 },
  "TC/Glow": { color: "#7ef3e8", emissive: "#7ef3e8", emissiveIntensity: 0.95 },
  "TC/Gold": { color: MAP_THEME.overheadWire, emissive: MAP_THEME.overheadWire, emissiveIntensity: 0.32 },
  "TC/Cyan": { color: MAP_THEME.cableChannel, emissive: MAP_THEME.cableChannel, emissiveIntensity: 0.65 },
  "TC/Concrete": { color: MAP_THEME.stationPad },
  "TC/ConcreteDark": { color: "#d6cebf" },
  "TC/Ink": { color: MAP_THEME.ink },
  "TC/Accent": { color: MAP_THEME.fault, emissive: MAP_THEME.fault, emissiveIntensity: 0.5 },
};

/** 每个资产的原始包围盒尺寸（世界单位，来自 dist/manifest.json）。 */
export const KIT_SIZES: Record<KitId, [number, number, number]> = {
  substation_750kv: [3.9, 1.34, 2.7],
  substation_compact: [2.5, 0.98, 1.8],
  power_plant: [4.3, 2.32, 3.1],
  pylon: [1.08, 2.17, 0.75],
  pylon_span: [2.41, 2.17, 0.75],
  pylon_small: [1.08, 2.17, 0.62],
  overhead_span: [2.45, 0.28, 0.64],
  cable_trench: [1.0, 0.14, 0.34],
  cable_manhole: [0.34, 0.09, 0.34],
  transformer_unit: [0.72, 0.72, 0.5],
  gantry_unit: [2.11, 1.14, 0.36],
  hall_unit: [1.6, 0.97, 1.15],
  cooling_tower_unit: [1.06, 1.9, 1.06],
  chimney_unit: [0.22, 2.42, 0.21],
  marker_station: [0.33, 0.56, 0.29],
  marker_generator: [0.30, 0.69, 0.29],
  marker_line: [0.30, 0.47, 0.29],
  marker_fault: [0.34, 0.65, 0.34],
};

const loader = new GLTFLoader();
let decoderBound = false;

function bindDecoder(): void {
  if (decoderBound) return;
  loader.setMeshoptDecoder(MeshoptDecoder);
  decoderBound = true;
}

const toonMaterials = new Map<string, MeshToonMaterial>();

/** 按 glb 里的材质名取共享 toon 材质；未知名字回退到主体米白。 */
export function toonMaterial(name: string): MeshToonMaterial {
  const cached = toonMaterials.get(name);
  if (cached) return cached;
  const recipe = TOON_RECIPES[name] ?? { color: MAP_THEME.enamel };
  const material = new MeshToonMaterial({
    color: new Color(recipe.color),
    gradientMap: sandboxGradientMap(),
    side: DoubleSide,
  });
  material.name = name;
  if (recipe.emissive) {
    material.emissive = new Color(recipe.emissive);
    material.emissiveIntensity = recipe.emissiveIntensity ?? 0.4;
  }
  toonMaterials.set(name, material);
  return material;
}

/**
 * 把 glb 自带的 PBR 材质替换成统一 toon 材质。
 * `TC/` 前缀的材质按名字映射；其它材质按自身颜色就近生成 toon 材质，保证不残留写实高光。
 */
export function toonify(root: Object3D): void {
  root.traverse((object) => {
    const mesh = object as Mesh;
    if (!mesh.isMesh) return;
    const source = Array.isArray(mesh.material) ? mesh.material[0] : mesh.material;
    const name = source instanceof MeshStandardMaterial ? source.name : "";
    if (name.startsWith("TC/")) {
      mesh.material = toonMaterial(name);
      return;
    }
    const fallback = new MeshToonMaterial({
      gradientMap: sandboxGradientMap(),
      side: DoubleSide,
      color: source instanceof MeshStandardMaterial ? source.color.clone() : new Color(MAP_THEME.enamel),
    });
    fallback.name = name || "TC/Enamel";
    mesh.material = fallback;
  });
}

const cache = new Map<KitId, Promise<Group>>();
const templates = new Map<KitId, Group>();

export function loadKit(id: KitId): Promise<Group> {
  const cached = cache.get(id);
  if (cached) return cached;
  bindDecoder();
  const promise = loader
    .loadAsync(`${TOON_BASE}${id}.glb`)
    .then((gltf) => {
      const root = gltf.scene;
      toonify(root);
      root.name = `kit-${id}`;
      // 用实测包围盒兜住手工维护的尺寸表：资产重做后归一化不会错位。
      const size = new Box3().setFromObject(root).getSize(new Vector3());
      KIT_SIZES[id] = [size.x, size.y, size.z];
      return root;
    })
    .catch((error) => {
      cache.delete(id);
      throw error;
    });
  cache.set(id, promise);
  return promise;
}

/** 场景初始化时一次性预载全部资产，后续摆放全部同步克隆。 */
export async function preloadToonKit(ids: KitId[] = Object.keys(KIT_SIZES) as KitId[]): Promise<void> {
  const loaded = await Promise.all(ids.map((id) => loadKit(id).then((root) => [id, root] as const)));
  for (const [id, root] of loaded) templates.set(id, root);
}

export function kitTemplate(id: KitId): Group | null {
  return templates.get(id) ?? null;
}

export interface KitPlacement {
  /** 按目标高度等比缩放（站、塔、图标用）。 */
  height?: number;
  /** 按目标水平宽度（XZ 最大边）等比缩放（井盖、地缆沟、导线用）。 */
  width?: number;
}

/**
 * 克隆一份资产：
 * - 底面自动贴到 y=0，水平方向以原点为中心（即“地面中心锚点”）；
 * - 可按高度或占地宽度归一化；
 * - 每个 mesh 复制独立材质，保证悬停高亮只影响当前实例。
 */
export function cloneKit(id: KitId, placement: KitPlacement = {}): Group | null {
  const template = templates.get(id);
  if (!template) return null;
  const clone = template.clone(true);
  clone.name = `kit-${id}`;
  const size = KIT_SIZES[id];
  let scale = 1;
  if (placement.height && size[1] > 1e-4) scale = placement.height / size[1];
  if (placement.width && Math.max(size[0], size[2]) > 1e-4) {
    scale = placement.width / Math.max(size[0], size[2]);
  }
  clone.scale.setScalar(scale);
  clone.traverse((object) => {
    const mesh = object as Mesh;
    if (mesh.isMesh) mesh.material = (mesh.material as MeshStandardMaterial).clone();
  });
  clone.updateMatrixWorld(true);
  return clone;
}

/** 取资产落地点：克隆结果已经底面贴地，直接用原点即可。 */
export function kitAnchor(): Vector3 {
  return new Vector3(0, 0, 0);
}

export function disposeToonKit(): void {
  for (const material of toonMaterials.values()) material.dispose();
  toonMaterials.clear();
  cache.clear();
  templates.clear();
}

