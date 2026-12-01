import { Box3, Color, Group, Mesh, MeshStandardMaterial, Vector3, Camera, Quaternion, type Object3D } from "three";
import { FontLoader, type FontData } from "three/examples/jsm/loaders/FontLoader.js";
import { TextGeometry } from "three/examples/jsm/geometries/TextGeometry.js";
import { DISTRICT_FONT } from "./districtFont.ts";
import { NINGXIA_CITY_RINGS } from "./ningxiaCityRings.ts";
import { projectAdministrative } from "./adminProjection.ts";
import { LABEL_STYLES } from "./labelStyles.ts";
import { MAP_THEME } from "../terrain/theme.ts";

export const LABEL_PLACEMENT = "outline-registered-illustrative";
/** 总览视角隐藏的市名（面向运维需要省域全貌，现在五个地级市名全显示）。 */
export const OVERVIEW_HIDDEN_PREFECTURES = new Set<string>([]);
const font = new FontLoader().parse(DISTRICT_FONT as unknown as FontData);

/** 真正的字形网格，无贴片和矩形底板。位置与市界使用同一投影。 */
export function createPrefectureLabels(box: Box3, heightAt: (x: number, z: number) => number = () => box.max.y): Group {
  const group = new Group();
  group.name = "prefecture-labels";
  const span = { minX: box.min.x, maxX: box.max.x, minZ: box.min.z, maxZ: box.max.z };
  for (const label of NINGXIA_CITY_RINGS.cities) {
    const holder = new Group();
    const projected = projectAdministrative(label.centroid[0], label.centroid[1], span);
    const height = heightAt(projected.x, projected.z);
    if (!Number.isFinite(height)) throw new Error(`辖区标签未命中地表：${label.name}`);
    holder.position.set(projected.x, height + 0.55, projected.z);
    const style = LABEL_STYLES.administrative;
    const geometry = new TextGeometry(label.name, { font, size: style.size, depth: style.depth, curveSegments: 5, bevelEnabled: true, bevelThickness: 0.055, bevelSize: 0.045, bevelSegments: 2 });
    geometry.computeBoundingBox();
    const bounds = geometry.boundingBox!;
    geometry.translate(-(bounds.min.x + bounds.max.x) / 2, -bounds.min.y, 0);
    const mesh = new Mesh(geometry, [
      // 地名要压在暖黄/绿的地形之上，给一点自发光否则远景发灰、看不清。
      new MeshStandardMaterial({ color: MAP_THEME.labelFace, roughness: 0.62, metalness: 0, emissive: new Color(0xfff3d6), emissiveIntensity: 0.35 }),
      new MeshStandardMaterial({ color: MAP_THEME.labelSide, roughness: 0.82, metalness: 0.05, emissive: new Color(0x1a547a), emissiveIntensity: 0.18 }),
    ]);
    holder.add(mesh);
    holder.userData.prefecture = label.adcode;
    holder.userData.prefectureName = label.name;
    if (OVERVIEW_HIDDEN_PREFECTURES.has(label.name)) holder.visible = false;
    group.add(holder);
  }
  group.userData.placement = LABEL_PLACEMENT;
  return group;
}

/** 字形保持竖立，只绕世界竖轴转向相机。 */
export function facePrefectureLabels(root: Object3D, camera: Camera): void {
  const cameraPosition = camera.getWorldPosition(new Vector3());
  root.traverse(object => {
    if (!object.userData.prefecture || !object.parent) return;
    const position = object.getWorldPosition(new Vector3());
    const yaw = Math.atan2(cameraPosition.x - position.x, cameraPosition.z - position.z);
    const facing = new Quaternion().setFromAxisAngle(new Vector3(0, 1, 0), yaw);
    object.quaternion.copy(object.parent.getWorldQuaternion(new Quaternion()).invert().multiply(facing));
  });
}
export function labelAnchor(box: Box3, east: number, north: number): Vector3 {
  return new Vector3(box.min.x + east * (box.max.x - box.min.x), box.max.y, box.max.z - north * (box.max.z - box.min.z));
}
