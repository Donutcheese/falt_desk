/**
 * 导入文件格式识别（纯函数）。
 *
 * 拖进来的文件可能是 `.all` 单文件，也可能是 COMTRADE 的 `.cfg` + `.dat` 一对；
 * 识别只根据扩展名与数量，不做内容嗅探（内容由后端解码，前端不重写解码器）。
 */

export type StudioFormat = "all" | "comtrade";

export type DetectedFileKind = "all" | "cfg" | "dat" | "other";

export type FormatFileInfo = {
  name: string;
  /** 字节数，仅用于界面展示；不参与识别。 */
  size?: number;
};

export type StudioDetection = {
  /** 自动识别出的格式；无法识别时为 `unknown`。 */
  format: StudioFormat | "unknown";
  all: FormatFileInfo | null;
  cfg: FormatFileInfo | null;
  dat: FormatFileInfo | null;
  /** 多余的、不影响识别结果的文件。 */
  others: FormatFileInfo[];
  /** 同时看到两种格式的文件时为 true（按 `.all` 优先）。 */
  conflict: boolean;
  /** 识别失败或需要提示时的说明文案。 */
  reason: string | null;
};

function extensionOf(name: string): string {
  const trimmed = name.trim().toLowerCase();
  const dot = trimmed.lastIndexOf(".");
  return dot < 0 ? "" : trimmed.slice(dot);
}

/** 单个文件的扩展名分类；`.vall` 本版本不受理，归入 `other`。 */
export function classifyWaveFileName(name: string): DetectedFileKind {
  const extension = extensionOf(name);
  if (extension === ".all") return "all";
  if (extension === ".cfg") return "cfg";
  if (extension === ".dat") return "dat";
  return "other";
}

/** 识别一组已选文件；`.all` 与 COMTRADE 同时出现时优先 `.all` 并标记冲突。 */
export function detectStudioFormat(files: readonly FormatFileInfo[]): StudioDetection {
  let all: FormatFileInfo | null = null;
  let cfg: FormatFileInfo | null = null;
  let dat: FormatFileInfo | null = null;
  const others: FormatFileInfo[] = [];
  for (const file of files) {
    const kind = classifyWaveFileName(file.name);
    if (kind === "all") all ??= file;
    else if (kind === "cfg") cfg ??= file;
    else if (kind === "dat") dat ??= file;
    else others.push(file);
  }
  const base = { all, cfg, dat, others, conflict: false };
  if (all) {
    return {
      ...base,
      format: "all",
      conflict: cfg !== null || dat !== null,
      reason: cfg !== null || dat !== null
        ? "同时看到 .all 与 COMTRADE 文件，默认按 .all 单文件识别，可在格式胶囊里手动切换"
        : null,
    };
  }
  if (cfg && dat) return { ...base, format: "comtrade", reason: null };
  if (cfg && !dat) {
    return { ...base, format: "unknown", reason: "COMTRADE 需要 .cfg 与 .dat 两个文件，还差 .dat" };
  }
  if (dat && !cfg) {
    return { ...base, format: "unknown", reason: "COMTRADE 需要 .cfg 与 .dat 两个文件，还差 .cfg" };
  }
  return {
    ...base,
    format: "unknown",
    reason: files.length === 0 ? "拖入或选择录波文件" : "未识别的文件类型：支持 .all 单文件或 .cfg + .dat",
  };
}

/**
 * 手动胶囊与自动识别合成最终格式。
 * 手动指定必须有对应文件支撑；否则返回 `unknown` 并说明缺哪一个，
 * 不允许「指定了格式却拿另一份文件去导入」。
 */
export function resolveStudioFormat(
  detection: StudioDetection,
  manual: "auto" | StudioFormat,
): { format: StudioFormat | "unknown"; reason: string | null } {
  if (manual === "auto") return { format: detection.format, reason: detection.reason };
  if (manual === "all") {
    if (detection.all) {
      return { format: "all", reason: detection.conflict ? "已手动切到 .all 单文件" : null };
    }
    return { format: "unknown", reason: "手动指定了 .all，但没有选中 .all 文件" };
  }
  if (detection.cfg && detection.dat) {
    return { format: "comtrade", reason: detection.conflict ? "已手动切到 COMTRADE" : null };
  }
  return { format: "unknown", reason: "手动指定了 COMTRADE，需要同时选中 .cfg 与 .dat" };
}

/** 界面上的格式胶囊文案。 */
export const STUDIO_FORMAT_TEXT: Record<StudioFormat, string> = {
  all: ".all",
  comtrade: "COMTRADE",
};

export function studioFormatDescription(format: StudioFormat | "unknown"): string {
  if (format === "all") return "站端 .all 录波：三相一次导入，A/B/C 只切换显示";
  if (format === "comtrade") return "COMTRADE 1999：.cfg + .dat，单通道显示";
  return "等待识别文件格式";
}
