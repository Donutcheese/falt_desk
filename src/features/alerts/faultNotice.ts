export type FaultNotice = {
  recordId: string;
  databaseId: string;
  lineName: string;
  deviceId: string;
  occurredAt: string;
  faultType: string;
  distanceKm: number | null;
};

export function acceptFaultNotice(
  item: { type?: string; payload?: Record<string, unknown> },
  seen: Set<string>,
  currentDatabaseId: string | null,
): FaultNotice | null {
  if (item.type !== "fault.changed" || !item.payload) return null;
  if (item.payload.demonstrated === true) return null;
  const recordId = typeof item.payload.record_id === "string" ? item.payload.record_id : "";
  const databaseId = typeof item.payload.database_id === "string" ? item.payload.database_id : "";
  if (!recordId || !databaseId) return null;
  if (currentDatabaseId && databaseId !== currentDatabaseId) return null;
  if (seen.has(recordId)) return null;
  const distance = item.payload.distance_from_a_km;
  return {
    recordId,
    databaseId,
    lineName: typeof item.payload.line_name === "string" ? item.payload.line_name : "",
    deviceId: typeof item.payload.device_id === "string" ? item.payload.device_id : "",
    occurredAt: typeof item.payload.occurred_at === "string" ? item.payload.occurred_at : "",
    faultType: typeof item.payload.fault_type === "string" ? item.payload.fault_type : "未判定",
    distanceKm: typeof distance === "number" && Number.isFinite(distance) ? distance : null,
  };
}
