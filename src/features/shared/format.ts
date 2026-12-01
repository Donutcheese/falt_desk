/** 采样率展示；未知时不造物理时间轴。 */
export function formatSampleRate(hz: number | null | undefined): string {
  if (hz == null || !Number.isFinite(hz)) return "采样率未知";
  if (hz >= 1_000_000) return `${trim3(hz / 1_000_000)} MHz`;
  if (hz >= 1_000) return `${trim3(hz / 1_000)} kHz`;
  return `${trim3(hz)} Hz`;
}

function trim3(value: number): string {
  return value.toFixed(3).replace(/\.?0+$/, "");
}

export function formatDistanceKm(value: number | null | undefined): string {
  if (value == null || !Number.isFinite(value)) return "—";
  return value.toFixed(3);
}

export function formatConfidence(value: number | null | undefined): string {
  if (value == null || !Number.isFinite(value)) return "—";
  return value.toFixed(2);
}

export function formatTimestamp(iso: string | null | undefined): string {
  if (!iso) return "—";
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return iso;
  const pad = (n: number, w = 2) => String(n).padStart(w, "0");
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}.${pad(date.getMilliseconds(), 3)}`;
}

export function indexToTimeMs(index: number, rateHz: number | null | undefined): string | null {
  if (rateHz == null || !Number.isFinite(rateHz) || rateHz <= 0) return null;
  const ms = (index / rateHz) * 1000;
  if (ms < 1) return `${(ms * 1000).toFixed(3)} µs`;
  return `${ms.toFixed(3)} ms`;
}

export function deltaTimeMs(
  indexA: number,
  indexB: number,
  rateHz: number | null | undefined,
): string | null {
  if (rateHz == null || !Number.isFinite(rateHz) || rateHz <= 0) return null;
  const ms = ((indexB - indexA) / rateHz) * 1000;
  const abs = Math.abs(ms);
  if (abs < 1) return `${(ms * 1000).toFixed(3)} µs`;
  return `${ms.toFixed(3)} ms`;
}
