/** 从 fault 详情 waves / wave_file_ids 字段解析 wave_id 列表。 */
export function parseWaveIds(raw: unknown): string[] {
  const ids = new Set<string>();
  function visit(value: unknown, depth: number) {
    if (depth > 8 || value == null) return;
    if (typeof value === "string") {
      const text = value.trim(); if (!text) return;
      if (text.startsWith("[") || text.startsWith("{")) { try { visit(JSON.parse(text), depth + 1); } catch { /* 畸形关联不作为录波ID发送。 */ } return; }
      ids.add(text); return;
    }
    if (Array.isArray(value)) { value.forEach(item => visit(item, depth + 1)); return; }
    if (typeof value === "object") {
      const entry = value as Record<string, unknown>;
      if (typeof entry.wave_id === "string") { visit(entry.wave_id, depth + 1); return; }
      if (typeof entry.id === "string") { visit(entry.id, depth + 1); return; }
      Object.values(entry).forEach(item => visit(item, depth + 1));
    }
  }
  visit(raw, 0);
  return [...ids];
}
