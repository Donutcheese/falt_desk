import type { Tone } from "../state/operational.ts";

/** docx 段 48：未完成配对组包的波形超过 TTL 后弹出 FIFO 的留痕。 */
export type PairingEviction = {
  wave_id: string;
  device_id: string;
  line_id: string | null;
  line_name: string | null;
  received_at: string;
  waited_seconds: number;
  evicted_at: string;
  reason: string;
  requeued_at: string | null;
  requeued_by: string | null;
};

export type PairingEvictionPage = {
  records: PairingEviction[];
  total: number;
  offset: number;
  limit: number;
  ttl_seconds: number;
  sweep_interval_seconds: number;
  caliber: string;
};

export type PairingSweepResult = {
  ttl_seconds: number;
  scanned: number;
  evicted: number;
  waiting: number;
  unparsed: number;
  items: PairingEviction[];
  generated_at: string;
  caliber: string;
};

/** 等待时长的人类可读写法：超过 1 小时按小时，否则按分钟。 */
export function waitedLabel(seconds: number): string {
  if (!Number.isFinite(seconds) || seconds < 0) return "—";
  if (seconds >= 3600) {
    const hours = seconds / 3600;
    const text = hours >= 100 ? hours.toFixed(0) : hours.toFixed(1).replace(/\.0$/, "");
    return `${text} 小时`;
  }
  if (seconds >= 60) return `${Math.floor(seconds / 60)} 分钟`;
  return `${Math.floor(seconds)} 秒`;
}

/** TTL 文案：86400 → 「24 小时」。 */
export function ttlLabel(seconds: number): string {
  if (!Number.isFinite(seconds) || seconds <= 0) return "—";
  if (seconds % 3600 === 0) return `${seconds / 3600} 小时`;
  if (seconds % 60 === 0) return `${seconds / 60} 分钟`;
  return `${seconds} 秒`;
}

/** 清退记录状态：人工重新入队过就和仍然被弹出区分开。 */
export function evictionStateLabel(row: PairingEviction): { text: string; tone: Tone } {
  if (row.requeued_at) return { text: "已重新入队", tone: "normal" };
  return { text: "已移出等待队列", tone: "warning" };
}

/** 手动清退后的提示文案。 */
export function sweepHeadline(result: PairingSweepResult): string {
  if (result.evicted > 0) {
    return `清退 ${result.evicted} 条超时还没配上对的波形（等待上限 ${ttlLabel(result.ttl_seconds)}），剩余 ${result.waiting} 条仍在等待配对。`;
  }
  if (result.waiting > 0) {
    return `本次没有需要清退的波形：${result.waiting} 条还在等待时限内，继续等配对。`;
  }
  return "当前没有等着配对的波形。";
}
