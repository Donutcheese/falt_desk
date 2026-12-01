import { CylinderGeometry, Group, Mesh, Vector3 } from "three";
import { cloneKit, toonMaterial } from "./toonKit.ts";

/**
 * 场站 / 线路图标：改用资产包里的立体图标牌（marker_*），
 * 不再用朝相机的圆柱贴片，避免俯视时图标被压成一条线。
 *
 * 总览视距下省域宽约 145 单位、屏幕上约 900px，所以图标高 1.9 才能稳定认出
 * （约 12px）；电厂用带冷却塔的 generator 图标，变电站用厂房剪影。
 */
const MARKER_HEIGHT = 1.5;

function fallbackPin(kind: "station" | "line"): Mesh {
  const pin = new Mesh(
    new CylinderGeometry(0.42, 0.44, 0.22, 16),
    toonMaterial(kind === "station" ? "TC/Steel" : "TC/Gold"),
  );
  pin.rotation.x = Math.PI / 2;
  return pin;
}

export function createGameMarker(kind: "station" | "line", id: string, position: Vector3, variant: "plant" | "station" = "station"): Group {
  const group = new Group();
  group.position.copy(position);
  group.userData.pick = { kind, id };
  group.userData.gameMarker = true;
  const template = kind === "line" ? "marker_line" : variant === "plant" ? "marker_generator" : "marker_station";
  const kit = cloneKit(template, { height: MARKER_HEIGHT });
  group.add(kit ?? fallbackPin(kind));
  group.traverse((child) => {
    const mesh = child as Mesh;
    if (mesh.isMesh) {
      mesh.castShadow = true;
      // 图标要高亮于底图，避免和厂站本体糊在一起。
      mesh.userData.nxIcon = true;
    }
  });
  return group;
}
