import type { FaultRecord as ApiFaultRecord, WaveRecord as ApiWaveRecord } from "../shared/types.ts";

export type ThemeMode = "light" | "dark";
export type HorizontalAxisMode = "time" | "samples";
export type SinglePhase = "A" | "B" | "C";
export type LineTerminal = "M端" | "N端";
export type TransientRoiSpanUs = 350 | 800 | 2000 | 60000;

export const FULL_RECORD_SAMPLES = 75000;
export const TRIGGER_OFFSET_US = 20000;

export interface TransientRoiWindow {
  totalSamples: number;
  totalDurationUs: number;
  startIdx: number;
  endIdx: number;
  startUs: number;
  endUs: number;
  peakIdx: number;
  peakUs: number;
  windowSamples: number;
  windowDurationUs: number;
  roiSpanUs: TransientRoiSpanUs;
  anchorOffsetUs: number;
}

export interface WaveformDiffMetrics {
  pearsonR: number;
  rmse: number;
  maxAbsDiff: number;
  peakDiffUs: number;
}

export interface StudioFaultRecord {
  id: string;
  lineId: string | null;
  lineName: string;
  occurredAt: string;
  faultType: string;
  phase: SinglePhase;
  distanceAKm: number | null;
  distanceBKm: number | null;
  totalLengthKm: number;
  confidence: number | null;
  reviewStatus: "已复核" | "待复核" | "需检查";
  rawStatus: string;
  reviewVersion: number;
  reviewNote: string;
  stationA: string;
  stationB: string;
  deviceMId: string;
  deviceNId: string;
  nearestTower: string;
  waveVelocityKmPerMs: number;
  deltaTUs: number;
  arrivalAUs: number;
  arrivalBUs: number;
  anchorOffsetUs: number;
  sampleRateMhz: number;
  linkedWaveformId: string;
  linkedWaveformNId?: string;
  waveIds: string[];
  category: "realtime" | "history" | "alarm";
  severity: "high" | "medium" | "resolved";
  seed: number;
  rawRecord: ApiFaultRecord;
}

export interface StudioWaveformRecord {
  id: string;
  lineId: string | null;
  lineName: string;
  deviceId: string;
  deviceName: string;
  stationName: string;
  phase: SinglePhase;
  terminal: LineTerminal;
  signalType: string;
  samplePoints: number;
  sampleRateLabel: string;
  sampleRateMhz: number;
  sampleRateHz: number;
  channelMode: string;
  integrity: "完整" | "缺包预警" | "待组包";
  rawIntegrity: string;
  recordedAt: string;
  clockText: string | null;
  gpsValid: boolean;
  peakCurrentKa: number | null;
  snrDb: number | null;
  firstWaveUs: number;
  reflectionWaveUs: number;
  anchorOffsetUs: number;
  faultSampleIndex: number | null;
  reflectionSampleIndex: number | null;
  pairedWaveformId?: string;
  linkedFaultId?: string;
  seed: number;
  rawWave: ApiWaveRecord;
}

export interface WaveformCompareContext {
  faultA: StudioFaultRecord;
  faultB: StudioFaultRecord;
  waveformA: StudioWaveformRecord;
  waveformB: StudioWaveformRecord;
}

export function usToSamplePoint(us: number, sampleRateMhz = 1.25): number {
  return Math.round(us * Math.max(0.05, sampleRateMhz));
}

export function samplePointToUs(pts: number, sampleRateMhz = 1.25): number {
  return pts / Math.max(0.05, sampleRateMhz);
}

/**
 * 仓库权威双端行波测距公式（对齐 MATLAB temp2 / Python double_end_by_times / Rust algorithms::double_end_by_times）：
 * d_A = (L + v * (t_B - t_A)) / 2，d_B = L - d_A
 * 注意：严格保持 (t_B - t_A) 符号方向，返回真实值与越界标记，不在生产保存路径静默钳位。
 */
export function doubleEndDistanceKm(
  lengthKm: number,
  velocityKmPerMs: number,
  tAMs: number,
  tBMs: number,
): {
  rawAKm: number;
  rawBKm: number;
  clampedAKm: number;
  clampedBKm: number;
  outOfRange: boolean;
} {
  const safeL = Math.max(0.001, lengthKm);
  const rawAKm = (safeL + velocityKmPerMs * (tBMs - tAMs)) / 2;
  const rawBKm = safeL - rawAKm;
  const outOfRange = !Number.isFinite(rawAKm) || rawAKm < -1e-9 || rawAKm > safeL + 1e-9;
  const clampedAKm = Math.max(0, Math.min(safeL, Number.isFinite(rawAKm) ? rawAKm : 0));
  const clampedBKm = Math.max(0, safeL - clampedAKm);
  return { rawAKm, rawBKm, clampedAKm, clampedBKm, outOfRange };
}

/**
 * 仓库权威单端行波反射测距公式（保留故障点反射 direct 与对端母线反射 remote 两个候选）：
 * d_direct = v * |t2 - t1| / 2，d_remote = L - d_direct
 */
export function singleEndDistanceKm(
  lengthKm: number,
  velocityKmPerMs: number,
  t1Ms: number,
  t2Ms: number,
): {
  directKm: number;
  remoteKm: number;
  clampedDirectKm: number;
  clampedRemoteKm: number;
  outOfRange: boolean;
} {
  const safeL = Math.max(0.001, lengthKm);
  const directKm = (velocityKmPerMs * Math.abs(t2Ms - t1Ms)) / 2;
  const remoteKm = safeL - directKm;
  const outOfRange = !Number.isFinite(directKm) || directKm < -1e-9 || directKm > safeL + 1e-9;
  const clampedDirectKm = Math.max(0, Math.min(safeL, Number.isFinite(directKm) ? directKm : 0));
  const clampedRemoteKm = Math.max(0, safeL - clampedDirectKm);
  return { directKm, remoteKm, clampedDirectKm, clampedRemoteKm, outOfRange };
}

/**
 * 零相位对称高斯加权平滑滤波器（抑制采集毛刺，零相位偏移保留波头陡度位置）。
 */
export function smoothSignalZeroPhase(
  input: Float32Array,
  radius = 4,
  passes = 2,
): Float32Array {
  const n = input.length;
  if (n < 5 || radius <= 0 || passes <= 0) {
    return new Float32Array(input);
  }
  const sigma = Math.max(0.8, radius * 0.55);
  const kernelSize = radius * 2 + 1;
  const kernel = new Float32Array(kernelSize);
  let kSum = 0;
  for (let k = -radius; k <= radius; k++) {
    const w = Math.exp(-(k * k) / (2 * sigma * sigma));
    kernel[k + radius] = w;
    kSum += w;
  }
  for (let i = 0; i < kernelSize; i++) {
    kernel[i] /= kSum;
  }

  let src = new Float32Array(input);
  let dst = new Float32Array(n);
  for (let p = 0; p < passes; p++) {
    for (let i = 0; i < n; i++) {
      let acc = 0;
      for (let k = -radius; k <= radius; k++) {
        const idx = i + k < 0 ? 0 : i + k >= n ? n - 1 : i + k;
        acc += src[idx] * kernel[k + radius];
      }
      dst[i] = acc;
    }
    const tmp = src;
    src = dst;
    dst = tmp;
  }
  return src;
}

/**
 * 按微秒偏移线性平移采样序列（用于多波形波头对齐对比模式）。
 */
export function shiftSignalByUs(
  input: Float32Array,
  shiftUs: number,
  tMaxUs = 350,
): Float32Array {
  const n = input.length;
  const out = new Float32Array(n);
  if (n < 2 || Math.abs(shiftUs) < 1e-4 || tMaxUs <= 0) {
    out.set(input);
    return out;
  }
  const shiftSamples = (shiftUs / tMaxUs) * (n - 1);
  for (let i = 0; i < n; i++) {
    const srcPos = i - shiftSamples;
    if (srcPos < 0 || srcPos > n - 1) {
      out[i] = 0;
    } else {
      const i0 = Math.floor(srcPos);
      const i1 = Math.min(n - 1, i0 + 1);
      const frac = srcPos - i0;
      out[i] = input[i0] * (1 - frac) + input[i1] * frac;
    }
  }
  return out;
}

/**
 * 计算两条真实波形切片之间的定量差异指标（Pearson r / RMSE / 最大绝对偏差 / 最大分歧时刻）。
 */
export function computeWaveformDiffMetrics(
  sigA: Float32Array,
  sigB: Float32Array,
  tMaxUs = 350,
): WaveformDiffMetrics {
  const n = Math.min(sigA.length, sigB.length);
  if (n === 0) {
    return { pearsonR: 0, rmse: 0, maxAbsDiff: 0, peakDiffUs: 0 };
  }
  let meanA = 0;
  let meanB = 0;
  let sumSqDiff = 0;
  let maxAbsDiff = 0;
  let peakDiffIdx = 0;

  for (let i = 0; i < n; i++) {
    const a = sigA[i];
    const b = sigB[i];
    meanA += a;
    meanB += b;
    const d = a - b;
    sumSqDiff += d * d;
    const ad = Math.abs(d);
    if (ad > maxAbsDiff) {
      maxAbsDiff = ad;
      peakDiffIdx = i;
    }
  }
  meanA /= n;
  meanB /= n;

  let cov = 0;
  let varA = 0;
  let varB = 0;
  for (let i = 0; i < n; i++) {
    const da = sigA[i] - meanA;
    const db = sigB[i] - meanB;
    cov += da * db;
    varA += da * da;
    varB += db * db;
  }
  const denom = Math.sqrt(varA * varB);
  const pearsonR = denom > 1e-8 ? Math.max(-1, Math.min(1, cov / denom)) : 0;
  const rmse = Math.sqrt(sumSqDiff / n);
  const peakDiffUs = n > 1 ? (peakDiffIdx / (n - 1)) * tMaxUs : 0;
  return { pearsonR, rmse, maxAbsDiff, peakDiffUs };
}

/**
 * 单趟 O(N) Teager-Kaiser 能量算子（TKEO）自适应突变聚焦窗提取（支持任意真实采样点数，如 1k / 16k / 75k）。
 */
export function computeTransientRoi75k(
  fullSignal: Float32Array,
  sampleRateMhz = 1.25,
  roiSpanUs: TransientRoiSpanUs = 350,
  anchorOffsetUs = TRIGGER_OFFSET_US,
): TransientRoiWindow {
  const totalSamples = fullSignal.length;
  const sr = Math.max(0.05, sampleRateMhz);
  if (totalSamples < 4) {
    return {
      totalSamples,
      totalDurationUs: 1,
      startIdx: 0,
      endIdx: Math.max(0, totalSamples - 1),
      startUs: 0,
      endUs: 1,
      peakIdx: 0,
      peakUs: 0,
      windowSamples: Math.max(2, totalSamples),
      windowDurationUs: 1,
      roiSpanUs,
      anchorOffsetUs: 0,
    };
  }
  const totalDurationUs = (totalSamples - 1) / sr;

  let peakIdx = Math.min(totalSamples - 2, Math.max(1, Math.round((anchorOffsetUs + 120) * sr)));
  let maxEnergy = -1;
  for (let i = 2; i < totalSamples - 2; i++) {
    const x = fullSignal[i];
    const tkeo = Math.abs(x * x - fullSignal[i - 1] * fullSignal[i + 1]);
    if (tkeo > maxEnergy) {
      maxEnergy = tkeo;
      peakIdx = i;
    }
  }
  const peakUs = peakIdx / sr;

  let effectiveAnchorUs = anchorOffsetUs;
  if (effectiveAnchorUs < 0 || effectiveAnchorUs >= totalDurationUs) {
    effectiveAnchorUs = Math.max(0, Math.min(totalDurationUs - Math.min(350, totalDurationUs), peakUs - 120));
  }

  let startUs: number;
  let endUs: number;
  if (roiSpanUs >= 60000 || roiSpanUs >= totalDurationUs) {
    startUs = 0;
    endUs = totalDurationUs;
  } else if (roiSpanUs === 350) {
    startUs = Math.max(0, Math.min(Math.max(0, totalDurationUs - 350), effectiveAnchorUs));
    endUs = Math.min(totalDurationUs, startUs + 350);
  } else {
    const centerUs = effectiveAnchorUs + 175;
    startUs = Math.max(0, centerUs - roiSpanUs * 0.5);
    endUs = Math.min(totalDurationUs, startUs + roiSpanUs);
    startUs = Math.max(0, endUs - roiSpanUs);
  }

  const startIdx = Math.max(0, Math.floor(startUs * sr));
  const endIdx = Math.min(totalSamples - 1, Math.ceil(endUs * sr));

  return {
    totalSamples,
    totalDurationUs: Math.max(1, totalDurationUs),
    startIdx,
    endIdx,
    startUs,
    endUs,
    peakIdx,
    peakUs,
    windowSamples: Math.max(2, endIdx - startIdx + 1),
    windowDurationUs: Math.max(1, endUs - startUs),
    roiSpanUs,
    anchorOffsetUs: effectiveAnchorUs,
  };
}

/**
 * 保峰分桶降采样（260 顶点压缩）：
 * 平缓基线桶取均值消除三维管道毛刺锯齿，突变桶取带符号绝对极值 100% 保留陡峭行波波头。
 */
export function extractPeakPreserving3DSeries(
  fullSignal: Float32Array,
  roi: TransientRoiWindow,
  targetPoints = 260,
): Float32Array {
  const out = new Float32Array(targetPoints);
  if (fullSignal.length === 0) return out;
  const sIdx = Math.max(0, Math.min(fullSignal.length - 1, roi.startIdx));
  const eIdx = Math.max(sIdx, Math.min(fullSignal.length - 1, roi.endIdx));
  const srcLen = eIdx - sIdx + 1;
  if (srcLen <= 1) return out;

  if (srcLen <= targetPoints) {
    for (let i = 0; i < targetPoints; i++) {
      const fIdx = sIdx + (i / (targetPoints - 1)) * (srcLen - 1);
      const i0 = Math.floor(fIdx);
      const i1 = Math.min(eIdx, i0 + 1);
      const frac = fIdx - i0;
      out[i] = fullSignal[i0] * (1 - frac) + fullSignal[i1] * frac;
    }
    return out;
  }

  const bucketSize = srcLen / targetPoints;
  for (let b = 0; b < targetPoints; b++) {
    const bStart = sIdx + Math.floor(b * bucketSize);
    const bEnd = Math.min(eIdx, sIdx + Math.floor((b + 1) * bucketSize));
    let mean = 0;
    let count = 0;
    let minV = Infinity;
    let maxV = -Infinity;
    for (let k = bStart; k <= bEnd; k++) {
      const v = fullSignal[k];
      mean += v;
      count++;
      if (v < minV) minV = v;
      if (v > maxV) maxV = v;
    }
    mean = count > 0 ? mean / count : 0;
    const devPos = Math.abs(maxV - mean);
    const devNeg = Math.abs(minV - mean);
    const spread = maxV - minV;
    if (spread < 0.095) {
      out[b] = mean;
    } else {
      out[b] = devPos >= devNeg ? maxV : minV;
    }
  }
  return out;
}

/**
 * 生成全量录波 180 桶缩略轮廓与对数能量分布（< 0.5 ms）。
 */
export function buildFull75kOverviewProfile(
  fullSignal: Float32Array,
  buckets = 180,
): { min: Float32Array; max: Float32Array; energy: Float32Array } {
  const min = new Float32Array(buckets);
  const max = new Float32Array(buckets);
  const energy = new Float32Array(buckets);
  const n = fullSignal.length;
  if (n < 3) return { min, max, energy };

  const step = n / buckets;
  let maxE = 1e-6;
  for (let b = 0; b < buckets; b++) {
    const s0 = Math.floor(b * step);
    const s1 = Math.min(n - 2, Math.floor((b + 1) * step));
    let lo = Infinity;
    let hi = -Infinity;
    let peakE = 0;
    for (let i = Math.max(1, s0); i <= Math.max(1, s1); i++) {
      const v = fullSignal[i];
      if (v < lo) lo = v;
      if (v > hi) hi = v;
      const e = Math.abs(v * v - fullSignal[i - 1] * fullSignal[i + 1]);
      if (e > peakE) peakE = e;
    }
    min[b] = lo === Infinity ? 0 : lo;
    max[b] = hi === -Infinity ? 0 : hi;
    energy[b] = peakE;
    if (peakE > maxE) maxE = peakE;
  }

  for (let b = 0; b < buckets; b++) {
    energy[b] = Math.log1p((energy[b] / maxE) * 18) / Math.log1p(18);
  }
  return { min, max, energy };
}

/**
 * 从真实采样切片提取前 3 个真实突变波头锚点，构建 96 × 34 柔和起伏 Morlet-Gaussian 小波频谱能量面。
 */
export function computeSculptedWaveletSurfaceFromSlice(
  slice: Float32Array,
  timeSteps = 96,
  freqBands = 34,
  seed = 101,
): Float32Array {
  const n = slice.length;
  const grid = new Float32Array(timeSteps * freqBands);
  if (n < 8) return grid;

  const energy = new Float32Array(n);
  let maxE = 1e-6;
  let sumE = 0;
  for (let i = 2; i < n - 2; i++) {
    const d1 = Math.abs(slice[i] - slice[i - 1]);
    const d2 = Math.abs(slice[i + 1] - 2 * slice[i] + slice[i - 1]);
    const tkeo = Math.abs(slice[i] * slice[i] - slice[i - 1] * slice[i + 1]);
    const e = d2 * 1.15 + d1 * 0.55 + Math.sqrt(tkeo) * 0.85;
    energy[i] = e;
    sumE += e;
    if (e > maxE) maxE = e;
  }
  const avgE = sumE / n;

  const minSep = Math.max(8, Math.floor(n * 0.08));
  const peaks: Array<{ posNorm: number; strength: number }> = [];
  const used = new Uint8Array(n);

  for (let k = 0; k < 3; k++) {
    let bestIdx = -1;
    let bestVal = avgE * 2.1;
    for (let i = 3; i < n - 3; i++) {
      if (used[i]) continue;
      if (energy[i] > bestVal) {
        bestVal = energy[i];
        bestIdx = i;
      }
    }
    if (bestIdx < 0) break;
    const relStrength = Math.min(1.25, (Math.log1p((bestVal / maxE) * 4.5) / Math.log1p(4.5)) * 1.18);
    peaks.push({ posNorm: bestIdx / (n - 1), strength: relStrength });
    for (let j = Math.max(0, bestIdx - minSep); j <= Math.min(n - 1, bestIdx + minSep); j++) {
      used[j] = 1;
    }
  }

  if (peaks.length === 0) {
    peaks.push({ posNorm: 0.5, strength: 0.35 });
  }

  const firstPeakNorm = peaks.reduce((m, p) => Math.min(m, p.posNorm), 1);
  for (let f = 0; f < freqBands; f++) {
    const fNorm = f / (freqBands - 1);
    for (let i = 0; i < timeSteps; i++) {
      const tNorm = i / (timeSteps - 1);
      let acc = 0;
      for (let p = 0; p < peaks.length; p++) {
        const pk = peaks[p];
        const sigmaBase = p === 0 ? 0.015 : p === 1 ? 0.022 : 0.03;
        const sigma = sigmaBase + (1 - fNorm) * (p === 0 ? 0.052 : 0.062);
        const dt = (tNorm - (pk.posNorm + 0.012 * (1 - fNorm))) / sigma;
        const freqProfile =
          p === 0
            ? 0.48 + 0.68 * Math.sin(fNorm * Math.PI * 0.86 + 0.2)
            : 0.4 + 0.62 * Math.exp(-Math.pow((fNorm - 0.56) / 0.34, 2));
        const rankWeight = p === 0 ? 1.0 : p === 1 ? 0.72 : 0.34;
        acc += rankWeight * pk.strength * Math.exp(-0.5 * dt * dt) * freqProfile;
      }
      if (tNorm > firstPeakNorm) {
        const dtTail = tNorm - firstPeakNorm;
        acc +=
          0.19 *
          Math.exp(-dtTail * 3.8) *
          Math.exp(-fNorm * 3.5) *
          (0.68 + 0.32 * Math.cos(dtTail * 28 + seed));
      }
      const floor = 0.022 + 0.014 * Math.sin(i * 0.34 + seed) * Math.cos(f * 0.52 + seed * 0.2);
      grid[f * timeSteps + i] = Math.min(1.42, Math.max(0, acc + floor));
    }
  }
  return grid;
}

/**
 * 单趟 O(N) db4 风格高频细节分量 d1 与瞬态包络提取（供 2D/3D 多尺度分量叠加）。
 */
export function deriveD1AndEnvelope75k(raw: Float32Array): {
  d1: Float32Array;
  env: Float32Array;
} {
  const n = raw.length;
  const d1 = new Float32Array(n);
  const env = new Float32Array(n);
  if (n < 4) return { d1, env };
  let maxD1 = 0.001;
  let smoothEnv = 0;

  for (let i = 2; i < n - 1; i++) {
    const detail = -0.1294 * raw[i - 2] + 0.2241 * raw[i - 1] - 0.8365 * raw[i] + 0.483 * raw[i + 1];
    d1[i] = detail;
    const ad = Math.abs(detail);
    if (ad > maxD1) maxD1 = ad;
    smoothEnv = Math.max(ad, smoothEnv * 0.92);
    env[i] = smoothEnv;
  }

  const invD1 = 1 / maxD1;
  for (let i = 0; i < n; i++) {
    d1[i] *= invD1;
    env[i] = Math.min(1, env[i] * invD1 * 1.15);
  }
  return { d1, env };
}
