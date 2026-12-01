/**
 * 总览三维地图真实故障线路高亮与落点推导纯逻辑。
 *
 * 严格约束：仅真实故障记录涉及的线路才会标红，无故障或非宁夏库时全网保持常态配色。
 */

export type MapFaultRecord = {
  record_id: string;
  line_id?: string | null;
  distance_a_km: number | null;
  distance_b_km?: number | null;
  status?: string | null;
  occurred_at?: string;
};

export type MapFaultMarker = {
  recordId: string;
  lineId: string;
  /** 沿线路从 M(A) 端到 N(B) 端的相对位置比例，范围 [0, 1]。 */
  ratio: number;
};

export type MapFaultState = {
  /** 当前存在真实故障的线路 ID 集合。 */
  faultLineIds: Set<string>;
  /** 最新一条具备有效双端距离的真实故障落点（用于光环定位）。 */
  latestFaultMarker: MapFaultMarker | null;
};

const INACTIVE_STATUSES = new Set(["dismissed", "false_alarm", "cancelled", "confirmed", "archived"]);

/** 仅实时库中未查看且未复核归档的有效真实故障才在三维地图上显示红线与行波动效。 */
export function isActiveRealFault(record: MapFaultRecord | null | undefined): record is MapFaultRecord {
  if (!record || !record.line_id || !record.line_id.trim()) return false;
  const status = (record.status ?? "").trim().toLowerCase();
  if (status && INACTIVE_STATUSES.has(status)) return false;
  return true;
}

/** 每条线路由最近一次有效故障决定提示状态，查看后不回退到历史故障。 */
export function selectUnviewedLineFaults<T extends MapFaultRecord>(
  records: readonly T[],
  viewed: ReadonlySet<string>,
): T[] {
  const ordered = records.filter(isActiveRealFault).sort((a, b) =>
    (b.occurred_at ?? "").localeCompare(a.occurred_at ?? ""),
  );
  const seenLines = new Set<string>();
  return ordered.filter(record => {
    const lineId = record.line_id!.trim();
    if (seenLines.has(lineId)) return false;
    seenLines.add(lineId);
    return !viewed.has(record.record_id);
  });
}

/**
 * 从当前地区真实故障列表提取需要标红的线路集合与最新故障点比例。
 */
export function resolveMapFaultState(
  records: readonly MapFaultRecord[] | undefined,
  showNingxiaFault: boolean,
): MapFaultState {
  const faultLineIds = new Set<string>();
  let latestFaultMarker: MapFaultMarker | null = null;
  if (!showNingxiaFault || !records || records.length === 0) {
    return { faultLineIds, latestFaultMarker };
  }

  for (const record of records) {
    if (!isActiveRealFault(record)) continue;
    const lineId = record.line_id!.trim();
    faultLineIds.add(lineId);

    if (!latestFaultMarker) {
      const m = record.distance_a_km;
      const n = record.distance_b_km;
      if (
        m != null &&
        n != null &&
        Number.isFinite(m) &&
        Number.isFinite(n) &&
        m >= 0 &&
        n >= 0 &&
        m + n > 0
      ) {
        const ratio = Math.min(1, Math.max(0, m / (m + n)));
        latestFaultMarker = {
          recordId: record.record_id,
          lineId,
          ratio,
        };
      }
    }
  }

  return { faultLineIds, latestFaultMarker };
}

/**
 * 判断一条三维地图走廊（可能包含多回成员线路）是否命中真实故障集合。
 */
export function corridorMatchesFault(
  corridorLineId: string | undefined,
  memberLineIds: readonly string[] | undefined,
  faultLineIds: ReadonlySet<string>,
): boolean {
  if (faultLineIds.size === 0) return false;
  if (corridorLineId && faultLineIds.has(corridorLineId)) return true;
  if (memberLineIds && memberLineIds.some((id) => faultLineIds.has(id))) return true;
  return false;
}
