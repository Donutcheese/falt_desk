/** §12：波速校验与来源（无默认值）。 */

export type WaveSpeedSource = "empty" | "branch" | "manual";

export function parsePositiveSpeed(text: string): number | null {
  const trimmed = text.trim();
  if (!trimmed) return null;
  const n = Number(trimmed);
  if (!Number.isFinite(n) || n <= 0) return null;
  return n;
}

export function waveSpeedSourceLabel(source: WaveSpeedSource): string {
  if (source === "branch") return "支路配置";
  if (source === "manual") return "人工填写";
  return "未填写";
}

export function waveSpeedBlockReason(speedText: string): string | null {
  if (!speedText.trim()) return "请填写波速（km/ms）；支路未配置波速时不能为空。";
  if (parsePositiveSpeed(speedText) == null) return "波速须为大于 0 的数值（km/ms）。";
  return null;
}
