import { Box3, BoxGeometry, Group, Mesh, TorusGeometry, Vector3, type Object3D } from "three";
import { cloneKit, toonMaterial } from "./toonKit.ts";

/**
 * 站场装配：直接克隆科技卡通资产包里的成品站模型。
 *
 * 早期这里是程序化 Box/Cylinder 拼装 + 写实 glb 变压器混搭，正是画风不统一的来源；
 * 现在统一由 3d/style-unify 生成，前端只负责摆放与拾取身份。
 */

/** 资产包未预载时的兜底占位，保证包围盒/图标锚点始终可算（同步构建时用到）。 */
function placeholder(name: string): Group {
  const group = new Group();
  group.name = `station-${name}-placeholder`;
  const pad = new Mesh(new BoxGeometry(3.6, 1.0, 2.4), toonMaterial("TC/Concrete"));
  pad.position.y = 0.5;
  group.add(pad);
  return group;
}

export function prepareStationAssets(): Promise<void> {
  // 站场资产统一由 prepareSceneAssets 里的 preloadToonKit 预载，这里保留空实现兼容旧调用。
  return Promise.resolve();
}

/** 稳定哈希：同一 rtu 每次刷新得到同一朝向/体量，避免巡游时"闪烁换装"。 */
function hashOf(value: string): number {
  let hash = 2166136261;
  for (let index = 0; index < value.length; index += 1) {
    hash ^= value.charCodeAt(index);
    hash = Math.imul(hash, 16777619);
  }
  return hash >>> 0;
}

export function createStationYard(rtu: string, name: string, compact: boolean): Group {
  const seed = hashOf(rtu);
  const isPlant = /电厂|发电厂|火电|热电|风电|光伏/.test(name);
  // 三类资产按站名与距离分配，再让 1/3 的常规站改用紧凑型，避免全图都是同一栋大院。
  const kitId = isPlant ? "power_plant" : compact || seed % 3 === 0 ? "substation_compact" : "substation_750kv";
  const group = cloneKit(kitId) ?? placeholder(rtu);
  group.name = `station-${rtu}`;
  group.userData.pick = { kind: "station", id: rtu };
  group.userData.frameAnchor = true;
  // 朝向只取 90° 的整数倍，保持"正南北"沙盘秩序感；体量做 ±8% 微扰，去掉复制感。
  group.rotation.y = (seed % 4) * (Math.PI / 2);
  group.scale.setScalar(0.92 + ((seed >>> 8) % 17) / 100);
  group.traverse((child) => {
    const mesh = child as Mesh;
    if (mesh.isMesh) {
      mesh.castShadow = true;
      mesh.receiveShadow = true;
    }
  });
  // 电厂再叠一个悬浮徽标 + 地面光环：电厂通常只有两三处，靠图标一眼认出比靠屋顶细节可靠。
  if (isPlant) group.add(plantBadge(seed));
  return group;
}

/** 电厂头顶的悬浮徽标：发电冷塔剪影 + 青色地面光环，不参与拾取（点击仍落到站场）。 */
function plantBadge(seed: number): Group {
  const badge = new Group();
  badge.name = "plant-badge";
  badge.userData.plantBadge = true;
  const mark = cloneKit("marker_generator", { height: 1.25 });
  if (mark) {
    mark.position.y = 2.55 + ((seed >>> 4) % 5) * 0.06;
    mark.traverse((child) => {
      const mesh = child as Mesh;
      if (mesh.isMesh) mesh.castShadow = false;
    });
    badge.add(mark);
  }
  const ring = new Mesh(new TorusGeometry(1.5, 0.045, 8, 40), toonMaterial("TC/Cyan"));
  ring.rotation.x = -Math.PI / 2;
  ring.position.y = 1.62;
  badge.add(ring);
  const halo = new Mesh(new TorusGeometry(1.9, 0.016, 6, 44), toonMaterial("TC/Gold"));
  halo.rotation.x = -Math.PI / 2;
  halo.position.y = 1.60;
  badge.add(halo);
  return badge;
}

export function stationIconAnchor(object: Object3D): Vector3 {
  object.updateMatrixWorld(true);
  const box = new Box3().setFromObject(object);
  if (box.isEmpty()) return object.position.clone().setY(object.position.y + 1.2);
  return new Vector3((box.min.x + box.max.x) / 2, box.max.y + 0.28, (box.min.z + box.max.z) / 2);
}
