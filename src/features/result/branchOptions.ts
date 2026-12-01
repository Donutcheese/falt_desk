/** 从 GET /api/v1/parameters/branches 解析支路（含可选波速）。 */

export type BranchOption = {
  branch_id: string;
  label: string;
  storedName?: string;
  length_km: number | null;
  wave_speed_km_per_ms: number | null;
  m_station?: string;
  n_station?: string;
};

export function parseBranchRecords(records: Record<string, unknown>[], knownNames: ReadonlyMap<string, string> = new Map()): BranchOption[] {
  return records.map((row) => {
    const id = String(row.branch_id ?? row.id ?? "");
    const name = String(row.name ?? "").trim();
    const chinese = [name, row.line_name, row.trunk_name, knownNames.get(id)].find(value => typeof value === "string" && /[\u3400-\u9fff]/.test(value));
    const stations = [row.m_station, row.n_station].filter(value => typeof value === "string" && /[\u3400-\u9fff]/.test(value));
    const lengthRaw = row.length_km;
    const length_km =
      typeof lengthRaw === "number"
        ? lengthRaw
        : typeof lengthRaw === "string" && lengthRaw.trim()
          ? Number(lengthRaw)
          : null;
    const speedRaw = row.wave_speed_km_per_ms;
    const wave_speed_km_per_ms =
      typeof speedRaw === "number"
        ? speedRaw
        : typeof speedRaw === "string" && speedRaw.trim()
          ? Number(speedRaw)
          : null;
    return {
      branch_id: id,
      label: typeof chinese === "string" ? chinese : stations.length === 2 ? stations.join("—") : "未登记线路名称",
      ...(name && name !== chinese ? { storedName: name } : {}),
      ...((typeof row.m_station === "string" && row.m_station.trim()) ? { m_station: row.m_station.trim() } : {}),
      ...((typeof row.n_station === "string" && row.n_station.trim()) ? { n_station: row.n_station.trim() } : {}),
      length_km: length_km != null && Number.isFinite(length_km) ? length_km : null,
      wave_speed_km_per_ms:
        wave_speed_km_per_ms != null && Number.isFinite(wave_speed_km_per_ms) && wave_speed_km_per_ms > 0
          ? wave_speed_km_per_ms
          : null,
    };
  });
}
