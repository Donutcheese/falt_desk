/**
 * 波形信号处理（纯函数）。
 *
 * 这里只做数值计算：滑窗 RMS、|x|²、db4 小波分解、极值抽稀、三相合成，
 * 不引入 React / DOM / three，因而可以在 node:test 里直接验证，后端不在线也能跑。
 */

/** 相别标识；`.all` 录波固定按 A/B/C 三相入库。 */
export type PhaseId = "A" | "B" | "C";

export const PHASE_IDS: readonly PhaseId[] = ["A", "B", "C"] as const;

/**
 * db4（4 阶消失矩、8 抽头）低通分解系数，系数和为 √2。
 * 与 MATLAB `wavemesh`/`wavedec(x, 2, "db4")` 的分解滤波器一致。
 */
export const DB4_LOW_PASS: readonly number[] = [
  0.2303778133088964,
  0.7148465705529154,
  0.6308807679298587,
  -0.0279837694168599,
  -0.1870348117188811,
  0.0308413818355607,
  0.0328830116668852,
  -0.010597401785069,
];

/** 高通分解系数：`g[n] = (-1)^n · h[N-1-n]`。 */
export function db4HighPass(low: readonly number[] = DB4_LOW_PASS): number[] {
  return low.map((value, index) => (index % 2 === 0 ? 1 : -1) * low[low.length - 1 - index]);
}

function prefixSums(values: ArrayLike<number>): { squares: Float64Array; counts: Int32Array } {
  const n = values.length;
  const squares = new Float64Array(n + 1);
  const counts = new Int32Array(n + 1);
  for (let index = 0; index < n; index += 1) {
    const value = values[index];
    const finite = Number.isFinite(value);
    squares[index + 1] = squares[index] + (finite ? value * value : 0);
    counts[index + 1] = counts[index] + (finite ? 1 : 0);
  }
  return { squares, counts };
}

/**
 * 滑窗 RMS：窗口按样点计，奇数窗口以当前点为中心、偶数窗口向左多取一点；
 * 首尾窗口收缩到可用范围；缺失样点（NaN）不计入均值，整窗无数据时返回 NaN。
 */
export function slidingRms(values: ArrayLike<number>, window: number): number[] {
  const n = values.length;
  const size = Math.max(1, Math.floor(Number.isFinite(window) ? window : 1));
  const before = Math.floor((size - 1) / 2);
  const after = size - 1 - before;
  const { squares, counts } = prefixSums(values);
  const out = new Array<number>(n);
  for (let index = 0; index < n; index += 1) {
    const left = Math.max(0, index - before);
    const right = Math.min(n, index + after + 1);
    const count = counts[right] - counts[left];
    if (count <= 0) {
      out[index] = Number.NaN;
      continue;
    }
    out[index] = Math.sqrt(Math.max(0, (squares[right] - squares[left]) / count));
  }
  return out;
}

/** 逐点 |x|²；缺失样点保持 NaN。 */
export function squaredSeries(values: ArrayLike<number>): number[] {
  const out = new Array<number>(values.length);
  for (let index = 0; index < values.length; index += 1) {
    const value = values[index];
    out[index] = Number.isFinite(value) ? value * value : Number.NaN;
  }
  return out;
}

/** 对称（半采样）延拓取边界外的样点，避免小波分解在首尾出现台阶。 */
function symmetricAt(values: ArrayLike<number>, position: number): number {
  const n = values.length;
  if (n === 0) return 0;
  if (n === 1) return values[0];
  const period = 2 * n;
  const wrapped = ((position % period) + period) % period;
  return wrapped < n ? values[wrapped] : values[period - 1 - wrapped];
}

export type DwtStep = {
  /** 近似系数，长度 `ceil(n / 2)`。 */
  approx: number[];
  /** 细节系数，长度与近似系数一致。 */
  detail: number[];
};

/** 单层 db 小波分解：分解滤波器作用后二抽取，结果长度 `ceil(n / 2)`。 */
export function dwtStep(values: ArrayLike<number>, low: readonly number[], high: readonly number[]): DwtStep {
  const n = values.length;
  if (n === 0) return { approx: [], detail: [] };
  const taps = low.length;
  const half = Math.floor(taps / 2);
  const outLength = Math.max(1, Math.ceil(n / 2));
  const approx = new Array<number>(outLength);
  const detail = new Array<number>(outLength);
  for (let index = 0; index < outLength; index += 1) {
    let sumApprox = 0;
    let sumDetail = 0;
    for (let tap = 0; tap < taps; tap += 1) {
      const sample = symmetricAt(values, 2 * index + tap - half + 1);
      sumApprox += low[tap] * sample;
      sumDetail += high[tap] * sample;
    }
    approx[index] = sumApprox;
    detail[index] = sumDetail;
  }
  return { approx, detail };
}

export type WaveletDecomposition = {
  /** 最深层近似系数。 */
  approx: number[];
  /** 各层细节系数，第 1 层在前。 */
  details: number[][];
};

/** db4 多层分解（一到两层）；样点太少时提前停止，不会为了凑层数补零。 */
export function db4Decompose(values: ArrayLike<number>, level: 1 | 2): WaveletDecomposition {
  const high = db4HighPass();
  let current: number[] = Array.from({ length: values.length }, (_, index) => values[index]);
  const details: number[][] = [];
  for (let depth = 0; depth < level; depth += 1) {
    if (current.length < 2) break;
    const step = dwtStep(current, DB4_LOW_PASS, high);
    details.push(step.detail);
    current = step.approx;
  }
  return { approx: current, details };
}

/** 曲线上的一个点；`index` 是原生采样序号，抽稀后仍然可回查。 */
export type SeriesPoint = { index: number; value: number };

/**
 * 极值抽稀：每个桶保留最小与最大两点并按原生序号排序。
 * 相比等间隔抽样，抖动或尖峰不会被跳过（故障波头正是尖峰）。
 * `stride` 是相邻样点的原生序号间隔，能量 / 小波这类派生序列用它换算回原序号。
 */
export function envelopePoints(values: ArrayLike<number>, target: number, stride = 1): SeriesPoint[] {
  const n = values.length;
  const limit = Math.max(1, Math.floor(Number.isFinite(target) ? target : 1));
  const step = Math.max(1, Math.floor(Number.isFinite(stride) ? stride : 1));
  if (n <= limit) {
    const all: SeriesPoint[] = [];
    for (let index = 0; index < n; index += 1) {
      const value = values[index];
      if (Number.isFinite(value)) all.push({ index: index * step, value });
    }
    return all;
  }
  const bucket = Math.ceil(n / limit);
  const out: SeriesPoint[] = [];
  for (let start = 0; start < n; start += bucket) {
    const stop = Math.min(n, start + bucket);
    let minValue = Number.POSITIVE_INFINITY;
    let maxValue = Number.NEGATIVE_INFINITY;
    let minIndex = -1;
    let maxIndex = -1;
    for (let index = start; index < stop; index += 1) {
      const value = values[index];
      if (!Number.isFinite(value)) continue;
      if (value < minValue) {
        minValue = value;
        minIndex = index;
      }
      if (value > maxValue) {
        maxValue = value;
        maxIndex = index;
      }
    }
    if (minIndex < 0 || maxIndex < 0) continue;
    if (minIndex === maxIndex) {
      out.push({ index: minIndex * step, value: minValue });
      continue;
    }
    if (minIndex < maxIndex) {
      out.push({ index: minIndex * step, value: minValue }, { index: maxIndex * step, value: maxValue });
    } else {
      out.push({ index: maxIndex * step, value: maxValue }, { index: minIndex * step, value: minValue });
    }
  }
  return out;
}

/**
 * `.all` 入库样点是 A/B/C 交错（a0 b0 c0 a1 b1 c1 …），按通道数拆回每相。
 * 单通道只产出 A；多于三通道时只取前三相（界面按三相呈现）。
 */
export function deinterleavePhases(
  samples: ArrayLike<number>,
  channelCount: number,
): Partial<Record<PhaseId, number[]>> {
  const count = Math.floor(channelCount);
  if (count <= 0) return {};
  const total = Math.floor(samples.length / count);
  if (count === 1) {
    const phase = new Array<number>(total);
    for (let index = 0; index < total; index += 1) phase[index] = samples[index];
    return { A: phase };
  }
  const out: Partial<Record<PhaseId, number[]>> = {};
  for (let channel = 0; channel < Math.min(3, count); channel += 1) {
    const phase = new Array<number>(total);
    for (let index = 0; index < total; index += 1) phase[index] = samples[index * count + channel];
    out[PHASE_IDS[channel]] = phase;
  }
  return out;
}

export type DemoWaveOptions = {
  /** 每相样点数，限制在 [600, 60000]。 */
  points?: number;
  sampleRateHz?: number;
  /** 故障发生的原生样点序号；默认落在 62% 处。 */
  faultIndex?: number;
};

export type DemoWave = {
  phases: Record<PhaseId, number[]>;
  sampleRateHz: number;
  /** 故障起始样点序号，用于在波形上标故障时刻。 */
  faultIndex: number;
};

function seededRandom(seed: number): () => number {
  let state = seed >>> 0;
  return () => {
    state = (state * 1664525 + 1013904223) >>> 0;
    return state / 4294967296;
  };
}

/**
 * 合成三相演示波形：50 Hz 基波 + 三次谐波 + 确定性噪声，
 * 故障时刻叠加衰减直流与 2.5 kHz 高频分量（行波形态），用于无后端时截图验收。
 * 全程无随机源以外的外部状态，同样入参永远得到同样的样点。
 */
export function synthesizeDemoWave(options: DemoWaveOptions = {}): DemoWave {
  const points = Math.min(60000, Math.max(600, Math.round(options.points ?? 12000)));
  const sampleRateHz = Math.min(10_000_000, Math.max(1, Math.round(options.sampleRateHz ?? 1_000_000)));
  const faultIndex = Math.min(points - 1, Math.max(1, Math.round(options.faultIndex ?? points * 0.62)));
  const random = seededRandom(20261112);
  const phases: Record<PhaseId, number[]> = { A: [], B: [], C: [] };
  const omega = (2 * Math.PI * 50) / sampleRateHz;
  const third = 3 * omega;
  for (let sample = 0; sample < points; sample += 1) {
    const noise = (random() - 0.5) * 24;
    const fault = sample >= faultIndex ? 950 * Math.exp(-(sample - faultIndex) / 90) : 0;
    const surge = sample >= faultIndex ? 260 * Math.exp(-(sample - faultIndex) / 400) : 0;
    PHASE_IDS.forEach((phase, channel) => {
      const offset = (channel * 2 * Math.PI) / 3;
      phases[phase].push(
        1200 * Math.sin(omega * sample - offset)
          + 90 * Math.sin(third * sample - offset + 0.4)
          + noise
          + fault * Math.cos(offset) * 1.2
          + surge * (channel === 0 ? 1 : 0.6),
      );
    });
  }
  return { phases, sampleRateHz, faultIndex };
}

/** 便于图例与读数使用的相别文案。 */
export const PHASE_TEXT: Record<PhaseId, string> = { A: "A 相", B: "B 相", C: "C 相" };
