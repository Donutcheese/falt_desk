/**
 * 本地录波文件导入：COMTRADE（.cfg + .dat）文件对。
 *
 * 这不是 docx 817 的条目——docx 里与导入有关的只有段 85「参数批量导入导出」，已由 G4 覆盖。
 * 这里承接的是 PyQt 版「打开录波文件 + 画波形」的能力，补齐 Web 侧缺口 capability.wave.import。
 *
 * 契约路径与 `/api/v2/waves/imports` 分开：那边是 `.all/.npy/.csv/.txt` 排队导入（202 + 任务单），
 * 本条同步解析、直接入库并返回波形摘要，不入队、不产生任务；两套语义混在一起会被读成同一件事。
 */

import type { ComtradeImportRequest, ComtradeImportResult } from "../../../contracts/types/v2.ts";

export type { ComtradeImportRequest, ComtradeImportResult };

export const COMTRADE_IMPORT_PATH = "/api/v2/waves/comtrade-imports";

/** 导入结果里的预处理标记：与 GET /waves/{id}/quality 同口径，只是没有 policy 与时间戳。 */
export type WaveImportQuality = {
  verdict?: "ok" | "suspect" | "rejected";
  flags?: string[];
  checked?: number;
  clamped?: number;
  saturated?: number;
  zero_run_max?: number;
  nonzero_ratio?: number;
};

const REASON_TEXT: Record<string, string> = {
  bad_cfg: ".cfg 解析失败：字段行数、列数或数值与规范不符",
  bad_dat: ".dat 解析失败：样点行缺列或数值不合法",
  unsupported_revision: "只支持 IEEE C37.111 的 1999 与 1991 版 .cfg",
  unsupported_data_type: "只支持 ASCII（ft=A）与二进制（ft=B）两种 .dat",
  no_analog_channel: ".cfg 里没有模拟量通道，没有可入库的采样序列",
  multi_channel: ".cfg 有多个模拟量通道，必须指定要导入哪一个",
  channel_not_found: "指定的通道不在 .cfg 里",
  bad_scale: "通道的 a 系数为 0 或无意义，无法从工程值反算码值",
  sample_count_mismatch: ".dat 样点数与 .cfg 声明的样点数不一致",
  empty_samples: "样点为空",
  missing_sample_rate: ".cfg 没有可用采样率",
  dat_format_mismatch: "文件形态与 .cfg 声明的数据格式不一致：ASCII 填 dat，二进制填 dat_hex",
};

/** 422 机器码 → 中文；未知码原样显示，避免后端新增原因时界面丢信息。 */
export function importErrorText(reason: string | null | undefined): string {
  if (!reason) return "文件解析未通过";
  return REASON_TEXT[reason] ?? `文件解析未通过（${reason}）`;
}

/** 导入成功一行：说清入了哪台装置、多少点、哪个通道带了什么单位。 */
export function importSummary(result: ComtradeImportResult | null | undefined): string {
  if (!result) return "尚未导入";
  const unit = result.channel.unit ? ` · 单位 ${result.channel.unit}` : "";
  const rate = result.sample_rate_hz ? ` · ${formatRate(result.sample_rate_hz)}` : "";
  return `${result.device_id}（${result.station}）：${result.sample_count} 点${rate} · 通道 ${result.channel.name}${unit}`;
}

/** 采样率一行：整数就按整数写，避免 1000000.0 Hz 这种读起来别扭的写法。 */
export function formatRate(hz: number | null | undefined): string {
  if (!hz || !Number.isFinite(hz) || hz <= 0) return "采样率未声明";
  const text = Number.isInteger(hz) ? String(hz) : hz.toFixed(3);
  return `${text} Hz`;
}

/** 标定关系一行：工程值怎么反算回码值，现场核对要用。 */
export function calibrationText(result: ComtradeImportResult | null | undefined): string {
  if (!result) return "尚无标定关系";
  const { a, b } = result.channel;
  return `raw = round((v − ${b}) / ${a})`;
}

/** 预览码值一行：只给前若干个，尾部说明还有多少点没列。 */
export function previewText(result: ComtradeImportResult | null | undefined): string {
  if (!result) return "无预览";
  const preview = result.samples_preview ?? [];
  if (preview.length === 0) return "无预览";
  const tail = result.sample_count > preview.length ? ` …（共 ${result.sample_count} 点）` : "";
  return `${preview.join("、")}${tail}`;
}

/** 契约里 quality 是自由对象（与质量接口同口径）；这里收窄成面板要用的字段。 */
export function importQuality(result: ComtradeImportResult | null | undefined): WaveImportQuality | null {
  const quality = result?.quality;
  if (!quality || typeof quality !== "object") return null;
  return quality as WaveImportQuality;
}

/** 预处理标记一行：没标记时如实写「没有标记」，不写成「正常」。 */
export function qualityText(quality: WaveImportQuality | null | undefined): string {
  if (!quality || !quality.verdict) return "没有预处理标记";
  const checked = quality.checked ?? 0;
  const clamped = quality.clamped ?? 0;
  const ratio = ((quality.nonzero_ratio ?? 0) * 100).toFixed(1);
  return `${checked} 点检查 / ${clamped} 点钳位 / 非零占比 ${ratio}%`;
}

/** 面板上的格式说明：两种 .dat 形态必须各自填对字段，写死在前端只为让现场少踩一次。 */
export const COMTRADE_FORM_HINT =
  "填表时按 .dat 的实际形态选：ASCII 文本的 .dat 填在「dat」里（填工程值，由平台按通道的 a、b 系数反算码值）；二进制的 .dat 填在「dat_hex」里（按小端 int16 写成 HEX 串，两个字符一个字节）。";
