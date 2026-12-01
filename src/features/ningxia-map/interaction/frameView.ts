import { CAMERA_FOV_DEG } from "./cameraTour.ts";

/** 斜向近景。方位角避开沿长轴俯视，避免地图在屏幕上竖起来。 */
export const INITIAL_YAW = 0.72;
export const FRAME_FILL = 0.58;

export function frameDistance(radius: number, fovDeg = CAMERA_FOV_DEG): number {
  const half = (fovDeg * Math.PI) / 180 / 2;
  return Math.max((radius / Math.sin(half)) * FRAME_FILL, 8);
}

export function rightMarginShift(groundWidth: number, cardFraction: number): number {
  const fraction = Math.min(0.34, Math.max(0.12, cardFraction));
  return groundWidth * fraction * 0.42;
}

/** 根据观察基向量拟合所有包围盒角点，默认视角显示全局并留出标签、卡片及横移余量。 */
export function globalFrameDistance(size: { x: number; y: number; z: number }, yaw: number, pitchDegrees: number, aspect: number, reservedFraction: number, actualPoints?: { x: number; y: number; z: number }[]): number {
  const pitch = pitchDegrees * Math.PI / 180;
  const tangent = Math.tan(CAMERA_FOV_DEG * Math.PI / 360);
  const horizontal = tangent * aspect * (1 - Math.min(.4, reservedFraction)) * .985;
  const vertical = tangent * .97;
  let distance = 20;
  const points = actualPoints ?? [];
  if (!actualPoints) {
  for (const x of [-size.x / 2 - 7, size.x / 2 + 7]) {
    for (const y of [-size.y / 2, size.y / 2 + 6]) {
      for (const z of [-size.z / 2 - 5, size.z / 2 + 5]) {
        points.push({ x, y, z });
      }
    }
  }
  }
  for (const { x, y, z } of points) {
        const right = Math.cos(yaw) * x - Math.sin(yaw) * z;
        const up = -Math.sin(yaw) * Math.sin(pitch) * x + Math.cos(pitch) * y - Math.cos(yaw) * Math.sin(pitch) * z;
        const toward = Math.sin(yaw) * Math.cos(pitch) * x + Math.sin(pitch) * y + Math.cos(yaw) * Math.cos(pitch) * z;
        distance = Math.max(distance, toward + Math.abs(right) / horizontal, toward + Math.abs(up) / vertical);
  }
  return distance;
}
