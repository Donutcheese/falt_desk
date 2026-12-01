/**
 * docx 817 段 237「7×24 小时不间断稳定运行，数据处理延迟≤1 秒」的前端读取与判定。
 *
 * 口径与后端一致：
 * - `upload` 是「采集端发送 → 平台可查询」的滑动窗口统计；
 * - `process` 是平台内从收到请求（含过载排队）到落库的耗时；
 * - `within_slo` 由上报延迟 p95 与 `slo_ms` 比较得出，样本不足时后端返回 `null`，
 *   界面按「待确认」显示，绝不把没有样本说成达标。
 */
import type { Tone } from "../state/operational.ts";

export type LatencySeries = {
  samples: number;
  total: number;
  p50_ms: number | null;
  p95_ms: number | null;
  max_ms: number | null;
  last_ms: number | null;
};

export type IngestLatency = {
  available: boolean;
  slo_ms: number;
  window: number;
  upload: LatencySeries;
  process: LatencySeries;
  within_slo: boolean | null;
  uptime_seconds?: number;
  started_at?: string;
  caliber?: string;
};

function readSeries(value: unknown): LatencySeries | undefined {
  if (!value || typeof value !== "object" || Array.isArray(value)) return undefined;
  const raw = value as Record<string, unknown>;
  if (typeof raw.samples !== "number") return undefined;
  const num = (key: string) => (typeof raw[key] === "number" ? (raw[key] as number) : null);
  return {
    samples: raw.samples,
    total: typeof raw.total === "number" ? raw.total : raw.samples,
    p50_ms: num("p50_ms"),
    p95_ms: num("p95_ms"),
    max_ms: num("max_ms"),
    last_ms: num("last_ms"),
  };
}

/** 从 `/api/v1/health` 响应里读延迟摘要；字段缺失或结构不对返回 undefined。 */
export function readLatency(body: unknown): IngestLatency | undefined {
  if (!body || typeof body !== "object" || Array.isArray(body)) return undefined;
  const raw = (body as Record<string, unknown>).latency;
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return undefined;
  const source = raw as Record<string, unknown>;
  if (typeof source.slo_ms !== "number") return undefined;
  const upload = readSeries(source.upload);
  const process = readSeries(source.process);
  if (!upload || !process) return undefined;
  return {
    available: source.available === true,
    slo_ms: source.slo_ms,
    window: typeof source.window === "number" ? source.window : upload.samples,
    upload,
    process,
    within_slo: typeof source.within_slo === "boolean" ? source.within_slo : null,
    uptime_seconds: typeof source.uptime_seconds === "number" ? source.uptime_seconds : undefined,
    started_at: typeof source.started_at === "string" ? source.started_at : undefined,
    caliber: typeof source.caliber === "string" ? source.caliber : undefined,
  };
}

/** 把秒数说成人话，供「连续运行」展示用。 */
export function formatUptime(seconds: number | undefined): string {
  if (typeof seconds !== "number" || !Number.isFinite(seconds) || seconds < 0) return "未知";
  const total = Math.floor(seconds);
  const days = Math.floor(total / 86_400);
  const hours = Math.floor((total % 86_400) / 3_600);
  const minutes = Math.floor((total % 3_600) / 60);
  if (days > 0) return `${days} 天 ${hours} 小时`;
  if (hours > 0) return `${hours} 小时 ${minutes} 分`;
  return `${minutes} 分`;
}

/** 运行总览「入库延迟」检查项：没样本 → 待确认；超 1 秒 → 需关注；否则正常。 */
export function latencyCheck(status: IngestLatency | undefined): { tone: Tone; detail: string } {
  if (!status) {
    return { tone: "unknown", detail: "尚无入库延迟信息（接口未返回 latency 字段）" };
  }
  const slo = status.slo_ms;
  const p95 = status.upload.p95_ms;
  if (!status.available || p95 === null) {
    return {
      tone: "unknown",
      detail: `还没有入库延迟样本；${slo} ms 约束待确认（窗口 ${status.window} 次）`,
    };
  }
  const processP95 = status.process.p95_ms;
  const processText = processP95 === null ? "处理耗时待采样" : `处理 p95 ${processP95} ms`;
  if (status.within_slo === false) {
    return {
      tone: "warning",
      detail: `上报延迟 p95 ${p95} ms，已超过 ${slo} ms 约束（${processText}，窗口 ${status.upload.samples} 次）`,
    };
  }
  if (status.within_slo === true) {
    return {
      tone: "normal",
      detail: `上报延迟 p95 ${p95} ms、${processText}，在 ${slo} ms 约束内（窗口 ${status.upload.samples} 次）`,
    };
  }
  return {
    tone: "unknown",
    detail: `延迟样本不足，未判定是否满足 ${slo} ms 约束（窗口 ${status.upload.samples} 次）`,
  };
}

/** 延迟面板/提示行的一句话结论。 */
export function latencyHeadline(status: IngestLatency | undefined): string {
  if (!status) return "正在读取入库延迟…";
  if (!status.available || status.upload.p95_ms === null) {
    return `尚未采样（约束 ${status.slo_ms} ms）；入库一次后即可看到分位数`;
  }
  const verdict = status.within_slo === false ? "超出约束" : status.within_slo === true ? "满足约束" : "样本不足";
  return `上报 p95 ${status.upload.p95_ms} ms / 处理 p95 ${status.process.p95_ms ?? "—"} ms，${verdict}（约束 ${status.slo_ms} ms，窗口 ${status.upload.samples} 次）`;
}
