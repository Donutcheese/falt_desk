import type { WindowPlot } from "../shared/types";
export const MAX_EXACT_POINTS = 262144;
/** 窗口跨度不超过该阈值时自动拉取逐点真实样点；更宽窗口单次拉取峰谷包络避免首屏多块阻塞。 */
export const FAST_EXACT_THRESHOLD = 8192;
const BLOCK_SIZE = 8192;
const LITE_BIN_LIMIT = 1024;
const ADAPTIVE_ENVELOPE_BINS = 2048;

/**
 * 自适应窗口加载：
 * - 宽窗口（> FAST_EXACT_THRESHOLD）发单次峰谷包络请求（最多 2048 桶），毫秒级首屏渲染；
 * - 缩小到阈值内自动走 exactWindow 分块逐点缓存，悬停即可精确读取单点原始码值。
 */
export async function adaptiveWindow(
  start: number,
  end: number,
  request: (left: number, right: number, bins: number) => Promise<WindowPlot>,
  signal: AbortSignal,
  cache?: Map<string, WindowPlot>,
  total = end,
): Promise<WindowPlot> {
  if (end - start <= FAST_EXACT_THRESHOLD) {
    return exactWindow(
      start,
      end,
      (left, right) => request(left, right, BLOCK_SIZE),
      signal,
      cache,
      total,
    );
  }
  signal.throwIfAborted();
  const data = await request(start, end, ADAPTIVE_ENVELOPE_BINS);
  signal.throwIfAborted();
  if (data.start_sample !== start || data.end_sample_exclusive !== end || !data.bins.length) {
    throw new Error("接口返回的波形窗口不完整");
  }
  return data;
}

/** 凝思宽窗口请求峰谷包络，窗口缩小至显示预算内即返回逐点数据。 */
export async function liteWindow(
  start: number, end: number,
  request: (left: number, right: number, bins: number) => Promise<WindowPlot>,
  signal: AbortSignal,
): Promise<WindowPlot> {
  signal.throwIfAborted();
  const budget = Math.min(end - start, LITE_BIN_LIMIT);
  const data = await request(start, end, budget);
  signal.throwIfAborted();
  if (data.start_sample !== start || data.end_sample_exclusive !== end || !data.bins.length || data.bins.length > budget ||
      (end - start <= LITE_BIN_LIMIT && data.bins.length !== end - start)) {
    throw new Error("接口返回的波形窗口不完整");
  }
  return data;
}
export function cachedSample(index: number, total: number, cache: Map<string, WindowPlot>): number | undefined {
  if (!Number.isSafeInteger(index) || index < 0 || index >= total) return undefined;
  const left = Math.floor(index / BLOCK_SIZE) * BLOCK_SIZE;
  const point = cache.get(`${left}:${Math.min(total, left + BLOCK_SIZE)}`)?.bins[index - left];
  return point?.start_index === index && point.end_index_exclusive === index + 1 ? point.min : undefined;
}

function assemble(chunks: WindowPlot[], start: number, end: number): WindowPlot {
  return { ...chunks[0], start_sample: start, end_sample_exclusive: end, mode: "samples", bins: chunks.flatMap(chunk => chunk.bins.slice(Math.max(0, start - chunk.start_sample), Math.min(chunk.bins.length, end - chunk.start_sample))) };
}

/** 固定全局块坐标：同一波形的任意子窗口都可复用已有数据。 */
export function cachedExactWindow(start: number, end: number, total: number, cache: Map<string, WindowPlot>): WindowPlot | null {
  if (![start, end, total].every(Number.isSafeInteger) || start < 0 || end > total || end <= start || end - start > MAX_EXACT_POINTS) return null;
  const chunks: WindowPlot[] = [];
  for (let left = Math.floor(start / BLOCK_SIZE) * BLOCK_SIZE; left < end; left += BLOCK_SIZE) {
    const key = `${left}:${Math.min(total, left + BLOCK_SIZE)}`;
    const block = cache.get(key);
    if (!block) return null;
    cache.delete(key); cache.set(key, block);
    chunks.push(block);
  }
  return assemble(chunks, start, end);
}

/** 使用既有窗口接口分块取逐点数据；最多两路请求，不把包络伪装成真实样点。 */
export async function exactWindow(
  start: number, end: number,
  request: (left: number, right: number) => Promise<WindowPlot>,
  signal: AbortSignal,
  cache?: Map<string, WindowPlot>,
  total = end,
): Promise<WindowPlot> {
  if (!Number.isSafeInteger(start) || !Number.isSafeInteger(end) || start < 0 || end <= start) throw new Error("样点窗口必须为有效的整数区间");
  if (end - start > MAX_EXACT_POINTS) throw new Error(`单个精密窗口最多 ${MAX_EXACT_POINTS} 点，请缩小窗口后查看`);
  if (!Number.isSafeInteger(total) || total < end) throw new Error("窗口超出录波范围");
  const first = Math.floor(start / BLOCK_SIZE) * BLOCK_SIZE;
  const count = Math.ceil((end - first) / BLOCK_SIZE);
  const chunks: WindowPlot[] = new Array(count);
  let next = 0;
  async function worker() {
    while (next < count) {
      signal.throwIfAborted();
      const slot = next++;
      const left = first + slot * BLOCK_SIZE, right = Math.min(total, left + BLOCK_SIZE);
      const key = `${left}:${right}`;
      const result = cache?.get(key) ?? await request(left, right);
      signal.throwIfAborted();
      if (result.bins.length !== right - left || result.bins.some((bin, i) => bin.start_index !== left + i || bin.end_index_exclusive !== left + i + 1 || bin.min_index !== left + i || bin.max_index !== left + i || bin.min !== bin.max || !Number.isFinite(bin.min))) {
        throw new Error("接口未返回完整逐点数据，不能作为精密波形显示");
      }
      chunks[slot] = result;
      if (cache) { cache.delete(key); cache.set(key, result); while (cache.size > 32) cache.delete(cache.keys().next().value!); }
    }
  }
  await Promise.all(Array.from({ length: Math.min(2, count) }, worker));
  signal.throwIfAborted();
  return assemble(chunks, start, end);
}
