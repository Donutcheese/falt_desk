import type { FaultRecord as ApiFaultRecord, WaveRecord as ApiWaveRecord } from "../shared/types.ts";
import { parseWaveIds } from "../shared/parseWaveIds.ts";
import { readableEnum, readableLineName } from "../shared/displayNames.ts";
import { formatTimestamp } from "../shared/format.ts";
import {
  TRIGGER_OFFSET_US,
  type LineTerminal,
  type SinglePhase,
  type StudioFaultRecord,
  type StudioWaveformRecord,
} from "./dsp75k.ts";
import type { RealWaveformBuffer } from "./waveBufferClient.ts";

export interface DeviceLedgerMeta {
  device_id: string;
  line_id?: string;
  line_name?: string;
  endpoint?: string;
  station_name?: string;
  station_no?: string | number;
  phase?: string;
}

export interface BranchLedgerMeta {
  branch_id: string;
  name: string;
  m_station: string;
  n_station: string;
  length_km: number | null;
  wave_speed_km_per_ms: number | null;
}

function stableSeed(id: string): number {
  let h = 2166136261;
  for (let i = 0; i < id.length; i++) {
    h ^= id.charCodeAt(i);
    h = Math.imul(h, 16777619);
  }
  return (h >>> 0) % 9973 + 101;
}

export function extractPhaseFromText(raw: string | undefined | null): SinglePhase {
  if (!raw) return "A";
  const upper = raw.toUpperCase();
  if (upper.includes("B")) return "B";
  if (upper.includes("C")) return "C";
  return "A";
}

/**
 * 解析复核备注中由后端写入的结构化人工波头校准标记：
 * [波头校准 M:#12345 N:#12456 v:296.400km/ms] 或 [波头校准 T1:#12345 T2:#12456 v:296.400km/ms]
 */
export function parseCalibrationTagFromNote(note: string | undefined | null): {
  markerA?: number;
  markerB?: number;
  velocityKmPerMs?: number;
} | null {
  if (!note) return null;
  const dual = /\[波头校准\s+M:#(\d+)\s+N:#(\d+)\s+v:([\d.]+)km\/ms\]/.exec(note);
  if (dual) {
    return {
      markerA: Number(dual[1]),
      markerB: Number(dual[2]),
      velocityKmPerMs: Number(dual[3]),
    };
  }
  const single = /\[波头校准\s+T1:#(\d+)\s+T2:#(\d+)\s+v:([\d.]+)km\/ms\]/.exec(note);
  if (single) {
    return {
      markerA: Number(single[1]),
      markerB: Number(single[2]),
      velocityKmPerMs: Number(single[3]),
    };
  }
  return null;
}

/**
 * 计算自适应基准微秒偏移 anchorOffsetUs，使得：
 * 1) 对于 75k 点（波头约在 #25,000 附近）自动对齐到 20,000 μs；
 * 2) 对于 1k / 16k 点等任意长度真实录波，自动对齐到波头前方约 100 μs 处，
 *    使默认 350 μs 突变窗精准包裹真实波头，且 absIdx = round((anchorOffsetUs + relUs) * srMhz) 双向零误差还原整数样点。
 */
export function computeAdaptiveAnchorUs(
  sampleCount: number,
  sampleRateMhz: number,
  primaryIdx: number | null,
  secondaryIdx?: number | null,
): number {
  const sr = Math.max(0.05, sampleRateMhz);
  const totalUs = sampleCount / sr;
  if (totalUs <= 360) return 0;

  const pUs = primaryIdx != null && primaryIdx >= 0 ? primaryIdx / sr : null;
  const sUs = secondaryIdx != null && secondaryIdx >= 0 ? secondaryIdx / sr : null;
  const minWaveUs =
    pUs != null && sUs != null ? Math.min(pUs, sUs) : (pUs ?? sUs ?? totalUs * 0.33);

  // 若录波接近标准 60ms COMTRADE 且波头落在 [20005 .. 20330 μs]，优先使用标准 20000 μs 触发点
  if (
    totalUs >= 40000 &&
    minWaveUs >= TRIGGER_OFFSET_US + 5 &&
    (pUs ?? minWaveUs) <= TRIGGER_OFFSET_US + 335 &&
    (sUs ?? minWaveUs) <= TRIGGER_OFFSET_US + 335
  ) {
    return TRIGGER_OFFSET_US;
  }

  const rawAnchor = Math.max(0, Math.min(totalUs - 350, minWaveUs - 105));
  // 对齐到整数采样点对应的微秒，确保整数样点双向无损映射
  const anchorSample = Math.max(0, Math.round(rawAnchor * sr));
  return anchorSample / sr;
}

export function estimateTowerLabel(
  distanceAKm: number | null,
  span?: Record<string, unknown> | null,
): string {
  if (span) {
    const fromTower = span.from_tower ?? span.tower_no ?? span.nearest_tower;
    const offsetM = span.offset_m ?? span.distance_from_tower_m;
    if (fromTower != null) {
      const offNum = Number(offsetM);
      const offStr =
        Number.isFinite(offNum) && offNum !== 0
          ? ` (${offNum >= 0 ? "+" : ""}${Math.round(offNum)} m)`
          : "";
      return `#${String(fromTower)} 号杆塔${offStr}`;
    }
  }
  if (distanceAKm == null || !Number.isFinite(distanceAKm)) return "待定位杆塔";
  const towerNo = Math.max(1, Math.round(distanceAKm / 0.45));
  const remM = Math.round((distanceAKm - (towerNo * 0.45)) * 1000);
  return `#${towerNo} 号杆塔 (${remM >= 0 ? "+" : ""}${remM} m)`;
}

export function adaptWaveRecord(
  wave: ApiWaveRecord,
  deviceMap: Record<string, DeviceLedgerMeta>,
  branchMap: Record<string, BranchLedgerMeta>,
  buffer?: RealWaveformBuffer | null,
  linkedFault?: ApiFaultRecord | null,
): StudioWaveformRecord {
  const dev = deviceMap[wave.device_id];
  const lineId = (wave.line_id != null ? String(wave.line_id) : dev?.line_id) ?? null;
  const branch = lineId ? branchMap[lineId] : undefined;
  const rawLine = wave.line_name || dev?.line_name || branch?.name || "未绑定线路";
  const lineName = readableLineName(rawLine);

  const terminal: LineTerminal = dev?.endpoint === "B" ? "N端" : "M端";
  const stationName =
    dev?.station_name ||
    (terminal === "M端" ? branch?.m_station : branch?.n_station) ||
    wave.device_id;
  const phase = extractPhaseFromText(dev?.phase);

  const srHz = buffer?.sampleRateHz ?? wave.sample_rate_hz ?? 1_000_000;
  const srMhz = Math.max(0.05, srHz / 1_000_000);
  const samplePoints = buffer?.sampleCount ?? wave.sample_count ?? 0;

  const calFromFault = parseCalibrationTagFromNote(linkedFault?.review_note);
  const faultSampleIdx =
    buffer?.faultSampleIndex ??
    wave.fault_sample_index ??
    (calFromFault
      ? terminal === "N端"
        ? calFromFault.markerB ?? null
        : calFromFault.markerA ?? null
      : null) ??
    // 后端未给波头下标时，用仓库 B 样条小波模极大算法的首波头；不再退回「能量最大点」（它常落在主峰而非波头）。
    (buffer ? (buffer.waveheadIndex ?? buffer.tkeoPeakIndex) : null);

  const reflectionSampleIdx =
    buffer?.reflectionSampleIndex ??
    (faultSampleIdx != null && samplePoints > 0
      ? Math.min(samplePoints - 1, faultSampleIdx + Math.max(12, Math.round(110 * srMhz)))
      : null);

  const anchorOffsetUs = computeAdaptiveAnchorUs(
    Math.max(1, samplePoints),
    srMhz,
    faultSampleIdx,
    reflectionSampleIdx,
  );

  const firstWaveUs =
    faultSampleIdx != null
      ? Math.max(0, faultSampleIdx / srMhz - anchorOffsetUs)
      : 120;
  const reflectionWaveUs =
    reflectionSampleIdx != null
      ? Math.max(firstWaveUs + 8, reflectionSampleIdx / srMhz - anchorOffsetUs)
      : Math.min(335, firstWaveUs + 110);

  let integrity: "完整" | "缺包预警" | "待组包" = "完整";
  if (wave.integrity && wave.integrity !== "complete") {
    integrity = wave.integrity.includes("pack") || wave.integrity.includes("pending") ? "待组包" : "缺包预警";
  }

  let peakCurrentKa: number | null = null;
  let snrDb: number | null = null;
  if (buffer && buffer.samples.length > 0) {
    const ratio = buffer.ratioU32 && buffer.ratioU32 > 0 ? buffer.ratioU32 : 1000;
    // 估算有效电流幅值（kA）与真实信噪比（dB）
    const rawKa = (buffer.peakAbs * (ratio / 1000)) / 1000;
    peakCurrentKa = Number((rawKa >= 0.05 ? rawKa : buffer.peakAbs / 100).toFixed(2));

    const preEnd = Math.max(8, Math.min(Math.floor(buffer.samples.length * 0.2), (faultSampleIdx ?? 64) - 8));
    let noiseSq = 0;
    for (let i = 0; i < preEnd; i++) {
      noiseSq += buffer.samples[i] * buffer.samples[i];
    }
    const rmsNoise = Math.sqrt(noiseSq / Math.max(1, preEnd));
    snrDb = Number(Math.min(52, Math.max(8, 20 * Math.log10(1 / Math.max(1e-4, rmsNoise)))).toFixed(1));
  }

  const waveWithClock = wave as ApiWaveRecord & { clock_text?: string | null; gps_valid?: boolean };

  return {
    id: wave.wave_id,
    lineId,
    lineName,
    deviceId: wave.device_id,
    deviceName: dev?.station_name ? `${dev.station_name} (${wave.device_id})` : wave.device_id,
    stationName,
    phase,
    terminal,
    signalType: wave.wave_kind === "power_frequency_current" ? "工频电流" : "行波电流",
    samplePoints,
    sampleRateLabel: `${srMhz.toFixed(srMhz % 1 === 0 ? 1 : 2)} MHz`,
    sampleRateMhz: srMhz,
    sampleRateHz: srHz,
    channelMode: `${wave.channel_count || 1}通道`,
    integrity,
    rawIntegrity: wave.integrity,
    recordedAt: formatTimestamp(waveWithClock.clock_text || wave.received_at || ""),
    clockText: waveWithClock.clock_text ?? null,
    gpsValid: waveWithClock.gps_valid ?? true,
    peakCurrentKa,
    snrDb,
    firstWaveUs: Number(firstWaveUs.toFixed(2)),
    reflectionWaveUs: Number(reflectionWaveUs.toFixed(2)),
    anchorOffsetUs,
    faultSampleIndex: faultSampleIdx,
    reflectionSampleIndex: reflectionSampleIdx,
    linkedFaultId: linkedFault?.record_id,
    seed: stableSeed(wave.wave_id),
    rawWave: wave,
  };
}

export function adaptFaultRecord(
  record: ApiFaultRecord,
  sourceCategory: "realtime" | "history",
  branchByNameOrId: Record<string, BranchLedgerMeta>,
  wavesById: Map<string, StudioWaveformRecord>,
  span?: Record<string, unknown> | null,
): StudioFaultRecord {
  const waveIds = parseWaveIds(record.wave_file_ids);
  const keyId = record.line_id ? String(record.line_id) : "";
  const branch =
    (keyId ? branchByNameOrId[keyId] : undefined) ??
    branchByNameOrId[record.line] ??
    branchByNameOrId[readableLineName(record.line)];

  const lineName = readableLineName(branch?.name || record.line || "未知线路");
  const distA = record.distance_a_km;
  const distB = record.distance_b_km ?? null;
  const derivedTotal =
    branch?.length_km && branch.length_km > 0
      ? branch.length_km
      : distA != null && distB != null && distA + distB > 0
        ? Number((distA + distB).toFixed(3))
        : distA != null && distA > 0
          ? Number(Math.max(distA * 1.6, 100).toFixed(3))
          : 100;

  const calTag = parseCalibrationTagFromNote(record.review_note);
  const waveVelocity =
    calTag?.velocityKmPerMs ??
    (branch?.wave_speed_km_per_ms && branch.wave_speed_km_per_ms > 0
      ? branch.wave_speed_km_per_ms
      : 296.4);

  const wfFirst = waveIds[0] ? wavesById.get(waveIds[0]) : undefined;
  const wfSecond = waveIds[1] ? wavesById.get(waveIds[1]) : undefined;
  const wfM =
    wfFirst?.terminal === "N端" && wfSecond?.terminal === "M端" ? wfSecond : wfFirst;
  const wfN =
    wfFirst?.terminal === "N端" && wfSecond?.terminal === "M端" ? wfFirst : wfSecond;

  const srMhz = wfM?.sampleRateMhz ?? wfN?.sampleRateMhz ?? 1.25;
  let anchorOffsetUs = wfM?.anchorOffsetUs ?? TRIGGER_OFFSET_US;
  let arrivalAUs = wfM?.firstWaveUs ?? 120;
  let arrivalBUs = wfN?.firstWaveUs ?? arrivalAUs;

  if (wfM && wfN && wfM.faultSampleIndex != null && wfN.faultSampleIndex != null) {
    anchorOffsetUs = computeAdaptiveAnchorUs(
      Math.max(wfM.samplePoints, wfN.samplePoints, 1),
      srMhz,
      wfM.faultSampleIndex,
      wfN.faultSampleIndex,
    );
    arrivalAUs = Math.max(0, wfM.faultSampleIndex / wfM.sampleRateMhz - anchorOffsetUs);
    arrivalBUs = Math.max(0, wfN.faultSampleIndex / wfN.sampleRateMhz - anchorOffsetUs);
  } else if (distA != null) {
    // 按仓库权威公式 d_A = (L + v * (t_B - t_A)) / 2 => (t_B - t_A) = (2 * d_A - L) / v (ms)
    const dtUsFromDist = (((2 * distA - derivedTotal) / waveVelocity) * 1000);
    arrivalBUs = Math.max(4, Math.min(344, arrivalAUs + dtUsFromDist));
  }

  const deltaTUs = arrivalBUs - arrivalAUs;

  let reviewStatus: "已复核" | "待复核" | "需检查" = "待复核";
  if (record.status === "confirmed") reviewStatus = "已复核";
  else if (record.status === "error") reviewStatus = "需检查";

  const phase = extractPhaseFromText(record.fault_type || wfM?.phase);
  const faultTypeLabel = readableEnum(record.fault_type, {}, `${phase}相接地故障`);

  return {
    id: record.record_id,
    lineId: record.line_id ? String(record.line_id) : (branch?.branch_id ?? null),
    lineName,
    occurredAt: formatTimestamp(record.occurred_at),
    faultType: faultTypeLabel,
    phase,
    distanceAKm: distA,
    distanceBKm: distB ?? (distA != null && derivedTotal >= distA ? Number((derivedTotal - distA).toFixed(3)) : null),
    totalLengthKm: derivedTotal,
    confidence: record.confidence,
    reviewStatus,
    rawStatus: record.status,
    reviewVersion: record.review_revision,
    reviewNote: record.review_note || "",
    stationA: wfM?.stationName || branch?.m_station || "M端场站",
    stationB: wfN?.stationName || branch?.n_station || "N端场站",
    deviceMId: wfM?.deviceId || (waveIds[0] ? `录波 ${waveIds[0].slice(0, 8)}` : "未绑定M端"),
    deviceNId: wfN?.deviceId || (waveIds[1] ? `录波 ${waveIds[1].slice(0, 8)}` : "未配对"),
    nearestTower: estimateTowerLabel(distA, span),
    waveVelocityKmPerMs: waveVelocity,
    deltaTUs: Number(deltaTUs.toFixed(2)),
    arrivalAUs: Number(arrivalAUs.toFixed(2)),
    arrivalBUs: Number(arrivalBUs.toFixed(2)),
    anchorOffsetUs,
    sampleRateMhz: srMhz,
    linkedWaveformId: wfM?.id ?? waveIds[0] ?? "",
    linkedWaveformNId: wfN?.id ?? waveIds[1],
    waveIds,
    category: sourceCategory,
    severity: reviewStatus === "待复核" ? "high" : "resolved",
    seed: stableSeed(record.record_id),
    rawRecord: record,
  };
}
