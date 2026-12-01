import { useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";
import {
  Activity,
  ArrowLeftRight,
  Check,
  CheckCircle2,
  Clock,
  Database,
  Download,
  FileArchive,
  GitCompareArrows,
  MapPin,
  RefreshCw,
  Search,
  X,
} from "lucide-react";
import { databaseGeneration, sameView, subscribeDatabase, viewDatabaseId } from "../../runtime/databaseContext.ts";
import { FaultComtradeSettings } from "./FaultComtradeSettings";
import { markFaultViewed, useViewedFaults } from "./viewedFaults";
import { faultSourceQuery, type FaultSource } from "./faultSource.ts";
import {
  useFormDraftString,
  useSessionFilters,
  useSessionOffset,
  useSessionScroll,
} from "../shell/pageSessionHelpers.ts";
import { PageState } from "../shared/PageState";
import { formatConfidence, formatDistanceKm } from "../shared/format";
import { readableLineName } from "../shared/displayNames";
import type { FaultRecord, PageResult, WaveRecord } from "../shared/types";
import { useGeneration, useAppSession } from "../../state/index.ts";
import { FaultAlarmsTab } from "./FaultAlarmsTab";
import { FaultWaveLinks } from "./FaultWaveLinks";
import { FaultWaveThumb } from "./FaultWaveThumb";
import { useStreamRefresh } from "../shared/useStreamRefresh.ts";
import { parseWaveIds } from "../shared/parseWaveIds";
import { writePermissionHint } from "../shared/permissionUi.ts";
import { apiBase, downloadBlob } from "../../api/index.ts";
import {
  FAULT_PACKAGE_CALIBER,
  downloadFaultPackage,
  faultPackageHeadline,
} from "../../api/faultPackage.ts";
import {
  FAULT_ARCHIVE_CALIBER,
  FAULT_ARCHIVE_POLL_MS,
  archiveStatePending,
  faultArchiveDownloadPath,
  faultArchiveHeadline,
  fetchFaultArchive,
  triggerFaultArchive,
  type FaultArchiveStatus,
} from "../../api/faultArchive.ts";
import {
  computeTransientRoi75k,
  computeWaveformDiffMetrics,
  deriveD1AndEnvelope75k,
  extractPeakPreserving3DSeries,
  shiftSignalByUs,
  usToSamplePoint,
  type StudioFaultRecord,
  type StudioWaveformRecord,
  type ThemeMode,
  type WaveformCompareContext,
} from "../studio/dsp75k";
import {
  adaptFaultRecord,
  adaptWaveRecord,
  type BranchLedgerMeta,
  type DeviceLedgerMeta,
} from "../studio/studioAdapter";
import { useRealWaveformBuffer } from "../studio/waveBufferClient";
import { PairBracket } from "../studio/PairBracket";
import type { CompareAlignmentMode } from "../studio/FaultWaveformEventScene";

const FAULT_REFRESH_TYPES = ["review.changed", "wave.ready", "fault.changed"] as const;
const REVIEW_TEXT: Record<string, string> = { pending: "待复核", confirmed: "已复核", error: "需检查" };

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

function normalizeCorridorStem(lineName: string): string {
  return lineName.replace(/[IⅠⅡⅢⅣ1234]+线$/, "线").trim();
}

function parseFaultEpochMs(occurredAt: string): number | null {
  const raw = occurredAt.trim().replace(" ", "T");
  const ms = Date.parse(raw);
  return Number.isFinite(ms) ? ms : null;
}

type Props = {
  selectedId: string;
  onSelect: (id: string) => void;
  tab: "list" | "alarms" | "comtrade";
  onTab: (tab: "list" | "alarms" | "comtrade") => void;
  onRecordsChange?: (records: FaultRecord[]) => void;
  /** 点击波形缩略图或跳转按钮：跳到「波形数据」页并选中该波形。 */
  onOpenWave?: (waveId: string) => void;
  /** 勾选两条真实故障执行多波形 3D 对比工作站。 */
  onCompareFaults?: (ctx: WaveformCompareContext) => void;
  /** 点击地图定位回到运行总览沙盘聚焦该故障。 */
  onJumpToOverview?: (recordId: string) => void;
};

export function FaultPage({
  selectedId,
  onSelect,
  tab,
  onTab,
  onRecordsChange,
  onOpenWave,
  onCompareFaults,
  onJumpToOverview,
}: Props) {
  const theme = useBodyTheme();
  const isDark = theme === "dark";
  const { token, health, can, pushToast, fetchJson, pageSessions } = useAppSession();
  const authToken = token ?? "";
  const database = useSyncExternalStore(subscribeDatabase, viewDatabaseId, viewDatabaseId);
  const [source, setSource] = useState<FaultSource>("realtime");
  const viewedFaults = useViewedFaults();
  const [loadedScope, setLoadedScope] = useState("");
  const scope = `${database ?? ""}:${source}`;
  const listGen = useGeneration();
  const detailGen = useGeneration();

  const [records, setRecords] = useState<FaultRecord[]>([]);
  const [total, setTotal] = useState(0);
  const [offset, setOffset] = useSessionOffset("fault", 0);
  const [limit] = useState(50);
  const [filters, setFilter] = useSessionFilters("fault", { line_id: "", status: "", startAt: "", endAt: "" });
  const startAt = String(filters.startAt ?? "");
  const endAt = String(filters.endAt ?? "");
  const lineIdFilter = String(filters.line_id || (filters as { line?: string }).line || "");
  const statusFilter = String(filters.status ?? "");

  const listScrollRef = useRef<HTMLDivElement>(null);
  const onListScroll = useSessionScroll("fault", listScrollRef);
  const reviewDraftKey = selectedId ? `review.${selectedId}` : "review._none";
  const [noteDraft, setNoteDraft] = useFormDraftString("fault", reviewDraftKey, "");

  const [listState, setListState] = useState<"loading" | "real" | "empty" | "error" | "offline" | "denied">("loading");
  const [listReason, setListReason] = useState<string | undefined>();
  const [listRequestId, setListRequestId] = useState<string | undefined>();
  const [refreshing, setRefreshing] = useState(false);

  const [detail, setDetail] = useState<Record<string, unknown> | null>(null);
  const [linkedWaveIds, setLinkedWaveIds] = useState<string[]>([]);
  const [faultSpan, setFaultSpan] = useState<Record<string, unknown> | null>(null);
  const [detailState, setDetailState] = useState<"empty" | "loading" | "real" | "error">("empty");
  const [reviewBusy, setReviewBusy] = useState(false);
  const [packageBusy, setPackageBusy] = useState(false);
  const [archive, setArchive] = useState<FaultArchiveStatus | null>(null);
  const [archiveBusy, setArchiveBusy] = useState(false);

  // 台账与波形元数据缓存（用于终端 M/N 配对与真实样点关联）
  const [branchMap, setBranchMap] = useState<Record<string, BranchLedgerMeta>>({});
  const [deviceMap, setDeviceMap] = useState<Record<string, DeviceLedgerMeta>>({});
  const [waveMetaList, setWaveMetaList] = useState<WaveRecord[]>([]);
  const [resolvedWaveMap, setResolvedWaveMap] = useState<Record<string, string[]>>({});

  // 多记录对比勾选、成组悬停、归档包浮层与双库计数
  const [compareIds, setCompareIds] = useState<string[]>([]);
  const [compareAlignment, setCompareAlignment] = useState<CompareAlignmentMode>("absolute");
  const [hoveredPairGroup, setHoveredPairGroup] = useState<number | null>(null);
  const [archiveModalOpen, setArchiveModalOpen] = useState(false);
  const [libraryCounts, setLibraryCounts] = useState<{ realtime: number | null; history: number | null }>({
    realtime: null,
    history: null,
  });

  // 同步拉取实时库与历史库条数，方便顶栏分页签直观展示
  const refreshLibraryCounts = useCallback(async () => {
    if (!authToken) return;
    const rtParams = new URLSearchParams(faultSourceQuery("realtime", database, 0, "", ""));
    const hiParams = new URLSearchParams(faultSourceQuery("history", database, 0, "", ""));
    const [rtRes, hiRes] = await Promise.all([
      fetchJson<PageResult<FaultRecord>>(`/api/v1/operations/fault-records?${rtParams}`, authToken),
      fetchJson<PageResult<FaultRecord>>(`/api/v1/operations/fault-records?${hiParams}`, authToken),
    ]);
    setLibraryCounts((prev) => ({
      realtime: rtRes.ok
        ? rtRes.data.records.filter(
            (record) => !viewedFaults.has(record.record_id) && (record.status ?? "").toLowerCase() !== "confirmed",
          ).length
        : prev.realtime,
      history: hiRes.ok ? hiRes.data.total : prev.history,
    }));
  }, [authToken, database, fetchJson, viewedFaults]);

  useEffect(() => {
    void refreshLibraryCounts();
  }, [refreshLibraryCounts]);

  useEffect(() => {
    listGen.bump();
    detailGen.bump();
    setRecords([]);
    setTotal(0);
    setDetail(null);
    setLinkedWaveIds([]);
    setArchive(null);
    setDetailState("empty");
    setListState("loading");
    setOffset(0);
    setCompareIds([]);
    onSelect("");
  }, [database, source]);

  // 加载当前地区线路台账、装置台账与最近录波元数据
  useEffect(() => {
    if (!authToken) {
      setBranchMap({});
      setDeviceMap({});
      setWaveMetaList([]);
      return;
    }
    const controller = new AbortController();
    void fetchJson<{ records?: Array<Record<string, unknown>> }>(
      "/api/v2/parameters/branches?limit=200",
      authToken,
      { signal: controller.signal },
    ).then((res) => {
      if (controller.signal.aborted || !res.ok) return;
      const raw = res.data as unknown;
      const list = Array.isArray(raw)
        ? (raw as Array<Record<string, unknown>>)
        : Array.isArray((raw as { records?: unknown })?.records)
          ? (raw as { records: Array<Record<string, unknown>> }).records
          : [];
      const next: Record<string, BranchLedgerMeta> = {};
      for (const item of list) {
        const branchId = String(item.branch_id ?? item.line_id ?? item.name ?? "");
        const name = typeof item.name === "string" ? item.name : branchId;
        if (!name && !branchId) continue;
        const lengthVal = Number(item.length_km ?? item.line_length_km);
        const speedVal = Number(item.wave_speed_km_per_ms);
        const meta: BranchLedgerMeta = {
          branch_id: branchId || name,
          name,
          m_station: typeof item.m_station === "string" ? item.m_station : "",
          n_station: typeof item.n_station === "string" ? item.n_station : "",
          length_km: Number.isFinite(lengthVal) && lengthVal > 0 ? lengthVal : null,
          wave_speed_km_per_ms: Number.isFinite(speedVal) && speedVal > 0 ? speedVal : null,
        };
        if (branchId) next[branchId] = meta;
        if (name) {
          next[name] = meta;
          next[readableLineName(name)] = meta;
        }
      }
      setBranchMap(next);
    });

    if (can("parameters.read")) {
      void fetchJson<{ records?: Array<Record<string, unknown>> }>(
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
    }

    if (can("waves.read")) {
      void fetchJson<PageResult<WaveRecord>>("/api/v2/waves?offset=0&limit=100", authToken, {
        signal: controller.signal,
      }).then((res) => {
        if (!controller.signal.aborted && res.ok) {
          setWaveMetaList(res.data.records);
        }
      });
    }

    return () => controller.abort();
  }, [authToken, can, fetchJson, database]);

  const loadList = useCallback(async () => {
    const generation = listGen.bump();
    const regionGeneration = databaseGeneration();
    setRefreshing(records.length > 0);
    if (records.length === 0) setListState("loading");
    const params = new URLSearchParams(faultSourceQuery(source, database, offset, startAt, endAt));
    if (lineIdFilter.trim()) params.set("line_id", lineIdFilter.trim());
    if (statusFilter.trim()) params.set("status", statusFilter.trim());
    const result = await fetchJson<PageResult<FaultRecord>>(
      `/api/v1/operations/fault-records?${params}`,
      authToken,
    );
    if (!listGen.isCurrent(generation) || !sameView(regionGeneration, database)) return;
    setRefreshing(false);
    if (result.ok) {
      const visibleRecords =
        source === "realtime"
          ? result.data.records.filter(
              (record) => !viewedFaults.has(record.record_id) && (record.status ?? "").toLowerCase() !== "confirmed",
            )
          : result.data.records;
      setRecords(visibleRecords);
      setLoadedScope(scope);
      onRecordsChange?.(visibleRecords);
      setTotal(source === "realtime" ? visibleRecords.length : result.data.total);
      setListState(visibleRecords.length === 0 ? "empty" : "real");
      setListReason(
        visibleRecords.length === 0
          ? lineIdFilter || statusFilter
            ? "filter_empty"
            : "library_empty"
          : undefined,
      );
      setListRequestId(undefined);
      if (!visibleRecords.some((r) => r.record_id === selectedId)) {
        onSelect(visibleRecords[0]?.record_id ?? "");
      }
      return;
    }
    if (result.failure.status === 401 || result.failure.status === 403) {
      setListState("denied");
      setListReason(result.failure.status === 401 ? "unauthorized" : "forbidden");
    } else if (!health.online) {
      setListState("offline");
    } else {
      setListState("error");
      setListReason("http_error");
    }
    setListRequestId(result.failure.requestId ?? undefined);
  }, [
    token,
    offset,
    limit,
    lineIdFilter,
    statusFilter,
    records.length,
    listGen,
    health.online,
    selectedId,
    onSelect,
    onRecordsChange,
    source,
    database,
    startAt,
    endAt,
    scope,
    viewedFaults,
    authToken,
    fetchJson,
  ]);

  useEffect(() => {
    void loadList();
  }, [loadList]);

  useEffect(() => {
    if (source !== "realtime" || !health.online) return;
    const timer = window.setInterval(() => void loadList(), 5000);
    return () => window.clearInterval(timer);
  }, [source, health.online, loadList]);

  const loadDetail = useCallback(async () => {
    if (!selectedId) {
      setDetail(null);
      setDetailState("empty");
      return;
    }
    const generation = detailGen.bump();
    const regionGeneration = databaseGeneration();
    setDetailState("loading");
    const result = await fetchJson<{
      record: FaultRecord;
      waves: unknown;
      result: Record<string, unknown> | null;
      span: Record<string, unknown> | null;
      type_judgement: Record<string, unknown> | null;
    }>(`/api/v2/faults/${encodeURIComponent(selectedId)}`, authToken);
    if (!detailGen.isCurrent(generation) || !sameView(regionGeneration, database)) return;
    if (result.ok) {
      const ids = parseWaveIds(result.data.waves ?? result.data.record.wave_file_ids);
      setLinkedWaveIds(ids);
      setResolvedWaveMap((prev) => ({ ...prev, [selectedId]: ids }));
      setFaultSpan(result.data.span ?? null);
      setDetail({ ...result.data.record, wave_ids: ids });
      setDetailState("real");
      const store = pageSessions.storeFor("fault");
      const drafts = (store.get().formDrafts ?? {}) as Record<string, string>;
      const k = `review.${selectedId}`;
      if (drafts[k] === undefined) {
        store.set({ formDrafts: { ...drafts, [k]: result.data.record.review_note || "" } });
      }
      return;
    }
    if (result.failure.status === 404) {
      setDetail(null);
      setDetailState("empty");
      return;
    }
    setDetailState("error");
  }, [selectedId, authToken, detailGen, pageSessions, database, fetchJson]);

  useEffect(() => {
    void loadDetail();
  }, [loadDetail]);

  // 为对比槽位补齐关联录波 ID
  useEffect(() => {
    if (!authToken || compareIds.length === 0) return;
    const controller = new AbortController();
    for (const fid of compareIds) {
      if (resolvedWaveMap[fid]) continue;
      const row = records.find((r) => r.record_id === fid);
      const direct = parseWaveIds(row?.wave_file_ids);
      if (direct.length > 0) {
        setResolvedWaveMap((prev) => ({ ...prev, [fid]: direct }));
        continue;
      }
      void fetchJson<{ record: FaultRecord; waves: unknown }>(
        `/api/v2/faults/${encodeURIComponent(fid)}`,
        authToken,
        { signal: controller.signal },
      ).then((res) => {
        if (controller.signal.aborted || !res.ok) return;
        const ids = parseWaveIds(res.data.waves ?? res.data.record.wave_file_ids);
        setResolvedWaveMap((prev) => ({ ...prev, [fid]: ids }));
      });
    }
    return () => controller.abort();
  }, [compareIds, authToken, records, resolvedWaveMap, fetchJson]);

  useStreamRefresh(() => {
    if (source !== "realtime") return;
    void loadList();
    void loadDetail();
  }, FAULT_REFRESH_TYPES);

  const wavesById = useMemo(() => {
    const map = new Map<string, StudioWaveformRecord>();
    for (const w of waveMetaList) {
      map.set(w.wave_id, adaptWaveRecord(w, deviceMap, branchMap));
    }
    return map;
  }, [waveMetaList, deviceMap, branchMap]);

  const studioRecords = useMemo(() => {
    if (loadedScope !== scope) return [];
    return records.map((rec) => {
      const mergedRec =
        resolvedWaveMap[rec.record_id] && parseWaveIds(rec.wave_file_ids).length === 0
          ? { ...rec, wave_file_ids: resolvedWaveMap[rec.record_id] }
          : rec;
      return adaptFaultRecord(
        mergedRec,
        source,
        branchMap,
        wavesById,
        rec.record_id === selectedId ? faultSpan : null,
      );
    });
  }, [records, loadedScope, scope, resolvedWaveMap, source, branchMap, wavesById, selectedId, faultSpan]);

  // 只把真正互为对端的两条单端故障记录（同线路/同走廊、同相别、120s 窗口内且主端场站/装置不同）用括号连接
  const groupedFaultRows = useMemo(() => {
    type GroupedFaultRow = {
      rec: StudioFaultRecord;
      pairPos: "top" | "bottom" | "single";
      pairGroupNo?: number;
      partnerId?: string;
    };

    const used = new Set<string>();
    const rows: GroupedFaultRow[] = [];
    let groupCounter = 0;

    const isDualMerged = (r: StudioFaultRecord) =>
      r.waveIds.length >= 2 || (r.stationA !== "M端场站" && r.stationB !== "N端场站");

    for (let i = 0; i < studioRecords.length; i++) {
      const item = studioRecords[i];
      if (used.has(item.id)) continue;

      const itemEpoch = parseFaultEpochMs(item.occurredAt);
      const itemStem = normalizeCorridorStem(item.lineName);
      let partner: StudioFaultRecord | undefined;

      if (!isDualMerged(item)) {
        for (let j = i + 1; j < studioRecords.length; j++) {
          const cand = studioRecords[j];
          if (used.has(cand.id) || isDualMerged(cand)) continue;

          const candEpoch = parseFaultEpochMs(cand.occurredAt);
          const sameLineAndPhase =
            (cand.lineName === item.lineName || normalizeCorridorStem(cand.lineName) === itemStem) &&
            cand.phase === item.phase;
          const withinWindow =
            itemEpoch !== null &&
            candEpoch !== null &&
            Math.abs(candEpoch - itemEpoch) <= 120_000;
          const oppositeEnds =
            (Boolean(item.stationA) && Boolean(cand.stationA) && item.stationA !== cand.stationA) ||
            (Boolean(item.deviceMId) && Boolean(cand.deviceMId) && item.deviceMId !== cand.deviceMId);

          if (sameLineAndPhase && withinWindow && oppositeEnds) {
            partner = cand;
            break;
          }
        }
      }

      if (partner) {
        groupCounter += 1;
        used.add(item.id);
        used.add(partner.id);
        rows.push({
          rec: item,
          pairPos: "top",
          pairGroupNo: groupCounter,
          partnerId: partner.id,
        });
        rows.push({
          rec: partner,
          pairPos: "bottom",
          pairGroupNo: groupCounter,
          partnerId: item.id,
        });
      } else {
        used.add(item.id);
        rows.push({
          rec: item,
          pairPos: "single",
        });
      }
    }

    return { rows, pairCount: groupCounter };
  }, [studioRecords]);

  const activeStudioFault = useMemo(
    () => studioRecords.find((f) => f.id === selectedId) ?? studioRecords[0] ?? null,
    [studioRecords, selectedId],
  );
  const selected = activeStudioFault?.rawRecord;

  const compareFaultA = useMemo(
    () => (compareIds[0] ? studioRecords.find((f) => f.id === compareIds[0]) ?? null : null),
    [compareIds, studioRecords],
  );
  const compareFaultB = useMemo(
    () => (compareIds[1] ? studioRecords.find((f) => f.id === compareIds[1]) ?? null : null),
    [compareIds, studioRecords],
  );
  const isComparingPair = Boolean(compareFaultA && compareFaultB);
  const focusFault = isComparingPair && compareFaultA ? compareFaultA : activeStudioFault;

  // 仅按需拉取选中/对比记录的真实二进制样点用于上方卡片缩略预览与定量对比（不渲染重型 3D 演示舞台）
  const primaryWaveMId = focusFault?.linkedWaveformId || null;
  const cmpWaveMId = isComparingPair ? (compareFaultB?.linkedWaveformId || null) : null;

  const { buffer: bufPrimaryM, loading: loadingPrimaryM } = useRealWaveformBuffer(primaryWaveMId, authToken, database);
  const { buffer: bufCmpM } = useRealWaveformBuffer(cmpWaveMId, authToken, database);

  const realSeries = useMemo(() => {
    const extract220 = (buf: typeof bufPrimaryM, fallbackAnchorUs: number) => {
      if (!buf || buf.samples.length < 8) return null;
      const srMhz = Math.max(0.05, (buf.sampleRateHz ?? 1_000_000) / 1_000_000);
      const roi = computeTransientRoi75k(buf.samples, srMhz, 350, fallbackAnchorUs);
      return extractPeakPreserving3DSeries(buf.samples, roi, 220);
    };
    return {
      seriesM: extract220(bufPrimaryM, focusFault?.anchorOffsetUs ?? 0),
      cmpSeriesM: extract220(bufCmpM, compareFaultB?.anchorOffsetUs ?? 0),
    };
  }, [bufPrimaryM, bufCmpM, focusFault?.anchorOffsetUs, compareFaultB?.anchorOffsetUs]);

  // 顶部详情卡片关联真实录波迷你 SVG 路径（原波 + d1 小波）
  const miniScope = useMemo(() => {
    if (!realSeries.seriesM || realSeries.seriesM.length < 8) {
      return { hasReal: false, rawPath: "", d1Path: "", srLabel: "—", peakLabel: "—" };
    }
    const raw = realSeries.seriesM;
    const { d1 } = deriveD1AndEnvelope75k(raw);
    const buildPath = (arr: Float32Array, scale: number) => {
      const step = Math.max(1, Math.floor(arr.length / 140));
      const pts: string[] = [];
      let count = 0;
      const totalPts = Math.ceil(arr.length / step);
      for (let i = 0; i < arr.length; i += step) {
        const x = (count / Math.max(1, totalPts - 1)) * 280;
        const y = 30 - arr[i] * scale;
        pts.push(`${count === 0 ? "M" : "L"}${x.toFixed(1)},${Math.max(3, Math.min(57, y)).toFixed(1)}`);
        count++;
      }
      return pts.join(" ");
    };
    const srHz = bufPrimaryM?.sampleRateHz ?? 1_000_000;
    const srMhz = srHz / 1_000_000;
    const ratio = bufPrimaryM?.ratioU32 && bufPrimaryM.ratioU32 > 0 ? bufPrimaryM.ratioU32 : 1000;
    const peakKa = bufPrimaryM ? ((bufPrimaryM.peakAbs * (ratio / 1000)) / 1000).toFixed(2) : "—";
    return {
      hasReal: true,
      rawPath: buildPath(raw, 20),
      d1Path: buildPath(d1, 17),
      srLabel: `${srMhz.toFixed(2)} MHz`,
      peakLabel: `${peakKa} kA`,
    };
  }, [realSeries.seriesM, bufPrimaryM]);

  // 双故障定量差异比对
  const compareAnalysis = useMemo(() => {
    if (!compareFaultA || !compareFaultB) return null;
    const shiftBUs = compareAlignment === "aligned" ? compareFaultA.arrivalAUs - compareFaultB.arrivalAUs : 0;
    const hasBothWaves = Boolean(realSeries.seriesM && realSeries.cmpSeriesM);

    let pathA = "";
    let pathB = "";
    let pathDiff = "";
    let metrics = { pearsonR: 0, rmse: 0, maxAbsDiff: 0, peakDiffUs: 0 };

    if (hasBothWaves && realSeries.seriesM && realSeries.cmpSeriesM) {
      const sigA = realSeries.seriesM;
      const sigB = shiftSignalByUs(realSeries.cmpSeriesM, shiftBUs, 350);
      const sigDiff = new Float32Array(sigA.length);
      for (let i = 0; i < sigA.length; i++) sigDiff[i] = sigA[i] - sigB[i];
      metrics = computeWaveformDiffMetrics(sigA, sigB, 350);

      const buildPath = (arr: Float32Array, scale: number, midY: number) =>
        Array.from(arr)
          .map((val, idx) => {
            const x = (idx / Math.max(1, arr.length - 1)) * 320;
            const y = midY - val * scale;
            return `${idx === 0 ? "M" : "L"}${x.toFixed(1)},${Math.max(4, Math.min(76, y)).toFixed(1)}`;
          })
          .join(" ");
      pathA = buildPath(sigA, 22, 40);
      pathB = buildPath(sigB, 22, 40);
      pathDiff = buildPath(sigDiff, 16, 40);
    }

    return {
      hasBothWaves,
      pathA,
      pathB,
      pathDiff,
      metrics,
      deltaArrivalUs: compareFaultB.arrivalAUs - compareFaultA.arrivalAUs,
      deltaArrivalPts:
        usToSamplePoint(compareFaultB.arrivalAUs, compareFaultB.sampleRateMhz) -
        usToSamplePoint(compareFaultA.arrivalAUs, compareFaultA.sampleRateMhz),
      deltaDistKm: (compareFaultB.distanceAKm ?? 0) - (compareFaultA.distanceAKm ?? 0),
    };
  }, [compareFaultA, compareFaultB, compareAlignment, realSeries.seriesM, realSeries.cmpSeriesM]);

  async function submitReview() {
    if (!selected || !can("faults.review")) {
      pushToast("warning", "当前身份不能提交复核。");
      return;
    }
    if (noteDraft.length > 2000) {
      pushToast("warning", "备注不能超过 2000 字符。");
      return;
    }
    setReviewBusy(true);
    const result = await fetchJson<FaultRecord>(
      `/api/v2/faults/${encodeURIComponent(selected.record_id)}/reviews`,
      authToken,
      {
        method: "POST",
        body: JSON.stringify({
          status: "confirmed",
          note: noteDraft,
          expected_revision: selected.review_revision,
        }),
      },
    );
    setReviewBusy(false);
    if (result.ok) {
      if (source === "realtime") {
        markFaultViewed(selected.record_id);
        pushToast("success", "复核已保存并归档至历史库，可点击「历史库」查看。");
      } else {
        pushToast("success", "复核已保存并同步更新。");
      }
      void loadList();
      void loadDetail();
      void refreshLibraryCounts();
      return;
    }
    pushToast("danger", result.failure.message);
  }

  const exportPackage = useCallback(async () => {
    if (!selected || !authToken) return;
    setPackageBusy(true);
    try {
      const result = await downloadFaultPackage(apiBase(), selected.record_id, authToken);
      downloadBlob(result.blob, result.fileName);
      pushToast("success", faultPackageHeadline(result));
    } catch (reason) {
      pushToast("danger", `故障包下载失败：${reason instanceof Error ? reason.message : String(reason)}`);
    } finally {
      setPackageBusy(false);
    }
  }, [selected, authToken, pushToast]);

  useEffect(() => {
    if (!selectedId || !authToken) {
      setArchive(null);
      return;
    }
    let cancelled = false;
    let timer: number | undefined;
    const load = async () => {
      try {
        const status = await fetchFaultArchive(fetchJson, authToken, selectedId);
        if (cancelled) return;
        setArchive(status);
        if (status && archiveStatePending(status.state)) {
          timer = window.setTimeout(() => void load(), FAULT_ARCHIVE_POLL_MS);
        }
      } catch {
        if (!cancelled) setArchive(null);
      }
    };
    void load();
    return () => {
      cancelled = true;
      if (timer !== undefined) window.clearTimeout(timer);
    };
  }, [selectedId, authToken, fetchJson]);

  const refreshArchive = useCallback(async () => {
    if (!selectedId || !authToken) return;
    try {
      const status = await fetchFaultArchive(fetchJson, authToken, selectedId);
      setArchive(status);
    } catch (reason) {
      pushToast("danger", `读取归档状态失败：${reason instanceof Error ? reason.message : String(reason)}`);
    }
  }, [selectedId, authToken, fetchJson, pushToast]);

  const archiveNow = useCallback(async () => {
    if (!selected || !authToken) return;
    setArchiveBusy(true);
    try {
      const result = await triggerFaultArchive(fetchJson, authToken, selected.record_id);
      if (result?.existing) {
        pushToast("info", "这条故障已有归档任务：复用它，不重复建。");
      } else {
        pushToast("success", "归档任务已受理：后台循环完成后可在这里下载归档包。");
      }
      await refreshArchive();
    } catch (reason) {
      pushToast("danger", `触发归档失败：${reason instanceof Error ? reason.message : String(reason)}`);
    } finally {
      setArchiveBusy(false);
    }
  }, [selected, authToken, fetchJson, pushToast, refreshArchive]);

  const downloadArchive = useCallback(async () => {
    if (!selected || !authToken) return;
    try {
      const response = await fetch(`${apiBase()}${faultArchiveDownloadPath(selected.record_id)}`, {
        headers: { authorization: `Bearer ${authToken}` },
      });
      if (!response.ok) throw new Error(`平台返回 ${response.status}`);
      const blob = await response.blob();
      downloadBlob(blob, archive?.fileName ?? `fault-${selected.record_id}.zip`);
      pushToast("success", `已下载归档包：${archive?.fileName ?? "fault.zip"}`);
    } catch (reason) {
      pushToast("danger", `下载归档包失败：${reason instanceof Error ? reason.message : String(reason)}`);
    }
  }, [selected, authToken, archive, pushToast]);

  const handleToggleQuickDualSelect = () => {
    if (compareIds.length === 2) {
      setCompareIds([]);
      return;
    }
    if (tab !== "list") onTab("list");
    if (studioRecords.length < 2) {
      pushToast("info", "当前列表不足 2 条故障记录，无法快速双选对比。");
      return;
    }
    const firstId = compareIds[0] || activeStudioFault?.id || studioRecords[0].id;
    const second = studioRecords.find((r) => r.id !== firstId);
    if (second) setCompareIds([firstId, second.id]);
  };

  const handleToggleCompareRecord = (faultId: string) => {
    setCompareIds((prev) => {
      if (prev.includes(faultId)) return prev.filter((id) => id !== faultId);
      if (prev.length < 2) return [...prev, faultId];
      return [prev[0], faultId];
    });
  };

  const handleSwapCompareAB = () => {
    setCompareIds((prev) => (prev.length === 2 ? [prev[1], prev[0]] : prev));
  };

  const handleExecuteWaveformCompare = () => {
    if (!compareFaultA || !compareFaultB) return;
    const wfA = compareFaultA.linkedWaveformId ? wavesById.get(compareFaultA.linkedWaveformId) : undefined;
    const wfB = compareFaultB.linkedWaveformId ? wavesById.get(compareFaultB.linkedWaveformId) : undefined;
    if (!wfA || !wfB) {
      pushToast("warning", "所选故障记录缺少已入库的关联真实录波，无法进入多波形 3D 工作站对比。");
      return;
    }
    if (onCompareFaults) {
      onCompareFaults({
        faultA: compareFaultA,
        faultB: compareFaultB,
        waveformA: wfA,
        waveformB: wfB,
      });
    } else if (onOpenWave) {
      onOpenWave(wfA.id);
    }
  };

  const writeDisabled = !health.online || reviewBusy;
  const distRatioPct =
    activeStudioFault && activeStudioFault.distanceAKm != null
      ? Math.max(2, Math.min(98, (activeStudioFault.distanceAKm / Math.max(1, activeStudioFault.totalLengthKm)) * 100))
      : 50;

  return (
    <div className="cepri-studio-scope cepri-studio-fill cepri-fault-studio cepri-canvas-bg gap-2.5 p-2.5">
      {/* 1. 上方信息卡片舱：将选中故障记录详情、测距读数、关联录波与复核卡片移至顶部（取消 3D 波形演示，释放下方数据库主视口空间） */}
      {tab === "list" && (
        <section
          aria-label="当前故障记录详情与复核卡片"
          className={`shrink-0 rounded-xl border px-4 py-3 transition-colors ${
            isDark
              ? "bg-[#0B1629]/95 border-[#1D3050]"
              : "bg-white border-[#D4E0F2] shadow-xs"
          }`}
        >
          {isComparingPair && compareFaultA && compareFaultB && compareAnalysis ? (
            <div className="grid grid-cols-1 lg:grid-cols-12 gap-4 items-center">
              {/* 左栏：事件 A vs 事件 B */}
              <div className="lg:col-span-4 space-y-2">
                <div className="flex items-center justify-between gap-2">
                  <span className="inline-flex items-center gap-1.5 text-xs font-bold text-[#165DFF] dark:text-[#38BDF8]">
                    <GitCompareArrows className="w-4 h-4" />
                    双记录对比摘要
                  </span>
                  <div className="flex items-center gap-1.5">
                    <button
                      type="button"
                      onClick={handleSwapCompareAB}
                      className="inline-flex items-center gap-1 px-2 py-0.5 rounded border border-[#C9D8EE] dark:border-[#243B61] bg-[#F7FAFF] dark:bg-[#11203A] text-[11px] font-medium text-[#1D3252] dark:text-[#CBD5E1] cursor-pointer"
                    >
                      <ArrowLeftRight className="w-3 h-3" /> 互换
                    </button>
                    <button
                      type="button"
                      onClick={() => setCompareIds([])}
                      className="px-2 py-0.5 rounded border border-[#C9D8EE] dark:border-[#243B61] bg-white dark:bg-[#11203A] text-[11px] font-medium text-[#5E708B] dark:text-[#9BB1D1] cursor-pointer"
                    >
                      退出对比
                    </button>
                  </div>
                </div>
                <div className="grid grid-cols-2 gap-2 text-xs">
                  <div className="p-2 rounded-lg border border-[#BFD5F5] dark:border-[#1E3D73] bg-[#F4F8FF] dark:bg-[#0E203E]">
                    <div className="text-[10.5px] font-bold text-[#0A35B8] dark:text-[#38BDF8]">
                      [A] {compareFaultA.lineName} · {compareFaultA.phase}相
                    </div>
                    <div className="font-mono-num text-[14px] font-extrabold text-[#165DFF] dark:text-[#60A5FA] mt-0.5">
                      {formatDistanceKm(compareFaultA.distanceAKm)} km
                    </div>
                    <div className="text-[10px] font-mono-num text-[#5E708B] dark:text-[#9BB1D1] truncate">
                      {compareFaultA.occurredAt}
                    </div>
                  </div>
                  <div className="p-2 rounded-lg border border-[#FCD5B5] dark:border-[#6B3715] bg-[#FFF8F2] dark:bg-[#2A190E]">
                    <div className="text-[10.5px] font-bold text-[#C2410C] dark:text-[#F59E0B]">
                      [B] {compareFaultB.lineName} · {compareFaultB.phase}相
                    </div>
                    <div className="font-mono-num text-[14px] font-extrabold text-[#C2410C] dark:text-[#F59E0B] mt-0.5">
                      {formatDistanceKm(compareFaultB.distanceAKm)} km
                    </div>
                    <div className="text-[10px] font-mono-num text-[#5E708B] dark:text-[#9BB1D1] truncate">
                      {compareFaultB.occurredAt}
                    </div>
                  </div>
                </div>
              </div>

              {/* 中栏：真实波形叠放预览 */}
              <div className="lg:col-span-4">
                {compareAnalysis.hasBothWaves ? (
                  <div className="rounded-lg border border-[#D4E0F2] dark:border-[#233A5E] bg-[#F8FBFF] dark:bg-[#071122] px-3 py-1.5">
                    <div className="flex items-center justify-between text-[10.5px] mb-1">
                      <span className="font-semibold text-[#334663] dark:text-[#CBD5E1]">真实波形叠放与残差 (A − B)</span>
                      <button
                        type="button"
                        onClick={() => setCompareAlignment((v) => (v === "absolute" ? "aligned" : "absolute"))}
                        className="px-1.5 py-0.5 rounded bg-[#E9F0FC] dark:bg-[#13233E] text-[#165DFF] dark:text-[#38BDF8] font-semibold cursor-pointer"
                      >
                        {compareAlignment === "aligned" ? "首波头对齐" : "绝对时轴"}
                      </button>
                    </div>
                    <svg viewBox="0 0 320 80" className="w-full h-[64px] overflow-visible">
                      <line
                        x1="0"
                        y1="40"
                        x2="320"
                        y2="40"
                        stroke={isDark ? "#1E3356" : "#D4E0F2"}
                        strokeWidth="1"
                        strokeDasharray="3 3"
                      />
                      <path
                        d={compareAnalysis.pathDiff}
                        fill="none"
                        stroke={isDark ? "#FB7185" : "#BE123C"}
                        strokeWidth="1.2"
                        strokeDasharray="3 2"
                      />
                      <path d={compareAnalysis.pathB} fill="none" stroke={isDark ? "#F59E0B" : "#C2410C"} strokeWidth="1.6" />
                      <path d={compareAnalysis.pathA} fill="none" stroke={isDark ? "#38BDF8" : "#0A35B8"} strokeWidth="1.7" />
                    </svg>
                  </div>
                ) : (
                  <div className="rounded-lg border border-dashed border-[#C9D8EE] dark:border-[#243B61] p-4 text-center text-xs text-[#677B99] dark:text-[#9BB1D1]">
                    所选记录未全部包含已入库采样流，仅对比数据库测距指标
                  </div>
                )}
              </div>

              {/* 右栏：定量差值与跳转波形工作站 */}
              <div className="lg:col-span-4 space-y-2">
                <div className="grid grid-cols-3 gap-2 text-center font-mono-num text-xs">
                  <div className="p-2 rounded-lg bg-[#F7FAFF] dark:bg-[#11203A] border border-[#E2EAF5] dark:border-[#1E3356]">
                    <div className="text-[10px] font-sans text-[#677B99] dark:text-[#8CA5CA]">测距差 ΔL</div>
                    <div className="font-bold text-[#C2410C] dark:text-[#F59E0B] mt-0.5">
                      {compareAnalysis.deltaDistKm >= 0 ? "+" : ""}
                      {compareAnalysis.deltaDistKm.toFixed(3)} km
                    </div>
                  </div>
                  <div className="p-2 rounded-lg bg-[#F7FAFF] dark:bg-[#11203A] border border-[#E2EAF5] dark:border-[#1E3356]">
                    <div className="text-[10px] font-sans text-[#677B99] dark:text-[#8CA5CA]">波头差 Δt</div>
                    <div className="font-bold text-[#165DFF] dark:text-[#38BDF8] mt-0.5">
                      {compareAnalysis.deltaArrivalUs >= 0 ? "+" : ""}
                      {compareAnalysis.deltaArrivalUs.toFixed(1)} μs
                    </div>
                  </div>
                  <div className="p-2 rounded-lg bg-[#F7FAFF] dark:bg-[#11203A] border border-[#E2EAF5] dark:border-[#1E3356]">
                    <div className="text-[10px] font-sans text-[#677B99] dark:text-[#8CA5CA]">相关系数 r</div>
                    <div className="font-bold text-[#059669] dark:text-[#34D399] mt-0.5">
                      {compareAnalysis.hasBothWaves
                        ? `${(compareAnalysis.metrics.pearsonR * 100).toFixed(1)}%`
                        : "—"}
                    </div>
                  </div>
                </div>
                <button
                  type="button"
                  onClick={handleExecuteWaveformCompare}
                  className="w-full inline-flex items-center justify-center gap-1.5 px-3 py-2 rounded-lg bg-gradient-to-r from-[#165DFF] to-[#0891B2] hover:from-[#0E47D1] hover:to-[#0E7490] text-white text-xs font-bold shadow-sm cursor-pointer"
                >
                  <GitCompareArrows className="w-4 h-4" />
                  <span>进入「波形数据」3D 多波形对比工作站</span>
                </button>
              </div>
            </div>
          ) : (
            <div className="grid grid-cols-1 lg:grid-cols-12 gap-3 items-stretch">
              {/* 左栏 + 中栏：严格对齐紧凑信息舱，不撑高文档流 */}
              <div className="lg:col-span-8">
                <PageState
                  region="fault.detail"
                  state={
                    detailState === "loading" && !activeStudioFault
                      ? "loading"
                      : activeStudioFault
                        ? "real"
                        : detailState === "error"
                          ? "error"
                          : "empty"
                  }
                  reason={!selectedId ? "no_selection" : undefined}
                >
                  {activeStudioFault ? (
                    <div className="grid grid-cols-1 md:grid-cols-12 gap-3 items-stretch h-full">
                      {/* 左栏：线路名称 + 杆塔 + 复核状态 + M/N 测距主进度条 */}
                      <div className="md:col-span-6 flex flex-col justify-between gap-2 min-w-0">
                        <div className="flex items-center justify-between gap-2">
                          <div className="flex items-center gap-1.5 min-w-0 flex-wrap">
                            <h3 className="text-[15px] font-extrabold text-[#0B192E] dark:text-[#E6EEFC] truncate">
                              {activeStudioFault.lineName} ({activeStudioFault.phase}相)
                            </h3>
                            <span className="text-[12px] font-bold text-[#DC2626] dark:text-[#FB7185] whitespace-nowrap">
                              {activeStudioFault.nearestTower}
                            </span>
                          </div>
                          <span
                            className={`inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[11px] font-semibold shrink-0 ${
                              activeStudioFault.reviewStatus === "已复核"
                                ? "bg-emerald-500/12 text-[#059669] dark:text-[#34D399]"
                                : "bg-amber-500/12 text-[#D97706] dark:text-[#FBBF24]"
                            }`}
                          >
                            {activeStudioFault.reviewStatus === "已复核" ? (
                              <CheckCircle2 className="w-3 h-3" />
                            ) : (
                              <Clock className="w-3 h-3" />
                            )}
                            {activeStudioFault.reviewStatus} · v{activeStudioFault.reviewVersion}
                          </span>
                        </div>

                        <div className="text-[11px] font-mono-num text-[#677B99] dark:text-[#8CA5CA] truncate">
                          {activeStudioFault.id} · {activeStudioFault.occurredAt} ·{" "}
                          <span className="text-[#165DFF] dark:text-[#38BDF8] font-semibold">
                            {activeStudioFault.waveIds.length >= 2 ? "M/N 双端关联" : "单端/单记录"}
                          </span>
                        </div>

                        {/* M / N 测距进度条与数值 */}
                        <div className="space-y-1.5 pt-0.5">
                          <div className="flex items-baseline justify-between gap-2 text-xs font-mono-num">
                            <span className="truncate text-[#165DFF] dark:text-[#60A5FA] font-bold">
                              M · {activeStudioFault.stationA.replace(/750kV|330kV/g, "")} ({formatDistanceKm(activeStudioFault.distanceAKm)} km)
                            </span>
                            <span className="truncate text-[#0891B2] dark:text-[#2DD4BF] font-bold">
                              ({formatDistanceKm(activeStudioFault.distanceBKm)} km) {activeStudioFault.stationB.replace(/750kV|330kV/g, "")} · N
                            </span>
                          </div>
                          <div className="relative h-2 rounded-full bg-[#DCE8FA] dark:bg-[#172844] overflow-visible">
                            <div
                              className="h-full rounded-full bg-gradient-to-r from-[#165DFF] via-[#0EA5E9] to-[#0891B2]"
                              style={{ width: `${distRatioPct}%` }}
                            />
                            <div
                              className="absolute top-1/2 -translate-y-1/2 w-3 h-3 rounded-full bg-[#DC2626] border-2 border-white dark:border-[#0B1629] shadow-xs"
                              style={{ left: `calc(${distRatioPct}% - 6px)` }}
                            />
                          </div>
                          <div className="flex items-center justify-between text-[10.5px] font-mono-num text-[#5E708B] dark:text-[#8CA5CA]">
                            <span>全长 {activeStudioFault.totalLengthKm.toFixed(3)} km</span>
                            <span>波速 {activeStudioFault.waveVelocityKmPerMs} km/ms</span>
                            <span>
                              |Δt| = {Math.abs(activeStudioFault.arrivalAUs - activeStudioFault.arrivalBUs).toFixed(2)} μs
                            </span>
                          </div>
                        </div>
                      </div>

                      {/* 中栏：2×3 紧凑元数据格（点击归档包按钮按需展开浮层，绝不撑爆页面高度） */}
                      <div className="md:col-span-6 grid grid-cols-2 gap-x-4 gap-y-1.5 md:pl-4 md:border-l border-[#E2EAF5] dark:border-[#1D3050] text-[11px] content-between">
                        <div className="min-w-0">
                          <div className="text-[10px] text-[#7E92B0] dark:text-[#8CA5CA]">M端场站 / 采集终端</div>
                          <div className="font-semibold text-[#0B192E] dark:text-[#E6EEFC] truncate mt-0.5">
                            {activeStudioFault.stationA} · <span className="font-mono-num font-normal text-[#5E708B]">{activeStudioFault.deviceMId}</span>
                          </div>
                        </div>
                        <div className="min-w-0">
                          <div className="text-[10px] text-[#7E92B0] dark:text-[#8CA5CA]">N端场站 / 采集终端</div>
                          <div className="font-semibold text-[#0B192E] dark:text-[#E6EEFC] truncate mt-0.5">
                            {activeStudioFault.stationB} · <span className="font-mono-num font-normal text-[#5E708B]">{activeStudioFault.deviceNId || "—"}</span>
                          </div>
                        </div>
                        <div className="min-w-0">
                          <div className="text-[10px] text-[#7E92B0] dark:text-[#8CA5CA]">M端首波到达时刻</div>
                          <div className="font-mono-num font-bold text-[#165DFF] dark:text-[#60A5FA] truncate mt-0.5">
                            {activeStudioFault.arrivalAUs.toFixed(2)} μs
                          </div>
                        </div>
                        <div className="min-w-0">
                          <div className="text-[10px] text-[#7E92B0] dark:text-[#8CA5CA]">N端首波到达时刻</div>
                          <div className="font-mono-num font-bold text-[#0891B2] dark:text-[#2DD4BF] truncate mt-0.5">
                            {activeStudioFault.arrivalBUs.toFixed(2)} μs
                          </div>
                        </div>
                        <div className="min-w-0">
                          <div className="text-[10px] text-[#7E92B0] dark:text-[#8CA5CA]">故障类型 / 置信度</div>
                          <div className="font-semibold text-[#0B192E] dark:text-[#E6EEFC] truncate mt-0.5">
                            {activeStudioFault.faultType} ·{" "}
                            <span className="font-mono-num text-[#059669] dark:text-[#34D399]">
                              {formatConfidence(activeStudioFault.confidence)}
                            </span>
                          </div>
                        </div>
                        <div className="min-w-0">
                          <div className="text-[10px] text-[#7E92B0] dark:text-[#8CA5CA]">关联录波与归档包</div>
                          <div className="flex items-center gap-1.5 mt-0.5">
                            <span className="font-mono-num text-[#334663] dark:text-[#CBD5E1] truncate max-w-[110px]">
                              {activeStudioFault.waveIds.length > 0
                                ? `${activeStudioFault.waveIds.length} 条录波`
                                : "无关联录波"}
                            </span>
                            <button
                              type="button"
                              onClick={() => setArchiveModalOpen(true)}
                              className="inline-flex items-center gap-1 px-1.5 py-0.5 rounded bg-[#EFF6FF] dark:bg-[#13294B] border border-[#BFDBFE] dark:border-[#1E40AF]/60 text-[#165DFF] dark:text-[#60A5FA] text-[10.5px] font-semibold cursor-pointer whitespace-nowrap shrink-0"
                            >
                              <FileArchive className="w-3 h-3" />
                              文件与归档包
                            </button>
                          </div>
                        </div>
                      </div>
                    </div>
                  ) : null}
                </PageState>
              </div>

              {/* 右栏：人工复核结论与巡线备注（带顶部快捷操作按钮，紧凑 2 行输入） */}
              <div className="lg:col-span-4 lg:pl-4 lg:border-l border-[#E2EAF5] dark:border-[#1D3050]">
                <PageState
                  region="fault.review"
                  state={selected ? "real" : "empty"}
                  reason={!selected ? "no_selection" : undefined}
                >
                  {selected ? (
                    <form
                      className="h-full flex flex-col justify-between gap-2"
                      onSubmit={(event) => {
                        event.preventDefault();
                        void submitReview();
                      }}
                    >
                      <div className="space-y-1.5">
                        <div className="flex items-center justify-between gap-2">
                          <label htmlFor="fault-review-note" className="text-xs font-bold text-[#0B192E] dark:text-[#E6EEFC] truncate">
                            人工复核结论与巡线备注
                          </label>
                          <div className="flex items-center gap-1.5 shrink-0">
                            {activeStudioFault?.linkedWaveformId && onOpenWave && (
                              <button
                                type="button"
                                onClick={() => onOpenWave(activeStudioFault.linkedWaveformId)}
                                className="inline-flex items-center gap-1 px-2 py-0.5 rounded border border-[#C9D8EE] dark:border-[#243B61] bg-[#F7FAFF] dark:bg-[#11203A] text-[#165DFF] dark:text-[#38BDF8] text-[11px] font-semibold cursor-pointer whitespace-nowrap"
                              >
                                <Activity className="w-3 h-3" />
                                查看波形
                              </button>
                            )}
                            {onJumpToOverview && activeStudioFault && (
                              <button
                                type="button"
                                onClick={() => onJumpToOverview(activeStudioFault.id)}
                                className="inline-flex items-center gap-1 px-2 py-0.5 rounded border border-[#FECACA] dark:border-[#7F1D1D] bg-[#FFF5F5] dark:bg-[#3A121C] text-[#DC2626] dark:text-[#FDA4AF] text-[11px] font-semibold cursor-pointer whitespace-nowrap"
                              >
                                <MapPin className="w-3 h-3" />
                                地图定位
                              </button>
                            )}
                          </div>
                        </div>
                        <textarea
                          id="fault-review-note"
                          rows={2}
                          value={noteDraft}
                          disabled={!can("faults.review")}
                          onChange={(e) => setNoteDraft(e.target.value)}
                          placeholder="填写巡线反馈或波头复核结论（≤2000字符）…"
                          className="w-full rounded-lg border border-[#C9D8EE] dark:border-[#243B61] bg-[#F8FAFE] dark:bg-[#11203A] px-2.5 py-1.5 text-xs text-[#0B192E] dark:text-white focus:outline-none focus:border-[#165DFF] resize-none"
                        />
                      </div>

                      <div className="flex items-center justify-between gap-2">
                        <span className="text-[11px] text-[#059669] dark:text-[#34D399] truncate">
                          {!can("faults.review")
                            ? writePermissionHint("faults.review")
                            : "复核保存后双库实时同步"}
                        </span>
                        <button
                          type="submit"
                          disabled={writeDisabled || !can("faults.review")}
                          className="px-3 py-1 rounded-md bg-[#165DFF] hover:bg-[#0E47D1] disabled:opacity-50 text-white text-xs font-semibold transition-colors cursor-pointer whitespace-nowrap shrink-0"
                        >
                          {reviewBusy ? "保存中…" : "确认并归档复核"}
                        </button>
                      </div>
                    </form>
                  ) : null}
                </PageState>
              </div>
            </div>
          )}
        </section>
      )}

      {/* 录波文件详情与故障归档包按需弹窗（不占据主页面高度） */}
      {archiveModalOpen && detail && selected && (
        <div
          className="fixed inset-0 z-50 flex items-center justify-center bg-slate-900/45 backdrop-blur-[2px] p-4"
          onClick={() => setArchiveModalOpen(false)}
        >
          <div
            className="w-full max-w-2xl max-h-[82vh] flex flex-col rounded-xl border border-[#D4E0F2] dark:border-[#1D3050] bg-white dark:bg-[#0B1629] shadow-2xl overflow-hidden"
            onClick={(e) => e.stopPropagation()}
          >
            <div className="shrink-0 flex items-center justify-between px-4 py-3 border-b border-[#E2EAF5] dark:border-[#1D3050] bg-[#F7FAFF] dark:bg-[#0A1426]">
              <div className="flex items-center gap-2">
                <FileArchive className="w-4 h-4 text-[#165DFF] dark:text-[#38BDF8]" />
                <span className="text-sm font-bold text-[#0B192E] dark:text-[#E6EEFC]">
                  关联录波文件与故障归档包 · {activeStudioFault?.lineName}
                </span>
              </div>
              <button
                type="button"
                onClick={() => setArchiveModalOpen(false)}
                className="p-1 rounded-md hover:bg-[#E9F0FC] dark:hover:bg-[#13233E] text-[#5E708B] cursor-pointer"
                aria-label="关闭弹窗"
              >
                <X className="w-4 h-4" />
              </button>
            </div>
            <div className="flex-1 min-h-0 overflow-y-auto p-4 space-y-4">
              {/* 关联录波迷你预览 */}
              {miniScope.hasReal && (
                <div className="rounded-lg border border-[#D4E0F2] dark:border-[#233A5E] bg-[#F8FBFF] dark:bg-[#071122] px-3 py-2">
                  <div className="flex items-center justify-between text-[11px] text-[#5E708B] dark:text-[#8CA5CA] mb-1">
                    <span>关联录波缩略图（蓝：原波 / 红：d1 小波）</span>
                    <span className="font-mono-num">{miniScope.srLabel} · 峰值 {miniScope.peakLabel}</span>
                  </div>
                  <svg viewBox="0 0 280 60" className="w-full h-[54px] overflow-visible">
                    <line x1="0" y1="30" x2="280" y2="30" stroke={isDark ? "#1E3356" : "#D4E0F2"} strokeWidth="1" strokeDasharray="3 3" />
                    <path d={miniScope.d1Path} fill="none" stroke={isDark ? "#FB7185" : "#DC2626"} strokeWidth="1.1" opacity="0.72" />
                    <path d={miniScope.rawPath} fill="none" stroke={isDark ? "#38BDF8" : "#165DFF"} strokeWidth="1.6" />
                  </svg>
                </div>
              )}

              {/* 故障归档包下载与后台归档任务 */}
              <div className="rounded-lg border border-[#E2EAF5] dark:border-[#1D3050] bg-[#F8FAFE] dark:bg-[#0D1A31] p-3 space-y-2 text-xs">
                <div className="flex flex-wrap items-center gap-2">
                  <button
                    type="button"
                    data-region="fault.detail.package"
                    disabled={packageBusy || !authToken}
                    onClick={() => void exportPackage()}
                    className="inline-flex items-center gap-1 px-3 py-1.5 rounded bg-[#165DFF] text-white text-xs font-semibold disabled:opacity-50 cursor-pointer"
                  >
                    <Download className="w-3.5 h-3.5" />
                    {packageBusy ? "打包中…" : "下载故障归档包（ZIP）"}
                  </button>
                  <span className="text-[11px] text-[#677B99] dark:text-[#8CA5CA]" data-region="fault.detail.package.caliber">
                    {FAULT_PACKAGE_CALIBER}
                  </span>
                </div>
                <div className="flex flex-wrap items-center gap-2" data-region="fault.detail.archive">
                  <button
                    type="button"
                    data-region="fault.detail.archive.trigger"
                    disabled={archiveBusy || !authToken || !can("faults.review")}
                    onClick={() => void archiveNow()}
                    className="px-2.5 py-1 rounded border border-[#C9D8EE] dark:border-[#243B61] bg-white dark:bg-[#11203A] text-xs disabled:opacity-50 cursor-pointer"
                  >
                    {archiveBusy ? "提交中…" : "立即生成归档包"}
                  </button>
                  <button
                    type="button"
                    data-region="fault.detail.archive.download"
                    disabled={archive?.state !== "succeeded"}
                    onClick={() => void downloadArchive()}
                    className="px-2.5 py-1 rounded border border-[#C9D8EE] dark:border-[#243B61] bg-white dark:bg-[#11203A] text-xs disabled:opacity-50 cursor-pointer"
                  >
                    下载已归档包
                  </button>
                  <button
                    type="button"
                    disabled={!authToken}
                    onClick={() => void refreshArchive()}
                    className="px-2.5 py-1 rounded border border-[#C9D8EE] dark:border-[#243B61] bg-white dark:bg-[#11203A] text-xs disabled:opacity-50 cursor-pointer"
                  >
                    刷新状态
                  </button>
                </div>
                <div className="text-[11px] text-[#677B99] dark:text-[#8CA5CA]" data-region="fault.detail.archive.status">
                  {faultArchiveHeadline(archive)}
                </div>
                <div className="text-[10.5px] text-[#7E92B0]" data-region="fault.detail.archive.caliber">
                  {FAULT_ARCHIVE_CALIBER}
                </div>
              </div>

              {/* 关联录波文件清单 */}
              {linkedWaveIds.length > 0 ? (
                <FaultWaveLinks token={authToken} waveIds={linkedWaveIds} />
              ) : (
                <div className="text-center text-xs text-[#677B99] py-4">当前故障记录暂无关联录波文件</div>
              )}
            </div>
          </div>
        </div>
      )}

      {/* 2. 主数据库记录工作区：全宽全高展示数据库列表与实时库/历史库切换 */}
      <div className="flex-1 min-h-0 flex flex-col rounded-xl border border-[#D4E0F2] dark:border-[#1D3050] bg-white dark:bg-[#0B1629] overflow-hidden shadow-xs">
        {/* 顶栏分页签与筛选器 */}
        <div className="shrink-0 flex flex-wrap items-center justify-between gap-2.5 px-4 py-2 border-b border-[#E2EAF5] dark:border-[#1D3050] bg-[#F7FAFF] dark:bg-[#0A1426]">
          <div className="flex flex-wrap items-center gap-2.5" role="tablist">
            <span className="inline-flex items-center gap-1.5 text-xs font-bold text-[#0B192E] dark:text-[#E6EEFC] mr-0.5">
              <Database className="w-3.5 h-3.5 text-[#165DFF] dark:text-[#38BDF8]" />
              故障数据库
            </span>
            <div className="flex items-center gap-1 p-0.5 bg-[#E9F0FC] dark:bg-[#13233E] rounded-md">
              <button
                type="button"
                onClick={() => {
                  onTab("list");
                  setSource("realtime");
                }}
                className={`px-2.5 py-1 text-xs font-medium rounded transition-colors cursor-pointer whitespace-nowrap ${
                  tab === "list" && source === "realtime"
                    ? "bg-white dark:bg-[#165DFF] text-[#165DFF] dark:text-white shadow-xs font-semibold"
                    : "text-[#566780] dark:text-[#9BB1D1] hover:text-[#0B192E] dark:hover:text-white"
                }`}
              >
                实时库 {libraryCounts.realtime !== null ? `(${libraryCounts.realtime})` : source === "realtime" && tab === "list" ? `(${total})` : ""}
              </button>
              <button
                type="button"
                onClick={() => {
                  onTab("list");
                  setSource("history");
                }}
                className={`px-2.5 py-1 text-xs font-medium rounded transition-colors cursor-pointer whitespace-nowrap ${
                  tab === "list" && source === "history"
                    ? "bg-white dark:bg-[#165DFF] text-[#165DFF] dark:text-white shadow-xs font-semibold"
                    : "text-[#566780] dark:text-[#9BB1D1] hover:text-[#0B192E] dark:hover:text-white"
                }`}
              >
                历史库 {libraryCounts.history !== null ? `(${libraryCounts.history})` : source === "history" && tab === "list" ? `(${total})` : ""}
              </button>
              <button
                type="button"
                onClick={() => onTab("alarms")}
                className={`px-2.5 py-1 text-xs font-medium rounded transition-colors cursor-pointer whitespace-nowrap ${
                  tab === "alarms"
                    ? "bg-white dark:bg-[#165DFF] text-[#165DFF] dark:text-white shadow-xs font-semibold"
                    : "text-[#566780] dark:text-[#9BB1D1] hover:text-[#0B192E] dark:hover:text-white"
                }`}
              >
                告警
              </button>
              <button
                type="button"
                onClick={() => onTab("comtrade")}
                className={`px-2.5 py-1 text-xs font-medium rounded transition-colors cursor-pointer whitespace-nowrap ${
                  tab === "comtrade"
                    ? "bg-white dark:bg-[#165DFF] text-[#165DFF] dark:text-white shadow-xs font-semibold"
                    : "text-[#566780] dark:text-[#9BB1D1] hover:text-[#0B192E] dark:hover:text-white"
                }`}
              >
                自动组包 COMTRADE
              </button>
            </div>

            {tab === "list" && (
              <>
                <button
                  type="button"
                  onClick={handleToggleQuickDualSelect}
                  className={`inline-flex items-center gap-1.5 px-2.5 py-1 text-xs font-semibold rounded-md border transition-colors cursor-pointer whitespace-nowrap ${
                    isComparingPair
                      ? "bg-[#165DFF] border-[#165DFF] text-white"
                      : "bg-white dark:bg-[#11203A] border-[#BFD5F5] dark:border-[#243B61] text-[#165DFF] dark:text-[#38BDF8] hover:border-[#165DFF]"
                  }`}
                >
                  <GitCompareArrows className="w-3.5 h-3.5" />
                  <span>{isComparingPair ? "取消双选 (2/2)" : `双选对比 (${compareIds.length}/2)`}</span>
                </button>

                {groupedFaultRows.pairCount > 0 && (
                  <span className="text-[11px] text-[#5E708B] dark:text-[#8CA5CA] font-mono-num">
                    含 {groupedFaultRows.pairCount} 组关联记录对
                  </span>
                )}
              </>
            )}
          </div>

          {tab === "list" && (
            <div className="flex flex-wrap items-center gap-2.5">
              <div className="relative">
                <Search className="w-3.5 h-3.5 text-[#7E92B0] absolute left-2.5 top-1/2 -translate-y-1/2 pointer-events-none" />
                <input
                  type="text"
                  value={lineIdFilter}
                  onChange={(e) => {
                    setFilter("line_id", e.target.value);
                    setOffset(0);
                  }}
                  placeholder="筛选线路编号/名称…"
                  className="pl-8 pr-2.5 py-1 w-[168px] text-xs bg-white dark:bg-[#11203A] border border-[#C9D8EE] dark:border-[#243B61] rounded-md text-[#0B192E] dark:text-white placeholder:text-[#8A9BB5] focus:outline-none focus:border-[#165DFF]"
                />
              </div>

              <select
                value={statusFilter}
                onChange={(e) => {
                  setFilter("status", e.target.value);
                  setOffset(0);
                }}
                aria-label="复核状态筛选"
                className="pl-2.5 py-1 text-xs bg-white dark:bg-[#11203A] border border-[#C9D8EE] dark:border-[#243B61] rounded-md text-[#1D3252] dark:text-[#CBD5E1] focus:outline-none focus:border-[#165DFF]"
              >
                <option value="">全部状态</option>
                <option value="confirmed">已复核</option>
                <option value="pending">待复核</option>
              </select>

              {source === "history" && (
                <>
                  <input
                    type="datetime-local"
                    value={startAt}
                    aria-label="开始时间"
                    onChange={(e) => {
                      setFilter("startAt", e.target.value);
                      setOffset(0);
                    }}
                    className="px-2 py-1 text-xs bg-white dark:bg-[#11203A] border border-[#C9D8EE] dark:border-[#243B61] rounded-md text-[#1D3252] dark:text-[#CBD5E1]"
                  />
                  <input
                    type="datetime-local"
                    value={endAt}
                    aria-label="结束时间"
                    onChange={(e) => {
                      setFilter("endAt", e.target.value);
                      setOffset(0);
                    }}
                    className="px-2 py-1 text-xs bg-white dark:bg-[#11203A] border border-[#C9D8EE] dark:border-[#243B61] rounded-md text-[#1D3252] dark:text-[#CBD5E1]"
                  />
                </>
              )}

              <button
                type="button"
                onClick={() => void loadList()}
                disabled={!health.online && records.length === 0}
                className="inline-flex items-center gap-1 px-2.5 py-1 text-xs font-medium text-[#1D3252] dark:text-[#CBD5E1] bg-white dark:bg-[#11203A] border border-[#C9D8EE] dark:border-[#243B61] hover:border-[#165DFF] rounded-md transition-colors cursor-pointer whitespace-nowrap"
              >
                <RefreshCw className="w-3 h-3" />
                刷新
              </button>
            </div>
          )}
        </div>

        {tab === "alarms" ? (
          <div className="flex-1 min-h-0 overflow-y-auto p-4">
            <FaultAlarmsTab />
          </div>
        ) : tab === "comtrade" ? (
          <div className="flex-1 min-h-0 overflow-y-auto p-4">
            <FaultComtradeSettings />
          </div>
        ) : (
          <>
            {/* 全宽数据库故障记录表格 */}
            <div className="flex-1 min-h-0 overflow-y-auto overscroll-contain" ref={listScrollRef} onScroll={onListScroll}>
              <PageState
                region="fault.list"
                state={loadedScope !== scope && listState === "real" ? "loading" : listState}
                reason={listReason}
                refreshing={refreshing}
                stale={!health.online && records.length > 0}
                requestId={listRequestId}
                title={listState === "empty" ? "没有匹配的故障记录：换个线路或复核状态再查。" : undefined}
                actions={
                  listState === "error" ? (
                    <button
                      type="button"
                      onClick={() => void loadList()}
                      className="px-3 py-1 rounded bg-[#165DFF] text-white text-xs font-medium"
                    >
                      重试
                    </button>
                  ) : null
                }
              >
                {loadedScope === scope && (listState === "real" || (listState === "offline" && studioRecords.length > 0)) ? (
                  <table aria-label="故障记录" className="w-full text-left border-collapse">
                    <thead className="sticky top-0 bg-[#F3F7FE] dark:bg-[#0E1C33] border-b border-[#DCE7F7] dark:border-[#1D3050] z-10">
                      <tr className="text-[11.5px] font-semibold text-[#475872] dark:text-[#9BB1D1]">
                        <th className="py-2 pl-3.5 pr-2 w-[56px]">对比</th>
                        <th className="py-2 pl-2 pr-3">线路 / 关联成组与相别</th>
                        <th className="py-2 px-3">终端配对 (M/N 场站)</th>
                        <th className="py-2 px-3">发生时间</th>
                        <th className="py-2 px-3">故障类型 / 杆塔</th>
                        <th className="py-2 px-3 text-right">距 M 端 (km)</th>
                        <th className="py-2 px-3 text-right">距 N 端 (km)</th>
                        <th className="py-2 px-3 text-right">全长 / 波速</th>
                        <th className="py-2 px-3 text-center">关联录波</th>
                        <th className="py-2 px-3 text-right">置信度</th>
                        <th className="py-2 px-4 text-right">复核状态</th>
                      </tr>
                    </thead>
                    <tbody className="text-xs">
                      {groupedFaultRows.rows.map(({ rec, pairPos, pairGroupNo }) => {
                        const compareSlotIdx = compareIds.indexOf(rec.id);
                        const isSlotA = compareSlotIdx === 0;
                        const isSlotB = compareSlotIdx === 1;
                        const isRowSelected = !isComparingPair && rec.id === activeStudioFault?.id;
                        const isPairedRecord = pairPos !== "single";
                        const isGroupHovered = Boolean(pairGroupNo && hoveredPairGroup === pairGroupNo);
                        const isDualTerminals =
                          rec.waveIds.length >= 2 ||
                          (rec.stationA !== "M端场站" && rec.stationB !== "N端场站");
                        const shortM = rec.stationA.replace(/750kV|330kV/g, "");
                        const shortN = rec.stationB.replace(/750kV|330kV/g, "");

                        const rowBg = isSlotA
                          ? "bg-[#E6F0FF] dark:bg-[#132E5C]"
                          : isSlotB
                            ? "bg-[#FFF3E6] dark:bg-[#3A2210]"
                            : isRowSelected
                              ? "selected bg-[#E4EFFF] dark:bg-[#173059]"
                              : isGroupHovered
                                ? "bg-[#EEF5FF] dark:bg-[#112648]"
                                : isPairedRecord
                                  ? pairPos === "top"
                                    ? "bg-[#F4F8FF]/90 dark:bg-[#0D1E38]/75"
                                    : "bg-[#F2FCFD]/90 dark:bg-[#0B2230]/75"
                                  : "hover:bg-[#F5F9FF] dark:hover:bg-[#12223C]";

                        const rowBorder =
                          pairPos === "top"
                            ? "border-b border-dashed border-[#BFD4F2] dark:border-[#244270]"
                            : "border-b border-[#EDF3FA] dark:border-[#172844]";

                        return (
                          <tr
                            key={rec.id}
                            tabIndex={0}
                            aria-label={`打开 ${rec.lineName} 的故障详情`}
                            onMouseEnter={() => {
                              if (pairGroupNo) setHoveredPairGroup(pairGroupNo);
                            }}
                            onMouseLeave={() => {
                              if (pairGroupNo) {
                                setHoveredPairGroup((prev) => (prev === pairGroupNo ? null : prev));
                              }
                            }}
                            onClick={() => onSelect(rec.id)}
                            onDoubleClick={() => {
                              if (rec.linkedWaveformId && onOpenWave) onOpenWave(rec.linkedWaveformId);
                            }}
                            onKeyDown={(event) => {
                              if (event.target === event.currentTarget && (event.key === "Enter" || event.key === " ")) {
                                event.preventDefault();
                                onSelect(rec.id);
                              }
                            }}
                            className={`transition-colors cursor-pointer ${rowBg} ${rowBorder}`}
                          >
                            <td
                              className="py-2 pl-3.5 pr-2 whitespace-nowrap"
                              onClick={(e) => {
                                e.stopPropagation();
                                handleToggleCompareRecord(rec.id);
                              }}
                            >
                              <button
                                type="button"
                                role="checkbox"
                                aria-checked={compareSlotIdx !== -1}
                                aria-label={`勾选对比 ${rec.lineName} ${rec.phase}相`}
                                className="inline-flex items-center gap-1.5 cursor-pointer group"
                              >
                                <span
                                  className={`w-4 h-4 rounded border flex items-center justify-center transition-colors ${
                                    isSlotA
                                      ? "bg-[#0A35B8] border-[#0A35B8] text-white"
                                      : isSlotB
                                        ? "bg-[#C2410C] border-[#C2410C] text-white"
                                        : "bg-white dark:bg-[#0B1629] border-[#B4C6E0] dark:border-[#324D78] group-hover:border-[#165DFF]"
                                  }`}
                                >
                                  {compareSlotIdx !== -1 && <Check className="w-3 h-3 stroke-[3]" />}
                                </span>
                                {isSlotA && (
                                  <span className="font-mono-num text-[11px] font-bold text-[#0A35B8] dark:text-[#38BDF8]">
                                    A
                                  </span>
                                )}
                                {isSlotB && (
                                  <span className="font-mono-num text-[11px] font-bold text-[#C2410C] dark:text-[#F59E0B]">
                                    B
                                  </span>
                                )}
                              </button>
                            </td>

                            <td className="py-0 pl-1 pr-3 whitespace-nowrap">
                              <div className="flex items-stretch min-h-[38px]">
                                <PairBracket
                                  position={pairPos}
                                  tag={
                                    isPairedRecord
                                      ? pairPos === "top"
                                        ? "M"
                                        : "N"
                                      : isDualTerminals
                                        ? "MN"
                                        : "M"
                                  }
                                  highlighted={isRowSelected || isGroupHovered}
                                  isDark={isDark}
                                  title={
                                    isPairedRecord && pairGroupNo
                                      ? `关联记录组 G${pairGroupNo} · 同故障走廊/关联录波成对记录`
                                      : undefined
                                  }
                                />
                                <div className="flex items-center gap-1.5 py-2 pl-1">
                                  <span className="font-semibold text-[#165DFF] dark:text-[#60A5FA]">
                                    {rec.lineName}
                                  </span>
                                  <span className="text-[11px] font-mono-num text-[#677B99] dark:text-[#8CA5CA]">
                                    {rec.phase}相
                                  </span>
                                  {pairPos === "top" && pairGroupNo && (
                                    <span className="ml-1 px-1.5 py-0.5 rounded text-[9.5px] font-semibold font-mono-num bg-blue-100/80 dark:bg-blue-500/15 text-[#165DFF] dark:text-sky-300 border border-blue-200 dark:border-sky-500/30">
                                      关联 G{pairGroupNo}
                                    </span>
                                  )}
                                </div>
                              </div>
                            </td>

                            <td className="py-2 px-3 whitespace-nowrap">
                              {isDualTerminals ? (
                                <div className="inline-flex items-center gap-1.5 px-2 py-0.5 rounded border border-[#C2D8F7] dark:border-[#244374] bg-[#F2F7FF] dark:bg-[#0F2342] text-[11px]">
                                  <span className="inline-flex items-center gap-1">
                                    <span className="font-mono-num text-[10px] font-bold text-[#165DFF] dark:text-[#38BDF8]">
                                      M
                                    </span>
                                    <span className="text-[#0B192E] dark:text-[#E6EEFC] font-medium">{shortM}</span>
                                  </span>
                                  <svg width="24" height="10" viewBox="0 0 28 10" className="shrink-0" aria-hidden="true">
                                    <line
                                      x1="3"
                                      y1="5"
                                      x2="25"
                                      y2="5"
                                      stroke={isDark ? "#38BDF8" : "#165DFF"}
                                      strokeWidth="1.5"
                                      strokeDasharray="2 1.5"
                                    />
                                    <circle cx="3" cy="5" r="2.2" fill={isDark ? "#38BDF8" : "#165DFF"} />
                                    <circle
                                      cx="14"
                                      cy="5"
                                      r="2.4"
                                      fill={isDark ? "#0B1629" : "#FFFFFF"}
                                      stroke={isDark ? "#38BDF8" : "#165DFF"}
                                      strokeWidth="1.3"
                                    />
                                    <circle cx="25" cy="5" r="2.2" fill={isDark ? "#2DD4BF" : "#0891B2"} />
                                  </svg>
                                  <span className="inline-flex items-center gap-1">
                                    <span className="font-mono-num text-[10px] font-bold text-[#0891B2] dark:text-[#2DD4BF]">
                                      N
                                    </span>
                                    <span className="text-[#0B192E] dark:text-[#E6EEFC] font-medium">{shortN}</span>
                                  </span>
                                </div>
                              ) : (
                                <span className="text-[11px] text-[#677B99] dark:text-[#8CA5CA]">
                                  M端 · {shortM}
                                </span>
                              )}
                            </td>

                            <td className="py-2 px-3 font-mono-num text-[#1D3252] dark:text-[#CBD5E1] whitespace-nowrap">
                              {rec.occurredAt}
                            </td>

                            <td className="py-2 px-3 whitespace-nowrap text-[11px] text-[#475872] dark:text-[#9BB1D1]">
                              <span>{rec.faultType}</span>
                              <span className="ml-1.5 font-mono-num text-[#677B99] dark:text-[#8CA5CA]">
                                · {rec.nearestTower}
                              </span>
                            </td>

                            <td className="py-2 px-3 text-right whitespace-nowrap">
                              <span className="inline-flex items-baseline gap-0.5 px-2 py-0.5 rounded-md bg-[#EFF6FF] dark:bg-[#13294B] border border-[#BFDBFE] dark:border-[#1E40AF]/60 font-mono-num font-extrabold text-[13px] text-[#165DFF] dark:text-[#60A5FA]">
                                {formatDistanceKm(rec.distanceAKm)}
                              </span>
                            </td>

                            <td className="py-2 px-3 text-right whitespace-nowrap">
                              <span className="font-mono-num font-semibold text-[#0891B2] dark:text-[#2DD4BF]">
                                {formatDistanceKm(rec.distanceBKm)}
                              </span>
                            </td>

                            <td className="py-2 px-3 text-right font-mono-num text-[11px] text-[#5E708B] dark:text-[#8CA5CA] whitespace-nowrap">
                              {rec.totalLengthKm.toFixed(1)} km · {rec.waveVelocityKmPerMs}
                            </td>

                            <td className="py-2 px-3 text-center whitespace-nowrap">
                              {rec.waveIds.length > 0 ? (
                                <button
                                  type="button"
                                  onClick={(ev) => {
                                    ev.stopPropagation();
                                    if (rec.linkedWaveformId && onOpenWave) onOpenWave(rec.linkedWaveformId);
                                  }}
                                  className="inline-flex items-center gap-1 px-2 py-0.5 rounded bg-blue-50 dark:bg-sky-500/15 text-[#165DFF] dark:text-[#38BDF8] text-[11px] font-semibold hover:underline cursor-pointer"
                                >
                                  <Activity className="w-3 h-3" />
                                  <span>{rec.waveIds.length} 条</span>
                                </button>
                              ) : (
                                <span className="text-[11px] text-[#8CA0BD]">—</span>
                              )}
                            </td>

                            <td className="py-2 px-3 text-right font-mono-num">
                              <span
                                className={
                                  (rec.confidence ?? 0) >= 0.85
                                    ? "text-[#059669] dark:text-[#34D399] font-semibold"
                                    : "text-[#D97706] dark:text-[#FBBF24] font-semibold"
                                }
                              >
                                {formatConfidence(rec.confidence)}
                              </span>
                            </td>

                            <td className="py-2 px-4 text-right whitespace-nowrap">
                              <span
                                className={`inline-flex items-center gap-1 text-xs font-medium ${
                                  rec.reviewStatus === "已复核"
                                    ? "text-[#059669] dark:text-[#34D399]"
                                    : "text-[#D97706] dark:text-[#FBBF24]"
                                }`}
                              >
                                {rec.reviewStatus === "已复核" ? (
                                  <CheckCircle2 className="w-3.5 h-3.5" />
                                ) : (
                                  <Clock className="w-3.5 h-3.5" />
                                )}
                                {rec.reviewStatus}
                              </span>
                            </td>
                          </tr>
                        );
                      })}
                    </tbody>
                  </table>
                ) : null}
              </PageState>
            </div>

            {/* 底部分页状态条 */}
            <div className="shrink-0 px-4 py-1.5 border-t border-[#E2EAF5] dark:border-[#1D3050] bg-[#F8FAFE] dark:bg-[#0A1426] flex flex-wrap items-center justify-between gap-2 text-[11px] text-[#5E708B] dark:text-[#8CA5CA]">
              <span>
                {source === "realtime"
                  ? `共 ${total} 条未查看实时故障 · 双击含录波记录可直接打开波形分析`
                  : `历史库共 ${total} 条 · 当前从第 ${total === 0 ? 0 : offset + 1} 条开始`}
              </span>
              <div className="flex items-center gap-2">
                {source === "realtime" && activeStudioFault && (
                  <button
                    type="button"
                    onClick={() => {
                      markFaultViewed(activeStudioFault.id);
                      setSource("history");
                    }}
                    className="px-2.5 py-0.5 rounded bg-[#E9F0FC] dark:bg-[#162C4E] text-[#165DFF] dark:text-[#60A5FA] font-semibold cursor-pointer"
                  >
                    ✓ 已查看，转入历史
                  </button>
                )}
                {source === "history" && (
                  <div className="flex items-center gap-1.5 font-mono-num">
                    <button
                      type="button"
                      disabled={offset <= 0}
                      onClick={() => setOffset(Math.max(0, offset - limit))}
                      className="px-2 py-0.5 rounded border border-[#C9D8EE] dark:border-[#243B61] bg-white dark:bg-[#11203A] disabled:opacity-40 cursor-pointer"
                    >
                      上一页
                    </button>
                    <button
                      type="button"
                      disabled={offset + limit >= total}
                      onClick={() => setOffset(offset + limit)}
                      className="px-2 py-0.5 rounded border border-[#C9D8EE] dark:border-[#243B61] bg-white dark:bg-[#11203A] disabled:opacity-40 cursor-pointer"
                    >
                      下一页
                    </button>
                  </div>
                )}
              </div>
            </div>
          </>
        )}
      </div>
    </div>
  );
}

export function FaultInspector({
  selectedId,
  records,
  onOpenWave,
}: {
  selectedId: string;
  records: FaultRecord[];
  onOpenWave?: (waveId: string) => void;
}) {
  const current = records.find((item) => item.record_id === selectedId);
  const { fetchJson, token } = useAppSession();
  const directIds = useMemo(() => parseWaveIds(current?.wave_file_ids), [current?.wave_file_ids]);
  const [resolved, setResolved] = useState<{ id: string; ids: string[]; failed?: boolean } | null>(null);
  useEffect(() => {
    if (!selectedId || !current || directIds.length) return;
    const controller = new AbortController();
    void fetchJson<{ record: FaultRecord; waves: unknown }>(
      `/api/v2/faults/${encodeURIComponent(selectedId)}`,
      token ?? "",
      { signal: controller.signal },
    ).then((result) => {
      if (controller.signal.aborted) return;
      setResolved({
        id: selectedId,
        ids: result.ok ? parseWaveIds(result.data.waves ?? result.data.record.wave_file_ids) : [],
        failed: !result.ok,
      });
    });
    return () => controller.abort();
  }, [selectedId, current?.record_id, directIds.length, fetchJson, token]);
  const ids = directIds.length ? directIds : resolved?.id === selectedId ? resolved.ids : [];
  return (
    <>
      <div className="record-head">
        <span>{current ? readableLineName(current.line) : "未选择故障"}</span>
        <span className="badge info">
          {current?.status ? REVIEW_TEXT[current.status] ?? current.status : "未选择"}
        </span>
      </div>
      <section>
        <h2>波形</h2>
        {ids.length ? (
          <div className="inspector-wave-list">
            {ids.map((id, index) => (
              <article className="inspector-wave-card" key={id}>
                <div className="inspector-wave-title">
                  <span>关联录波 {index + 1}</span>
                  <span className="small-label">点击查看</span>
                </div>
                <FaultWaveThumb waveId={id} width={240} height={96} onOpen={onOpenWave} />
                <button type="button" className="inspector-wave-link" title={id} onClick={() => onOpenWave?.(id)}>
                  打开这段录波
                </button>
              </article>
            ))}
          </div>
        ) : (
          <div className="wave-empty">
            {!current
              ? "选择一条故障记录"
              : resolved?.id !== selectedId
                ? "正在读取关联录波…"
                : resolved.failed
                  ? "录波关联暂不可用，请重新选择记录重试"
                  : "此记录没有关联录波"}
          </div>
        )}
        <p className="small-label">距 A 端 {formatDistanceKm(current?.distance_a_km ?? null)} km</p>
      </section>
      <section>
        <h2>复核备注</h2>
        <p>{current?.review_note || "—"}</p>
      </section>
    </>
  );
}
