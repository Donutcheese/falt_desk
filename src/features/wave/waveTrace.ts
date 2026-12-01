/**
 * 波形数据模型与多视图派生序列（纯函数）。
 *
 * 一个 `WaveTrace` 是「每相一条原生分辨率样点序列 + 采样率 + 可选故障时刻」；
 * 三个视图（原版 / 能量 / 小波）都由它派生，且共用同一原生序号窗口，
 * 因此切换视图不会移动 x 轴，也不会重新请求数据。
 */
import {
  DB4_LOW_PASS,
  PHASE_IDS,
  db4Decompose,
  deinterleavePhases,
  envelopePoints,
  slidingRms,
  squaredSeries,
  synthesizeDemoWave,
  type PhaseId,
  type SeriesPoint,
} from "./waveSignals.ts";

export type WaveView = "raw" | "energy" | "wavelet";
export type EnergyMode = "rms" | "square";
export type TraceSource = "demo" | "all" | "comtrade";

export type WaveTrace = {
  /** 每相原生样点，长度一致；单通道只有 A。 */
  phases: Partial<Record<PhaseId, number[]>>;
  /** 每相样点数（原生分辨率）。 */
  total: number;
  sampleRateHz: number | null;
  /** 码值单位，真实数据一般是 `code`。 */
  unit: string;
  /** 演示波形的故障起始序号；真实数据为 null。 */
  faultIndex: number | null;
  source: TraceSource;
  label: string;
};

/** 超过该点数就自动降采样（设计文档第 7 节：5 万点以上降采样）。 */
export const AUTO_DECIMATE_THRESHOLD = 50_000;

export const DEFAULT_ENERGY_WINDOW = 51;
export const MAX_ENERGY_WINDOW = 4001;
export const DEFAULT_TARGET_POINTS = 4096;

export type ViewOptions = {
  energyMode: EnergyMode;
  /** 滑窗 RMS 的窗口长度（样点）。 */
  energyWindow: number;
  waveletLevel: 1 | 2;
  /** 绘制时的目标点数上限，由画布宽度决定。 */
  targetPoints: number;
};

export const DEFAULT_VIEW_OPTIONS: ViewOptions = {
  energyMode: "rms",
  energyWindow: DEFAULT_ENERGY_WINDOW,
  waveletLevel: 1,
  targetPoints: DEFAULT_TARGET_POINTS,
};

function clampEnergyWindow(window: number): number {
  if (!Number.isFinite(window)) return DEFAULT_ENERGY_WINDOW;
  return Math.max(1, Math.min(MAX_ENERGY_WINDOW, Math.round(window)));
}

/** 统一构造：各相等长截断，非法样点保留为 NaN 交由派生逻辑跳过。 */
export function makeTrace(input: {
  phases: Partial<Record<PhaseId, number[]>>;
  sampleRateHz: number | null;
  unit?: string;
  faultIndex?: number | null;
  source: TraceSource;
  label: string;
}): WaveTrace {
  const present = PHASE_IDS.filter((phase) => {
    const series = input.phases[phase];
    return Array.isArray(series) && series.length > 0;
  });
  const total = present.reduce((min, phase) => Math.min(min, input.phases[phase]?.length ?? 0), Number.POSITIVE_INFINITY);
  const bounded = Number.isFinite(total) ? total : 0;
  const phases: Partial<Record<PhaseId, number[]>> = {};
  for (const phase of present) phases[phase] = (input.phases[phase] ?? []).slice(0, bounded);
  const rate = input.sampleRateHz != null && Number.isFinite(input.sampleRateHz) && input.sampleRateHz > 0
    ? input.sampleRateHz
    : null;
  const fault = input.faultIndex != null && Number.isFinite(input.faultIndex) && bounded > 0
    ? Math.max(0, Math.min(bounded - 1, Math.round(input.faultIndex)))
    : null;
  return {
    phases,
    total: bounded,
    sampleRateHz: rate,
    unit: input.unit ?? "code",
    faultIndex: fault,
    source: input.source,
    label: input.label,
  };
}

/** 合成三相演示波形（无后端时用）。 */
export function demoWaveTrace(options: { points?: number; sampleRateHz?: number } = {}): WaveTrace {
  const demo = synthesizeDemoWave(options);
  return makeTrace({
    phases: demo.phases,
    sampleRateHz: demo.sampleRateHz,
    unit: "code",
    faultIndex: demo.faultIndex,
    source: "demo",
    label: "演示波形（合成三相）",
  });
}

/** `.all` 入库样点是三相交错，拆回 A/B/C 后构造轨迹；超过 `maxNativePoints` 时只取前段。 */
export function traceFromInterleaved(input: {
  samples: readonly number[];
  channelCount: number;
  sampleRateHz: number | null;
  unit?: string;
  label: string;
  maxNativePoints?: number;
}): WaveTrace {
  const count = Math.max(1, Math.min(3, Math.floor(input.channelCount)));
  const rawLimit = Math.max(1, Math.floor(input.maxNativePoints ?? input.samples.length));
  const usable = Math.min(input.samples.length, rawLimit * count);
  const samples = usable < input.samples.length ? input.samples.slice(0, usable) : input.samples;
  return makeTrace({
    phases: deinterleavePhases(samples, count),
    sampleRateHz: input.sampleRateHz,
    unit: input.unit,
    source: "all",
    label: input.label,
  });
}

/** COMTRADE 同步导入结果里的单通道预览样点。 */
export function traceFromPreview(input: {
  samples: readonly number[];
  sampleRateHz: number | null;
  unit?: string;
  label: string;
}): WaveTrace {
  return makeTrace({
    phases: { A: Array.from(input.samples) },
    sampleRateHz: input.sampleRateHz,
    unit: input.unit,
    source: "comtrade",
    label: input.label,
  });
}

export type ViewCurve = {
  phase: PhaseId;
  role: "main" | "detail";
  /** 原生序号与值，已按目标点数抽稀。 */
  points: SeriesPoint[];
  label: string;
};

function strideOf(level: 1 | 2): number {
  return level === 1 ? 2 : 4;
}

/**
 * 生成某个视图下每条可绘制曲线。
 * - 原版：极值抽稀后的原生样点；
 * - 能量：先在全分辨率上算滑窗 RMS / |x|²，再抽稀（窗口参数才真实反映物理窗口）；
 * - 小波：db4 分解后画所选层的近似 + 细节，横轴序号按二抽取倍数还原。
 */
export function buildViewCurves(
  trace: WaveTrace,
  view: WaveView,
  options: Partial<ViewOptions> = {},
): ViewCurve[] {
  const settings: ViewOptions = { ...DEFAULT_VIEW_OPTIONS, ...options };
  const target = Math.max(32, Math.floor(settings.targetPoints));
  const curves: ViewCurve[] = [];
  for (const phase of PHASE_IDS) {
    const values = trace.phases[phase];
    if (!values || values.length === 0) continue;
    if (view === "raw") {
      curves.push({ phase, role: "main", points: envelopePoints(values, target), label: `${phase} 相原始码值` });
      continue;
    }
    if (view === "energy") {
      const series = settings.energyMode === "square"
        ? squaredSeries(values)
        : slidingRms(values, clampEnergyWindow(settings.energyWindow));
      const label = settings.energyMode === "square" ? `${phase} 相 |x|²` : `${phase} 相滑窗 RMS`;
      curves.push({ phase, role: "main", points: envelopePoints(series, target), label });
      continue;
    }
    const level = settings.waveletLevel === 1 ? 1 : 2;
    const stride = strideOf(level);
    const decomposition = db4Decompose(values, level);
    curves.push({
      phase,
      role: "main",
      points: envelopePoints(decomposition.approx, target, stride),
      label: `${phase} 相 a${level} 近似`,
    });
    const detail = decomposition.details[level - 1];
    if (detail && detail.length > 0) {
      curves.push({
        phase,
        role: "detail",
        points: envelopePoints(detail, target, stride),
        label: `${phase} 相 d${level} 细节`,
      });
    }
  }
  return curves;
}

/** 坐标轴 / 图例文案。 */
export function viewAxisLabel(view: WaveView, options: Partial<ViewOptions> = {}): string {
  const settings: ViewOptions = { ...DEFAULT_VIEW_OPTIONS, ...options };
  if (view === "energy") {
    return settings.energyMode === "square"
      ? "|x|²（码值²）"
      : `滑窗 RMS（窗口 ${clampEnergyWindow(settings.energyWindow)} 点）`;
  }
  if (view === "wavelet") {
    const level = settings.waveletLevel === 1 ? 1 : 2;
    return `db4 ${level === 1 ? "一" : "二"}层：a${level} 近似 + d${level} 细节`;
  }
  return "原始码值";
}

/** hover 读数用的瞬时值：取最近样点的原生值。 */
export function phaseValueAt(trace: WaveTrace, phase: PhaseId, index: number): number | null {
  const values = trace.phases[phase];
  if (!values || values.length === 0) return null;
  const position = Math.round(index);
  if (!Number.isFinite(position) || position < 0 || position >= values.length) return null;
  const value = values[position];
  return Number.isFinite(value) ? value : null;
}

/** 当前窗口内可见曲线的最大幅值（|y|），用于 hover 读数。 */
export function amplitudeInWindow(
  curves: readonly ViewCurve[],
  window: readonly [number, number],
): number | null {
  let peak = 0;
  let seen = false;
  const [start, end] = window;
  for (const curve of curves) {
    if (curve.role !== "main") continue;
    for (const point of curve.points) {
      if (point.index < start || point.index >= end) continue;
      const magnitude = Math.abs(point.value);
      if (!Number.isFinite(magnitude)) continue;
      seen = true;
      if (magnitude > peak) peak = magnitude;
    }
  }
  return seen ? peak : null;
}

/** 该轨迹是否已被降采样（界面提示用）。 */
export function isDownsampled(trace: WaveTrace): boolean {
  return trace.total > AUTO_DECIMATE_THRESHOLD;
}

/** db4 抽头数导出给单测核对，避免测试里重复写常数。 */
export const DB4_TAP_COUNT = DB4_LOW_PASS.length;
