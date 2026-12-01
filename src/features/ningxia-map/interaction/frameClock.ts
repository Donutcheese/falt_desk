/** 帧间隔按实际毫秒记录，不截断。暂停时不把空档加进运镜时间。 */

export type FrameClock = {
  samples: number[];
  elapsed: number;
};

export function createFrameClock(): FrameClock {
  return { samples: [], elapsed: 0 };
}

export function noteFrame(clock: FrameClock, rawMs: number, running: boolean): void {
  if (!Number.isFinite(rawMs) || rawMs < 0) return;
  clock.samples.push(rawMs);
  if (clock.samples.length > 240) clock.samples.shift();
  if (running) clock.elapsed += rawMs / 1000;
}

export function frameSummary(samples: number[]): { last: number; p50: number; p95: number; max: number } {
  if (!samples.length) return { last: 0, p50: 0, p95: 0, max: 0 };
  const sorted = [...samples].sort((a, b) => a - b);
  const pick = (quantile: number) => sorted[Math.min(sorted.length - 1, Math.floor(quantile * (sorted.length - 1)))] ?? 0;
  return {
    last: samples[samples.length - 1] ?? 0,
    p50: pick(0.5),
    p95: pick(0.95),
    max: sorted[sorted.length - 1] ?? 0,
  };
}
