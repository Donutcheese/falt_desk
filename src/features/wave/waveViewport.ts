import type { WindowBin } from "../shared/types";

/** 窗口始终为非空的整数半开区间。 */
export function clampWindow(start: number, end: number, total: number): [number, number] {
  const count = Math.max(1, Math.floor(total));
  const width = Math.min(count, Math.max(1, Math.round(end - start)));
  const left = Math.max(0, Math.min(count - width, Math.round(start)));
  return [left, left + width];
}

/** 极值按真实索引排序；单样点区间不制造重复点。 */
export function indexedPoints(bins: WindowBin[]): { index: number; value: number }[] {
  return bins.flatMap(bin => bin.min_index === bin.max_index
    ? [{ index: bin.min_index, value: bin.min }]
    : [{ index: bin.min_index, value: bin.min }, { index: bin.max_index, value: bin.max }].sort((a, b) => a.index - b.index));
}

type Point = { index: number; value: number };

/** 按可见像素列保留峰值和谷值，只压缩绘图路径。 */
export function pixelEnvelope(bins: WindowBin[], start: number, end: number, columns: number): Point[] {
  const span = end - start;
  if (span <= columns) return indexedPoints(bins);

  const minimum = new Array<Point | undefined>(columns);
  const maximum = new Array<Point | undefined>(columns);
  const add = (index: number, value: number) => {
    const column = Math.floor((index - start) * columns / span);
    const low = minimum[column];
    const high = maximum[column];
    if (!low || value < low.value) minimum[column] = { index, value };
    if (!high || value > high.value) maximum[column] = { index, value };
  };
  for (const bin of bins) {
    add(bin.min_index, bin.min);
    if (bin.max_index !== bin.min_index) add(bin.max_index, bin.max);
  }

  return minimum.flatMap((low, column) => {
    const high = maximum[column];
    if (!low || !high) return [];
    if (low.index === high.index) return [low];
    return low.index < high.index ? [low, high] : [high, low];
  });
}
