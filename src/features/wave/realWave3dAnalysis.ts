/**
 * 真实样点三维频谱（STFT）与多尺度小波（db4）纯数值计算模块。
 *
 * 严格基于后端返回的真实波形窗口样点计算，不合成、不插造假行波。
 * 零 DOM / React / Three 依赖，可直接由 node:test 单元测试验证。
 */
import type { WindowPlot } from "../shared/types";
import { DB4_LOW_PASS, db4HighPass, dwtStep } from "./waveSignals.ts";

export type RealSeries = {
  values: Float64Array;
  startSample: number;
  endSample: number;
  effectiveRateHz: number | null;
  exact: boolean;
};

export type StftSurfaceResult = {
  timeSteps: number;
  freqBins: number;
  /** 长度为 freqBins * timeSteps，按 [f * timeSteps + t] 排列，归一化到 [0, 1]。 */
  grid: Float32Array;
  maxFreqKhz: number;
  peakFreqKhz: number;
  peakTimeRatio: number;
  peakDb: number;
  sampleCount: number;
};

export type MultiScaleWaveletResult = {
  points: number;
  raw: Float32Array;
  d1: Float32Array;
  d2: Float32Array;
  d3: Float32Array;
  peakRaw: number;
  peakD1: number;
  peakD2: number;
  peakD3: number;
  /** 长度为 freqBands * timeSteps 的多尺度能量面，归一化到 [0, 1]。 */
  surfaceGrid: Float32Array;
  timeSteps: number;
  scaleBands: number;
};

/**
 * 从真实 WindowPlot 提取均匀一维实数序列。
 * - 若为逐点数据（每 bin 仅含 1 点）且长度 <= maxSamples，原样保留；
 * - 若超长或为包络数据，按等步长分桶取绝对幅值最大极值点（保留高频脉冲尖峰），同时换算等效采样率。
 */
export function extractRealSeries(plot: WindowPlot, maxSamples = 4096): RealSeries {
  const bins = plot.bins;
  const startSample = plot.start_sample;
  const endSample = plot.end_sample_exclusive;
  if (!bins.length) {
    return {
      values: new Float64Array(0),
      startSample,
      endSample,
      effectiveRateHz: plot.sample_rate_hz,
      exact: true,
    };
  }
  const exact = bins.every((bin) => bin.end_index_exclusive - bin.start_index === 1);
  if (exact && bins.length <= maxSamples) {
    const values = new Float64Array(bins.length);
    for (let i = 0; i < bins.length; i += 1) {
      values[i] = bins[i].min;
    }
    return {
      values,
      startSample,
      endSample,
      effectiveRateHz: plot.sample_rate_hz,
      exact: true,
    };
  }

  // 对包络或超长窗口做保峰均匀映射（不造假点，只从真实 bin 极值抽取）
  const outLen = Math.min(maxSamples, Math.max(64, bins.length));
  const values = new Float64Array(outLen);
  const ratio = bins.length / outLen;
  for (let i = 0; i < outLen; i += 1) {
    const left = Math.floor(i * ratio);
    const right = Math.min(bins.length, Math.max(left + 1, Math.floor((i + 1) * ratio)));
    let chosen = 0;
    let maxAbs = -1;
    for (let j = left; j < right; j += 1) {
      const b = bins[j];
      if (Math.abs(b.max) >= maxAbs) {
        maxAbs = Math.abs(b.max);
        chosen = b.max;
      }
      if (Math.abs(b.min) > maxAbs) {
        maxAbs = Math.abs(b.min);
        chosen = b.min;
      }
    }
    values[i] = chosen;
  }
  const totalSpan = Math.max(1, endSample - startSample);
  const effectiveRateHz =
    plot.sample_rate_hz && plot.sample_rate_hz > 0
      ? plot.sample_rate_hz * (outLen / totalSpan)
      : null;

  return {
    values,
    startSample,
    endSample,
    effectiveRateHz,
    exact: false,
  };
}

/** 原地基-2 Cooley-Tukey 复数 FFT（length 须为 2 的幂）。 */
export function fftRadix2(re: Float64Array, im: Float64Array): void {
  const n = re.length;
  if (n <= 1) return;
  // 位反转置换
  for (let i = 1, j = 0; i < n; i += 1) {
    let bit = n >> 1;
    while (j & bit) {
      j ^= bit;
      bit >>= 1;
    }
    j ^= bit;
    if (i < j) {
      const tr = re[i];
      re[i] = re[j];
      re[j] = tr;
      const ti = im[i];
      im[i] = im[j];
      im[j] = ti;
    }
  }
  for (let len = 2; len <= n; len <<= 1) {
    const half = len >> 1;
    const angle = (-2 * Math.PI) / len;
    const wStepRe = Math.cos(angle);
    const wStepIm = Math.sin(angle);
    for (let start = 0; start < n; start += len) {
      let wRe = 1;
      let wIm = 0;
      for (let k = 0; k < half; k += 1) {
        const uRe = re[start + k];
        const uIm = im[start + k];
        const vRe = re[start + k + half] * wRe - im[start + k + half] * wIm;
        const vIm = re[start + k + half] * wIm + im[start + k + half] * wRe;
        re[start + k] = uRe + vRe;
        im[start + k] = uIm + vIm;
        re[start + k + half] = uRe - vRe;
        im[start + k + half] = uIm - vIm;
        const nextRe = wRe * wStepRe - wIm * wStepIm;
        wIm = wRe * wStepIm + wIm * wStepRe;
        wRe = nextRe;
      }
    }
  }
}

/**
 * 基于真实样点计算短时傅里叶变换（STFT）三维时频能量面。
 * 采用去直流 + Hann 窗 + 基-2 FFT，对数幅值归一化到 [0, 1]。
 */
export function computeStftSpectrogram(
  samples: ArrayLike<number>,
  sampleRateHz: number | null,
  timeSteps = 64,
  freqBins = 32,
): StftSurfaceResult {
  const n = samples.length;
  const grid = new Float32Array(timeSteps * freqBins);
  const nyquistKhz = sampleRateHz && sampleRateHz > 0 ? sampleRateHz / 2000 : 0.5;
  if (n < 8) {
    return {
      timeSteps,
      freqBins,
      grid,
      maxFreqKhz: nyquistKhz,
      peakFreqKhz: 0,
      peakTimeRatio: 0,
      peakDb: -80,
      sampleCount: n,
    };
  }

  // 选择适配当前样点长度的 2 的幂 FFT 窗长（64 ~ 256）
  let fftSize = 64;
  if (n >= 512) fftSize = 256;
  else if (n >= 192) fftSize = 128;
  while (fftSize > n && fftSize > 16) fftSize >>= 1;

  const halfFft = fftSize >> 1;
  const hann = new Float64Array(fftSize);
  for (let i = 0; i < fftSize; i += 1) {
    hann[i] = 0.5 * (1 - Math.cos((2 * Math.PI * i) / Math.max(1, fftSize - 1)));
  }

  // 计算全局直流分量
  let mean = 0;
  for (let i = 0; i < n; i += 1) mean += samples[i];
  mean /= n;

  const re = new Float64Array(fftSize);
  const im = new Float64Array(fftSize);
  const rawDb = new Float32Array(timeSteps * freqBins);
  let maxMag = 1e-9;
  let peakBin = 0;
  let peakTime = 0;

  const maxOffset = Math.max(0, n - fftSize);
  for (let t = 0; t < timeSteps; t += 1) {
    const start = timeSteps <= 1 ? 0 : Math.round((t / (timeSteps - 1)) * maxOffset);
    for (let i = 0; i < fftSize; i += 1) {
      const v = start + i < n ? samples[start + i] - mean : 0;
      re[i] = v * hann[i];
      im[i] = 0;
    }
    fftRadix2(re, im);

    for (let f = 0; f < freqBins; f += 1) {
      // 跳过 DC(0)，把 1..halfFft 映射到 freqBins
      const kStart = Math.max(1, Math.floor(1 + (f / freqBins) * (halfFft - 1)));
      const kEnd = Math.max(kStart + 1, Math.floor(1 + ((f + 1) / freqBins) * (halfFft - 1)));
      let binPeak = 0;
      for (let k = kStart; k < Math.min(halfFft, kEnd); k += 1) {
        const mag = Math.hypot(re[k], im[k]) / fftSize;
        if (mag > binPeak) binPeak = mag;
      }
      rawDb[f * timeSteps + t] = binPeak;
      if (binPeak > maxMag) {
        maxMag = binPeak;
        peakBin = f;
        peakTime = t;
      }
    }
  }

  // 动态范围 48 dB 对数压缩，兼顾主峰锐度与低幅谐波可读性
  const minDb = -48;
  for (let i = 0; i < rawDb.length; i += 1) {
    const rel = rawDb[i] / maxMag;
    const db = rel > 1e-6 ? 20 * Math.log10(rel) : minDb;
    grid[i] = Math.max(0, Math.min(1, (db - minDb) / -minDb));
  }

  const peakFreqKhz = ((peakBin + 0.5) / freqBins) * nyquistKhz;
  const peakTimeRatio = timeSteps <= 1 ? 0 : peakTime / (timeSteps - 1);
  const peakDb = maxMag > 1e-9 ? 20 * Math.log10(maxMag) : -80;

  return {
    timeSteps,
    freqBins,
    grid,
    maxFreqKhz: nyquistKhz,
    peakFreqKhz,
    peakTimeRatio,
    peakDb,
    sampleCount: n,
  };
}

/** 将任意长度数组做保峰重采样并归一化到 [-1, 1]，返回峰值幅度。 */
function resampleSigned(values: ArrayLike<number>, target: number): { series: Float32Array; peak: number } {
  const out = new Float32Array(target);
  const n = values.length;
  if (n === 0 || target <= 0) return { series: out, peak: 0 };

  let peak = 0;
  for (let i = 0; i < n; i += 1) {
    const abs = Math.abs(values[i]);
    if (Number.isFinite(abs) && abs > peak) peak = abs;
  }
  const denom = peak > 1e-9 ? peak : 1;

  for (let i = 0; i < target; i += 1) {
    const left = Math.floor((i * n) / target);
    const right = Math.min(n, Math.max(left + 1, Math.floor(((i + 1) * n) / target)));
    let best = 0;
    let bestAbs = -1;
    for (let j = left; j < right; j += 1) {
      const v = values[j];
      if (!Number.isFinite(v)) continue;
      if (Math.abs(v) > bestAbs) {
        bestAbs = Math.abs(v);
        best = v;
      }
    }
    out[i] = best / denom;
  }
  return { series: out, peak };
}

/**
 * 基于真实样点执行 3 层 db4 离散小波分解（与 MATLAB db4 一致），
 * 输出原始归一化序列、d1/d2/d3 多尺度细节立体带及连续尺度小波能量面。
 */
export function computeMultiScaleWavelet(
  samples: ArrayLike<number>,
  targetPoints = 180,
  timeSteps = 64,
  scaleBands = 24,
): MultiScaleWaveletResult {
  const n = samples.length;
  if (n < 4) {
    return {
      points: targetPoints,
      raw: new Float32Array(targetPoints),
      d1: new Float32Array(targetPoints),
      d2: new Float32Array(targetPoints),
      d3: new Float32Array(targetPoints),
      peakRaw: 0,
      peakD1: 0,
      peakD2: 0,
      peakD3: 0,
      surfaceGrid: new Float32Array(timeSteps * scaleBands),
      timeSteps,
      scaleBands,
    };
  }

  // 去直流
  let mean = 0;
  for (let i = 0; i < n; i += 1) mean += samples[i];
  mean /= n;
  const centered = new Float64Array(n);
  for (let i = 0; i < n; i += 1) centered[i] = samples[i] - mean;

  const high = db4HighPass();
  const s1 = dwtStep(centered, DB4_LOW_PASS, high);
  const s2 = s1.approx.length >= 2 ? dwtStep(s1.approx, DB4_LOW_PASS, high) : { approx: s1.approx, detail: s1.detail };
  const s3 = s2.approx.length >= 2 ? dwtStep(s2.approx, DB4_LOW_PASS, high) : { approx: s2.approx, detail: s2.detail };
  const s4 = s3.approx.length >= 2 ? dwtStep(s3.approx, DB4_LOW_PASS, high) : { approx: s3.approx, detail: s3.detail };

  const rawR = resampleSigned(centered, targetPoints);
  const d1R = resampleSigned(s1.detail, targetPoints);
  const d2R = resampleSigned(s2.detail, targetPoints);
  const d3R = resampleSigned(s3.detail, targetPoints);

  // 将 4 层真实小波细节（d1 高频 -> d4 低频）及近似包络构建连续尺度能量面
  const levels = [s1.detail, s2.detail, s3.detail, s4.detail, s4.approx];
  const levelEnvelopes = levels.map((arr) => {
    const env = new Float32Array(timeSteps);
    if (!arr.length) return env;
    let maxAbs = 1e-9;
    for (let i = 0; i < arr.length; i += 1) {
      const a = Math.abs(arr[i]);
      if (a > maxAbs) maxAbs = a;
    }
    for (let t = 0; t < timeSteps; t += 1) {
      const left = Math.floor((t * arr.length) / timeSteps);
      const right = Math.min(arr.length, Math.max(left + 1, Math.floor(((t + 1) * arr.length) / timeSteps)));
      let peak = 0;
      for (let j = left; j < right; j += 1) {
        const a = Math.abs(arr[j]);
        if (a > peak) peak = a;
      }
      env[t] = peak / maxAbs;
    }
    return env;
  });

  const surfaceGrid = new Float32Array(timeSteps * scaleBands);
  for (let b = 0; b < scaleBands; b += 1) {
    // b=0 对应最低频尺度(s4.approx)，b=scaleBands-1 对应最高频细节(d1)
    const pos = ((scaleBands - 1 - b) / Math.max(1, scaleBands - 1)) * (levels.length - 1);
    const lowIdx = Math.floor(pos);
    const highIdx = Math.min(levels.length - 1, lowIdx + 1);
    const frac = pos - lowIdx;
    const envLow = levelEnvelopes[lowIdx];
    const envHigh = levelEnvelopes[highIdx];
    for (let t = 0; t < timeSteps; t += 1) {
      const energy = envLow[t] * (1 - frac) + envHigh[t] * frac;
      // 用 sqrt 增强高频细节脉冲在三维表面的视觉辨识度（保持单调）
      surfaceGrid[b * timeSteps + t] = Math.sqrt(Math.max(0, Math.min(1, energy)));
    }
  }

  return {
    points: targetPoints,
    raw: rawR.series,
    d1: d1R.series,
    d2: d2R.series,
    d3: d3R.series,
    peakRaw: rawR.peak,
    peakD1: d1R.peak,
    peakD2: d2R.peak,
    peakD3: d3R.peak,
    surfaceGrid,
    timeSteps,
    scaleBands,
  };
}
