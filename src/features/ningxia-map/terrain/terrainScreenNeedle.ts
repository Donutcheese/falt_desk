import { Box3, Mesh, Object3D, PerspectiveCamera, Vector3, MathUtils } from "three";
import { CAMERA_FOV_DEG, CAMERA_PITCH_DEG, poseAt } from "../interaction/cameraTour.ts";
import { globalFrameDistance, INITIAL_YAW } from "../interaction/frameView.ts";

/** 与总览相机一致（NingxiaMapStage resize 近似），用于投影级回归。 */
export function overviewCameraForTerrain(root: Object3D, surface: Mesh, width = 1920, height = 1080): PerspectiveCamera {
  const box = new Box3().setFromObject(surface);
  const camera = new PerspectiveCamera(CAMERA_FOV_DEG, width / height, 0.1, 800);
  const reserve = Math.min(width * 0.2, 292);
  camera.setViewOffset(width, height, reserve / 2, height * 0.1, width, height);
  const center = box.getCenter(new Vector3());
  const size = box.getSize(new Vector3());
  const points: Vector3[] = [];
  root.updateMatrixWorld(true);
  root.traverse((object) => {
    const mesh = object as Mesh;
    if (!mesh.isMesh || mesh.userData.role !== "surface") return;
    const positions = mesh.geometry.getAttribute("position");
    for (let i = 0; i < positions.count; i += 64) {
      points.push(new Vector3().fromBufferAttribute(positions, i).applyMatrix4(mesh.matrixWorld).sub(center));
    }
  });
  const distance = globalFrameDistance(size, INITIAL_YAW, CAMERA_PITCH_DEG, width / height, reserve / width, points.length ? points : undefined) * 0.8;
  const pose = poseAt(0);
  const pitch = MathUtils.degToRad(pose.pitchDeg);
  const yaw = INITIAL_YAW;
  const planar = Math.cos(pitch) * distance;
  camera.position.set(
    center.x + Math.sin(yaw) * planar,
    center.y + Math.sin(pitch) * distance,
    center.z + Math.cos(yaw) * planar,
  );
  camera.lookAt(center);
  camera.near = Math.max(0.1, distance / 200);
  camera.far = distance * 8;
  camera.updateProjectionMatrix();
  return camera;
}

/** 统计地表三角在屏幕上的最大边长（西南 ROI 内）。 */
export function maxProjectedEdgeInRoi(
  surface: Mesh,
  camera: PerspectiveCamera,
  width: number,
  height: number,
  roi: { x0: number; y0: number; cw: number; ch: number },
): { maxE: number; tri: number; idx: [number, number, number] } | null {
  const pos = surface.geometry.getAttribute("position");
  const idx = surface.geometry.getIndex();
  if (!idx) return null;
  surface.updateMatrixWorld(true);
  camera.updateMatrixWorld(true);
  camera.updateProjectionMatrix();
  let best: { maxE: number; tri: number; idx: [number, number, number] } | null = null;
  for (let t = 0; t < idx.count; t += 3) {
    const ia = idx.getX(t);
    const ib = idx.getX(t + 1);
    const ic = idx.getX(t + 2);
    const ps = [ia, ib, ic].map((i) =>
      new Vector3(pos.getX(i), pos.getY(i), pos.getZ(i)).applyMatrix4(surface.matrixWorld).project(camera),
    );
    const px = ps.map((p) => [(p.x * 0.5 + 0.5) * width, (-p.y * 0.5 + 0.5) * height]);
    const cx = (px[0][0] + px[1][0] + px[2][0]) / 3;
    const cy = (px[0][1] + px[1][1] + px[2][1]) / 3;
    if (cx < roi.x0 || cx > roi.x0 + roi.cw || cy < roi.y0 || cy > roi.y0 + roi.ch) continue;
    const edges = [
      Math.hypot(px[1][0] - px[0][0], px[1][1] - px[0][1]),
      Math.hypot(px[2][0] - px[1][0], px[2][1] - px[1][1]),
      Math.hypot(px[0][0] - px[2][0], px[0][1] - px[2][1]),
    ];
    const maxE = Math.max(...edges);
    if (!best || maxE > best.maxE) best = { maxE, tri: t / 3, idx: [ia, ib, ic] };
  }
  return best;
}
