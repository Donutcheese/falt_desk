export type ManualFormat = "all" | "comtrade";
export const MANUAL_DEFAULTS = { length: "1000", speed: "299.790", window: "4000", threshold: "5", interval: "" };
export type ManualSettings = typeof MANUAL_DEFAULTS;
export type RecordingFile = { name: string; data_hex: string; cfg?: string };
export type AnalysisSeries = { name: string; values: number[]; markers: number[]; sample_interval_ms: number; start_index: number };
export type ManualAnalysis = {
  analysis_id?: string;
  algorithm: string; mode: "single" | "double"; phase: string;
  distance_a_km: number; distance_b_km: number | null; candidate_distances_km: number[];
  ambiguous: boolean; detail: string; series: AnalysisSeries[]; warnings: string[]; elapsed_ms: number;
  protocol?: string; phase_label?: string;
};

export function validateManualSettings(settings: ManualSettings, allowUnknownLength = false): string | null {
  for (const [key, title] of [["length", "线路全长"], ["speed", "行波速度"], ["window", "时间窗"], ["threshold", "首波头阈值"]] as const) {
    if (key === "length" && allowUnknownLength && settings.length.trim() === "0") continue;
    if (!settings[key].trim() || !Number.isFinite(Number(settings[key])) || Number(settings[key]) <= 0) return `${title}必须为大于零的有限数值`;
  }
  if (Number(settings.speed) > 299.792458) return "行波速度不能超过光速 299.792458 km/ms";
  if (settings.interval.trim() && (!Number.isFinite(Number(settings.interval)) || Number(settings.interval) <= 0)) return "采样间隔必须为大于零的有限数值";
  return null;
}

export function pairRecordingFiles(files: { name: string }[], format: ManualFormat): { data: number; cfg?: number } {
  if (format === "all") {
    if (files.length !== 1 || !/\.(?:all|vall)$/i.test(files[0].name)) throw new Error("每端请选择一个 .all 或 .vall 文件");
    return { data: 0 };
  }
  const cfg = files.findIndex(file => /\.cfg$/i.test(file.name));
  const data = files.findIndex(file => /\.dat$/i.test(file.name));
  if (files.length !== 2 || cfg < 0 || data < 0) throw new Error("每端需要同时选择 .cfg 和 .dat 两个文件");
  if (files[cfg].name.replace(/\.cfg$/i, "").toLowerCase() !== files[data].name.replace(/\.dat$/i, "").toLowerCase()) throw new Error("请选择同名的 COMTRADE 文件对");
  return { cfg, data };
}

export async function readRecordingFiles(files: File[], format: ManualFormat): Promise<RecordingFile> {
  const pair = pairRecordingFiles(files, format);
  if (files.some(file => file.size > 12 * 1024 * 1024)) throw new Error("单个文件不能超过 12 MB，请缩小录波范围");
  const bytes = new Uint8Array(await files[pair.data].arrayBuffer());
  const parts: string[] = [];
  for (let start = 0; start < bytes.length; start += 8192) parts.push(Array.from(bytes.subarray(start, start + 8192), value => value.toString(16).padStart(2, "0")).join(""));
  const cfg = pair.cfg === undefined ? undefined : await files[pair.cfg].text();
  return { name: files.map(file => file.name).join(" + "), data_hex: parts.join(""), cfg };
}
