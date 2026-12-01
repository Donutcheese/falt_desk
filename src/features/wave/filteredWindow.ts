import type { WindowPlot } from "../shared/types.ts";

/** 接口返回全录波数组，窗口保持全录波样点坐标和全部峰值。 */
export function filteredWindow(samples: number[], rate: number | null, start: number, end: number): WindowPlot {
  const left = Math.max(0, Math.min(samples.length - 1, Math.floor(start)));
  const right = Math.max(left + 1, Math.min(samples.length, Math.ceil(end)));
  return { start_sample: left, end_sample_exclusive: right, sample_rate_hz: rate, unit: "滤波值", mode: "exact", bins: samples.slice(left, right).map((value, offset) => ({ start_index: left + offset, end_index_exclusive: left + offset + 1, min: value, max: value, min_index: left + offset, max_index: left + offset })) };
}
