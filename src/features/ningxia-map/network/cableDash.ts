import { Vector3 } from "three";

/**
 * 地缆走廊的虚线切分与沿线比例取点。
 *
 * 都是纯几何函数，不依赖 three 的渲染对象，便于单测：
 * 沙盘上"地缆"读起来应该是一条断续的发光槽道（虚线），
 * 故障点则必须落在按线路长度比例计算的位置，而不是包围盒中点。
 */

/** 一段亮线长度（世界单位）。 */
export const CABLE_DASH_LENGTH = 1.1;
/** 一段暗隙长度（世界单位）。 */
export const CABLE_GAP_LENGTH = 0.7;

function lerpPoint(a: Vector3, b: Vector3, t: number): Vector3 {
  return new Vector3(a.x + (b.x - a.x) * t, a.y + (b.y - a.y) * t, a.z + (b.z - a.z) * t);
}

/**
 * 把折线切成"亮段 / 暗隙"交替的短折线序列。
 *
 * 返回的每一段都可以直接喂给 TubeGeometry；段与段之间留空即形成虚线。
 * 退化输入（少于 2 点、总长为 0）返回空数组。
 */
export function dashSegments(
  points: Vector3[],
  dashLength: number = CABLE_DASH_LENGTH,
  gapLength: number = CABLE_GAP_LENGTH,
): Vector3[][] {
  if (points.length < 2 || dashLength <= 0 || gapLength <= 0) return [];

  const segments: Vector3[][] = [];
  let current: Vector3[] = [points[0]!.clone()];
  let dashing = true;
  let progress = 0;

  for (let index = 0; index < points.length - 1; index += 1) {
    const a = points[index]!;
    const b = points[index + 1]!;
    const spanLength = a.distanceTo(b);
    if (spanLength <= 1e-6) continue;

    let t = 0;
    while (t < 1 - 1e-9) {
      const modeLength = dashing ? dashLength : gapLength;
      const modeLeft = modeLength - progress;
      const spanLeft = (1 - t) * spanLength;
      const step = Math.min(modeLeft, spanLeft);
      t = Math.min(1, t + step / spanLength);
      progress += step;
      const point = lerpPoint(a, b, t);

      if (dashing) current.push(point);
      if (progress >= modeLength - 1e-9) {
        if (dashing && current.length >= 2) segments.push(current);
        current = dashing ? [] : [point.clone()];
        dashing = !dashing;
        progress = 0;
        if (dashing) {
          const anchor = lerpPoint(a, b, t);
          if (current.length === 0) current = [anchor];
        }
      }
    }
  }

  if (dashing && current.length >= 2) segments.push(current);
  return segments;
}

/** 折线总长（与 three 的 curve.getLength() 同量纲，但只依赖端点）。 */
export function polylineLength(points: Vector3[]): number {
  let total = 0;
  for (let index = 0; index < points.length - 1; index += 1) {
    total += points[index]!.distanceTo(points[index + 1]!);
  }
  return total;
}

/**
 * 按累计弧长取折线上比例 `ratio`（0~1）处的点。
 * 故障点、光点定位都用它，保证"等比例落在线上"。
 */
export function pointAtRatio(points: Vector3[], ratio: number): Vector3 | null {
  if (points.length === 0) return null;
  if (points.length === 1) return points[0]!.clone();
  const clamped = Math.min(1, Math.max(0, Number.isFinite(ratio) ? ratio : 0));
  const total = polylineLength(points);
  if (total <= 1e-6) return points[0]!.clone();
  let target = total * clamped;
  for (let index = 0; index < points.length - 1; index += 1) {
    const a = points[index]!;
    const b = points[index + 1]!;
    const span = a.distanceTo(b);
    if (span <= 1e-6) continue;
    if (target <= span) return lerpPoint(a, b, target / span);
    target -= span;
  }
  return points[points.length - 1]!.clone();
}

/** 沿线每隔 `spacing` 取一个点（含首尾），上限 `limit` 个。 */
export function pointsAlong(points: Vector3[], spacing: number, limit = 64): Vector3[] {
  const total = polylineLength(points);
  if (total <= 1e-6 || spacing <= 0) return [];
  const count = Math.min(limit, Math.max(2, Math.floor(total / spacing) + 1));
  const result: Vector3[] = [];
  for (let index = 0; index < count; index += 1) {
    const point = pointAtRatio(points, index / (count - 1));
    if (point) result.push(point);
  }
  return result;
}
