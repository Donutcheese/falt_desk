/**
 * docx 段 39：装置工况实时库（线路电流、电池、机箱温度、电源）。
 *
 * 口径：数值保持协议原文单位（mV、℃、A），后端不做换算，前端也不做「看起来更顺眼」的换算——
 * 现场核对时要能和装置报文逐字节对上。
 */

export type DeviceWorkingStatus = {
  device_id: string;
  clock: string;
  power_source: number;
  battery_mv: number;
  temperature_c: number;
  current_a: number;
  record_count: number;
  updated_at: string;
};

export type DeviceWorkingStatusList = {
  records: DeviceWorkingStatus[];
  total: number;
  limit: number;
  caliber?: string;
};

/** 电源代码（表 G.30 第 13 字节）：只认已知取值，其余原样显示代码而不是猜。 */
export function powerSourceLabel(code: number | null | undefined): string {
  if (code === 1) return "主电源";
  if (code === 2) return "备用电池";
  if (code === 0) return "未知";
  if (code === null || code === undefined) return "—";
  return `电源代码 ${code}`;
}

export function batteryText(mv: number | null | undefined): string {
  if (mv === null || mv === undefined) return "—";
  return `${mv} mV`;
}

export function temperatureText(c: number | null | undefined): string {
  if (c === null || c === undefined) return "—";
  return `${c} ℃`;
}

export function currentText(a: number | null | undefined): string {
  if (a === null || a === undefined) return "—";
  return `${a} A`;
}

/** 面板抬头：条数与口径一起说清，避免把「没有装置上报」误读成「没有装置」。 */
export function realtimeHeadline(list: DeviceWorkingStatusList | null): string {
  if (!list) return "装置实时状态未加载";
  if (list.records.length === 0) {
    return "还没有装置上报过工况：装置发出工况报文（0x05/0x05）后这里才会出现数据。";
  }
  const latest = list.records
    .map((item) => item.updated_at)
    .filter(Boolean)
    .sort()
    .at(-1);
  const tail = latest ? `最近一次落库 ${latest}` : "落库时间未知";
  return `${list.records.length} 台装置有实时工况（最多显示 ${list.limit} 台），${tail}。`;
}

/** 顶部提示语：明确这里只覆盖「装置主动上报」的量测，不替代波形与通讯日志。 */
export const REALTIME_CALIBER =
  "实时工况每台装置只留最新一次上报：电源、电池电压、机箱温度、线路电流都取自装置上报的工况报文（docx 段 39 / 表 G.30）；装置没上报的量测这里不会出现，也不会补 0。";
