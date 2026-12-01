import { readableLineName } from "../shared/displayNames.ts";
export type FaultSource = "realtime" | "history";
export const REALTIME_FAULT_WINDOW_MS = 24 * 60 * 60 * 1000;
export function faultLineLabel(stationPair: string | undefined, line: unknown): string {
  return stationPair?.trim() || readableLineName(line);
}
export function faultSourceQuery(source: FaultSource, database: string | null, offset = 0, startAt = "", endAt = "", now = Date.now()) {
  const query = new URLSearchParams({ offset: String(source === "realtime" ? 0 : offset), limit: "50" });
  if (database) query.set("database_id", database);
  if (source === "realtime") query.set("start_at", new Date(now - REALTIME_FAULT_WINDOW_MS).toISOString());
  if (source === "history") {
    for (const [key, value] of [["start_at", startAt], ["end_at", endAt]]) {
      const date = new Date(value);
      if (value && Number.isFinite(date.getTime())) query.set(key, date.toISOString());
    }
  }
  return query.toString();
}
export function comtradePolicyBody(enabled: boolean, destination: string, kinds: string[]) { return { enabled, destination: destination.trim(), kinds }; }
