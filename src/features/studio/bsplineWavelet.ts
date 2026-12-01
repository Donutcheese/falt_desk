/**
 * B 样条小波波头检测（与仓库权威算法逐项对齐）。
 *
 * 对齐来源：
 * - `ningxia_python_project/net_faultlocation/algorithm/two_end_location/BdWTF3.py`（= MATLAB `BdWTF3.m`）
 * - `.../locmaxwtf.py`（= MATLAB `locmaxwtf.m`）
 * - `.../temp2.py` 的波头流程：BdWTF3(S=12, P=1) → 首尾 150 点清零 → locmaxwtf 五点模极大 →
 *   从搜索起点之后取最大模值 → 第一个超过 0.5·max 的模极大点即为波头。
 *
 * 这里不是通用小波库，而是对上述 Python/MATLAB 的忠实翻译（含循环回绕边界），
 * 让前端「3D 小波面 / 波头定位 / 解释面板」与后端生产算法看到的是同一组系数。
 */

export const BSPLINE_DEFAULT_S = 12;
export const BSPLINE_DEFAULT_P = 1;
/** MATLAB 双端脚本固定首尾各清零 150 点以抑制边界回绕。 */
export const BSPLINE_EDGE_TRIM = 150;
/** MATLAB 脚本从第 5000 点之后搜索波头（Python 0-based 为 4999）。 */
export const BSPLINE_SEARCH_START = 4999;
/** 与生产算法一致：第一个超过「搜索区最大模极值 × 0.5」的点。 */
export const BSPLINE_HALF_RATIO = 0.5;

export interface BSplineFilters {
  S: number;
  P: number;
  /** 高通滤波器 g(n)，长度 S + 2P + 1。 */
  g: Float64Array;
  /** 低通系数 qS，长度 S + 2。 */
  qS: Float64Array;
  kmin: number;
  kmax: number;
}

const filterCache = new Map<string, BSplineFilters>();

/** 构造 BdWTF3 里的 qdp/qS/g，下标已换成 0-based。 */
export function buildBSplineFilters(S = BSPLINE_DEFAULT_S, P = BSPLINE_DEFAULT_P): BSplineFilters {
  const key = `${S}:${P}`;
  const cached = filterCache.get(key);
  if (cached) return cached;

  const qdp = new Float64Array(P + 2);
  qdp[1] = 1;
  qdp[0] = 1;
  for (let m = 2; m <= P; m++) {
    for (let n = m - 2; n >= 0; n--) qdp[n + 1] = (qdp[n + 1] + qdp[n]) / 2;
    qdp[0] /= 2;
    qdp[m] = qdp[0];
  }

  const qS = new Float64Array(S + 2);
  qS[1] = 1;
  qS[0] = 1;
  for (let m = 2; m <= S; m++) {
    for (let n = m - 2; n >= 0; n--) qS[n + 1] = (qS[n + 1] + qS[n]) / 2;
    qS[0] /= 2;
    qS[m] = qS[0];
  }

  const km = S + 2 * P;
  const g = new Float64Array(km + 1);
  for (let k = 0; k <= km; k++) {
    let T = 1;
    let acc = 0;
    for (let dp1 = 0; dp1 <= P; dp1++) {
      const kp = k - 2 * dp1;
      if (kp >= 0 && kp <= S) acc += T * qdp[dp1] * qS[kp];
      T = -T;
    }
    g[k] = acc;
  }

  const built: BSplineFilters = {
    S,
    P,
    g,
    qS,
    kmin: Math.trunc(-(S / 2 + P)),
    kmax: Math.trunc(S / 2 + P),
  };
  filterCache.set(key, built);
  return built;
}

/**
 * B 样条小波细节系数 w（对应 Python `BdWTF3` 的第一个返回值）。
 * 边界沿用 MATLAB 的循环回绕，不改成别的 padding。
 */
export function bdwtf3(x: ArrayLike<number>, S = BSPLINE_DEFAULT_S, P = BSPLINE_DEFAULT_P): Float64Array {
  const N = x.length;
  const w = new Float64Array(N);
  if (N === 0) return w;
  const { g, kmin, kmax } = buildBSplineFilters(S, P);
  for (let n = 0; n < N; n++) {
    let acc = 0;
    for (let k = kmin; k <= kmax; k++) {
      const k2n = k + n;
      const src = k2n < 0 ? N + k2n : k2n <= N - 1 ? k2n : k2n - N;
      acc += g[k - kmin] * (x[((src % N) + N) % N] as number);
    }
    w[n] = acc;
  }
  return w;
}

/**
 * 只在 [start, end] 区间计算细节系数，区间外的取样按零处理（不回绕）。
 * 用于 3D 尺度-时间面：ROI 只有几百点，回绕会把另一端的突变抄进来。
 */
export function bdwtf3Range(
  x: ArrayLike<number>,
  start: number,
  end: number,
  S: number,
  P = BSPLINE_DEFAULT_P,
): Float64Array {
  const N = x.length;
  const lo = Math.max(0, Math.min(N - 1, start));
  const hi = Math.max(lo, Math.min(N - 1, end));
  const out = new Float64Array(hi - lo + 1);
  const { g, kmin, kmax } = buildBSplineFilters(S, P);
  for (let n = lo; n <= hi; n++) {
    let acc = 0;
    for (let k = kmin; k <= kmax; k++) {
      const idx = n + k;
      if (idx < 0 || idx >= N) continue;
      acc += g[k - kmin] * (x[idx] as number);
    }
    out[n - lo] = acc;
  }
  return out;
}

/** 首尾清零（对应 `_trim_wavelet_edges`）；信号很短时按比例收缩，避免全部清零。 */
export function trimWaveletEdges(w: Float64Array, trim = BSPLINE_EDGE_TRIM): number {
  const n = w.length;
  const edge = Math.max(0, Math.min(trim, Math.floor(n / 4)));
  for (let i = 0; i < edge; i++) {
    w[i] = 0;
    w[n - 1 - i] = 0;
  }
  return edge;
}

/** 五点模极大判据 |w(k-2)| < |w(k-1)| < |w(k)| > |w(k+1)| > |w(k+2)|（对应 `locmaxwtf`）。 */
export function locMax5(w: ArrayLike<number>): Float64Array {
  const N = w.length;
  const out = new Float64Array(N);
  if (N < 5) return out;
  for (let k = 2; k < N - 2; k++) {
    const a0 = Math.abs(w[k - 2] as number);
    const a1 = Math.abs(w[k - 1] as number);
    const a2 = Math.abs(w[k] as number);
    const a3 = Math.abs(w[k + 1] as number);
    const a4 = Math.abs(w[k + 2] as number);
    if (a0 < a1 && a1 < a2 && a2 > a3 && a3 > a4) out[k] = w[k] as number;
  }
  return out;
}

export interface BSplineWaveheadOptions {
  S?: number;
  P?: number;
  edgeTrim?: number;
  /** 搜索起点（0-based）；默认 4999，短录波自动收缩。 */
  searchStart?: number;
  /** 判据比例，默认 0.5（生产算法的「半峰」判据）。 */
  ratio?: number;
}

export interface BSplineWaveheadResult {
  found: boolean;
  /** 波头样点下标（0-based，相对传入信号）。 */
  index: number;
  /** 波头处模极大值（带符号）。 */
  value: number;
  /** 搜索区最大模极值（判据基准）。 */
  maxAbs: number;
  /** 判据阈值 = ratio × maxAbs。 */
  threshold: number;
  /** 全部通过判据的候选下标（升序）。 */
  candidates: number[];
  /** 搜索区最大模极值所在下标（主峰，通常晚于波头）。 */
  mainPeakIndex: number;
  searchStart: number;
  edgeTrim: number;
  ratio: number;
  /** 主峰极性：+1 / -1。 */
  polarity: 1 | -1;
  /** 系数（已清零首尾，供解释面板/绘图复用）。 */
  coefficients: Float64Array;
  locmax: Float64Array;
}

/** 与生产算法一致地根据信号长度收缩搜索起点：长录波用 4999，短录波不超过 n/4。 */
export function resolveSearchStart(n: number, requested?: number): number {
  const base = requested ?? BSPLINE_SEARCH_START;
  return Math.max(0, Math.min(base, Math.floor(n / 4)));
}

/**
 * 单相 B 样条小波波头检测：
 * BdWTF3 → 首尾清零 → locmaxwtf → 搜索区最大模极值 → 第一个超过 ratio·max 的模极大点。
 */
export function detectWaveheadBSpline(
  signal: ArrayLike<number>,
  options: BSplineWaveheadOptions = {},
): BSplineWaveheadResult {
  const S = options.S ?? BSPLINE_DEFAULT_S;
  const P = options.P ?? BSPLINE_DEFAULT_P;
  const ratio = options.ratio ?? BSPLINE_HALF_RATIO;
  const n = signal.length;
  const w = bdwtf3(signal, S, P);
  const edge = trimWaveletEdges(w, options.edgeTrim ?? BSPLINE_EDGE_TRIM);
  const locmax = locMax5(w);
  const start = Math.max(resolveSearchStart(n, options.searchStart), edge);

  let maxAbs = 0;
  let mainPeakIndex = -1;
  for (let i = start; i < n; i++) {
    const a = Math.abs(locmax[i]);
    if (a > maxAbs) {
      maxAbs = a;
      mainPeakIndex = i;
    }
  }
  const threshold = ratio * maxAbs;
  const candidates: number[] = [];
  if (maxAbs > 0) {
    for (let i = start; i < n; i++) {
      if (Math.abs(locmax[i]) >= threshold && locmax[i] !== 0) candidates.push(i);
    }
  }
  const index = candidates.length > 0 ? candidates[0] : -1;
  return {
    found: index >= 0,
    index,
    value: index >= 0 ? locmax[index] : 0,
    maxAbs,
    threshold,
    candidates,
    mainPeakIndex,
    searchStart: start,
    edgeTrim: edge,
    ratio,
    polarity: mainPeakIndex >= 0 && locmax[mainPeakIndex] < 0 ? -1 : 1,
    coefficients: w,
    locmax,
  };
}

/**
 * 尺度-时间能量面（3D 频谱面的真实数据源）：
 * 对 [startIdx, endIdx] 内的真实样点，在 freqBands 个 B 样条尺度（S = 2, 4, …）上计算 |w|，
 * 按各尺度的稳态噪声做归一，对数压缩后再轻度平滑，得到柔和、可解释的小波脊线。
 * 返回 freq-major 网格：`grid[f * timeSteps + i]`，高度范围约 0~1.3，f=0 为最高频（最小尺度）。
 */
export function computeBSplineScalogram(
  full: ArrayLike<number>,
  startIdx: number,
  endIdx: number,
  timeSteps = 96,
  freqBands = 34,
): Float32Array {
  const grid = new Float32Array(timeSteps * freqBands);
  const N = full.length;
  if (N < 8 || endIdx <= startIdx) return grid;
  const lo = Math.max(0, startIdx);
  const hi = Math.min(N - 1, endIdx);
  const span = hi - lo + 1;
  if (span < 4) return grid;

  // 稳态噪声估计区：窗口之前最多 2400 点；不够就用窗口自己的前 1/4。
  const preHi = Math.max(0, lo - 24);
  const preLo = Math.max(0, preHi - 2400);
  const usePre = preHi - preLo >= 160;

  const raw = new Float32Array(freqBands * timeSteps);
  let globalMax = 1e-9;
  for (let f = 0; f < freqBands; f++) {
    const S = 2 + 2 * f;
    const fNorm = freqBands > 1 ? f / (freqBands - 1) : 0.5;
    // 中高频聚焦钟形权重：避免最低频与极高频把整个 Z 轴拉成等高平板，呈现自然三维时频山峰
    const bandEnvelope = 0.22 + 0.78 * Math.pow(Math.sin(Math.PI * (0.08 + 0.84 * fNorm)), 1.35);
    const w = bdwtf3Range(full, lo, hi, S);
    const ref = usePre ? bdwtf3Range(full, preLo, preHi, S) : w.subarray(0, Math.max(4, Math.floor(w.length / 4)));
    let meanAbs = 0;
    for (let r = 0; r < ref.length; r++) meanAbs += Math.abs(ref[r]);
    meanAbs = ref.length > 0 ? meanAbs / ref.length : 0;
    // 扣除稳态工频基线泄漏，保留真实突变行波模极大能量并按尺度做平方根均衡
    const scaleGain = 1 / Math.sqrt(S * 0.5);
    for (let i = 0; i < timeSteps; i++) {
      const a = Math.floor((i * span) / timeSteps);
      const b = Math.max(a + 1, Math.floor(((i + 1) * span) / timeSteps));
      let m = 0;
      for (let k = a; k < Math.min(span, b); k++) {
        const excess = Math.max(0, Math.abs(w[k]) - meanAbs * 1.35);
        if (excess > m) m = excess;
      }
      const v = Math.log1p(m * scaleGain * 8.0) * bandEnvelope;
      raw[f * timeSteps + i] = v;
      if (v > globalMax) globalMax = v;
    }
  }

  // 归一后做两轮 5 点高斯平滑（时间向 + 尺度向）：保留波头真实脊线位置，彻底消除网格折痕毛刺。
  const norm = new Float32Array(raw.length);
  for (let i = 0; i < raw.length; i++) norm[i] = raw[i] / globalMax;
  const k5 = [1, 4, 6, 4, 1];
  const tmp = new Float32Array(raw.length);
  for (let f = 0; f < freqBands; f++) {
    for (let i = 0; i < timeSteps; i++) {
      let acc = 0;
      for (let d = -2; d <= 2; d++) {
        const ii = Math.max(0, Math.min(timeSteps - 1, i + d));
        acc += norm[f * timeSteps + ii] * k5[d + 2];
      }
      tmp[f * timeSteps + i] = acc / 16;
    }
  }
  for (let f = 0; f < freqBands; f++) {
    for (let i = 0; i < timeSteps; i++) {
      let acc = 0;
      for (let d = -2; d <= 2; d++) {
        const ff = Math.max(0, Math.min(freqBands - 1, f + d));
        acc += tmp[ff * timeSteps + i] * k5[d + 2];
      }
      const v = acc / 16;
      grid[f * timeSteps + i] = Math.min(1.3, Math.pow(v, 1.08) * 1.28);
    }
  }
  return grid;
}
