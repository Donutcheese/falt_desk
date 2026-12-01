// 需求①（工业级稳定性）：把指标采样画成趋势线。
//
// 这里只做几何计算，不碰 React / DOM，方便单测：
// - 同一张图里的多条线共用一个 y 轴（同一量纲才能比）；
// - 读不到的采样（null）**断线**，不补 0、不插值；
// - 时间为空/顺序错乱的样本由调用方先用 parseMetricHistory 过滤，这里只按数组顺序画。

import { formatSampleTime, type MetricSample } from "./metricHistory.ts";

export interface TrendPick {
  key: string;
  label: string;
  unit: string;
  pick: (sample: MetricSample) => number | null;
}

export interface TrendLine {
  key: string;
  label: string;
  unit: string;
  /** SVG path 的 d 属性；null 表示这个窗口内没有可画的点。 */
  path: string | null;
  min: number;
  max: number;
  last: number | null;
  /** 断成几段（null 采样会被切开），用于在界面上说明"中间有缺口"。 */
  segments: number;
}

export interface TrendChart {
  width: number;
  height: number;
  padX: number;
  padY: number;
  lines: TrendLine[];
  /** y 轴上限（同一张图共用）；没有可画点时是 0。 */
  max: number;
  /** x 轴刻度：首、中、尾（去重）。anchor 决定文字往哪边排，避免首尾刻度出框。 */
  ticks: { x: number; label: string; anchor: "start" | "middle" | "end" }[];
  samples: number;
}

export interface TrendGeometry {
  width?: number;
  height?: number;
  padX?: number;
  padY?: number;
}

export const TREND_DEFAULT_WIDTH = 720;
export const TREND_DEFAULT_HEIGHT = 140;
const DEFAULT_PAD_X = 8;
const DEFAULT_PAD_Y = 12;

function round(value: number): number {
  return Math.round(value * 10) / 10;
}

/** 同一张图里多条线，共用一个 y 轴；null 断开成多段。 */
export function buildTrend(samples: MetricSample[], picks: TrendPick[], geometry: TrendGeometry = {}): TrendChart {
  const width = geometry.width ?? TREND_DEFAULT_WIDTH;
  const height = geometry.height ?? TREND_DEFAULT_HEIGHT;
  const padX = geometry.padX ?? DEFAULT_PAD_X;
  const padY = geometry.padY ?? DEFAULT_PAD_Y;

  const innerWidth = Math.max(1, width - padX * 2);
  const innerHeight = Math.max(1, height - padY * 2);
  const count = samples.length;

  const xAt = (index: number): number => {
    if (count <= 1) return padX;
    return round(padX + (index / (count - 1)) * innerWidth);
  };

  let peak = 0;
  const raw = picks.map((pick) =>
    samples.map((sample) => {
      const value = pick.pick(sample);
      if (value === null || !Number.isFinite(value)) return null;
      if (value > peak) peak = value;
      return value;
    }),
  );
  const max = peak > 0 ? peak : 0;
  const yAt = (value: number): number => {
    if (max <= 0) return round(height - padY);
    return round(height - padY - (value / max) * innerHeight);
  };

  const lines: TrendLine[] = picks.map((pick, pickIndex) => {
    const values = raw[pickIndex];
    const parts: string[] = [];
    let current: string[] = [];
    let segments = 0;
    const seen: number[] = [];
    for (let index = 0; index < values.length; index += 1) {
      const value = values[index];
      if (value === null) {
        if (current.length > 0) {
          parts.push(current.join(" "));
          current = [];
          segments += 1;
        }
        continue;
      }
      seen.push(value);
      const command = current.length === 0 ? "M" : "L";
      current.push(`${command}${xAt(index)},${yAt(value)}`);
    }
    if (current.length > 0) {
      parts.push(current.join(" "));
      segments += 1;
    }
    return {
      key: pick.key,
      label: pick.label,
      unit: pick.unit,
      path: parts.length > 0 ? parts.join(" ") : null,
      min: seen.length > 0 ? Math.min(...seen) : 0,
      max: seen.length > 0 ? Math.max(...seen) : 0,
      last: seen.length > 0 ? seen[seen.length - 1] : null,
      segments,
    };
  });

  const ticks: { x: number; label: string; anchor: "start" | "middle" | "end" }[] = [];
  const tickIndexes = count === 0 ? [] : count === 1 ? [0] : [0, Math.floor((count - 1) / 2), count - 1];
  for (const index of tickIndexes) {
    const sample = samples[index];
    if (!sample) continue;
    const anchor = index === 0 ? "start" : index === count - 1 ? "end" : "middle";
    ticks.push({ x: xAt(index), label: formatSampleTime(sample.sampledAt).slice(11), anchor });
  }

  return { width, height, padX, padY, lines, max, ticks, samples: count };
}

/** 一条线的读数摘要，给图例用；没有点就说"没有数据"，不写 0。 */
export function trendLineSummary(line: TrendLine): string {
  if (line.last === null) return "窗口内没有数据";
  const parts = [`最新 ${line.last}${line.unit}`];
  if (line.min !== line.max) parts.push(`区间 ${line.min}–${line.max}${line.unit}`);
  if (line.segments > 1) parts.push(`断成 ${line.segments} 段`);
  return parts.join(" · ");
}

/** 图区里没有采样时给一句人话，避免空白图看起来像"全是 0"。 */
export function trendEmptyText(samples: number): string {
  if (samples <= 0) return "还没有采样点：采样器每 60 秒落一条，等一条出来再看趋势。";
  if (samples === 1) return "只有 1 条采样：再等一条才能画出趋势。";
  return "";
}
