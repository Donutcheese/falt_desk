/**
 * 波形 x 轴窗口变换（纯函数）。
 *
 * 窗口一律是「原生采样序号的整数半开区间」`[start, end)`，与
 * `waveViewport.clampWindow` 的约定一致；三个视图（原版 / 能量 / 小波）共用同一窗口，
 * 所以缩放只处理序号，不关心曲线是哪种派生序列。
 */
import { clampWindow } from "./waveViewport.ts";

export type IndexWindow = readonly [number, number];

/** 最小窗口宽度：再放大就只剩十几个样点，曲线失去意义。 */
export const MIN_WINDOW_POINTS = 16;

/** 单次滚轮缩放的比例。 */
export const WHEEL_ZOOM_STEP = 1.2;

/** 整段录波窗口。 */
export function fullWindow(total: number): [number, number] {
  return clampWindow(0, Math.max(1, Math.round(total)), Math.max(1, Math.round(total)));
}

/**
 * 把任意窗口夹到 [0, total) 内，并保证宽度 ≥ `MIN_WINDOW_POINTS`（总点数更少时取全段）。
 * 宽度先夹取、再夹位置，这样平移/缩放时窗口宽度保持不变，不会被边界「压扁」。
 */
export function clampViewWindow(start: number, end: number, total: number): [number, number] {
  const count = Math.max(1, Math.round(total));
  const minWidth = Math.min(count, MIN_WINDOW_POINTS);
  const rawWidth = Math.round(Number.isFinite(end) ? end - start : count);
  const width = Math.max(minWidth, Math.min(count, Number.isFinite(rawWidth) ? rawWidth : count));
  const left = Math.max(0, Math.min(count - width, Math.round(Number.isFinite(start) ? start : 0)));
  return clampWindow(left, left + width, count);
}

/** 比例位置（0…1）换算成窗口内的序号。 */
export function ratioToIndex(window: IndexWindow, ratio: number, total: number): number {
  const [start, end] = window;
  const clamped = Math.max(0, Math.min(1, Number.isFinite(ratio) ? ratio : 0));
  return Math.max(0, Math.min(Math.max(1, Math.round(total)) - 1, Math.round(start + (end - start) * clamped)));
}

/** 序号换算成窗口内的比例位置（0…1）。 */
export function indexToRatio(window: IndexWindow, index: number): number {
  const [start, end] = window;
  if (end <= start) return 0;
  return Math.max(0, Math.min(1, (index - start) / (end - start)));
}

/**
 * 以 `anchorRatio` 为定点缩放：`factor < 1` 放大（窗口变窄），`> 1` 缩小。
 * 定点保持在光标下的样点不动，这是滚轮缩放的预期手感。
 */
export function zoomViewWindow(
  window: IndexWindow,
  factor: number,
  anchorRatio: number,
  total: number,
): [number, number] {
  const [start, end] = window;
  const count = Math.max(1, Math.round(total));
  const width = end - start;
  const step = Number.isFinite(factor) ? factor : 1;
  const nextWidth = Math.max(Math.min(count, MIN_WINDOW_POINTS), Math.round(width * step));
  const anchor = ratioToIndex(window, anchorRatio, count);
  const keep = (anchor - start) / Math.max(1, width);
  const nextStart = anchor - nextWidth * keep;
  return clampViewWindow(nextStart, nextStart + nextWidth, count);
}

/** 平移：`deltaRatio` 为窗口宽度的比例（正数向右）。 */
export function panViewWindow(window: IndexWindow, deltaRatio: number, total: number): [number, number] {
  const [start, end] = window;
  const width = end - start;
  const delta = Number.isFinite(deltaRatio) ? deltaRatio * width : 0;
  const nextStart = start + delta;
  return clampViewWindow(nextStart, nextStart + width, total);
}

/** 框选缩放：两个比例位置换算成新的窗口；框太小（< 4 个样点）时视为误触，保持原窗口。 */
export function boxViewWindow(
  window: IndexWindow,
  ratioA: number,
  ratioB: number,
  total: number,
): [number, number] {
  const count = Math.max(1, Math.round(total));
  const a = ratioToIndex(window, ratioA, count);
  const b = ratioToIndex(window, ratioB, count);
  const start = Math.min(a, b);
  const end = Math.max(a, b) + 1;
  if (end - start < 4) return clampViewWindow(window[0], window[1], count);
  return clampViewWindow(start, end, count);
}

/** 滚轮增量换算缩放因子：向下滚（deltaY > 0）缩小，向上滚放大。 */
export function wheelZoomFactor(deltaY: number): number {
  if (!Number.isFinite(deltaY) || deltaY === 0) return 1;
  return deltaY > 0 ? WHEEL_ZOOM_STEP : 1 / WHEEL_ZOOM_STEP;
}

/** 窗口覆盖的时长（毫秒）；采样率未知时返回 null，不造时间轴。 */
export function windowDurationMs(window: IndexWindow, sampleRateHz: number | null | undefined): number | null {
  if (sampleRateHz == null || !Number.isFinite(sampleRateHz) || sampleRateHz <= 0) return null;
  return ((window[1] - window[0]) / sampleRateHz) * 1000;
}

/** 时长文案：小于 1 ms 用微秒，避免出现 0.000 ms。 */
export function formatDurationMs(ms: number | null): string {
  if (ms === null || !Number.isFinite(ms)) return "采样率未知";
  if (ms < 1) return `${(ms * 1000).toFixed(1)} µs`;
  if (ms >= 1000) return `${(ms / 1000).toFixed(2)} s`;
  return `${ms.toFixed(2)} ms`;
}
