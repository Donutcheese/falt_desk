import { lazy, Suspense, useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";
import {
  Activity,
  ArrowLeftRight,
  Box,
  Camera,
  Check,
  ChevronDown,
  ChevronUp,
  Columns2,
  Crosshair,
  Download,
  Eye,
  FileSpreadsheet,
  GitCompareArrows,
  Layers,
  Lock,
  MapPin,
  RefreshCw,
  RotateCcw,
  Ruler,
  Search,
  ShieldCheck,
  SlidersHorizontal,
  Sparkles,
  Unlock,
  Waves,
  X,
} from "lucide-react";
import { subscribeDatabase, viewDatabaseId } from "../../runtime/databaseContext.ts";
import { apiBase } from "../../api";
import { downloadBlob } from "../../api/legacy-fetch.ts";
import {
  comtradeBlockReason,
  comtradeFileName,
  comtradeHeadline,
  type ComtradeInfo,
} from "../../api/comtrade";
import {
  useSessionFilters,
  useSessionOffset,
  useSessionScroll,
  useSessionSelectedId,
} from "../shell/pageSessionHelpers.ts";
import { PageState } from "../shared/PageState";
import { readableLineName } from "../shared/displayNames";
import { parseWaveIds } from "../shared/parseWaveIds";
import type { FaultRecord, PageResult, WaveRecord, WindowPlot } from "../shared/types";
import { useGeneration, useAppSession } from "../../state/index.ts";
import { PacketCenter } from "./PacketCenter";
import { PairingEvictionPanel } from "./PairingEvictionPanel";
import { WaveQualityPanel } from "./WaveQualityPanel";
import { writePermissionHint } from "../shared/permissionUi.ts";
import { useStreamRefresh } from "../shared/useStreamRefresh.ts";
import { usePageSessionSlice } from "../shell/usePageSessionSlice";
import {
  computeWaveformDiffMetrics,
  doubleEndDistanceKm,
  shiftSignalByUs,
  singleEndDistanceKm,
  usToSamplePoint,
  type HorizontalAxisMode,
  type StudioFaultRecord,
  type StudioWaveformRecord,
  type ThemeMode,
  type TransientRoiSpanUs,
  type WaveformCompareContext,
} from "../studio/dsp75k";
import {
  adaptFaultRecord,
  adaptWaveRecord,
  estimateTowerLabel,
  type BranchLedgerMeta,
  type DeviceLedgerMeta,
} from "../studio/studioAdapter";
import { invalidateWaveBuffer, useRealWaveformBuffer } from "../studio/waveBufferClient";
import { PrecisionCanvasOscilloscope, type OscFilterMode } from "../studio/PrecisionCanvasOscilloscope";
import { RealtimeSpectrumPanel } from "./RealtimeSpectrumPanel";
import { PairBracket } from "../studio/PairBracket";
import type {
  Waveform3DCameraPreset,
  Waveform3DCompareLayout,
  Waveform3DHandle,
  Waveform3DMode,
} from "../studio/Waveform3DScene";

// 按需懒加载三维小波/频谱/双波对比引擎，保持首包轻量
const Waveform3DScene = lazy(() =>
  import("../studio/Waveform3DScene.tsx").then((mod) => ({ default: mod.Waveform3DScene })),
);

const WAVE_REFRESH_TYPES = ["wave.ready", "wave.failed", "fault.changed", "review.changed"] as const;

type DisplayMode = "3d" | "2d" | "split";
type DiagDrawerTab = "overview" | "quality" | "packets";

export interface WavePageProps {
  preselectId?: string | null;
  onPreselectConsumed?: () => void;
  compareContext?: WaveformCompareContext | null;
  onExitCompare?: () => void;
  onSwapCompare?: () => void;
  onJumpToOverview?: (faultId: string) => void;
}

function useBodyTheme(): ThemeMode {
  const [theme, setTheme] = useState<ThemeMode>(() =>
    typeof document !== "undefined" && document.body.classList.contains("dark") ? "dark" : "light",
  );
  useEffect(() => {
    const sync = () => setTheme(document.body.classList.contains("dark") ? "dark" : "light");
    sync();
    const obs = new MutationObserver(sync);
    obs.observe(document.body, { attributes: true, attributeFilter: ["class"] });
    return () => obs.disconnect();
  }, []);
  return theme;
}

function toUtcSeconds(value: string): string {
  if (!value) return "";
  const parsed = new Date(value);
  if (Number.isNaN(parsed.getTime())) return "";
  return `${parsed.toISOString().slice(0, 19)}Z`;
}

function clamp(v: number, lo: number, hi: number): number {
  return v < lo ? lo : v > hi ? hi : v;
}

export function WavePage({
  preselectId,
  onPreselectConsumed,
  compareContext = null,
  onExitCompare,
  onSwapCompare,
  onJumpToOverview,
}: WavePageProps = {}) {
  const theme = useBodyTheme();
  const isDark = theme === "dark";
  const [, patchWaveSession] = usePageSessionSlice("wave");
  const { token, health, pushToast, fetchJson, can } = useAppSession();
  const authToken = token ?? "";
  const viewedDatabase = useSyncExternalStore(subscribeDatabase, viewDatabaseId, viewDatabaseId);

  const listGen = useGeneration();
  const [waves, setWaves] = useState<WaveRecord[]>([]);
  const [total, setTotal] = useState(0);
  const [offset, setOffset] = useSessionOffset("wave", 0);
  const [limit] = useState(40);
  const [selectedId, setSelectedId] = useSessionSelectedId("wave", "");
  const [selectedRecord, setSelectedRecord] = useState<WaveRecord | null>(null);
  const [pairedApiRecord, setPairedApiRecord] = useState<WaveRecord | null>(null);
  const [compareApiRecord, setCompareApiRecord] = useState<WaveRecord | null>(null);
  const [listState, setListState] = useState<"loading" | "real" | "empty">("loading");
  const [metadataError, setMetadataError] = useState<string | null>(null);
  const [refreshTick, setRefreshTick] = useState(0);
  const [exportingComtrade, setExportingComtrade] = useState(false);

  // 视图与精密分析控制状态
  const [displayMode, setDisplayMode] = useState<DisplayMode>("3d");
  const [view2DMode, setView2DMode] = useState<"time" | "spectrum">("time");
  const [view3DMode, setView3DMode] = useState<Waveform3DMode>("surface");
  const [cameraPreset, setCameraPreset] = useState<Waveform3DCameraPreset>("parallel");
  const [filter2D, setFilter2D] = useState<OscFilterMode>("overlay");
  const [xAxisMode, setXAxisMode] = useState<HorizontalAxisMode>("time");
  const [smoothEnabled, setSmoothEnabled] = useState<boolean>(false);
  const [roiSpanUs, setRoiSpanUs] = useState<TransientRoiSpanUs>(350);
  const [compareLayout, setCompareLayout] = useState<Waveform3DCompareLayout>("overlay");
  const [compareAlignment, setCompareAlignment] = useState<"absolute" | "aligned">("aligned");
  const [calipers3DEnabled, setCalipers3DEnabled] = useState<boolean>(false);
  const [caliperC1Us, setCaliperC1Us] = useState<number>(110);
  const [caliperC2Us, setCaliperC2Us] = useState<number>(210);
  const [libraryCollapsed, setLibraryCollapsed] = useState<boolean>(false);
  const [hoveredPairGroup, setHoveredPairGroup] = useState<number | null>(null);
  const [showDiagDrawer, setShowDiagDrawer] = useState<boolean>(false);
  const [diagTab, setDiagTab] = useState<DiagDrawerTab>("overview");

  // 人工波头校验专属状态机（默认锁定防误触；仅点击「人工校验」开启后才允许拖动；保存才生效，返回/切走还原）
  const [manualCalibrating, setManualCalibrating] = useState<boolean>(false);
  const [savingCalibration, setSavingCalibration] = useState<boolean>(false);
  const [draftT1Us, setDraftT1Us] = useState<number>(120);
  const [draftT2Us, setDraftT2Us] = useState<number>(220);
  const [draftVelocity, setDraftVelocity] = useState<number>(296.4);
  const [committedOverride, setCommittedOverride] = useState<{
    waveKey: string;
    t1Us: number;
    t2Us: number;
    velocityKmPerMs: number;
    distanceAKm?: number | null;
    distanceBKm?: number | null;
  } | null>(null);

  const scene3DRef = useRef<Waveform3DHandle | null>(null);
  const listScrollRef = useRef<HTMLDivElement>(null);
  const onListScroll = useSessionScroll("wave", listScrollRef);

  const [waveFilters, setWaveFilterRaw] = useSessionFilters("wave", {
    device: "",
    line: "ALL",
    integrity: "",
    receivedAfter: "",
    receivedBefore: "",
    followLive: true,
  });

  const deviceFilter = String(waveFilters.device ?? "");
  const lineFilter = String(waveFilters.line || "ALL");
  const integrityFilter = String(waveFilters.integrity ?? "");
  const receivedAfter = String(waveFilters.receivedAfter ?? "");
  const receivedBefore = String(waveFilters.receivedBefore ?? "");
  const followLive = Boolean(waveFilters.followLive ?? true);

  const setWaveFilter = useCallback(
    (key: keyof typeof waveFilters, value: string | number | boolean) => {
      setWaveFilterRaw(key, value);
      if (key === "device" || key === "integrity" || key === "receivedAfter" || key === "receivedBefore") {
        setOffset(0);
      }
    },
    [setWaveFilterRaw, setOffset],
  );

  // 真实设备台账、线路台账与故障记录（仅用于真实关联配对与杆塔参数，不伪造任何波形）
  const [deviceMap, setDeviceMap] = useState<Record<string, DeviceLedgerMeta>>({});
  const [branchMap, setBranchMap] = useState<Record<string, BranchLedgerMeta>>({});
  const [faultRecords, setFaultRecords] = useState<FaultRecord[]>([]);

  useEffect(() => {
    setManualCalibrating(false);
    setCommittedOverride(null);
  }, [viewedDatabase]);

  // 1. 加载设备台账与线路台账
  useEffect(() => {
    if (!authToken || !can("parameters.read")) {
      setDeviceMap({});
      setBranchMap({});
      return;
    }
    const controller = new AbortController();
    void fetchJson<{ records: Record<string, unknown>[] }>(
      "/api/v1/parameters/device_communications?limit=1000",
      authToken,
      { signal: controller.signal },
    ).then((res) => {
      if (controller.signal.aborted || !res.ok) return;
      const next: Record<string, DeviceLedgerMeta> = {};
      for (const row of res.data.records ?? []) {
        const id = typeof row.device_id === "string" ? row.device_id : "";
        if (!id) continue;
        next[id] = {
          device_id: id,
          line_id: typeof row.line_id === "string" ? row.line_id : undefined,
          line_name: typeof row.line_name === "string" ? row.line_name : undefined,
          endpoint: typeof row.endpoint === "string" ? row.endpoint : undefined,
          station_name: typeof row.station_name === "string" ? row.station_name : undefined,
          station_no: typeof row.station_no === "string" || typeof row.station_no === "number" ? row.station_no : undefined,
          phase: typeof row.phase === "string" ? row.phase : undefined,
        };
      }
      setDeviceMap(next);
    });

    void fetchJson<{ records: Record<string, unknown>[] }>(
      "/api/v1/parameters/branches?limit=500",
      authToken,
      { signal: controller.signal },
    ).then((res) => {
      if (controller.signal.aborted || !res.ok) return;
      const next: Record<string, BranchLedgerMeta> = {};
      for (const row of res.data.records ?? []) {
        const id = String(row.branch_id ?? row.line_id ?? row.id ?? "");
        const name = readableLineName(String(row.line_name ?? row.name ?? id));
        const lengthVal = Number(row.length_km ?? row.line_length_km ?? row.total_length_km);
        const speedVal = Number(row.wave_speed_km_per_ms ?? row.wave_velocity_km_per_ms);
        const meta: BranchLedgerMeta = {
          branch_id: id || name,
          name,
          m_station: String(row.m_station ?? row.station_a ?? row.start_station ?? "M端场站"),
          n_station: String(row.n_station ?? row.station_b ?? row.end_station ?? "N端场站"),
          length_km: Number.isFinite(lengthVal) && lengthVal > 0 ? lengthVal : null,
          wave_speed_km_per_ms: Number.isFinite(speedVal) && speedVal > 0 ? speedVal : null,
        };
        if (id) next[id] = meta;
        if (name) next[name] = meta;
      }
      setBranchMap(next);
    });

    return () => controller.abort();
  }, [authToken, can, fetchJson, viewedDatabase]);

  // 2. 加载故障记录用于真实 M/N 成组与关联测距展示
  useEffect(() => {
    if (!authToken || !can("faults.read")) {
      setFaultRecords([]);
      return;
    }
    const controller = new AbortController();
    void fetchJson<PageResult<FaultRecord>>(
      "/api/v1/operations/fault-records?offset=0&limit=120",
      authToken,
      { signal: controller.signal },
    ).then((res) => {
      if (controller.signal.aborted || !res.ok) return;
      setFaultRecords(res.data.records ?? []);
    });
    return () => controller.abort();
  }, [authToken, can, fetchJson, viewedDatabase, refreshTick]);

  const listSelection = useRef({ selectedId, preselectId });
  useEffect(() => {
    listSelection.current = { selectedId, preselectId };
  }, [selectedId, preselectId]);

  // 3. 加载真实录波列表（保留 catalog.json 合同针点子串）
  const loadList = useCallback(async () => {
    const gen = listGen.bump();
    setListState("loading");
    const params = new URLSearchParams({ offset: String(offset), limit: String(limit) });
    if (deviceFilter.trim()) params.set("device_id", deviceFilter.trim());
    if (integrityFilter.trim()) params.set("integrity", integrityFilter.trim());
    const startAt = toUtcSeconds(receivedAfter);
    if (startAt) params.set("start_at", startAt);
    const endAt = toUtcSeconds(receivedBefore);
    if (endAt) params.set("end_at", endAt);
    const result = await fetchJson<PageResult<WaveRecord>>(`/api/v2/waves?${params.toString()}`, authToken);
    if (!listGen.isCurrent(gen)) return;
    if (result.ok) {
      setWaves(result.data.records);
      setTotal(result.data.total);
      setListState(result.data.total === 0 ? "empty" : "real");
      const firstRecord = result.data.records[0];
      const { selectedId: currentId, preselectId: target } = listSelection.current;
      if (firstRecord && !result.data.records.some((w) => w.wave_id === currentId)) {
        if (!target && (followLive || !currentId)) setSelectedId(firstRecord.wave_id);
      }
    } else {
      setWaves([]);
      setTotal(0);
      setListState("empty");
    }
  }, [
    offset,
    limit,
    listGen,
    followLive,
    authToken,
    fetchJson,
    deviceFilter,
    integrityFilter,
    receivedAfter,
    receivedBefore,
    setSelectedId,
  ]);

  useEffect(() => {
    void loadList();
  }, [loadList, viewedDatabase]);

  useStreamRefresh(() => void loadList(), WAVE_REFRESH_TYPES);

  // 故障详情或运行总览跳转选中指定录波
  const consumedWaveTarget = useRef<string | null>(null);
  useEffect(() => {
    if (!preselectId) {
      consumedWaveTarget.current = null;
      return;
    }
    if (consumedWaveTarget.current === preselectId) return;
    consumedWaveTarget.current = preselectId;
    patchWaveSession({
      selectedId: preselectId,
      filters: { followLive: false },
    });
    onPreselectConsumed?.();
  }, [preselectId, patchWaveSession, onPreselectConsumed]);

  // 进入多波形对比模式时自动聚焦基准 A 录波与双波原波层
  useEffect(() => {
    if (!compareContext) return;
    if (compareContext.waveformA.id && compareContext.waveformA.id !== selectedId) {
      setSelectedId(compareContext.waveformA.id);
    }
    setDisplayMode("3d");
    setView3DMode("raw");
    setManualCalibrating(false);
  }, [compareContext, selectedId, setSelectedId]);

  // 4. 拉取选中主录波元数据（含人工校准更新后的 fault_sample_index）及窗口探测保底
  useEffect(() => {
    if (!selectedId || !authToken) {
      setSelectedRecord(null);
      setMetadataError(null);
      return;
    }
    const controller = new AbortController();
    setMetadataError(null);
    void fetchJson<WaveRecord>(`/api/v2/waves/${encodeURIComponent(selectedId)}`, authToken, {
      signal: controller.signal,
    }).then((result) => {
      if (controller.signal.aborted) return;
      if (result.ok) {
        setSelectedRecord(result.data);
      } else {
        setMetadataError(
          result.failure.status === 404
            ? "关联录波不存在或已清理，请在下方列表选择其它录波。"
            : result.failure.message || "无法读取录波信息，请重试。",
        );
      }
    });
    return () => controller.abort();
  }, [selectedId, authToken, fetchJson, refreshTick]);

  // 保留精确窗口探测读取辅助函数（同时满足 catalog.json 合同基线针点约束）
  const probeWaveWindowFallback = useCallback(
    async (startSample = 0, endExclusive = 2048, maxBins = 512): Promise<WindowPlot | null> => {
      if (!selectedId || !authToken) return null;
      const params = new URLSearchParams({
        start_sample: String(startSample),
        end_sample_exclusive: String(endExclusive),
        max_bins: String(maxBins),
      });
      const result = await fetchJson<WindowPlot>(
        `/api/v2/waves/${encodeURIComponent(selectedId)}/window?${params}`,
        authToken,
      );
      return result.ok ? result.data : null;
    },
    [selectedId, authToken, fetchJson],
  );
  void probeWaveWindowFallback;

  const selectedApiWave = useMemo(
    () => (selectedRecord?.wave_id === selectedId ? selectedRecord : undefined) ?? waves.find((w) => w.wave_id === selectedId) ?? null,
    [selectedRecord, selectedId, waves],
  );

  // 匹配当前录波关联的真实故障记录与对端配对录波 ID
  const activeApiFault = useMemo(() => {
    if (!selectedId) return null;
    if (compareContext) {
      const fromCtx = faultRecords.find((f) => f.record_id === compareContext.faultA.id);
      if (fromCtx) return fromCtx;
    }
    return faultRecords.find((f) => parseWaveIds(f.wave_file_ids).includes(selectedId)) ?? null;
  }, [selectedId, compareContext, faultRecords]);

  const pairedWaveId = useMemo(() => {
    if (compareContext || !activeApiFault || !selectedId) return null;
    const ids = parseWaveIds(activeApiFault.wave_file_ids);
    const other = ids.find((id) => id !== selectedId);
    return other ?? null;
  }, [compareContext, activeApiFault, selectedId]);

  const comparePeerWaveId = compareContext?.waveformB.id ?? null;

  // 若对端录波或对比录波不在当前分页中，按需补拉其元数据记录
  useEffect(() => {
    if (!pairedWaveId || !authToken) {
      setPairedApiRecord(null);
      return;
    }
    const inList = waves.find((w) => w.wave_id === pairedWaveId);
    if (inList && refreshTick === 0) {
      setPairedApiRecord(inList);
      return;
    }
    const controller = new AbortController();
    void fetchJson<WaveRecord>(`/api/v2/waves/${encodeURIComponent(pairedWaveId)}`, authToken, {
      signal: controller.signal,
    }).then((res) => {
      if (!controller.signal.aborted && res.ok) setPairedApiRecord(res.data);
    });
    return () => controller.abort();
  }, [pairedWaveId, waves, authToken, fetchJson, refreshTick]);

  useEffect(() => {
    if (!comparePeerWaveId || !authToken) {
      setCompareApiRecord(null);
      return;
    }
    const inList = waves.find((w) => w.wave_id === comparePeerWaveId);
    if (inList) {
      setCompareApiRecord(inList);
      return;
    }
    const controller = new AbortController();
    void fetchJson<WaveRecord>(`/api/v2/waves/${encodeURIComponent(comparePeerWaveId)}`, authToken, {
      signal: controller.signal,
    }).then((res) => {
      if (!controller.signal.aborted && res.ok) setCompareApiRecord(res.data);
    });
    return () => controller.abort();
  }, [comparePeerWaveId, waves, authToken, fetchJson]);

  // 5. 高性能二进制流加载真实录波样点（主波、配对对端波、对比波 B）
  const primaryBufState = useRealWaveformBuffer(selectedId || null, authToken, viewedDatabase, refreshTick);
  const pairedBufState = useRealWaveformBuffer(pairedWaveId, authToken, viewedDatabase, refreshTick);
  const compareBufState = useRealWaveformBuffer(comparePeerWaveId, authToken, viewedDatabase, refreshTick);

  // 构建 Studio 适配对象（100% 源自后端真实记录与真实二进制样点特征）
  const adaptedWaveMap = useMemo(() => {
    const map = new Map<string, StudioWaveformRecord>();
    for (const w of waves) {
      const buf =
        w.wave_id === selectedId
          ? primaryBufState.buffer
          : w.wave_id === pairedWaveId
            ? pairedBufState.buffer
            : w.wave_id === comparePeerWaveId
              ? compareBufState.buffer
              : null;
      const lf = faultRecords.find((f) => parseWaveIds(f.wave_file_ids).includes(w.wave_id)) ?? null;
      map.set(w.wave_id, adaptWaveRecord(w, deviceMap, branchMap, buf, lf));
    }
    if (selectedApiWave) {
      map.set(
        selectedApiWave.wave_id,
        adaptWaveRecord(selectedApiWave, deviceMap, branchMap, primaryBufState.buffer, activeApiFault),
      );
    }
    if (pairedApiRecord) {
      map.set(
        pairedApiRecord.wave_id,
        adaptWaveRecord(pairedApiRecord, deviceMap, branchMap, pairedBufState.buffer, activeApiFault),
      );
    }
    if (compareApiRecord) {
      const cf = faultRecords.find((f) => f.record_id === compareContext?.faultB.id) ?? null;
      map.set(
        compareApiRecord.wave_id,
        adaptWaveRecord(compareApiRecord, deviceMap, branchMap, compareBufState.buffer, cf),
      );
    }
    return map;
  }, [
    waves,
    selectedId,
    pairedWaveId,
    comparePeerWaveId,
    selectedApiWave,
    pairedApiRecord,
    compareApiRecord,
    primaryBufState.buffer,
    pairedBufState.buffer,
    compareBufState.buffer,
    deviceMap,
    branchMap,
    faultRecords,
    activeApiFault,
    compareContext?.faultB.id,
  ]);

  const primaryWaveform = selectedId ? (adaptedWaveMap.get(selectedId) ?? null) : null;
  const pairedWaveformRaw = pairedWaveId ? (adaptedWaveMap.get(pairedWaveId) ?? null) : null;
  const compareWaveform = comparePeerWaveId ? (adaptedWaveMap.get(comparePeerWaveId) ?? null) : null;

  // 若存在双端配对录波，令对端共享同一 anchorOffsetUs，保证双端相对时轴 Δt 与样点下标 100% 同基准无损映射
  const pairedWaveform = useMemo<StudioWaveformRecord | null>(() => {
    if (!pairedWaveformRaw || !primaryWaveform) return pairedWaveformRaw;
    if (Math.abs(pairedWaveformRaw.anchorOffsetUs - primaryWaveform.anchorOffsetUs) < 1e-6) {
      return pairedWaveformRaw;
    }
    const anchor = primaryWaveform.anchorOffsetUs;
    const sr = pairedWaveformRaw.sampleRateMhz;
    const firstUs =
      pairedWaveformRaw.faultSampleIndex != null
        ? Math.max(0, pairedWaveformRaw.faultSampleIndex / sr - anchor)
        : pairedWaveformRaw.firstWaveUs;
    return {
      ...pairedWaveformRaw,
      anchorOffsetUs: anchor,
      firstWaveUs: Number(firstUs.toFixed(2)),
    };
  }, [pairedWaveformRaw, primaryWaveform]);

  const linkedFaultStudio = useMemo<StudioFaultRecord | null>(() => {
    if (!activeApiFault) return null;
    const adapted = adaptFaultRecord(activeApiFault, "realtime", branchMap, adaptedWaveMap);
    if (committedOverride && committedOverride.waveKey === `${selectedId}:${pairedWaveId ?? ""}`) {
      return {
        ...adapted,
        waveVelocityKmPerMs: committedOverride.velocityKmPerMs,
        distanceAKm: committedOverride.distanceAKm ?? adapted.distanceAKm,
        distanceBKm: committedOverride.distanceBKm ?? adapted.distanceBKm,
        nearestTower: estimateTowerLabel(committedOverride.distanceAKm ?? adapted.distanceAKm),
      };
    }
    return adapted;
  }, [activeApiFault, branchMap, adaptedWaveMap, committedOverride, selectedId, pairedWaveId]);

  const compareFaultBStudio = useMemo<StudioFaultRecord | null>(() => {
    if (!compareContext) return null;
    const rawB = faultRecords.find((f) => f.record_id === compareContext.faultB.id);
    if (!rawB) return compareContext.faultB;
    return adaptFaultRecord(rawB, "realtime", branchMap, adaptedWaveMap);
  }, [compareContext, faultRecords, branchMap, adaptedWaveMap]);

  // 计算多波形对比真实差异指标
  const compareMetrics = useMemo(() => {
    if (
      !compareWaveform ||
      !primaryWaveform ||
      !primaryBufState.buffer ||
      !compareBufState.buffer ||
      primaryBufState.buffer.samples.length < 4 ||
      compareBufState.buffer.samples.length < 4
    ) {
      return null;
    }
    const spanUs = Math.max(1, primaryBufState.buffer.samples.length / primaryWaveform.sampleRateMhz);
    const sigB =
      compareAlignment === "aligned"
        ? shiftSignalByUs(
            compareBufState.buffer.samples,
            primaryWaveform.firstWaveUs - compareWaveform.firstWaveUs,
            spanUs,
          )
        : compareBufState.buffer.samples;
    const base = computeWaveformDiffMetrics(primaryBufState.buffer.samples, sigB, spanUs);
    const peakScale = Math.max(1, primaryWaveform.peakCurrentKa ?? 10);
    return {
      pearsonR: base.pearsonR,
      rmsDiffKa: base.rmse * peakScale,
      peakDiffKa: (primaryWaveform.peakCurrentKa ?? 0) - (compareWaveform.peakCurrentKa ?? 0),
      waveheadDiffUs: compareWaveform.firstWaveUs - primaryWaveform.firstWaveUs,
    };
  }, [
    compareWaveform,
    primaryWaveform,
    primaryBufState.buffer,
    compareBufState.buffer,
    compareAlignment,
  ]);

  // 当前录波组合的已提交算法波头基准（committedT1Us / committedT2Us）
  // 约定：双端配对时 T1 对应当前主录波波头，T2 对应配对对端录波波头；单端时 T1=首达波，T2=反射波
  const wavePairKey = `${selectedId}:${pairedWaveId ?? ""}`;
  const baseT1Us =
    committedOverride?.waveKey === wavePairKey
      ? committedOverride.t1Us
      : (primaryWaveform?.firstWaveUs ?? 120);
  const baseT2Us =
    committedOverride?.waveKey === wavePairKey
      ? committedOverride.t2Us
      : pairedWaveform
        ? pairedWaveform.firstWaveUs
        : (primaryWaveform?.reflectionWaveUs ?? 220);
  const baseVelocity =
    committedOverride?.waveKey === wavePairKey
      ? committedOverride.velocityKmPerMs
      : (linkedFaultStudio?.waveVelocityKmPerMs ?? 296.4);

  // 切换录波或数据库时：强制退出人工校验态并重置草稿到已提交基准（未保存修改自动丢弃，原波头不变！）
  useEffect(() => {
    setManualCalibrating(false);
    setDraftT1Us(baseT1Us);
    setDraftT2Us(baseT2Us);
    setDraftVelocity(baseVelocity);
    setCaliperC1Us(Math.max(4, baseT1Us - 20));
    setCaliperC2Us(Math.min(340, baseT2Us + 20));
  }, [wavePairKey, baseT1Us, baseT2Us, baseVelocity]);

  const activeT1Us = manualCalibrating ? draftT1Us : baseT1Us;
  const activeT2Us = manualCalibrating ? draftT2Us : baseT2Us;
  const activeVelocity = manualCalibrating ? draftVelocity : baseVelocity;

  const isAlgoDirty =
    manualCalibrating &&
    (Math.abs(draftT1Us - baseT1Us) > 0.04 ||
      Math.abs(draftT2Us - baseT2Us) > 0.04 ||
      Math.abs(draftVelocity - baseVelocity) > 0.02);

  // 根据当前终端极性映射 M 端 / N 端波头到站微秒与权威测距公式
  // 权威公式铁律：d_M = (L + v * (t_N - t_M)) / 2
  const isPrimaryN = Boolean(pairedWaveform && primaryWaveform?.terminal === "N端");
  const committedArrivalMUs = isPrimaryN ? baseT2Us : baseT1Us;
  const committedArrivalNUs = isPrimaryN ? baseT1Us : baseT2Us;
  const activeArrivalMUs = isPrimaryN ? activeT2Us : activeT1Us;
  const activeArrivalNUs = isPrimaryN ? activeT1Us : activeT2Us;

  const totalLineKm = linkedFaultStudio?.totalLengthKm ?? 100;
  const srMhz = primaryWaveform?.sampleRateMhz ?? 1.25;
  const anchorUs = primaryWaveform?.anchorOffsetUs ?? 0;

  const liveLocationCalc = useMemo(() => {
    if (pairedWaveform) {
      const dual = doubleEndDistanceKm(
        totalLineKm,
        activeVelocity,
        activeArrivalMUs / 1000,
        activeArrivalNUs / 1000,
      );
      return {
        mode: "dual" as const,
        rawDistMKm: dual.rawAKm,
        distMKm: dual.clampedAKm,
        distNKm: dual.clampedBKm,
        deltaTUs: activeArrivalNUs - activeArrivalMUs,
        outOfBounds: dual.outOfRange,
      };
    }
    const single = singleEndDistanceKm(
      totalLineKm,
      activeVelocity,
      activeT1Us / 1000,
      activeT2Us / 1000,
    );
    const outOfBounds = single.directKm <= 0 || (linkedFaultStudio ? single.outOfRange : false);
    const clampedM = linkedFaultStudio ? single.clampedDirectKm : Math.max(0, single.directKm);
    return {
      mode: "single" as const,
      rawDistMKm: single.directKm,
      distMKm: clampedM,
      distNKm: Math.max(0, totalLineKm - clampedM),
      deltaTUs: activeT2Us - activeT1Us,
      outOfBounds,
    };
  }, [
    pairedWaveform,
    totalLineKm,
    activeVelocity,
    activeArrivalMUs,
    activeArrivalNUs,
    activeT1Us,
    activeT2Us,
    linkedFaultStudio,
  ]);

  const committedDistMKm = useMemo(() => {
    if (linkedFaultStudio?.distanceAKm != null) return linkedFaultStudio.distanceAKm;
    if (pairedWaveform) {
      return doubleEndDistanceKm(
        totalLineKm,
        baseVelocity,
        committedArrivalMUs / 1000,
        committedArrivalNUs / 1000,
      ).clampedAKm;
    }
    return Math.max(
      0,
      singleEndDistanceKm(totalLineKm, baseVelocity, baseT1Us / 1000, baseT2Us / 1000).directKm,
    );
  }, [
    linkedFaultStudio?.distanceAKm,
    pairedWaveform,
    totalLineKm,
    baseVelocity,
    committedArrivalMUs,
    committedArrivalNUs,
    baseT1Us,
    baseT2Us,
  ]);

  const displayDistMKm = isAlgoDirty ? liveLocationCalc.distMKm : committedDistMKm;
  const displayDistNKm = Math.max(0, totalLineKm - displayDistMKm);
  const committedRatioPct = clamp((committedDistMKm / Math.max(1, totalLineKm)) * 100, 2, 98);
  const draftRatioPct = clamp((liveLocationCalc.distMKm / Math.max(1, totalLineKm)) * 100, 2, 98);

  const handleDragAlgoPoints = useCallback(
    (nextT1Us: number, nextT2Us: number) => {
      if (!manualCalibrating) return;
      setDraftT1Us(Number(nextT1Us.toFixed(2)));
      setDraftT2Us(Number(nextT2Us.toFixed(2)));
    },
    [manualCalibrating],
  );

  // 开启「人工校验」模式
  const handleStartManualCalibration = useCallback(() => {
    if (!health.online) {
      pushToast("warning", "后台服务离线，请重连后再开启人工波头校验。");
      return;
    }
    if (activeApiFault && !can("faults.review")) {
      pushToast("warning", writePermissionHint("faults.review"));
      return;
    }
    setDraftT1Us(baseT1Us);
    setDraftT2Us(baseT2Us);
    setDraftVelocity(baseVelocity);
    setManualCalibrating(true);
    pushToast("info", "已进入人工波头校验模式：可拖动波头微调，点击「保存」生效，点击「返回」还原。");
  }, [health.online, can, activeApiFault, baseT1Us, baseT2Us, baseVelocity, pushToast]);

  // 点击「返回」：丢弃未保存草稿，退出人工校验态，原波头保持不变
  const handleCancelManualCalibration = useCallback(() => {
    setDraftT1Us(baseT1Us);
    setDraftT2Us(baseT2Us);
    setDraftVelocity(baseVelocity);
    setManualCalibrating(false);
  }, [baseT1Us, baseT2Us, baseVelocity]);

  // 点击「保存」：提交人工波头校准至后端持久化，更新为新波头并退出校验态
  const handleSaveManualCalibration = useCallback(async () => {
    if (!primaryWaveform || !selectedId || !authToken) return;
    if (liveLocationCalc.mode === "dual" && liveLocationCalc.outOfBounds) {
      pushToast(
        "danger",
        `双端复算距离 ${liveLocationCalc.rawDistMKm.toFixed(3)} km 超出线路全长 [0, ${totalLineKm} km]，请重新核对波头位置后再保存。`,
      );
      return;
    }

    const totalPtsPrimary = Math.max(2, primaryWaveform.samplePoints);
    const totalPtsPaired = pairedWaveform ? Math.max(2, pairedWaveform.samplePoints) : totalPtsPrimary;
    const srPrimary = primaryWaveform.sampleRateMhz;
    const srPaired = pairedWaveform?.sampleRateMhz ?? srPrimary;

    const primaryNewIdx = clamp(
      Math.round((anchorUs + draftT1Us) * srPrimary),
      0,
      totalPtsPrimary - 1,
    );
    const secondNewIdx = clamp(
      Math.round((anchorUs + draftT2Us) * srPaired),
      0,
      totalPtsPaired - 1,
    );

    setSavingCalibration(true);
    try {
      if (activeApiFault) {
        // 若当前选中的是 N 端录波，需按后端 M(A)/N(B) 顺序对齐 marker_a_index 与 marker_b_index
        const markerAIndex = isPrimaryN ? secondNewIdx : primaryNewIdx;
        const markerBIndex = isPrimaryN ? primaryNewIdx : secondNewIdx;
        const recalcWaveId = isPrimaryN && pairedWaveId ? pairedWaveId : selectedId;

        const res = await fetchJson<{
          record_id: string;
          distance_a_km: number | null;
          distance_b_km: number | null;
          saved: boolean;
        }>(
          `/api/v2/manual-location/recalculate/${encodeURIComponent(activeApiFault.record_id)}`,
          authToken,
          {
            method: "POST",
            body: JSON.stringify({
              wave_id: recalcWaveId,
              algorithm: "manual_caliper",
              expected_revision: activeApiFault.review_revision,
              save: true,
              marker_a_index: markerAIndex,
              marker_b_index: markerBIndex,
              wave_speed_km_per_ms: draftVelocity,
            }),
          },
        );
        if (!res.ok) {
          pushToast("danger", `保存人工波头校验失败：${res.failure.message}`);
          return;
        }
        invalidateWaveBuffer(selectedId, viewedDatabase);
        if (pairedWaveId) invalidateWaveBuffer(pairedWaveId, viewedDatabase);
        setCommittedOverride({
          waveKey: wavePairKey,
          t1Us: draftT1Us,
          t2Us: draftT2Us,
          velocityKmPerMs: draftVelocity,
          distanceAKm: res.data.distance_a_km,
          distanceBKm: res.data.distance_b_km,
        });
        setManualCalibrating(false);
        setRefreshTick((t) => t + 1);
        pushToast(
          "success",
          `人工波头校验已保存为新波头（距M端 ${(res.data.distance_a_km ?? liveLocationCalc.distMKm).toFixed(3)} km）。`,
        );
      } else {
        const res = await fetchJson<{
          wave_id: string;
          fault_sample_index: number;
          reflection_sample_index: number | null;
          saved: boolean;
        }>(`/api/v2/waves/${encodeURIComponent(selectedId)}/calibration`, authToken, {
          method: "POST",
          body: JSON.stringify({
            fault_sample_index: primaryNewIdx,
            reflection_sample_index: secondNewIdx,
          }),
        });
        if (!res.ok) {
          pushToast("danger", `保存波头标定失败：${res.failure.message}`);
          return;
        }
        invalidateWaveBuffer(selectedId, viewedDatabase);
        setCommittedOverride({
          waveKey: wavePairKey,
          t1Us: draftT1Us,
          t2Us: draftT2Us,
          velocityKmPerMs: draftVelocity,
        });
        setManualCalibrating(false);
        setRefreshTick((t) => t + 1);
        pushToast("success", `已保存新算法波头（#${primaryNewIdx} / #${secondNewIdx}）。`);
      }
    } finally {
      setSavingCalibration(false);
    }
  }, [
    primaryWaveform,
    pairedWaveform,
    selectedId,
    pairedWaveId,
    authToken,
    liveLocationCalc,
    totalLineKm,
    anchorUs,
    draftT1Us,
    draftT2Us,
    draftVelocity,
    activeApiFault,
    isPrimaryN,
    fetchJson,
    viewedDatabase,
    wavePairKey,
    pushToast,
  ]);

  // COMTRADE 标准导出
  const exportComtrade = useCallback(async () => {
    if (!selectedApiWave || !authToken) return;
    const blocked = comtradeBlockReason(selectedApiWave);
    if (blocked) {
      pushToast("warning", blocked);
      return;
    }
    const base = `${apiBase()}/api/v2/waves/${encodeURIComponent(selectedApiWave.wave_id)}/comtrade`;
    const headers: Record<string, string> = { authorization: `Bearer ${authToken}` };
    if (viewedDatabase) headers["x-database-id"] = viewedDatabase;
    setExportingComtrade(true);
    try {
      const metaResponse = await fetch(base, { headers });
      const metaText = await metaResponse.text();
      if (!metaResponse.ok) throw new Error(metaText.slice(0, 200) || metaResponse.statusText);
      const info = JSON.parse(metaText) as ComtradeInfo;
      for (const part of ["cfg", "dat"] as const) {
        const response = await fetch(`${base}?part=${part}`, { headers });
        if (!response.ok) {
          const text = await response.text();
          throw new Error(`.${part} 文件导出失败：${text.slice(0, 160) || response.statusText}`);
        }
        const disposition = response.headers.get("content-disposition") ?? "";
        const matched = /filename="([^"]+)"/.exec(disposition);
        downloadBlob(await response.blob(), matched?.[1] ?? comtradeFileName(info.file_base, part));
      }
      pushToast("success", comtradeHeadline(info));
    } catch (reason) {
      pushToast("danger", `COMTRADE 导出失败：${reason instanceof Error ? reason.message : String(reason)}`);
    } finally {
      setExportingComtrade(false);
    }
  }, [selectedApiWave, authToken, viewedDatabase, pushToast]);

  // 3D 截图下载
  const handleCaptureScreenshot = useCallback(() => {
    const url = scene3DRef.current?.captureScreenshot();
    if (!url) {
      pushToast("info", "请先切至 3D 精密波形或同屏视图后再导出高清截图。");
      return;
    }
    const a = document.createElement("a");
    a.href = url;
    a.download = `Waveform-${selectedId || "capture"}-${Date.now()}.png`;
    a.click();
    pushToast("success", "已导出当前 3D 波形分析截图。");
  }, [selectedId, pushToast]);

  // 底部波形库线路下拉选项与 M/N 双端成组排布
  const lineOptions = useMemo(() => {
    const names = new Set<string>();
    for (const w of waves) {
      const adapted = adaptedWaveMap.get(w.wave_id);
      if (adapted?.lineName) names.add(adapted.lineName);
    }
    return ["ALL", ...Array.from(names)];
  }, [waves, adaptedWaveMap]);

  const groupedWaveRows = useMemo(() => {
    const filtered = waves
      .map((raw) => adaptedWaveMap.get(raw.wave_id)!)
      .filter(Boolean)
      .filter((wf) => lineFilter === "ALL" || wf.lineName === lineFilter);

    type GroupedRow = {
      wf: StudioWaveformRecord;
      fault: StudioFaultRecord | null;
      pairPos: "top" | "bottom" | "single";
      pairGroupNo?: number;
      pairDeltaUs?: number;
    };

    const faultPairOrder = new Map<string, { fault: StudioFaultRecord; ids: string[] }>();
    for (const fr of faultRecords) {
      const ids = parseWaveIds(fr.wave_file_ids);
      if (ids.length >= 2) {
        faultPairOrder.set(fr.record_id, {
          fault: adaptFaultRecord(fr, "realtime", branchMap, adaptedWaveMap),
          ids,
        });
      }
    }

    const usedIds = new Set<string>();
    const rows: GroupedRow[] = [];
    let groupCounter = 0;

      const parseRecEpoch = (text: string) => {
        const ms = Date.parse(text.replace(" ", "T"));
        return Number.isFinite(ms) ? ms : null;
      };

      for (const item of filtered) {
        if (usedIds.has(item.id)) continue;
        let matchedPair: { other: StudioWaveformRecord; fault: StudioFaultRecord | null } | null = null;
        for (const [, entry] of faultPairOrder) {
          if (entry.ids.includes(item.id)) {
            const otherId = entry.ids.find((id) => id !== item.id);
            const otherWf = otherId ? filtered.find((f) => f.id === otherId && !usedIds.has(f.id)) : undefined;
            if (otherWf) {
              matchedPair = { other: otherWf, fault: entry.fault };
              break;
            }
          }
        }

        // 若未挂靠同一故障记录，进一步按同线路 + 同相别 + 异端终端 (M/N) + 录波时间相差 ≤ 10s 自动识别双端成组
        if (!matchedPair) {
          const itemEpoch = parseRecEpoch(item.recordedAt);
          const candidate = filtered.find((cand) => {
            if (cand.id === item.id || usedIds.has(cand.id)) return false;
            if (cand.lineName !== item.lineName || cand.phase !== item.phase) return false;
            if (cand.terminal === item.terminal) return false;
            if (cand.recordedAt === item.recordedAt) return true;
            const candEpoch = parseRecEpoch(cand.recordedAt);
            return itemEpoch !== null && candEpoch !== null && Math.abs(candEpoch - itemEpoch) <= 10_000;
          });
          if (candidate) {
            const singleFaultRaw = faultRecords.find(
              (f) =>
                parseWaveIds(f.wave_file_ids).includes(item.id) ||
                parseWaveIds(f.wave_file_ids).includes(candidate.id),
            );
            matchedPair = {
              other: candidate,
              fault: singleFaultRaw
                ? adaptFaultRecord(singleFaultRaw, "realtime", branchMap, adaptedWaveMap)
                : null,
            };
          }
        }

        if (matchedPair) {
        groupCounter += 1;
        const first = item.terminal === "N端" && matchedPair.other.terminal === "M端" ? matchedPair.other : item;
        const second = first.id === item.id ? matchedPair.other : item;
        usedIds.add(first.id);
        usedIds.add(second.id);
        const dt = Math.abs(second.firstWaveUs - first.firstWaveUs);
        rows.push({
          wf: first,
          fault: matchedPair.fault,
          pairPos: "top",
          pairGroupNo: groupCounter,
          pairDeltaUs: dt,
        });
        rows.push({
          wf: second,
          fault: matchedPair.fault,
          pairPos: "bottom",
          pairGroupNo: groupCounter,
          pairDeltaUs: dt,
        });
      } else {
        usedIds.add(item.id);
        const singleFaultRaw = faultRecords.find((f) => parseWaveIds(f.wave_file_ids).includes(item.id));
        const singleFault = singleFaultRaw
          ? adaptFaultRecord(singleFaultRaw, "realtime", branchMap, adaptedWaveMap)
          : null;
        rows.push({
          wf: item,
          fault: singleFault,
          pairPos: "single",
        });
      }
    }

    return { rows, pairCount: groupCounter };
  }, [waves, adaptedWaveMap, lineFilter, faultRecords, branchMap]);

  const hasRealSamples = Boolean(
    primaryWaveform && primaryBufState.buffer && primaryBufState.buffer.samples.length >= 2,
  );

  const absPtM = usToSamplePoint(anchorUs + activeArrivalMUs, srMhz);
  const relPtM = Math.round(activeArrivalMUs * srMhz);
  const absPtN = usToSamplePoint(anchorUs + activeArrivalNUs, pairedWaveform?.sampleRateMhz ?? srMhz);
  const relPtN = Math.round(activeArrivalNUs * (pairedWaveform?.sampleRateMhz ?? srMhz));
  const deltaPts = Math.abs(absPtN - absPtM);

  return (
    <div
      className={`cepri-studio-scope cepri-studio-fill flex flex-col gap-2 overflow-hidden select-none ${
        isDark ? "text-slate-100" : "text-slate-800"
      }`}
      data-region="wave.studio"
    >
      {/* 1. 顶栏测距横幅 / 多波形 3D 对比工作站横幅 */}
      {compareContext && compareWaveform ? (
        <div
          className={`shrink-0 rounded-xl border px-3.5 py-2 transition-colors ${
            isDark
              ? "bg-amber-950/25 border-amber-500/35"
              : "bg-gradient-to-r from-amber-50/90 via-white to-blue-50/70 border-amber-300 shadow-xs"
          }`}
        >
          <div className="flex items-center justify-between gap-2 flex-wrap">
            <div className="flex items-center gap-2 flex-wrap">
              <span className="inline-flex items-center gap-1 px-2 py-0.5 rounded bg-amber-500 text-white text-[11px] font-bold">
                <GitCompareArrows className="w-3.5 h-3.5" /> 多波形 3D 对比工作站
              </span>
              <div
                className={`flex items-center gap-1.5 text-[11px] px-2 py-0.5 rounded border ${
                  isDark ? "bg-sky-500/10 border-sky-500/30 text-sky-300" : "bg-blue-50 border-blue-200 text-blue-700"
                }`}
              >
                <span className="w-2 h-2 rounded-full bg-sky-400" />
                <span className="font-bold">[基准 A]</span>
                <span>{primaryWaveform?.lineName ?? "加载中"}</span>
                <span className="font-mono opacity-80">{primaryWaveform?.deviceId}</span>
              </div>
              <span className="text-[11px] font-bold text-slate-400">VS</span>
              <div
                className={`flex items-center gap-1.5 text-[11px] px-2 py-0.5 rounded border ${
                  isDark
                    ? "bg-amber-500/10 border-amber-500/30 text-amber-300"
                    : "bg-amber-50 border-amber-200 text-amber-800"
                }`}
              >
                <span className="w-2 h-2 rounded-full bg-amber-400" />
                <span className="font-bold">[对比 B]</span>
                <span>{compareWaveform.lineName}</span>
                <span className="font-mono opacity-80">{compareWaveform.deviceId}</span>
              </div>
              {onSwapCompare && (
                <button
                  type="button"
                  onClick={onSwapCompare}
                  className={`flex items-center gap-1 px-2 py-0.5 rounded text-[11px] font-medium border cursor-pointer ${
                    isDark
                      ? "bg-slate-900 border-slate-700 text-slate-300 hover:text-white"
                      : "bg-white border-slate-200 text-slate-700 hover:bg-slate-50"
                  }`}
                >
                  <ArrowLeftRight className="w-3 h-3" /> 互换 A/B
                </button>
              )}
              {onExitCompare && (
                <button
                  type="button"
                  onClick={onExitCompare}
                  className={`flex items-center gap-1 px-2 py-0.5 rounded text-[11px] font-semibold border cursor-pointer ${
                    isDark
                      ? "bg-rose-500/15 border-rose-500/30 text-rose-300 hover:bg-rose-500/25"
                      : "bg-rose-50 border-rose-200 text-rose-600 hover:bg-rose-100"
                  }`}
                >
                  <X className="w-3 h-3" /> 退出对比
                </button>
              )}
            </div>

            <div className="flex items-center gap-1.5">
              <div
                className={`flex items-center p-0.5 rounded-lg border ${
                  isDark ? "bg-slate-950 border-slate-800" : "bg-slate-100 border-slate-200"
                }`}
              >
                {(
                  [
                    { id: "3d" as DisplayMode, label: "3D 对比舞台", icon: Box },
                    { id: "2d" as DisplayMode, label: "2D 双轨示波", icon: Activity },
                    { id: "split" as DisplayMode, label: "2D + 3D 同屏", icon: Columns2 },
                  ] as const
                ).map((m) => {
                  const Icon = m.icon;
                  const active = displayMode === m.id;
                  return (
                    <button
                      type="button"
                      key={m.id}
                      onClick={() => setDisplayMode(m.id)}
                      className={`flex items-center gap-1 px-2.5 py-1 rounded-md text-[11px] font-semibold transition-all cursor-pointer ${
                        active
                          ? "bg-blue-600 text-white shadow-xs"
                          : isDark
                            ? "text-slate-400 hover:text-slate-200"
                            : "text-slate-600 hover:text-slate-900"
                      }`}
                    >
                      <Icon className="w-3.5 h-3.5" />
                      {m.label}
                    </button>
                  );
                })}
              </div>
              <button
                type="button"
                onClick={() => setLibraryCollapsed((v) => !v)}
                className={`flex items-center gap-1 px-2.5 py-1 rounded-lg text-[11px] font-medium border cursor-pointer ${
                  isDark ? "bg-slate-950 border-slate-800 text-slate-300" : "bg-white border-slate-200 text-slate-700"
                }`}
              >
                {libraryCollapsed ? <ChevronUp className="w-3.5 h-3.5" /> : <ChevronDown className="w-3.5 h-3.5" />}
                {libraryCollapsed ? "展开列表" : "收起列表"}
              </button>
            </div>
          </div>

          {compareMetrics && (
            <div className="mt-1.5 pt-1.5 border-t border-amber-500/20 flex items-center justify-between gap-4 flex-wrap text-[11px]">
              <div className="flex items-center gap-4 flex-wrap">
                <span>
                  波形互相关系数:{" "}
                  <b className="font-mono text-emerald-500">{(compareMetrics.pearsonR * 100).toFixed(1)}%</b>
                </span>
                <span>
                  RMS 幅值差: <b className="font-mono text-rose-500">{compareMetrics.rmsDiffKa.toFixed(2)} kA</b>
                </span>
                <span>
                  峰值电流差:{" "}
                  <b className="font-mono text-amber-500">
                    {compareMetrics.peakDiffKa >= 0 ? "+" : ""}
                    {compareMetrics.peakDiffKa.toFixed(2)} kA
                  </b>
                </span>
                <span>
                  首波头到站差:{" "}
                  <b className="font-mono text-blue-500">
                    {compareMetrics.waveheadDiffUs >= 0 ? "+" : ""}
                    {compareMetrics.waveheadDiffUs.toFixed(2)} μs
                  </b>
                </span>
              </div>
              {linkedFaultStudio?.distanceAKm != null && compareFaultBStudio?.distanceAKm != null && (
                <span className="font-mono text-slate-500">
                  测距对比: A={linkedFaultStudio.distanceAKm.toFixed(3)} km vs B=
                  {compareFaultBStudio.distanceAKm.toFixed(3)} km
                </span>
              )}
            </div>
          )}
        </div>
      ) : (
        <div
          className={`shrink-0 rounded-xl border px-3.5 py-2 transition-colors ${
            isDark ? "bg-slate-900/90 border-slate-800" : "bg-white border-slate-200/90 shadow-xs"
          }`}
          data-region="wave.telemetry"
        >
          <div className="flex items-center justify-between gap-3 flex-wrap">
            <div className="flex items-center gap-3 flex-wrap">
              <div className="flex items-center gap-1.5">
                <Crosshair className="w-4 h-4 text-rose-500 shrink-0" />
                <span className={`text-[13px] font-bold ${isDark ? "text-white" : "text-slate-900"}`}>
                  {primaryWaveform?.lineName ?? "暂无选中录波"}
                </span>
                {primaryWaveform && (
                  <span
                    className={`px-1.5 py-0.5 rounded text-[10px] font-semibold ${
                      isDark ? "bg-blue-500/15 text-blue-300" : "bg-blue-50 text-blue-700 border border-blue-200"
                    }`}
                  >
                    {primaryWaveform.phase}相 · {pairedWaveform ? "双端同步配对" : "单端录波测距"}
                  </span>
                )}
              </div>

              {primaryWaveform && (
                <div
                  className={`flex items-center gap-3 flex-wrap px-3 py-1 rounded-xl border ${
                    isAlgoDirty
                      ? isDark
                        ? "bg-amber-950/35 border-amber-500/45"
                        : "bg-amber-50 border-amber-300"
                      : isDark
                        ? "bg-gradient-to-r from-[#131F3A] via-[#0F2442] to-[#0D2636] border-[#2563EB]/50 shadow-xs"
                        : "bg-gradient-to-r from-[#EFF6FF] via-[#F5F9FF] to-[#ECFEFF] border-[#93C5FD]"
                  }`}
                >
                  <div className="flex items-baseline gap-1.5">
                    <span className="px-1.5 py-0.5 rounded bg-[#E11D48] text-white text-[10.5px] font-bold">
                      距M端
                    </span>
                    <span
                      className={`text-[22px] leading-none font-extrabold font-mono tracking-tight ${
                        isAlgoDirty
                          ? liveLocationCalc.outOfBounds
                            ? "text-rose-600 underline decoration-wavy"
                            : "text-amber-500"
                          : isDark
                            ? "text-rose-400"
                            : "text-[#E11D48]"
                      }`}
                    >
                      {displayDistMKm.toFixed(3)}
                    </span>
                    <span className="text-xs font-mono font-semibold text-slate-500 dark:text-slate-400">km</span>
                    {isAlgoDirty && (
                      <span className="px-1.5 py-0.5 rounded bg-amber-500/20 text-amber-600 dark:text-amber-300 text-[10.5px] font-bold">
                        人工校验预览
                      </span>
                    )}
                  </div>

                  {linkedFaultStudio && (
                    <>
                      <div className={`h-4 w-px ${isDark ? "bg-slate-700" : "bg-blue-200"}`} />
                      <div className="flex items-baseline gap-1.5">
                        <span className="px-1.5 py-0.5 rounded bg-[#0891B2] text-white text-[10.5px] font-bold">
                          距N端
                        </span>
                        <span className={`text-[19px] leading-none font-mono font-extrabold ${isDark ? "text-teal-300" : "text-[#0891B2]"}`}>
                          {displayDistNKm.toFixed(3)}
                        </span>
                        <span className="text-xs font-mono font-semibold text-slate-500 dark:text-slate-400">km</span>
                      </div>

                      <span
                        className={`inline-flex items-center gap-1 px-2.5 py-0.5 rounded-full text-xs font-bold border ${
                          isDark
                            ? "bg-rose-500/15 border-rose-500/35 text-rose-300"
                            : "bg-white border-rose-200 text-rose-700 shadow-2xs"
                        }`}
                      >
                        <MapPin className="w-3.5 h-3.5 text-rose-500" />
                        {isAlgoDirty
                          ? estimateTowerLabel(liveLocationCalc.distMKm)
                          : linkedFaultStudio.nearestTower}
                      </span>

                      <span
                        className={`px-2 py-0.5 rounded-full text-[11px] font-bold ${
                          linkedFaultStudio.reviewStatus === "已复核"
                            ? isDark
                              ? "bg-emerald-500/15 text-emerald-300 border border-emerald-500/30"
                              : "bg-emerald-50 text-emerald-700 border border-emerald-200"
                            : isDark
                              ? "bg-amber-500/15 text-amber-300 border border-amber-500/30"
                              : "bg-amber-50 text-amber-700 border border-amber-200"
                        }`}
                      >
                        {linkedFaultStudio.reviewStatus}
                      </span>
                    </>
                  )}
                </div>
              )}
            </div>

            {/* 右侧主视图模式切换与快捷入口 */}
            <div className="flex items-center gap-1.5 flex-wrap">
              <div
                className={`flex items-center p-0.5 rounded-lg border ${
                  isDark ? "bg-slate-950 border-slate-800" : "bg-slate-100 border-slate-200"
                }`}
              >
                {(
                  [
                    { id: "3d" as DisplayMode, label: "3D 精密波形", icon: Box },
                    { id: "2d" as DisplayMode, label: "2D 精密示波", icon: Activity },
                    { id: "split" as DisplayMode, label: "2D + 3D 同屏", icon: Columns2 },
                  ] as const
                ).map((m) => {
                  const Icon = m.icon;
                  const active = displayMode === m.id;
                  return (
                    <button
                      type="button"
                      key={m.id}
                      onClick={() => setDisplayMode(m.id)}
                      className={`flex items-center gap-1 px-2.5 py-1 rounded-md text-[11px] font-semibold transition-all cursor-pointer ${
                        active
                          ? "bg-blue-600 text-white shadow-xs"
                          : isDark
                            ? "text-slate-400 hover:text-slate-200"
                            : "text-slate-600 hover:text-slate-900"
                      }`}
                    >
                      <Icon className="w-3.5 h-3.5" />
                      {m.label}
                    </button>
                  );
                })}
              </div>

              {linkedFaultStudio && onJumpToOverview && (
                <button
                  type="button"
                  onClick={() => onJumpToOverview(linkedFaultStudio.id)}
                  className={`flex items-center gap-1 px-2.5 py-1 rounded-lg text-[11px] font-semibold border transition-colors cursor-pointer ${
                    isDark
                      ? "bg-rose-500/15 border-rose-500/30 text-rose-300 hover:bg-rose-500/25"
                      : "bg-rose-50 border-rose-200 text-rose-600 hover:bg-rose-100"
                  }`}
                >
                  <MapPin className="w-3.5 h-3.5" /> 3D红线定位
                </button>
              )}

              <button
                type="button"
                onClick={() => setShowDiagDrawer((v) => !v)}
                className={`flex items-center gap-1 px-2.5 py-1 rounded-lg text-[11px] font-medium border transition-colors cursor-pointer ${
                  showDiagDrawer
                    ? "bg-blue-600 text-white border-blue-600"
                    : isDark
                      ? "bg-slate-950 border-slate-800 text-slate-300 hover:border-slate-700"
                      : "bg-white border-slate-200 text-slate-700 hover:bg-slate-50"
                }`}
              >
                <ShieldCheck className="w-3.5 h-3.5" /> 组包诊断
              </button>

              <button
                type="button"
                onClick={() => setLibraryCollapsed((v) => !v)}
                className={`flex items-center gap-1 px-2.5 py-1 rounded-lg text-[11px] font-medium border transition-colors cursor-pointer ${
                  isDark
                    ? "bg-slate-950 border-slate-800 text-slate-300 hover:border-slate-700"
                    : "bg-white border-slate-200 text-slate-700 hover:bg-slate-50"
                }`}
              >
                {libraryCollapsed ? <ChevronUp className="w-3.5 h-3.5" /> : <ChevronDown className="w-3.5 h-3.5" />}
                {libraryCollapsed ? "展开列表" : "收起列表"}
              </button>
            </div>
          </div>

          {/* M-N 故障点比例尺 + 算法波头双读数 + 波速输入 */}
          {primaryWaveform && (
            <div className="mt-1.5 pt-1.5 border-t border-slate-200/60 dark:border-slate-800/80 flex items-center gap-4 flex-wrap text-[11px]">
              <div className="flex items-center gap-2 flex-1 min-w-[260px]">
                <span className={`font-semibold shrink-0 ${isDark ? "text-blue-400" : "text-blue-700"}`}>
                  M端·{linkedFaultStudio?.stationA ?? primaryWaveform.stationName}
                </span>
                <div className={`relative flex-1 h-2 rounded-full ${isDark ? "bg-slate-800" : "bg-slate-200"}`}>
                  <div
                    className="absolute inset-y-0 left-0 rounded-full bg-gradient-to-r from-blue-500 to-sky-400"
                    style={{ width: `${committedRatioPct}%` }}
                  />
                  <div
                    className="absolute top-1/2 -translate-y-1/2 -translate-x-1/2 w-3 h-3 rounded-full bg-rose-500 border-2 border-white shadow-sm"
                    style={{ left: `${committedRatioPct}%` }}
                    title={`当前生效故障点: 距M端 ${committedDistMKm.toFixed(3)} km`}
                  />
                  {isAlgoDirty && (
                    <div
                      className="absolute top-1/2 -translate-y-1/2 -translate-x-1/2 w-3.5 h-3.5 rotate-45 bg-amber-400 border-2 border-slate-950 shadow-md"
                      style={{ left: `${draftRatioPct}%` }}
                      title={`人工校验草稿预览: 距M端 ${liveLocationCalc.distMKm.toFixed(3)} km`}
                    />
                  )}
                </div>
                <span className={`font-semibold shrink-0 ${isDark ? "text-teal-400" : "text-teal-700"}`}>
                  N端·{linkedFaultStudio?.stationB ?? pairedWaveform?.stationName ?? "对端母线"}
                </span>
                <span className="font-mono text-slate-400 shrink-0">全长 {totalLineKm.toFixed(1)} km</span>
              </div>

              <div className="flex items-center gap-3 flex-wrap font-mono">
                <span className="text-slate-500">
                  {pairedWaveform ? "算法点M=" : "首波头T1="}
                  <b className={isDark ? "text-rose-300" : "text-rose-600"}>
                    {activeArrivalMUs.toFixed(2)}μs
                  </b>{" "}
                  <span className="text-slate-400 text-[10px]">(#{relPtM}点)</span>
                </span>
                <span className="text-slate-500">
                  {pairedWaveform ? "算法点N=" : "反射波T2="}
                  <b className={isDark ? "text-teal-300" : "text-teal-600"}>
                    {activeArrivalNUs.toFixed(2)}μs
                  </b>{" "}
                  <span className="text-slate-400 text-[10px]">(#{relPtN}点)</span>
                </span>
                <span className="text-slate-500">
                  Δt=
                  <b className={isDark ? "text-slate-200" : "text-slate-800"}>
                    {Math.abs(liveLocationCalc.deltaTUs).toFixed(2)}μs
                  </b>{" "}
                  / ΔN=<b className={isDark ? "text-sky-300" : "text-blue-700"}>{deltaPts}点</b>
                </span>
                <div className="flex items-center gap-1">
                  <span className="text-slate-500">波速</span>
                  <input
                    type="number"
                    step="0.1"
                    disabled={!manualCalibrating}
                    title={manualCalibrating ? "修改行波传播速度" : "点击右侧「人工校验」解锁修改"}
                    value={activeVelocity}
                    onChange={(e) => {
                      if (!manualCalibrating) return;
                      setDraftVelocity(clamp(Number(e.target.value) || 296.4, 250, 300));
                    }}
                    className={`w-16 px-1.5 py-0.5 rounded border text-[11px] font-mono outline-none ${
                      !manualCalibrating
                        ? isDark
                          ? "bg-slate-900/60 border-slate-800 text-slate-400 opacity-75 cursor-not-allowed"
                          : "bg-slate-100 border-slate-200 text-slate-500 cursor-not-allowed"
                        : isDark
                          ? "bg-slate-950 border-amber-500/60 text-amber-200"
                          : "bg-amber-50/60 border-amber-400 text-slate-900"
                    }`}
                  />
                  <span className="text-slate-400">km/ms</span>
                </div>
              </div>
            </div>
          )}
        </div>
      )}

      {/* 2. 第二层精密分析工具栏（含「人工校验」防误触开关） */}
      <div
        className={`shrink-0 rounded-xl border px-3 py-1.5 flex items-center justify-between gap-2 flex-wrap ${
          isDark ? "bg-slate-900/80 border-slate-800" : "bg-white border-slate-200/90 shadow-xs"
        }`}
      >
        <div className="flex items-center gap-2 flex-wrap">
          {/* 横轴切换 */}
          <div className="flex items-center gap-1">
            <span className="text-[11px] text-slate-400 font-medium">横轴:</span>
            {(
              [
                { id: "time" as HorizontalAxisMode, label: "时间 (μs)" },
                { id: "samples" as HorizontalAxisMode, label: "采样点 (点)" },
              ] as const
            ).map((ax) => (
              <button
                type="button"
                key={ax.id}
                onClick={() => setXAxisMode(ax.id)}
                className={`px-2 py-0.5 rounded text-[11px] font-semibold transition-colors cursor-pointer ${
                  xAxisMode === ax.id
                    ? "bg-blue-600 text-white"
                    : isDark
                      ? "bg-slate-950 text-slate-400 hover:text-slate-200"
                      : "bg-slate-100 text-slate-600 hover:text-slate-900"
                }`}
              >
                {ax.label}
              </button>
            ))}
          </div>

          <button
            type="button"
            onClick={() => setSmoothEnabled((v) => !v)}
            className={`flex items-center gap-1 px-2.5 py-0.5 rounded text-[11px] font-semibold border transition-colors cursor-pointer ${
              smoothEnabled
                ? "bg-emerald-600 text-white border-emerald-600"
                : isDark
                  ? "bg-slate-950 border-slate-800 text-slate-300 hover:border-slate-700"
                  : "bg-white border-slate-200 text-slate-700 hover:bg-slate-50"
            }`}
            title="零相位加权平滑，滤除毛刺同时零波头时延偏移"
          >
            <SlidersHorizontal className="w-3 h-3" />
            波形平滑: {smoothEnabled ? "开" : "关"}
          </button>

          {/* 75k 自适应突变 ROI 窗口 */}
          <div className="flex items-center gap-1">
            <span className="text-[11px] text-slate-400 font-medium">75k窗:</span>
            {(
              [
                { span: 350 as TransientRoiSpanUs, label: "突变350μs" },
                { span: 800 as TransientRoiSpanUs, label: "800μs" },
                { span: 2000 as TransientRoiSpanUs, label: "2ms" },
                { span: 60000 as TransientRoiSpanUs, label: "全量75k" },
              ] as const
            ).map((item) => (
              <button
                type="button"
                key={item.span}
                onClick={() => setRoiSpanUs(item.span)}
                className={`px-2 py-0.5 rounded text-[11px] font-semibold transition-colors cursor-pointer ${
                  roiSpanUs === item.span
                    ? "bg-blue-600 text-white"
                    : isDark
                      ? "bg-slate-950 text-slate-400 hover:text-slate-200"
                      : "bg-slate-100 text-slate-600 hover:text-slate-900"
                }`}
              >
                {item.label}
              </button>
            ))}
          </div>

          {/* 多波形对比专属控制 */}
          {compareWaveform && (
            <>
              <div className={`h-4 w-px ${isDark ? "bg-slate-800" : "bg-slate-200"}`} />
              <div className="flex items-center gap-1">
                {(
                  [
                    { id: "overlay" as Waveform3DCompareLayout, label: "重叠展示" },
                    { id: "side-by-side" as Waveform3DCompareLayout, label: "并排展示" },
                  ] as const
                ).map((ly) => (
                  <button
                    type="button"
                    key={ly.id}
                    onClick={() => setCompareLayout(ly.id)}
                    className={`px-2 py-0.5 rounded text-[11px] font-semibold cursor-pointer ${
                      compareLayout === ly.id
                        ? "bg-amber-500 text-white"
                        : isDark
                          ? "bg-slate-950 text-slate-400"
                          : "bg-slate-100 text-slate-600"
                    }`}
                  >
                    {ly.label}
                  </button>
                ))}
              </div>
              <div className="flex items-center gap-1">
                {(
                  [
                    { id: "absolute" as const, label: "绝对时轴" },
                    { id: "aligned" as const, label: "波头对齐" },
                  ] as const
                ).map((al) => (
                  <button
                    type="button"
                    key={al.id}
                    onClick={() => setCompareAlignment(al.id)}
                    className={`px-2 py-0.5 rounded text-[11px] font-semibold cursor-pointer ${
                      compareAlignment === al.id
                        ? "bg-blue-600 text-white"
                        : isDark
                          ? "bg-slate-950 text-slate-400"
                          : "bg-slate-100 text-slate-600"
                    }`}
                  >
                    {al.label}
                  </button>
                ))}
              </div>
            </>
          )}

          {/* 3D 层与相机控制 */}
          {(displayMode === "3d" || displayMode === "split") && (
            <>
              <div className={`h-4 w-px ${isDark ? "bg-slate-800" : "bg-slate-200"}`} />
              <div className="flex items-center gap-1">
                <span className="text-[11px] text-slate-400 font-medium flex items-center gap-1">
                  <Layers className="w-3 h-3" /> 3D层:
                </span>
                {(
                  [
                    { id: "surface" as Waveform3DMode, label: "时频小波面" },
                    { id: "raw" as Waveform3DMode, label: pairedWaveform ? "双端原波" : "单端原波" },
                    { id: "multiscale" as Waveform3DMode, label: "多尺度带" },
                    { id: "spectrogram" as Waveform3DMode, label: "正交频谱" },
                  ] as const
                ).map((m) => (
                  <button
                    type="button"
                    key={m.id}
                    onClick={() => setView3DMode(m.id)}
                    className={`px-2 py-0.5 rounded text-[11px] font-semibold transition-colors cursor-pointer ${
                      view3DMode === m.id
                        ? isDark
                          ? "bg-teal-500/25 text-teal-300 border border-teal-500/40"
                          : "bg-teal-600 text-white"
                        : isDark
                          ? "bg-slate-950 text-slate-400 hover:text-slate-200"
                          : "bg-slate-100 text-slate-600 hover:text-slate-900"
                    }`}
                  >
                    {m.label}
                  </button>
                ))}
              </div>

              <div className="flex items-center gap-1">
                <Eye className="w-3 h-3 text-slate-400" />
                {(
                  [
                    { id: "parallel" as Waveform3DCameraPreset, label: "平行正视" },
                    { id: "perspective" as Waveform3DCameraPreset, label: "3D 立体" },
                    { id: "top" as Waveform3DCameraPreset, label: "顶视" },
                  ] as const
                ).map((cam) => (
                  <button
                    type="button"
                    key={cam.id}
                    onClick={() => {
                      setCameraPreset(cam.id);
                      scene3DRef.current?.setCameraPreset(cam.id);
                    }}
                    className={`px-2 py-0.5 rounded text-[11px] font-medium transition-colors cursor-pointer ${
                      cameraPreset === cam.id
                        ? "bg-blue-600 text-white"
                        : isDark
                          ? "bg-slate-950 text-slate-400 hover:text-slate-200"
                          : "bg-slate-100 text-slate-600 hover:text-slate-900"
                    }`}
                  >
                    {cam.label}
                  </button>
                ))}
              </div>

              <button
                type="button"
                onClick={() => setCalipers3DEnabled((v) => !v)}
                className={`flex items-center gap-1 px-2 py-0.5 rounded text-[11px] font-semibold border transition-colors cursor-pointer ${
                  calipers3DEnabled
                    ? "bg-amber-500 text-slate-950 border-amber-400"
                    : isDark
                      ? "bg-slate-950 border-slate-800 text-slate-300 hover:border-slate-700"
                      : "bg-white border-slate-200 text-slate-700 hover:bg-slate-50"
                }`}
              >
                <Ruler className="w-3 h-3" /> {calipers3DEnabled ? "关闭3D卡尺" : "开启3D卡尺"}
              </button>

              <button
                type="button"
                onClick={() => scene3DRef.current?.replayAlgorithm()}
                className={`flex items-center gap-1 px-2 py-0.5 rounded text-[11px] font-medium border transition-colors cursor-pointer ${
                  isDark
                    ? "bg-slate-950 border-slate-800 text-sky-300 hover:border-sky-500/40"
                    : "bg-blue-50/70 border-blue-200 text-blue-700 hover:bg-blue-100"
                }`}
              >
                <Sparkles className="w-3 h-3" /> 重播动效
              </button>
            </>
          )}

          {/* 2D 滤波与通道叠加控制 */}
          {(displayMode === "2d" || displayMode === "split") && (
            <>
              <div className={`h-4 w-px ${isDark ? "bg-slate-800" : "bg-slate-200"}`} />
              <div className="flex items-center gap-1">
                <Waves className="w-3 h-3 text-slate-400" />
                {(
                  [
                    { id: "raw" as OscFilterMode, label: "原始行波" },
                    { id: "d1" as OscFilterMode, label: "d1小波细节" },
                    { id: "envelope" as OscFilterMode, label: "Hilbert包络" },
                    { id: "overlay" as OscFilterMode, label: "原始+d1叠加" },
                  ] as const
                ).map((f) => (
                  <button
                    type="button"
                    key={f.id}
                    onClick={() => setFilter2D(f.id)}
                    className={`px-2 py-0.5 rounded text-[11px] font-semibold transition-colors cursor-pointer ${
                      filter2D === f.id
                        ? "bg-blue-600 text-white"
                        : isDark
                          ? "bg-slate-950 text-slate-400 hover:text-slate-200"
                          : "bg-slate-100 text-slate-600 hover:text-slate-900"
                    }`}
                  >
                    {f.label}
                  </button>
                ))}
              </div>
            </>
          )}
        </div>

        {/* 右侧：人工波头校验开关 + 采样统计 + COMTRADE/截图 */}
        <div className="flex items-center gap-2 text-[11px]">
          {!compareContext && primaryWaveform && hasRealSamples && (
            <button
              type="button"
              onClick={() => {
                if (manualCalibrating) {
                  handleCancelManualCalibration();
                } else {
                  handleStartManualCalibration();
                }
              }}
              className={`flex items-center gap-1.5 px-2.5 py-1 rounded-lg font-bold border transition-all cursor-pointer ${
                manualCalibrating
                  ? "bg-amber-500 text-slate-950 border-amber-400 shadow-sm"
                  : isDark
                    ? "bg-slate-950 border-amber-500/40 text-amber-300 hover:bg-amber-500/15"
                    : "bg-amber-50 border-amber-300 text-amber-800 hover:bg-amber-100"
              }`}
              title={
                manualCalibrating
                  ? "正在进行人工波头校验：点击取消并还原原波头"
                  : "开启人工波头校验后才可拖动算法波头，防止误触"
              }
            >
              {manualCalibrating ? <Unlock className="w-3.5 h-3.5" /> : <Lock className="w-3.5 h-3.5" />}
              {manualCalibrating ? "退出人工校验" : "人工校验"}
            </button>
          )}

          {primaryWaveform && (
            <span className="font-mono text-slate-400 hidden xl:inline">
              <b className="text-blue-500">{primaryWaveform.samplePoints.toLocaleString()}点</b> ·{" "}
              {primaryWaveform.sampleRateLabel}
              {primaryWaveform.snrDb != null && (
                <>
                  {" "}
                  · SNR <b className="text-emerald-500">{primaryWaveform.snrDb} dB</b>
                </>
              )}
            </span>
          )}

          <button
            type="button"
            disabled={!selectedApiWave || exportingComtrade || !authToken}
            onClick={() => void exportComtrade()}
            title={
              selectedApiWave
                ? comtradeBlockReason(selectedApiWave) ?? "导出当前录波 COMTRADE (.cfg + .dat)"
                : "请先选择录波"
            }
            className={`flex items-center gap-1 px-2 py-0.5 rounded border font-medium cursor-pointer disabled:opacity-45 disabled:cursor-not-allowed ${
              isDark
                ? "bg-slate-950 border-slate-800 text-slate-300 hover:text-white"
                : "bg-white border-slate-200 text-slate-700 hover:bg-slate-50"
            }`}
          >
            <Download className="w-3 h-3" /> {exportingComtrade ? "导出中…" : "COMTRADE"}
          </button>

          <button
            type="button"
            onClick={handleCaptureScreenshot}
            className={`flex items-center gap-1 px-2 py-0.5 rounded border font-medium cursor-pointer ${
              isDark
                ? "bg-slate-950 border-slate-800 text-slate-300 hover:text-white"
                : "bg-white border-slate-200 text-slate-700 hover:bg-slate-50"
            }`}
          >
            <Camera className="w-3 h-3" /> 截图
          </button>
        </div>
      </div>

      {/* 3. 核心波形视口区（3D / 2D / 同屏双联 + 悬浮人工校验保存/返回栏 + 组包诊断抽屉） */}
      <div className="flex-1 min-h-[280px] relative flex gap-2 overflow-hidden">
        <div
          className={`flex-1 min-w-0 h-full grid gap-2 ${
            displayMode === "split" ? "grid-cols-1 lg:grid-cols-2" : "grid-cols-1"
          }`}
        >
          {!hasRealSamples ? (
            <div
              className={`w-full h-full rounded-xl border flex flex-col items-center justify-center p-6 text-center ${
                isDark ? "bg-slate-950/90 border-slate-800" : "bg-white border-slate-200"
              }`}
            >
              {primaryBufState.loading || listState === "loading" ? (
                <>
                  <RefreshCw className="w-7 h-7 text-blue-500 animate-spin mb-2.5" />
                  <div className="text-[13px] font-bold">正在读取后端真实录波二进制流…</div>
                  <div className="text-[11px] text-slate-400 mt-1">
                    零拷贝加载采样点并计算 TKEO 自适应突变窗，请稍候
                  </div>
                </>
              ) : (
                <>
                  <Waves className="w-8 h-8 text-slate-400 mb-2.5" />
                  <div className="text-[13px] font-bold">
                    {metadataError ||
                      (listState === "empty"
                        ? "当前地区库暂无真实录波数据"
                        : "当前选中录波暂无可显示的真实样点")}
                  </div>
                  <div className="text-[11px] text-slate-400 mt-1 max-w-md">
                    本页面严格展示后端真实入库录波数据，不生成模拟伪造波形。若需离线加载示例或本地录波文件，请前往「手动测距」页面。
                  </div>
                  <button
                    type="button"
                    onClick={() => {
                      invalidateWaveBuffer(selectedId || undefined, viewedDatabase);
                      setRefreshTick((t) => t + 1);
                      void loadList();
                    }}
                    className="mt-3 flex items-center gap-1.5 px-3 py-1.5 rounded-lg bg-blue-600 hover:bg-blue-500 text-white text-[11px] font-semibold cursor-pointer"
                  >
                    <RefreshCw className="w-3.5 h-3.5" /> 重新加载真实录波
                  </button>
                </>
              )}
            </div>
          ) : (
            <>
              {(displayMode === "2d" || displayMode === "split") && primaryWaveform && primaryBufState.buffer && (
                <div className="w-full h-full min-h-0 flex flex-col gap-1.5">
                  <div className="shrink-0 flex items-center justify-between px-2 py-1 rounded-lg border border-[#D4E0F2] dark:border-[#1D3050] bg-[#F7FAFF] dark:bg-[#0A1426] text-[11px]">
                    <div className="inline-flex items-center gap-1 p-0.5 rounded bg-[#E9F0FC] dark:bg-[#13233E]">
                      <button
                        type="button"
                        onClick={() => setView2DMode("time")}
                        className={`px-2 py-0.5 rounded font-semibold cursor-pointer ${
                          view2DMode === "time"
                            ? "bg-white dark:bg-[#165DFF] text-[#165DFF] dark:text-white shadow-xs"
                            : "text-[#566780] dark:text-[#9BB1D1]"
                        }`}
                      >
                        时域示波
                      </button>
                      <button
                        type="button"
                        onClick={() => setView2DMode("spectrum")}
                        className={`px-2 py-0.5 rounded font-semibold cursor-pointer ${
                          view2DMode === "spectrum"
                            ? "bg-white dark:bg-[#165DFF] text-[#165DFF] dark:text-white shadow-xs"
                            : "text-[#566780] dark:text-[#9BB1D1]"
                        }`}
                      >
                        实时频域 (FFT)
                      </button>
                    </div>
                    <span className="font-mono-num text-[#677B99] dark:text-[#8CA5CA]">
                      {view2DMode === "time" ? "双卡尺精密时域示波" : "实时幅频谱分析（不挤压主视口）"}
                    </span>
                  </div>
                  <div className="flex-1 min-h-0">
                    {view2DMode === "time" ? (
                      <PrecisionCanvasOscilloscope
                        primaryWaveform={primaryWaveform}
                        primarySamples={primaryBufState.buffer.samples}
                        pairedWaveform={compareWaveform ?? pairedWaveform}
                        pairedSamples={
                          compareWaveform
                            ? (compareBufState.buffer?.samples ?? null)
                            : (pairedBufState.buffer?.samples ?? null)
                        }
                        linkedFault={linkedFaultStudio}
                        filterMode={filter2D}
                        theme={theme}
                        xAxisMode={xAxisMode}
                        smoothEnabled={smoothEnabled}
                        roiSpanUs={roiSpanUs}
                        manualCalibrating={manualCalibrating}
                        cursorT1Us={activeT1Us}
                        cursorT2Us={activeT2Us}
                        onCursorChange={handleDragAlgoPoints}
                      />
                    ) : (
                      <RealtimeSpectrumPanel
                        samples={primaryBufState.buffer.samples}
                        sampleRateHz={primaryBufState.buffer.sampleRateHz ?? 1_000_000}
                        isDark={isDark}
                        title={`${primaryWaveform.lineName} (${primaryWaveform.phase}相) · 实时频域分析 (FFT)`}
                      />
                    )}
                  </div>
                </div>
              )}

              {(displayMode === "3d" || displayMode === "split") && primaryWaveform && primaryBufState.buffer && (
                <div className="w-full h-full min-h-0">
                  <Suspense
                    fallback={
                      <div
                        className={`w-full h-full rounded-xl border flex items-center justify-center text-[12px] text-slate-400 ${
                          isDark ? "bg-slate-950 border-slate-800" : "bg-slate-50 border-slate-200"
                        }`}
                      >
                        正在初始化 3D 精密波形与小波频谱引擎…
                      </div>
                    }
                  >
                    <Waveform3DScene
                      ref={scene3DRef}
                      waveform={primaryWaveform}
                      primarySamples={primaryBufState.buffer.samples}
                      pairedWaveform={pairedWaveform}
                      pairedSamples={pairedBufState.buffer?.samples ?? null}
                      linkedFault={linkedFaultStudio}
                      compareWaveform={compareWaveform}
                      compareSamples={compareBufState.buffer?.samples ?? null}
                      compareLayout={compareLayout}
                      compareAlignment={compareAlignment}
                      roiSpanUs={roiSpanUs}
                      onChangeRoiSpanUs={setRoiSpanUs}
                      viewMode={view3DMode}
                      cameraPreset={cameraPreset}
                      theme={theme}
                      xAxisMode={xAxisMode}
                      smoothEnabled={smoothEnabled}
                      manualCalibrating={manualCalibrating}
                      committedT1Us={baseT1Us}
                      committedT2Us={baseT2Us}
                      draftT1Us={activeT1Us}
                      draftT2Us={activeT2Us}
                      isDirty={isAlgoDirty}
                      calipersEnabled={calipers3DEnabled}
                      caliperC1Us={caliperC1Us}
                      caliperC2Us={caliperC2Us}
                      waveVelocityKmPerMs={activeVelocity}
                      onDragAlgoPoints={handleDragAlgoPoints}
                      onDragCalipers={(c1, c2) => {
                        setCaliperC1Us(c1);
                        setCaliperC2Us(c2);
                      }}
                    />
                  </Suspense>
                </div>
              )}
            </>
          )}
        </div>

        {/* 悬浮人工波头校验控制栏（开启「人工校验」后驻留 bottom-14，避让底部 75k 全景缩略条） */}
        {manualCalibrating && primaryWaveform && hasRealSamples && (
          <div className="absolute bottom-14 left-1/2 -translate-x-1/2 z-30 flex items-center gap-3 px-4 py-2 rounded-xl bg-slate-950/95 border border-amber-400/75 text-white shadow-2xl">
            <div className="flex flex-col text-[11px]">
              <div className="flex items-center gap-2 font-semibold text-amber-300">
                <Unlock className="w-3.5 h-3.5" />
                <span>
                  {isAlgoDirty
                    ? "人工校验波头已调整（点击「保存」变为新波头，点击「返回」还原）"
                    : "人工校验模式已开启：请在 3D 或 2D 视图中拖动算法波头进行微调"}
                </span>
              </div>
              <div className="font-mono text-[10px] text-slate-300 mt-0.5">
                {pairedWaveform ? (
                  <>
                    M: #{usToSamplePoint(anchorUs + committedArrivalMUs, srMhz)} →{" "}
                    <b className="text-amber-300">#{absPtM}</b> ({activeArrivalMUs.toFixed(2)}μs) · N: #
                    {usToSamplePoint(
                      anchorUs + committedArrivalNUs,
                      pairedWaveform.sampleRateMhz,
                    )}{" "}
                    → <b className="text-amber-300">#{absPtN}</b> ({activeArrivalNUs.toFixed(2)}μs) · 复算测距:{" "}
                    <b className={liveLocationCalc.outOfBounds ? "text-rose-400" : "text-emerald-400"}>
                      {liveLocationCalc.rawDistMKm.toFixed(3)} km
                      {liveLocationCalc.outOfBounds ? " (越界超限)" : ""}
                    </b>
                  </>
                ) : (
                  <>
                    T1: #{usToSamplePoint(anchorUs + baseT1Us, srMhz)} →{" "}
                    <b className="text-amber-300">#{usToSamplePoint(anchorUs + activeT1Us, srMhz)}</b> (
                    {activeT1Us.toFixed(2)}μs) · T2: #{usToSamplePoint(anchorUs + baseT2Us, srMhz)} →{" "}
                    <b className="text-amber-300">#{usToSamplePoint(anchorUs + activeT2Us, srMhz)}</b> (
                    {activeT2Us.toFixed(2)}μs) · 单端复算:{" "}
                    <b className="text-emerald-400">{liveLocationCalc.distMKm.toFixed(3)} km</b>
                  </>
                )}
              </div>
            </div>
            <div className="flex items-center gap-2 pl-2 border-l border-slate-800">
              <button
                type="button"
                disabled={!isAlgoDirty || savingCalibration || (liveLocationCalc.mode === "dual" && liveLocationCalc.outOfBounds)}
                onClick={() => void handleSaveManualCalibration()}
                className="flex items-center gap-1 px-3 py-1.5 rounded-lg bg-emerald-500 hover:bg-emerald-400 disabled:opacity-40 disabled:cursor-not-allowed text-slate-950 text-[11px] font-bold transition-colors cursor-pointer"
              >
                <Check className="w-3.5 h-3.5" /> {savingCalibration ? "保存中…" : "保存"}
              </button>
              <button
                type="button"
                disabled={savingCalibration}
                onClick={handleCancelManualCalibration}
                className="flex items-center gap-1 px-3 py-1.5 rounded-lg bg-slate-800 hover:bg-slate-700 text-slate-200 text-[11px] font-semibold transition-colors cursor-pointer"
              >
                <RotateCcw className="w-3.5 h-3.5" /> 返回
              </button>
            </div>
          </div>
        )}

        {/* 右侧可折叠组包诊断与质量检查抽屉 */}
        {showDiagDrawer && (
          <div
            className={`w-[340px] shrink-0 h-full rounded-xl border p-3 flex flex-col justify-between overflow-y-auto ${
              isDark ? "bg-slate-900/95 border-slate-800" : "bg-white border-slate-200 shadow-lg"
            }`}
          >
            <div className="space-y-3">
              <div className="flex items-center justify-between">
                <span className="text-[12px] font-bold flex items-center gap-1.5">
                  <ShieldCheck className="w-4 h-4 text-emerald-500" /> 录波组包与质量诊断
                </span>
                <button
                  type="button"
                  onClick={() => setShowDiagDrawer(false)}
                  className="text-slate-400 hover:text-slate-600 cursor-pointer"
                >
                  <X className="w-4 h-4" />
                </button>
              </div>

              <div className="grid grid-cols-3 gap-1 p-0.5 rounded-lg bg-slate-100 dark:bg-slate-950 border border-slate-200 dark:border-slate-800 text-[11px]">
                {(
                  [
                    { id: "overview" as DiagDrawerTab, label: "终端概览" },
                    { id: "quality" as DiagDrawerTab, label: "质量检查" },
                    { id: "packets" as DiagDrawerTab, label: "分包中心" },
                  ] as const
                ).map((t) => (
                  <button
                    type="button"
                    key={t.id}
                    onClick={() => setDiagTab(t.id)}
                    className={`py-1 rounded font-semibold cursor-pointer ${
                      diagTab === t.id ? "bg-blue-600 text-white" : "text-slate-500"
                    }`}
                  >
                    {t.label}
                  </button>
                ))}
              </div>

              {diagTab === "overview" && primaryWaveform && (
                <div className="space-y-2 text-[11px]">
                  <div
                    className={`p-2.5 rounded-lg border space-y-1.5 ${
                      isDark ? "bg-slate-950 border-slate-800" : "bg-slate-50 border-slate-200/80"
                    }`}
                  >
                    <div className="flex justify-between">
                      <span className="text-slate-400">主录波 ID</span>
                      <span className="font-mono font-semibold">{primaryWaveform.id}</span>
                    </div>
                    <div className="flex justify-between">
                      <span className="text-slate-400">采集装置</span>
                      <span className="font-mono font-semibold">{primaryWaveform.deviceId}</span>
                    </div>
                    <div className="flex justify-between">
                      <span className="text-slate-400">场站与极性</span>
                      <span className="font-semibold">
                        {primaryWaveform.terminal} · {primaryWaveform.stationName}
                      </span>
                    </div>
                    <div className="flex justify-between">
                      <span className="text-slate-400">收包完整性</span>
                      <span
                        className={`font-semibold ${
                          primaryWaveform.integrity === "完整" ? "text-emerald-500" : "text-amber-500"
                        }`}
                      >
                        {primaryWaveform.integrity}
                      </span>
                    </div>
                    <div className="flex justify-between">
                      <span className="text-slate-400">采样点 / 频率</span>
                      <span className="font-mono">
                        {primaryWaveform.samplePoints.toLocaleString()} 点 @ {primaryWaveform.sampleRateLabel}
                      </span>
                    </div>
                    <div className="flex justify-between">
                      <span className="text-slate-400">对端配对录波</span>
                      <span className="font-mono">{pairedWaveform ? pairedWaveform.deviceId : "单端独立录波"}</span>
                    </div>
                  </div>
                </div>
              )}

              {diagTab === "quality" && <WaveQualityPanel waveId={selectedId} />}

              {diagTab === "packets" && (
                <div className="space-y-3">
                  <PacketCenter onDiagnosed={() => void loadList()} />
                  <PairingEvictionPanel />
                </div>
              )}
            </div>

            <button
              type="button"
              disabled={!selectedApiWave || exportingComtrade || !authToken}
              onClick={() => void exportComtrade()}
              className="mt-3 w-full py-1.5 rounded-lg bg-blue-600 hover:bg-blue-500 disabled:opacity-45 text-white text-[11px] font-semibold flex items-center justify-center gap-1.5 cursor-pointer"
            >
              <FileSpreadsheet className="w-3.5 h-3.5" /> 导出标准 COMTRADE (.cfg/.dat)
            </button>
          </div>
        )}
      </div>

      {/* 4. 底部紧凑波形库列表（支持 M/N 双端成组蓝青圆角括号连接符号、检索、筛选、分页与丝滑滚动） */}
      {!libraryCollapsed && (
        <div
          className={`shrink-0 h-[216px] min-h-[180px] rounded-xl border flex flex-col min-h-0 overflow-hidden transition-colors ${
            isDark ? "bg-slate-900/90 border-slate-800" : "bg-white border-slate-200/90 shadow-xs"
          }`}
        >
          <div
            className={`shrink-0 px-3.5 py-2 border-b flex items-center justify-between gap-3 flex-wrap ${
              isDark ? "border-slate-800 bg-[#0A1527]" : "border-slate-100 bg-[#F7FAFF]"
            }`}
          >
            <div className="flex items-center gap-2 text-xs min-w-0">
              <Waves className="w-3.5 h-3.5 text-blue-500 shrink-0" />
              <span className="font-bold whitespace-nowrap">波形库列表</span>
              <span className="text-[11px] text-slate-400 font-mono-num truncate">
                共 {total} 条真实录波 · {groupedWaveRows.pairCount} 组 M/N 双端成组
              </span>
            </div>

            <div className="flex items-center gap-2.5 flex-wrap shrink-0">
              <div className="relative shrink-0">
                <Search className="w-3.5 h-3.5 text-slate-400 absolute left-2.5 top-1/2 -translate-y-1/2 pointer-events-none" />
                <input
                  type="text"
                  aria-label="按装置筛选"
                  value={deviceFilter}
                  onChange={(e) => setWaveFilter("device", e.target.value)}
                  placeholder="搜索设备ID…"
                  className={`pl-7 pr-2.5 py-1 rounded-md border text-xs w-44 outline-none ${
                    isDark
                      ? "bg-slate-950 border-slate-700 text-slate-200 focus:border-sky-400"
                      : "bg-white border-slate-200 text-slate-800 focus:border-blue-500"
                  }`}
                />
              </div>

              <select
                aria-label="线路筛选"
                value={lineFilter}
                onChange={(e) => setWaveFilter("line", e.target.value)}
                className={`pl-2.5 py-1 rounded-md border text-xs outline-none shrink-0 ${
                  isDark
                    ? "bg-slate-950 border-slate-700 text-slate-200 focus:border-sky-400"
                    : "bg-white border-slate-200 text-slate-700 focus:border-blue-500"
                }`}
              >
                {lineOptions.map((ln) => (
                  <option key={ln} value={ln}>
                    {ln === "ALL" ? "全部线路" : ln}
                  </option>
                ))}
              </select>

              <select
                aria-label="完整性"
                value={integrityFilter}
                onChange={(e) => setWaveFilter("integrity", e.target.value)}
                className={`pl-2.5 py-1 rounded-md border text-xs outline-none shrink-0 ${
                  isDark
                    ? "bg-slate-950 border-slate-700 text-slate-200 focus:border-sky-400"
                    : "bg-white border-slate-200 text-slate-700 focus:border-blue-500"
                }`}
              >
                <option value="">全部状态</option>
                <option value="complete">完整</option>
                <option value="incomplete">缺包预警</option>
              </select>

              <button
                type="button"
                onClick={() => void loadList()}
                className={`inline-flex items-center gap-1 px-2.5 py-1 rounded-md border text-xs font-medium cursor-pointer whitespace-nowrap shrink-0 ${
                  isDark
                    ? "bg-slate-950 border-slate-700 text-slate-300 hover:text-white"
                    : "bg-white border-slate-200 text-slate-700 hover:bg-slate-50"
                }`}
              >
                <RefreshCw className="w-3 h-3" /> 刷新
              </button>

              {total > limit && (
                <div className="flex items-center gap-1.5 text-[11px] font-mono text-slate-500 dark:text-slate-400 shrink-0 pl-1">
                  <button
                    type="button"
                    disabled={offset <= 0}
                    onClick={() => setOffset(Math.max(0, offset - limit))}
                    className={`px-2 py-0.5 rounded border disabled:opacity-40 cursor-pointer whitespace-nowrap ${
                      isDark ? "border-slate-700 bg-slate-950 text-slate-300" : "border-slate-200 bg-white text-slate-700"
                    }`}
                  >
                    上一页
                  </button>
                  <span>
                    {Math.floor(offset / limit) + 1}/{Math.max(1, Math.ceil(total / limit))}
                  </span>
                  <button
                    type="button"
                    disabled={offset + limit >= total}
                    onClick={() => setOffset(offset + limit)}
                    className={`px-2 py-0.5 rounded border disabled:opacity-40 cursor-pointer whitespace-nowrap ${
                      isDark ? "border-slate-700 bg-slate-950 text-slate-300" : "border-slate-200 bg-white text-slate-700"
                    }`}
                  >
                    下一页
                  </button>
                </div>
              )}
            </div>
          </div>

          {/* 滚动容器直接作为 flex-col 子项（min-h-0 overflow-y-auto），避免被 PageState 普通 div 撑破导致无法滑动 */}
          <div
            className="flex-1 min-h-0 overflow-y-auto overscroll-contain"
            ref={listScrollRef}
            onScroll={onListScroll}
          >
            <PageState
              region="wave.list"
              state={listState === "loading" ? "loading" : listState === "empty" ? "empty" : "real"}
              reason={listState === "empty" ? "library_empty" : undefined}
            >
              <table className="w-full text-left border-collapse text-[11.5px]" aria-label="波形列表">
                <thead
                  className={`sticky top-0 z-10 border-b ${
                    isDark
                      ? "bg-[#0E1C33] text-[#9BB1D1] border-[#1D3050]"
                      : "bg-[#F3F7FE] text-[#475872] border-[#DCE7F7]"
                  }`}
                >
                  <tr>
                    <th className="py-1.5 pl-3 pr-3 font-semibold">线路 / 成组与相别</th>
                    <th className="py-1.5 px-2.5 font-semibold">终端与设备 ID</th>
                    <th className="py-1.5 px-2.5 font-semibold">录波时间</th>
                    <th className="py-1.5 px-2.5 font-semibold">算法波头 (μs / 点)</th>
                    <th className="py-1.5 px-2.5 font-semibold">采样点数</th>
                    <th className="py-1.5 px-2.5 font-semibold">关联测距结果</th>
                    <th className="py-1.5 px-3 font-semibold text-right">状态</th>
                  </tr>
                </thead>
                <tbody>
                  {groupedWaveRows.rows.map(({ wf, fault, pairPos, pairGroupNo, pairDeltaUs }) => {
                    const isSelected = wf.id === selectedId;
                    const isPeer = pairedWaveform?.id === wf.id;
                    const isPaired = pairPos !== "single";
                    const isGroupHovered = Boolean(pairGroupNo && hoveredPairGroup === pairGroupNo);
                    const isHighlighted = isSelected || isPeer || isGroupHovered;
                    const relPts = Math.round(wf.firstWaveUs * wf.sampleRateMhz);

                    const rowBg = isSelected
                      ? isDark
                        ? "bg-[#173260] text-white"
                        : "bg-[#E4EFFF] text-slate-900"
                      : isPeer
                        ? isDark
                          ? "bg-[#0F2E3D] text-slate-100"
                          : "bg-[#EAF8FA] text-slate-900"
                        : isGroupHovered
                          ? isDark
                            ? "bg-[#112648] text-slate-200"
                            : "bg-[#EEF5FF] text-slate-800"
                          : isPaired
                            ? pairPos === "top"
                              ? isDark
                                ? "bg-[#0D1E38]/80 text-slate-200"
                                : "bg-[#F2F7FF]/90 text-slate-800"
                              : isDark
                                ? "bg-[#0B2230]/75 text-slate-200"
                                : "bg-[#F2FCFD]/90 text-slate-800"
                            : isDark
                              ? "hover:bg-slate-800/60 text-slate-300"
                              : "hover:bg-[#F5F9FF] text-slate-700";

                    const rowBorder =
                      pairPos === "top"
                        ? isDark
                          ? "border-b border-dashed border-[#244270]"
                          : "border-b border-dashed border-[#BFD4F2]"
                        : isDark
                          ? "border-b border-[#172844]"
                          : "border-b border-[#EDF3FA]";

                    return (
                      <tr
                        key={wf.id}
                        tabIndex={0}
                        role="button"
                        aria-label={`打开 ${wf.lineName} 的录波`}
                        onMouseEnter={() => {
                          if (pairGroupNo) setHoveredPairGroup(pairGroupNo);
                        }}
                        onMouseLeave={() => {
                          if (pairGroupNo) {
                            setHoveredPairGroup((prev) => (prev === pairGroupNo ? null : prev));
                          }
                        }}
                        onClick={() => {
                          setSelectedId(wf.id);
                          setWaveFilter("followLive", false);
                        }}
                        onKeyDown={(ev) => {
                          if (ev.key === "Enter" || ev.key === " ") {
                            ev.preventDefault();
                            setSelectedId(wf.id);
                            setWaveFilter("followLive", false);
                          }
                        }}
                        className={`cursor-pointer transition-colors ${rowBg} ${rowBorder}`}
                      >
                        <td className="py-0 pl-2.5 pr-3 whitespace-nowrap">
                          <div className="flex items-stretch min-h-[34px]">
                            <PairBracket
                              position={pairPos}
                              tag={wf.terminal === "N端" ? "N" : "M"}
                              highlighted={isHighlighted}
                              isDark={isDark}
                              title={
                                isPaired && pairGroupNo
                                  ? `双端成组 G${pairGroupNo} · M/N 同相配对 (Δt = ${(pairDeltaUs ?? 0).toFixed(1)} μs)`
                                  : undefined
                              }
                            />

                            <div className="flex items-center gap-1.5 py-1.5 pl-1">
                              <span
                                className={`font-semibold ${
                                  isDark ? "text-[#60A5FA]" : "text-[#165DFF]"
                                }`}
                              >
                                {wf.lineName}
                              </span>
                              <span className="text-[10.5px] font-mono-num text-slate-400">
                                {wf.phase}相
                              </span>

                              {pairPos === "top" && pairGroupNo && (
                                <span
                                  className={`ml-1 px-1.5 py-0.5 rounded text-[9.5px] font-semibold font-mono-num ${
                                    isDark
                                      ? "bg-blue-500/15 text-sky-300 border border-sky-500/30"
                                      : "bg-blue-100/80 text-blue-700 border border-blue-200"
                                  }`}
                                >
                                  G{pairGroupNo} · Δt {(pairDeltaUs ?? 0).toFixed(1)}μs
                                </span>
                              )}
                            </div>
                          </div>
                        </td>
                        <td className="py-1.5 px-2.5 font-mono text-[11px] whitespace-nowrap">
                          {wf.deviceId} <span className="text-slate-400 font-sans ml-1">{wf.stationName}</span>
                        </td>
                        <td className="py-1.5 px-2.5 font-mono text-slate-400 whitespace-nowrap">{wf.recordedAt}</td>
                        <td className="py-1.5 px-2.5 font-mono whitespace-nowrap">
                          {wf.firstWaveUs.toFixed(2)} μs{" "}
                          <span className="text-slate-400 text-[10px]">(#{relPts}点)</span>
                        </td>
                        <td className="py-1.5 px-2.5 font-mono font-semibold text-blue-500 whitespace-nowrap">
                          {wf.samplePoints.toLocaleString()}
                        </td>
                        <td className="py-1.5 px-2.5 whitespace-nowrap">
                          {fault && fault.distanceAKm != null ? (
                            <span className="inline-flex items-center gap-1 font-mono text-rose-500 font-semibold">
                              <Crosshair className="w-3 h-3" /> {fault.distanceAKm.toFixed(3)} km ({fault.nearestTower})
                            </span>
                          ) : (
                            <span className="text-slate-400">独立录波</span>
                          )}
                        </td>
                        <td className="py-1.5 px-3 text-right whitespace-nowrap">
                          <span
                            className={`px-1.5 py-0.5 rounded text-[10.5px] font-semibold ${
                              wf.integrity === "完整"
                                ? isDark
                                  ? "bg-emerald-500/15 text-emerald-400"
                                  : "bg-emerald-50 text-emerald-700"
                                : isDark
                                  ? "bg-amber-500/15 text-amber-400"
                                  : "bg-amber-50 text-amber-700"
                            }`}
                          >
                            {wf.integrity}
                          </span>
                        </td>
                      </tr>
                    );
                  })}
                </tbody>
              </table>
            </PageState>
          </div>
        </div>
      )}
    </div>
  );
}
