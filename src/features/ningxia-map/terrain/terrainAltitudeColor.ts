import { BufferAttribute, Color, type Mesh } from "three";
import { MAP_THEME } from "./theme.ts";

/** 海拔归一化 t → 顶点色，分段线性插值。 */
const STOPS: { t: number; color: string }[] = [
  { t: 0.0, color: MAP_THEME.sage },
  { t: 0.16, color: MAP_THEME.sage },
  { t: 0.24, color: MAP_THEME.meadow },
  { t: 0.3, color: MAP_THEME.foothill },
  { t: 0.4, color: MAP_THEME.sand },
  { t: 0.58, color: MAP_THEME.warmGold },
  { t: 0.82, color: MAP_THEME.rock },
  { t: 1.0, color: MAP_THEME.rock },
];

/** 分位高度 → 色带 t：让中高脊梁落到黄山停点，低地仍用绿色段。 */
const Y_TO_T: { p: number; t: number }[] = [
  { p: 0, t: 0 },
  { p: 0.5, t: 0.16 },
  { p: 0.7, t: 0.4 },
  { p: 0.9, t: 0.82 },
  { p: 1, t: 1 },
];

function altitudeColor(t: number): Color {
  const clamped = Math.max(0, Math.min(1, t));
  for (let index = 1; index < STOPS.length; index += 1) {
    const high = STOPS[index]!;
    if (clamped <= high.t) {
      const low = STOPS[index - 1]!;
      const span = Math.max(high.t - low.t, 1e-6);
      const mix = (clamped - low.t) / span;
      return new Color(low.color).lerp(new Color(high.color), mix);
    }
  }
  return new Color(STOPS[STOPS.length - 1]!.color);
}

function percentileHeight(sorted: number[], p: number): number {
  const index = Math.min(sorted.length - 1, Math.max(0, Math.floor(sorted.length * p)));
  return sorted[index]!;
}

function heightToT(y: number, sorted: number[], minY: number): number {
  const anchors = Y_TO_T.map((item) => ({
    y: item.p === 0 ? minY : percentileHeight(sorted, item.p),
    t: item.t,
  }));
  for (let index = 1; index < anchors.length; index += 1) {
    const high = anchors[index]!;
    if (y <= high.y) {
      const low = anchors[index - 1]!;
      const span = Math.max(high.y - low.y, 1e-6);
      return low.t + ((y - low.y) / span) * (high.t - low.t);
    }
  }
  return 1;
}

/** 起伏重构后按当前顶点 Y 重着色。 */
export function recolorSurfaceByAltitude(surface: Mesh): void {
  const position = surface.geometry.getAttribute("position");
  let minY = Infinity;
  const heights: number[] = [];
  for (let index = 0; index < position.count; index += 1) {
    const y = position.getY(index);
    heights.push(y);
    if (y < minY) minY = y;
  }
  heights.sort((a, b) => a - b);
  const colors = new Float32Array(position.count * 3);
  const color = new Color();
  for (let index = 0; index < position.count; index += 1) {
    const t = heightToT(position.getY(index), heights, minY);
    color.copy(altitudeColor(t));
    colors[index * 3] = color.r;
    colors[index * 3 + 1] = color.g;
    colors[index * 3 + 2] = color.b;
  }
  if (surface.geometry.getAttribute("color")) surface.geometry.deleteAttribute("color");
  const colorAttr = new BufferAttribute(colors, 3);
  colorAttr.needsUpdate = true;
  surface.geometry.setAttribute("color", colorAttr);
  const material = surface.material;
  if (!Array.isArray(material) && material && "vertexColors" in material) {
    material.vertexColors = true;
    material.needsUpdate = true;
  }
}
