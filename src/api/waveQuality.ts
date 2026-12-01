/**
 * docx 段 45：波形预处理标记（极值过滤、空值剔除、异常原始数据标记）。
 *
 * 口径：极值超限点按满量程钳位但**不删样点**（删点会破坏首波时序，测距要用首波到达时刻）；
 * 真正剔除的只有空样点和样点数不足的帧，它们不进正式波形表而是转异常留存。
 * 界面只负责把机器码翻译成人话，别在这里重算阈值。
 */

export type WaveQualityFlag =
  | "empty_samples"
  | "too_few_samples"
  | "extreme_clamped"
  | "saturated_samples"
  | "flatline_channel"
  | "low_signal";

export type WaveQualityPolicy = {
  full_scale: number;
  min_samples: number;
  max_zero_run: number;
  min_nonzero_ratio: number;
};

export type WaveQualityReport = {
  wave_id: string;
  integration?: string;
  verdict: "ok" | "suspect" | "rejected";
  flags: WaveQualityFlag[];
  checked: number;
  clamped: number;
  saturated: number;
  zero_run_max: number;
  nonzero_ratio: number;
  policy: WaveQualityPolicy;
  created_at?: string;
  caliber?: string;
};

const FLAG_TEXT: Record<WaveQualityFlag, string> = {
  empty_samples: "样点为空（断帧或解码失败）",
  too_few_samples: "样点太少，不足最少点数",
  extreme_clamped: "有样点超出量程，已按满量程钳位",
  saturated_samples: "钳位后贴满量程（饱和）",
  flatline_channel: "有一段很长的零值（信号疑似丢失）",
  low_signal: "非零占比过低（疑似无信号）",
};

/** 标记码 → 中文说明；未知码原样显示，避免后端新增标记时界面丢信息。 */
export function flagText(flag: string): string {
  return FLAG_TEXT[flag as WaveQualityFlag] ?? flag;
}

export function verdictText(verdict: string | null | undefined): string {
  if (verdict === "ok") return "正常";
  if (verdict === "suspect") return "已入库但有可疑标记";
  if (verdict === "rejected") return "未入库（转异常留存）";
  return "—";
}

/** 概览一行：`8 点检查 / 2 点钳位 / 最长零段 0 / 非零占比 100.0%`。 */
export function qualitySummary(report: WaveQualityReport | null | undefined): string {
  if (!report) return "未加载预处理标记";
  const percent = (report.nonzero_ratio * 100).toFixed(1);
  return `${report.checked} 点检查 / ${report.clamped} 点钳位 / 最长零段 ${report.zero_run_max} / 非零占比 ${percent}%`;
}

/** 阈值一行：现场改了环境变量，这里显示的是后端真实生效值。 */
export function policyText(policy: WaveQualityPolicy | null | undefined): string {
  if (!policy) return "判定门限未上报";
  return `满量程 ±${policy.full_scale}（码值） / 最少 ${policy.min_samples} 点 / 最长零段 ${policy.max_zero_run} 点 / 非零占比不低于 ${policy.min_nonzero_ratio}`;
}

/** 页面提示：没标记的旧数据要说清原因，不能显示成「一切正常」。 */
export function qualityAbsenceText(code: string | null | undefined): string {
  if (code === "wave_quality_not_found") {
    return "该波形没有预处理标记：多为本轮上线前入库的旧数据，重新入库后才有";
  }
  if (code === "wave_not_found") return "波形不存在，可能已被清理";
  return "预处理标记读取失败";
}
