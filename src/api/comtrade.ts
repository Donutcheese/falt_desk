/** docx 段 47：波形封装成 COMTRADE 标准文件的导出辅助。 */

export type ComtradePart = "cfg" | "dat";

export type ComtradeInfo = {
  wave_id: string;
  device_id: string;
  station: string;
  /** 首个通道 id，兼容旧消费方；完整清单看 channel_ids。 */
  channel_id: string;
  channel_ids: string[];
  channel_count: number;
  file_base: string;
  format: string;
  sample_count: number;
  sample_rate_hz: number;
  start_at: string;
  cfg: string;
  dat: string;
  cfg_digest: string;
  dat_digest: string;
  caliber: string;
};

/** 导出文件名由服务端的 file_base 决定，保证 .cfg / .dat 成对同名。 */
export function comtradeFileName(fileBase: string, part: ComtradePart): string {
  const base = (fileBase || "").trim() || "wave";
  return `${base}.${part}`;
}

function rateLabel(hz: number): string {
  if (hz >= 1_000_000) return `${trim(hz / 1_000_000)} MHz`;
  if (hz >= 1_000) return `${trim(hz / 1_000)} kHz`;
  return `${trim(hz)} Hz`;
}

function trim(value: number): string {
  return value.toFixed(3).replace(/\.?0+$/, "");
}

/** 导出成功后的提示：厂站、通道数、点数、采样率、起点，够运维确认导的是哪一份。 */
export function comtradeHeadline(info: ComtradeInfo): string {
  const station = info.station || info.device_id;
  const rate = info.sample_rate_hz > 0 ? rateLabel(info.sample_rate_hz) : "采样率未知";
  const start = info.start_at ? info.start_at.replace("T", " ").replace("Z", "") : "起点未知";
  const channels = info.channel_count ?? (info.channel_ids?.length || 1);
  const channelLabel = channels > 1 ? ` · ${channels} 通道（${info.channel_ids.join("/")}）` : "";
  return `已导出 COMTRADE 文件：${station}${channelLabel} · ${info.sample_count} 点 · ${rate} · 起点 ${start}`;
}

/** 导出前先挡掉「后端一定会拒绝」的波形，避免把 422 当成功提示。 */
export function comtradeBlockReason(row: {
  channel_count?: number | null;
  sample_rate_hz?: number | null;
}): string | null {
  const channels = row.channel_count ?? 0;
  if (!channels) return "通道数未知：这条波形的台账信息不全，补齐通道后才能封装";
  if (row.sample_rate_hz == null || row.sample_rate_hz <= 0) return "缺少采样率，生成不了 COMTRADE 的时间列";
  // 多通道已支持：按点交错拆列导出，不再在前端拦截。样点串长度对不上的情况只有
  // 入库数据本身不完整时才会出现，交给后端 422 sample_layout_mismatch 说明。
  return null;
}
