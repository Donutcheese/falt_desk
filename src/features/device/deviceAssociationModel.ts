/**
 * 设备关联与台账推导纯逻辑模块。
 *
 * 业务流程：先手输设备 ID（支持未上报设备预登记） -> 选择线路 -> 选择场站 -> 选择相位，
 * 端点（A=M 端 / B=N 端）与场站号均优先从当前地区线路台账及已有设备台账自动推导，
 * 严格保持地区隔离（仅宁夏地区允许使用宁夏全网拓扑台账补齐端点/站号）。
 */
import { NETWORK_LINES, NETWORK_STATIONS } from "../ningxia-map/network/fullNetworkData.ts";
import { parseBranchRecords } from "../result/branchOptions.ts";

export type RecordRow = Record<string, unknown>;
export type EndpointCode = "A" | "B";
export type PhaseCode = "A" | "B" | "C";

export type StationLedgerOption = {
  /** 唯一选择键（格式：`A::站名` 或 `B::站名`，兼容两端同名极端情况）。 */
  key: string;
  endpoint: EndpointCode;
  endpointLabel: "M 端" | "N 端";
  stationName: string;
  stationNo: number | null;
  stationNoSource: "branch" | "region_ledger" | "ningxia_ledger" | "missing";
};

export type LedgerBranch = {
  branch_id: string;
  label: string;
  length_km: number | null;
  wave_speed_km_per_ms: number | null;
  stations: StationLedgerOption[];
};

export type DeviceStatusKind = "registered" | "observed_unregistered" | "pre_register";

export type PairingSummary = {
  mDevices: string[];
  nDevices: string[];
  ready: boolean;
  mStationName: string;
  nStationName: string;
};

function toText(value: unknown): string {
  return typeof value === "string" || typeof value === "number" ? String(value).trim() : "";
}

function toPositiveInt(value: unknown): number | null {
  if (typeof value === "number" && Number.isInteger(value) && value > 0) return value;
  if (typeof value === "string" && /^\d+$/.test(value.trim())) {
    const parsed = Number(value.trim());
    return Number.isSafeInteger(parsed) && parsed > 0 ? parsed : null;
  }
  return null;
}

const NINGXIA_STATION_BY_RTU = new Map(NETWORK_STATIONS.map((s) => [s.rtu, s]));
const NINGXIA_STATION_BY_NAME = new Map(NETWORK_STATIONS.map((s) => [s.name, s]));
const NINGXIA_LINE_BY_ID = new Map(NETWORK_LINES.map((l) => [l.lineId, l]));

/**
 * 构建当前地区线路台账选项，自动推导每条线路 M/N 端场站与站号。
 */
export function buildLedgerBranches(
  rawBranches: readonly RecordRow[],
  existingDevices: readonly RecordRow[],
  useNingxiaLedger: boolean,
): LedgerBranch[] {
  const knownNames = useNingxiaLedger
    ? new Map(NETWORK_LINES.map((line) => [line.lineId, line.name]))
    : undefined;
  const parsed = parseBranchRecords([...rawBranches], knownNames);

  // 从当前地区已有设备台账建立 (line_id + endpoint) -> station_name / station_no 映射（保持地区隔离）
  const stationNoByLineEnd = new Map<string, number>();
  const stationNameByLineEnd = new Map<string, string>();
  const stationNoByName = new Map<string, number>();
  for (const dev of existingDevices) {
    const lid = toText(dev.line_id);
    const ep = toText(dev.endpoint);
    const sname = toText(dev.station_name);
    if (lid && (ep === "A" || ep === "B") && sname && !stationNameByLineEnd.has(`${lid}::${ep}`)) {
      stationNameByLineEnd.set(`${lid}::${ep}`, sname);
    }
    const sno = toPositiveInt(dev.station_no);
    if (sno === null) continue;
    if (lid && (ep === "A" || ep === "B") && !stationNoByLineEnd.has(`${lid}::${ep}`)) {
      stationNoByLineEnd.set(`${lid}::${ep}`, sno);
    }
    if (sname && !stationNoByName.has(sname)) {
      stationNoByName.set(sname, sno);
    }
  }

  return parsed.map((branch, idx) => {
    const raw = rawBranches[idx] ?? {};
    const nxLine = useNingxiaLedger ? NINGXIA_LINE_BY_ID.get(branch.branch_id) : undefined;
    const nxM = nxLine ? NINGXIA_STATION_BY_RTU.get(nxLine.m) : undefined;
    const nxN = nxLine ? NINGXIA_STATION_BY_RTU.get(nxLine.n) : undefined;

    const mStation =
      branch.m_station ||
      toText(raw.m_station) ||
      stationNameByLineEnd.get(`${branch.branch_id}::A`) ||
      nxM?.name ||
      "";
    const nStation =
      branch.n_station ||
      toText(raw.n_station) ||
      stationNameByLineEnd.get(`${branch.branch_id}::B`) ||
      nxN?.name ||
      "";

    const resolveEndpoint = (
      endpoint: EndpointCode,
      stationName: string,
      rawNoCandidates: unknown[],
      nxStation: (typeof NETWORK_STATIONS)[number] | undefined,
    ): StationLedgerOption | null => {
      if (!stationName) return null;
      const endpointLabel = endpoint === "A" ? "M 端" : "N 端";

      for (const candidate of rawNoCandidates) {
        const parsedNo = toPositiveInt(candidate);
        if (parsedNo !== null) {
          return {
            key: `${endpoint}::${stationName}`,
            endpoint,
            endpointLabel,
            stationName,
            stationNo: parsedNo,
            stationNoSource: "branch",
          };
        }
      }

      const fromRegion =
        stationNoByLineEnd.get(`${branch.branch_id}::${endpoint}`) ??
        stationNoByName.get(stationName) ??
        null;
      if (fromRegion !== null) {
        return {
          key: `${endpoint}::${stationName}`,
          endpoint,
          endpointLabel,
          stationName,
          stationNo: fromRegion,
          stationNoSource: "region_ledger",
        };
      }

      if (useNingxiaLedger) {
        const fromNx = nxStation?.stationNo ?? NINGXIA_STATION_BY_NAME.get(stationName)?.stationNo ?? null;
        if (fromNx !== null) {
          return {
            key: `${endpoint}::${stationName}`,
            endpoint,
            endpointLabel,
            stationName,
            stationNo: fromNx,
            stationNoSource: "ningxia_ledger",
          };
        }
      }

      return {
        key: `${endpoint}::${stationName}`,
        endpoint,
        endpointLabel,
        stationName,
        stationNo: null,
        stationNoSource: "missing",
      };
    };

    const stations: StationLedgerOption[] = [];
    const optM = resolveEndpoint(
      "A",
      mStation,
      [raw.m_station_no, raw.m_rtu_no, raw.station_a_no, raw.a_station_no],
      nxM,
    );
    const optN = resolveEndpoint(
      "B",
      nStation,
      [raw.n_station_no, raw.n_rtu_no, raw.station_b_no, raw.b_station_no],
      nxN,
    );
    if (optM) stations.push(optM);
    if (optN) stations.push(optN);

    return {
      branch_id: branch.branch_id,
      label: branch.label,
      length_km: branch.length_km ?? nxLine?.lengthKm ?? null,
      wave_speed_km_per_ms: branch.wave_speed_km_per_ms,
      stations,
    };
  });
}

/** 根据线路和已选场站键推导端点与站号；若原设备已有登记端点/站名可自动定位选项。 */
export function matchStationOption(
  branch: LedgerBranch | undefined,
  preferredKey: string,
  fallbackEndpoint?: string,
  fallbackStationName?: string,
): StationLedgerOption | null {
  if (!branch || !branch.stations.length) return null;
  if (preferredKey) {
    const exact = branch.stations.find((item) => item.key === preferredKey);
    if (exact) return exact;
  }
  if (fallbackEndpoint === "A" || fallbackEndpoint === "B") {
    const byEnd = branch.stations.find((item) => item.endpoint === fallbackEndpoint);
    if (byEnd) return byEnd;
  }
  if (fallbackStationName) {
    const byName = branch.stations.find((item) => item.stationName === fallbackStationName);
    if (byName) return byName;
  }
  return branch.stations[0] ?? null;
}

/** 判断手输设备 ID 当前状态：已登记 / 已上报待关联 / 未上报预登记（均允许保存写入）。 */
export function classifyDeviceStatus(
  deviceId: string,
  existingDevices: readonly RecordRow[],
  observedIds: readonly string[],
): DeviceStatusKind {
  const id = deviceId.trim();
  if (!id) return "pre_register";
  if (existingDevices.some((row) => toText(row.device_id) === id)) return "registered";
  if (observedIds.includes(id)) return "observed_unregistered";
  return "pre_register";
}

/** 规范化并校验待写入的设备关联负载（允许未上报设备写入）。 */
export function buildAssociationPayload(params: {
  priorRecord?: RecordRow | null;
  deviceId: string;
  branch: LedgerBranch | undefined;
  station: StationLedgerOption | null;
  phase: PhaseCode;
}): { ok: true; record: RecordRow; deviceId: string } | { ok: false; reason: string } {
  const deviceId = params.deviceId.trim();
  if (!deviceId) return { ok: false, reason: "请先输入设备 ID。" };
  if (/\s/.test(deviceId)) return { ok: false, reason: "设备 ID 不能包含空格。" };
  if (!params.branch) return { ok: false, reason: "请选择所属线路。" };
  if (!params.station) return { ok: false, reason: "请选择该线路对应的场站。" };
  if (!["A", "B", "C"].includes(params.phase)) return { ok: false, reason: "请选择有效相位（A/B/C）。" };

  const stationNo = params.station.stationNo;
  if (stationNo === null) {
    return { ok: false, reason: "当前地区台账未包含该场站站号，请先完善地区台账。" };
  }

  const record: RecordRow = {
    ...(params.priorRecord ?? {}),
    device_id: deviceId,
    line_id: params.branch.branch_id,
    line_name: params.branch.label,
    endpoint: params.station.endpoint,
    station_name: params.station.stationName,
    station_no: stationNo,
    phase: params.phase,
  };
  return { ok: true, record, deviceId };
}

/** 计算指定线路 + 相位在当前地区的同相双端配对就绪情况（包含当前正在编辑的预览）。 */
export function summarizeLinePhasePairing(
  branch: LedgerBranch | undefined,
  phase: PhaseCode,
  existingDevices: readonly RecordRow[],
  pendingDraft?: { deviceId: string; endpoint: EndpointCode } | null,
): PairingSummary | null {
  if (!branch) return null;
  const mStationName = branch.stations.find((s) => s.endpoint === "A")?.stationName ?? "M 端";
  const nStationName = branch.stations.find((s) => s.endpoint === "B")?.stationName ?? "N 端";
  const mSet = new Set<string>();
  const nSet = new Set<string>();
  const pendingId = pendingDraft?.deviceId.trim() ?? "";

  for (const row of existingDevices) {
    const did = toText(row.device_id);
    if (!did || did === pendingId) continue;
    if (toText(row.line_id) !== branch.branch_id) continue;
    if (toText(row.phase) !== phase) continue;
    const ep = toText(row.endpoint);
    if (ep === "A") mSet.add(did);
    else if (ep === "B") nSet.add(did);
  }
  if (pendingId && pendingDraft) {
    if (pendingDraft.endpoint === "A") mSet.add(pendingId);
    else nSet.add(pendingId);
  }
  return {
    mDevices: [...mSet],
    nDevices: [...nSet],
    ready: mSet.size > 0 && nSet.size > 0,
    mStationName,
    nStationName,
  };
}
