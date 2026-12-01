/** 相机屏幕水平方向的平移。输入为投影距离，不改变方位与俯仰。 */
export function horizontalPanDelta(pixels: number, viewportHeight: number, distance: number, fovDegrees: number): number {
  if (![pixels, viewportHeight, distance, fovDegrees].every(Number.isFinite) || viewportHeight <= 0 || distance <= 0) return 0;
  return -pixels * 2 * distance * Math.tan(fovDegrees * Math.PI / 360) / viewportHeight;
}
export function boundedPan(current: number, delta: number, groundWidth: number): number {
  const limit = Math.max(0, groundWidth) * 0.35;
  return Math.max(-limit, Math.min(limit, current + delta));
}
export const DRAG_THRESHOLD_PX = 4;
