import { BufferAttribute, Color, Mesh, MeshStandardMaterial, Vector3, type Object3D } from "three";
import { MAP_THEME } from "./theme.ts";

const SAGE = new Color(MAP_THEME.sage);
const MEADOW = new Color(MAP_THEME.meadow);
const FOOTHILL = new Color(MAP_THEME.foothill);
const YELLOW = new Color(MAP_THEME.sand);
const WARM_GOLD = new Color(MAP_THEME.warmGold);
const ROCK = new Color(MAP_THEME.rock);
const PEDESTAL = new Color(MAP_THEME.pedestal);
const PATCH = new Color(MAP_THEME.foothill);

export type TerrainMeshes = {
  surface: Mesh | null;
  shell: Mesh | null;
};

type Role = "surface" | "plinth" | "shell" | "patch" | "unknown";

function roleOf(name: string): Role {
  if (name.includes("-1-162")) return "surface";
  if (name.includes("-2-79")) return "plinth";
  if (name.includes("-3-297")) return "shell";
  if (name.includes("-4-282")) return "patch";
  return "unknown";
}

function disposeMaterial(material: Mesh["material"]): void {
  const list = Array.isArray(material) ? material : material ? [material] : [];
  list.forEach((item) => item.dispose());
}

function bandColor(height: number): Color {
  if (height < 0.18) return SAGE;
  if (height < 0.40) return MEADOW;
  if (height < 0.52) return FOOTHILL;
  if (height < 0.76) return YELLOW;
  if (height < 0.88) return WARM_GOLD;
  return ROCK;
}

function paintSurface(mesh: Mesh): MeshStandardMaterial {
  const position = mesh.geometry.getAttribute("position");
  let minZ = Infinity;
  let maxZ = -Infinity;
  for (let index = 0; index < position.count; index += 1) {
    const z = position.getZ(index);
    if (z < minZ) minZ = z;
    if (z > maxZ) maxZ = z;
  }
  const span = Math.max(maxZ - minZ, 1e-4);
  const colors = new Float32Array(position.count * 3);
  const color = new Color();
  for (let index = 0; index < position.count; index += 1) {
    const height = (position.getZ(index) - minZ) / span;
    color.copy(bandColor(height));
    colors[index * 3] = color.r;
    colors[index * 3 + 1] = color.g;
    colors[index * 3 + 2] = color.b;
  }
  mesh.geometry.setAttribute("color", new BufferAttribute(colors, 3));
  return new MeshStandardMaterial({ color: 0xffffff, vertexColors: true, roughness: 0.92, metalness: 0 });
}

function solid(color: Color, roughness: number): MeshStandardMaterial {
  return new MeshStandardMaterial({ color, roughness, metalness: 0 });
}

/** 按网格身份着色。原材质是黑色 fallback，这里直接换掉。 */
export function paintTerrain(root: Object3D): TerrainMeshes {
  const found: TerrainMeshes = { surface: null, shell: null };
  root.traverse((object) => {
    const mesh = object as Mesh;
    if (!mesh.isMesh) return;
    const role = roleOf(`${mesh.name} ${mesh.parent?.name ?? ""}`);
    mesh.userData.role = role;
    mesh.castShadow = true;
    mesh.receiveShadow = true;
    const next = role === "surface" || role === "unknown"
      ? paintSurface(mesh)
      : role === "plinth"
        ? solid(PEDESTAL, 0.95)
        : role === "shell"
          ? solid(PEDESTAL, 0.95)
          : solid(PATCH, 0.94);
    if (role === "shell") {
      mesh.visible = false;
    }
    disposeMaterial(mesh.material);
    mesh.material = next;
    if (role === "surface") found.surface = mesh;
    if (role === "shell") found.shell = mesh;
  });
  return found;
}
