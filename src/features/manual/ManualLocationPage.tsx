import React, { useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";
import {
  AlertTriangle,
  ArrowLeftRight,
  Check,
  ChevronDown,
  Crosshair,
  Database,
  FileUp,
  Hand,
  Maximize2,
  Minus,
  Play,
  Plus,
  Sparkles,
  Upload,
  Waves,
  X,
  ZoomIn,
  ZoomOut,
} from "lucide-react";
import { useAppSession } from "../../state/index.ts";
import { subscribeDatabase, viewDatabaseId } from "../../runtime/databaseContext.ts";
import { usePageSessionSlice } from "../shell/usePageSessionSlice";
import { parseBranchRecords } from "../result/branchOptions";
import { buildLedgerBranches, type RecordRow } from "../device/deviceAssociationModel";
import { readTopologyDocument } from "../topology/topologyDocument";
import {
  MANUAL_DEFAULTS,
  readRecordingFiles,
  validateManualSettings,
  type AnalysisSeries,
  type ManualAnalysis,
  type ManualFormat,
  type RecordingFile,
} from "./manualRequest";
import { useCurrentRegion } from "../shared/useCurrentRegion.ts";
import { NETWORK_LINES, NETWORK_STATIONS } from "../ningxia-map/network/fullNetworkData.ts";
import {
  writePermissionHint,
  writePermissionHintPoint,
} from "../shared/permissionUi.ts";
import {
  doubleEndDistanceKm,
  singleEndDistanceKm,
  smoothSignalZeroPhase,
  type HorizontalAxisMode,
  type SinglePhase,
  type ThemeMode,
} from "../studio/dsp75k";
import { decodeAll, type DecodedAll } from "../wave/allDecoder";
import { detectWaveheadBSpline } from "../studio/bsplineWavelet";

interface CommittedManualSnapshot {
  distMKm: number;
  distNKm: number;
  rawDistMKm: number;
  remoteCandidateKm: number | null;
  ratioPct: number;
  outOfRange: boolean;
  deltaSamples: number;
  deltaUs: number;
  c1AbsIdx: number;
  c2AbsIdx: number;
  lengthKm: number;
  velocityKmPerMs: number;
  sampleRateMhz: number;
  elapsedMs: number;
  formulaStepText: string;
  methodSummary: string;
}

interface EnrichedBranchOption {
  branch_id: string;
  label: string;
  storedName?: string;
  length_km: number | null;
  wave_speed_km_per_ms: number | null;
  m_station: string;
  n_station: string;
}

function extractPhaseFromDecodedAll(decoded: DecodedAll, p: SinglePhase): Float32Array {
  const chOffset = p === "B" ? 1 : p === "C" ? 2 : 0;
  const n = decoded.sampleCount;
  const out = new Float32Array(n);
  for (let i = 0; i < n; i++) {
    out[i] = decoded.interleaved[i * 3 + chOffset] ?? 0;
  }
  return out;
}

export interface ManualLocationPageProps {
  onJumpToFault?: (faultId: string) => void;
}

type CanvasTool = "c1" | "c2" | "pan";
type LocalPreviewChannel = "raw_current" | "wavelet_d1";

function transformLocalChannel(raw: Float32Array, channel: LocalPreviewChannel): Float32Array {
  if (channel === "raw_current") return raw;
  const n = raw.length;
  const out = new Float32Array(n);
  for (let i = 2; i < n - 2; i++) {
    out[i] = (raw[i + 1] - raw[i - 1]) * 1.65 - (raw[i + 2] - raw[i - 2]) * 0.45;
  }
  return out;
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

export function ManualLocationPage({ onJumpToFault }: ManualLocationPageProps = {}) {
  const theme = useBodyTheme();
  const isDark = theme === "dark";
  const { token, fetchJson, health, can, pushToast } = useAppSession();
  const databaseId = useSyncExternalStore(subscribeDatabase, viewDatabaseId, viewDatabaseId);
  const [session, patchSession] = usePageSessionSlice("manual");

  // 默认双端测距模式，与用户会话双向同步
  const mode: "double" | "single" = session.filters?.mode === "single" ? "single" : "double";
  const setMode = useCallback(
    (next: "double" | "single") => patchSession({ filters: { ...session.filters, mode: next } }),
    [patchSession, session.filters],
  );

  const [format, setFormat] = useState<ManualFormat>("all");
  const [protocol, setProtocol] = useState<"gbt35721" | "distributedLowPotential">("gbt35721");
  const [algorithm, setAlgorithm] = useState<"legacy" | "enhanced">("legacy");
  const [phase, setPhase] = useState<SinglePhase>("A");
  const [settings, setSettings] = useState({ ...MANUAL_DEFAULTS });

  // 真实数据库线路台账、设备关联台账与拓扑场站台账
  const [branchRecords, setBranchRecords] = useState<RecordRow[]>([]);
  const [deviceRecords, setDeviceRecords] = useState<RecordRow[]>([]);
  const [topoStations, setTopoStations] = useState<string[]>([]);
  const { region, province } = useCurrentRegion();
  const useNingxiaLedger =
    province?.code === "ningxia" && (!databaseId || region?.database_id === databaseId);

  const branches = useMemo<EnrichedBranchOption[]>(() => {
    const knownNames = useNingxiaLedger
      ? new Map(NETWORK_LINES.map((line) => [line.lineId, line.name]))
      : undefined;
    const baseParsed = parseBranchRecords(branchRecords, knownNames);
    const ledger = buildLedgerBranches(branchRecords, deviceRecords, useNingxiaLedger);
    return baseParsed.map((b, idx) => {
      const lb = ledger[idx];
      const stM = lb?.stations.find((s) => s.endpoint === "A")?.stationName ?? b.m_station ?? "";
      const stN = lb?.stations.find((s) => s.endpoint === "B")?.stationName ?? b.n_station ?? "";
      return {
        branch_id: b.branch_id,
        label: b.label,
        storedName: b.storedName,
        length_km: lb?.length_km ?? b.length_km,
        wave_speed_km_per_ms: lb?.wave_speed_km_per_ms ?? b.wave_speed_km_per_ms,
        m_station: stM,
        n_station: stN,
      };
    });
  }, [branchRecords, deviceRecords, useNingxiaLedger]);

  // 聚合当前地区数据库全部可选场站列表（供 M/N 端场站下拉菜单选择，无需手动打字）
  const allStationNames = useMemo<string[]>(() => {
    const set = new Set<string>();
    for (const b of branches) {
      if (b.m_station.trim()) set.add(b.m_station.trim());
      if (b.n_station.trim()) set.add(b.n_station.trim());
    }
    for (const d of deviceRecords) {
      const sname = typeof d.station_name === "string" ? d.station_name.trim() : "";
      if (sname) set.add(sname);
    }
    for (const tn of topoStations) {
      if (tn.trim()) set.add(tn.trim());
    }
    if (useNingxiaLedger) {
      for (const ns of NETWORK_STATIONS) {
        if (ns.name.trim()) set.add(ns.name.trim());
      }
    }
    return Array.from(set);
  }, [branches, deviceRecords, topoStations, useNingxiaLedger]);

  // 页面初始为空态（无任何内置演示波形，引导用户直接选择线路与导入录波文件）
  const [branchId, setBranchId] = useState<string>("");
  const [branchError, setBranchError] = useState("");
  const [binding, setBinding] = useState({
    line: "",
    m: "",
    n: "",
  });

  const [localChannel, setLocalChannel] = useState<LocalPreviewChannel>("raw_current");
  const [fileA, setFileA] = useState<RecordingFile | null>(null);
  const [fileB, setFileB] = useState<RecordingFile | null>(null);
  const [localAllA, setLocalAllA] = useState<DecodedAll | null>(null);
  const [localAllB, setLocalAllB] = useState<DecodedAll | null>(null);
  const [readingSide, setReadingSide] = useState<"A" | "B" | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [result, setResult] = useState<ManualAnalysis | null>(null);
  const [committedSnapshot, setCommittedSnapshot] = useState<CommittedManualSnapshot | null>(null);
  const [backendKeyCommitted, setBackendKeyCommitted] = useState<string>("");
  const [seriesIndex, setSeriesIndex] = useState(0);
  const [archive, setArchive] = useState<{ busy: boolean; message: string; savedId: string | null }>({
    busy: false,
    message: "",
    savedId: null,
  });

  // 精密双卡尺与示波视口控制
  const [caliper1, setCaliper1] = useState<number>(0);
  const [caliper2, setCaliper2] = useState<number>(0);
  const [algoMarkerM, setAlgoMarkerM] = useState<number>(0);
  const [algoMarkerN, setAlgoMarkerN] = useState<number>(0);
  const [activeTool, setActiveTool] = useState<CanvasTool>("c1");
  const [xAxisMode, setXAxisMode] = useState<HorizontalAxisMode>("samples");
  const [smoothEnabled, setSmoothEnabled] = useState<boolean>(false);
  const [viewStart, setViewStart] = useState<number>(0);
  const [viewEnd, setViewEnd] = useState<number>(1000);
  const [hoverSample, setHoverSample] = useState<number | null>(null);
  const [draggingTarget, setDraggingTarget] = useState<"c1" | "c2" | "pan" | null>(null);
  const [canvasSize, setCanvasSize] = useState({ w: 920, h: 460 });

  const inputARef = useRef<HTMLInputElement>(null);
  const inputBRef = useRef<HTMLInputElement>(null);
  const canvasWrapRef = useRef<HTMLDivElement>(null);
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const panOriginRef = useRef<{ x: number; start: number; end: number } | null>(null);
  const abortRef = useRef<AbortController | null>(null);
  const savingRef = useRef(false);
  const fileGenRef = useRef(0);

  const locked = busy || readingSide !== null || archive.busy;

  // 切换地区数据库时清空所选线路与场站绑定，并拉取最新台账
  useEffect(() => {
    const controller = new AbortController();
    setBranchRecords([]);
    setDeviceRecords([]);
    setTopoStations([]);
    setBranchError("");
    setBranchId("");
    setBinding({ line: "", m: "", n: "" });

    async function loadLedgers() {
      const records: RecordRow[] = [];
      const limit = 200;
      for (let offset = 0; !controller.signal.aborted; offset += limit) {
        const response = await fetchJson<{ records: RecordRow[]; total?: number }>(
          `/api/v1/parameters/branches?limit=${limit}&offset=${offset}`,
          token ?? "",
          { signal: controller.signal },
        );
        if (controller.signal.aborted) return;
        if (!response.ok) {
          setBranchError(response.failure.message);
          break;
        }
        const page = response.data.records ?? [];
        records.push(...page);
        if (page.length < limit || (response.data.total !== undefined && records.length >= response.data.total)) break;
      }
      if (!controller.signal.aborted) setBranchRecords(records);

      if (can("parameters.read")) {
        const devResp = await fetchJson<{ records: RecordRow[] }>(
          "/api/v1/parameters/device_communications?limit=1000",
          token ?? "",
          { signal: controller.signal },
        );
        if (!controller.signal.aborted && devResp.ok) {
          setDeviceRecords(devResp.data.records ?? []);
        }
      }

      if (can("topology.read")) {
        const topoResp = await fetchJson<unknown>("/api/v2/topology", token ?? "", {
          signal: controller.signal,
        });
        if (!controller.signal.aborted && topoResp.ok) {
          const doc = readTopologyDocument(topoResp.data);
          if (doc) {
            setTopoStations(
              doc.nodes
                .map((n) => (n.name && n.name.trim() ? n.name.trim() : n.id.trim()))
                .filter(Boolean),
            );
          }
        }
      }
    }

    if (token && health.online) void loadLedgers();
    return () => {
      controller.abort();
      abortRef.current?.abort();
    };
  }, [databaseId, token, health.online, can, fetchJson]);

  const selectedBranch = useMemo(
    () => branches.find((b) => b.branch_id === branchId),
    [branches, branchId],
  );

  // 若用户先选了线路而场站台账稍后异步返回，自动补齐所选线路的默认 M/N 场站
  useEffect(() => {
    if (!selectedBranch) return;
    setBinding((prev) => ({
      line: selectedBranch.storedName ?? selectedBranch.label,
      m: prev.m || selectedBranch.m_station || "",
      n: prev.n || selectedBranch.n_station || "",
    }));
  }, [selectedBranch]);

  const linePairStations = useMemo(() => {
    if (!selectedBranch) return [] as string[];
    const list: string[] = [];
    if (selectedBranch.m_station) list.push(selectedBranch.m_station);
    if (selectedBranch.n_station && selectedBranch.n_station !== selectedBranch.m_station) {
      list.push(selectedBranch.n_station);
    }
    return list;
  }, [selectedBranch]);

  const otherStationOptions = useMemo(() => {
    const pairSet = new Set(linePairStations);
    return allStationNames.filter((s) => !pairSet.has(s));
  }, [allStationNames, linePairStations]);

  const handleSelectBranch = useCallback(
    (nextBranchId: string) => {
      setBranchId(nextBranchId);
      setArchive({ busy: false, message: "", savedId: null });
      if (!nextBranchId) {
        setBinding({ line: "", m: "", n: "" });
        return;
      }
      const found = branches.find((b) => b.branch_id === nextBranchId);
      if (found) {
        setSettings((prev) => ({
          ...prev,
          length: found.length_km != null ? String(found.length_km) : prev.length,
          speed:
            found.wave_speed_km_per_ms != null
              ? String(found.wave_speed_km_per_ms)
              : prev.speed,
        }));
        setBinding({
          line: found.storedName ?? found.label,
          m: found.m_station || "",
          n: found.n_station || "",
        });
      }
    },
    [branches],
  );

  const handleSelectStationM = useCallback(
    (nextM: string) => {
      setBinding((prev) => {
        let nextN = prev.n;
        if (nextM && nextM === prev.n && linePairStations.length === 2) {
          nextN = linePairStations.find((s) => s !== nextM) ?? prev.n;
        }
        return { ...prev, m: nextM, n: nextN };
      });
    },
    [linePairStations],
  );

  const handleSelectStationN = useCallback(
    (nextN: string) => {
      setBinding((prev) => {
        let nextM = prev.m;
        if (nextN && nextN === prev.m && linePairStations.length === 2) {
          nextM = linePairStations.find((s) => s !== nextN) ?? prev.m;
        }
        return { ...prev, m: nextM, n: nextN };
      });
    },
    [linePairStations],
  );

  // 构造真实后端请求体
  const buildAnalyzeBody = useCallback(
    (overrideA?: RecordingFile | null, overrideB?: RecordingFile | null) => ({
      protocol,
      algorithm,
      mode,
      format,
      file_a: overrideA !== undefined ? overrideA : fileA,
      file_b: mode === "double" ? (overrideB !== undefined ? overrideB : fileB) : undefined,
      line_length_km: Number(settings.length),
      wave_speed_km_per_ms: Number(settings.speed),
      search_window_us: Number(settings.window),
      first_wave_sigma: Number(settings.threshold),
      sampling_interval_ms: settings.interval.trim() ? Number(settings.interval) : undefined,
      phase: algorithm === "enhanced" ? "AUTO" : phase,
    }),
    [protocol, algorithm, mode, format, fileA, fileB, settings, phase],
  );

  // 调用真实后端解析 .all / COMTRADE 并定位波头与距离
  const runBackendAnalyze = useCallback(
    async (overrideA?: RecordingFile | null, overrideB?: RecordingFile | null) => {
      const targetA = overrideA !== undefined ? overrideA : fileA;
      const targetB = overrideB !== undefined ? overrideB : fileB;
      const invalid = validateManualSettings(settings, algorithm === "enhanced" && mode === "single");
      if (invalid) {
        setError(invalid);
        return;
      }
      if (!targetA || (mode === "double" && !targetB)) {
        setError(mode === "double" ? "请分别导入 M 端与 N 端录波文件" : "请先导入 M 端录波文件");
        return;
      }
      if (!health.online) {
        setError("后台服务离线，请先启动本机后台服务后再执行录波计算。");
        return;
      }
      if (!can("location.write")) {
        setError(writePermissionHintPoint("location.write"));
        return;
      }

      abortRef.current?.abort();
      const controller = new AbortController();
      abortRef.current = controller;
      setBusy(true);
      setError("");
      setArchive({ busy: false, message: "", savedId: null });

      try {
        const response = await fetchJson<ManualAnalysis>("/api/v2/manual-location/analyze", token ?? "", {
          method: "POST",
          signal: controller.signal,
          body: JSON.stringify(buildAnalyzeBody(targetA, targetB)),
        });
        if (controller.signal.aborted) return;
        if (!response.ok) {
          setError(response.failure.message);
          return;
        }
        const data = response.data;
        setResult(data);
        setSeriesIndex(0);

        const stagesA = data.series.filter(
          (s) => data.mode !== "double" || s.name.startsWith("A端") || s.name.endsWith("·A端"),
        );
        const firstA = stagesA[0];
        const firstB =
          firstA && data.mode === "double"
            ? data.series.find(
                (s) => s.name === firstA.name.replace(/^A端/, "B端").replace(/·A端$/, "·B端"),
              )
            : undefined;

        const totalLen = firstA?.values.length ?? 4096;
        const m1 =
          firstA && firstA.markers.length > 0
            ? Math.max(0, Math.min(totalLen - 1, firstA.markers[0] - firstA.start_index))
            : Math.floor(totalLen * 0.5);
        const m2 =
          data.mode === "double"
            ? firstB && firstB.markers.length > 0
              ? Math.max(0, Math.min((firstB.values.length || totalLen) - 1, firstB.markers[0] - firstB.start_index))
              : m1
            : firstA && firstA.markers.length > 1
              ? Math.max(0, Math.min(totalLen - 1, firstA.markers[1] - firstA.start_index))
              : Math.min(totalLen - 1, m1 + 200);

        setAlgoMarkerM(m1);
        setAlgoMarkerN(m2);
        setCaliper1(m1);
        setCaliper2(m2);

        const mid = Math.round((m1 + m2) / 2);
        const half = Math.max(400, Math.abs(m2 - m1) * 3);
        setViewStart(Math.max(0, mid - half));
        setViewEnd(Math.min(totalLen - 1, mid + half));

        const safeL = Math.max(0.001, Number(settings.length) || 100);
        const safeV = Math.max(50, Math.min(299.792458, Number(settings.speed) || 299.79));
        const srMhz = firstA && firstA.sample_interval_ms > 0 ? 1 / (firstA.sample_interval_ms * 1000) : 1.0;
        const startIdx = firstA?.start_index ?? 0;
        const c1Abs = startIdx + m1;
        const c2Abs = (firstB?.start_index ?? startIdx) + m2;
        const dSamples = c2Abs - c1Abs;
        const dUs = dSamples / Math.max(0.05, srMhz);
        const rawM = data.distance_a_km;
        const outRange = rawM < 0 || (safeL > 0 && rawM > safeL);
        const clampedM = safeL > 0 ? Math.max(0, Math.min(safeL, rawM)) : Math.max(0, rawM);
        const clampedN = data.distance_b_km ?? (safeL > 0 ? Math.max(0, safeL - clampedM) : 0);
        const effDtMs = data.mode === "double" ? (2 * rawM - safeL) / safeV : (2 * rawM) / safeV;

        setCommittedSnapshot({
          distMKm: clampedM,
          distNKm: clampedN,
          rawDistMKm: rawM,
          remoteCandidateKm: data.mode === "single" && safeL > clampedM ? safeL - clampedM : null,
          ratioPct: safeL > 0 ? (clampedM / safeL) * 100 : 50,
          outOfRange: outRange,
          deltaSamples: dSamples,
          deltaUs: dUs,
          c1AbsIdx: c1Abs,
          c2AbsIdx: c2Abs,
          lengthKm: safeL,
          velocityKmPerMs: safeV,
          sampleRateMhz: Math.max(0.05, srMhz),
          elapsedMs: data.elapsed_ms,
          formulaStepText:
            data.mode === "double"
              ? `(${safeL} + ${safeV} × (${effDtMs >= 0 ? "+" : ""}${effDtMs.toFixed(6)} ms)) / 2 = ${rawM.toFixed(6)} km`
              : `${safeV} × |${effDtMs.toFixed(6)} ms| / 2 = ${rawM.toFixed(6)} km`,
          methodSummary: data.detail || `${data.algorithm === "enhanced" ? "ALG-PRJ-0722" : "波峰法"} · ${data.phase_label ?? data.phase}`,
        });
        setBackendKeyCommitted(`${targetA.name}|${targetB?.name ?? ""}|${algorithm}|${protocol}|${mode}|${phase}|${settings.interval}`);
        pushToast("success", `测距计算完成：距 ${data.mode === "single" ? "测量" : "M"} 端 ${clampedM.toFixed(3)} km`);
      } finally {
        if (!controller.signal.aborted) setBusy(false);
      }
    },
    [fileA, fileB, settings, algorithm, protocol, phase, mode, health, can, fetchJson, token, buildAnalyzeBody, pushToast],
  );

  // 选择本地真实 .all / .vall / COMTRADE 文件（仅本地解码预览波形，由用户点击「开始计算」显式触发解算）
  const handleSelectLocalFiles = useCallback(
    async (files: File[], side: "A" | "B") => {
      if (!files.length) return;
      const gen = ++fileGenRef.current;
      setReadingSide(side);
      setError("");
      setResult(null);
      setCommittedSnapshot(null);
      setBackendKeyCommitted("");
      setArchive({ busy: false, message: "", savedId: null });
      try {
        const rec = await readRecordingFiles(files, format);
        let parsedAll: DecodedAll | null = null;
        if (format === "all") {
          try {
            const rawBytes = new Uint8Array(await files[0].arrayBuffer());
            parsedAll = decodeAll(rawBytes, files[0].name);
          } catch {
            parsedAll = null;
          }
        }
        if (fileGenRef.current !== gen) return;
        if (side === "A") {
          setFileA(rec);
          setLocalAllA(parsedAll);
          if (parsedAll && parsedAll.sampleCount >= 2) {
            const rawM = extractPhaseFromDecodedAll(parsedAll, phase);
            const detM = detectWaveheadBSpline(rawM);
            const mIdx = detM.found ? detM.index : Math.floor(parsedAll.sampleCount * 0.5);
            setAlgoMarkerM(mIdx);
            setCaliper1(mIdx);
            if (!localAllB) {
              setCaliper2(Math.min(parsedAll.sampleCount - 1, mIdx + 120));
            }
            setViewStart(0);
            setViewEnd(parsedAll.sampleCount - 1);
          }
        } else {
          setFileB(rec);
          setLocalAllB(parsedAll);
          if (parsedAll && parsedAll.sampleCount >= 2) {
            const rawN = extractPhaseFromDecodedAll(parsedAll, phase);
            const detN = detectWaveheadBSpline(rawN);
            const nIdx = detN.found ? detN.index : Math.floor(parsedAll.sampleCount * 0.5);
            setAlgoMarkerN(nIdx);
            setCaliper2(nIdx);
          }
        }
      } catch (reason) {
        if (fileGenRef.current === gen) {
          setError(reason instanceof Error ? reason.message : "读取录波文件失败，请重新选择");
        }
      } finally {
        if (fileGenRef.current === gen) setReadingSide(null);
      }
    },
    [format, phase, localAllB],
  );

  const handleClearFiles = useCallback(() => {
    abortRef.current?.abort();
    setFileA(null);
    setFileB(null);
    setLocalAllA(null);
    setLocalAllB(null);
    setResult(null);
    setCommittedSnapshot(null);
    setBackendKeyCommitted("");
    setError("");
    setArchive({ busy: false, message: "", savedId: null });
  }, []);

  // 提取当前展示的 M/N 真实波形序列
  const backendStages = useMemo<AnalysisSeries[]>(() => {
    if (!result) return [];
    return result.series.filter(
      (s) => result.mode !== "double" || s.name.startsWith("A端") || s.name.endsWith("·A端"),
    );
  }, [result]);

  const shownBackendA = backendStages[seriesIndex] ?? backendStages[0];
  const shownBackendB = useMemo<AnalysisSeries | undefined>(() => {
    if (!shownBackendA || result?.mode !== "double") return undefined;
    return result.series.find(
      (s) => s.name === shownBackendA.name.replace(/^A端/, "B端").replace(/·A端$/, "·B端"),
    );
  }, [shownBackendA, result]);

  const activeTraces = useMemo(() => {
    if (shownBackendA) {
      const arrM = Float32Array.from(shownBackendA.values);
      const arrN = shownBackendB ? Float32Array.from(shownBackendB.values) : arrM;
      const traceM = smoothEnabled ? smoothSignalZeroPhase(arrM, 3, 1) : arrM;
      const traceN = smoothEnabled ? smoothSignalZeroPhase(arrN, 3, 1) : arrN;
      const srMhz =
        shownBackendA.sample_interval_ms > 0 ? 1 / (shownBackendA.sample_interval_ms * 1000) : 1.0;
      return {
        hasWaveform: traceM.length >= 2,
        hasSecondTrack: Boolean(shownBackendB && shownBackendB.values.length >= 2),
        traceM,
        traceN,
        totalSamples: Math.max(2, traceM.length),
        startIndex: shownBackendA.start_index ?? 0,
        sampleRateMhz: Math.max(0.05, srMhz),
      };
    }
    if (localAllA || localAllB) {
      const primaryDecoded = localAllA ?? localAllB!;
      const rawM = localAllA
        ? transformLocalChannel(extractPhaseFromDecodedAll(localAllA, phase), localChannel)
        : new Float32Array(primaryDecoded.sampleCount);
      const rawN = localAllB
        ? transformLocalChannel(extractPhaseFromDecodedAll(localAllB, phase), localChannel)
        : new Float32Array(primaryDecoded.sampleCount);
      const traceM = smoothEnabled ? smoothSignalZeroPhase(rawM, 3, 1) : rawM;
      const traceN = smoothEnabled ? smoothSignalZeroPhase(rawN, 3, 1) : rawN;
      const manualIntMs =
        settings.interval.trim() && Number(settings.interval) > 0 ? Number(settings.interval) : null;
      const srMhz = manualIntMs
        ? 1 / (manualIntMs * 1000)
        : primaryDecoded.sampleRateHz && primaryDecoded.sampleRateHz > 0
          ? primaryDecoded.sampleRateHz / 1_000_000
          : 1.0;
      return {
        hasWaveform: Math.max(traceM.length, traceN.length) >= 2,
        hasSecondTrack: Boolean(localAllB && traceN.length >= 2),
        traceM,
        traceN,
        totalSamples: Math.max(2, traceM.length, traceN.length),
        startIndex: 0,
        sampleRateMhz: Math.max(0.05, srMhz),
      };
    }
    return {
      hasWaveform: false,
      hasSecondTrack: false,
      traceM: new Float32Array(0),
      traceN: new Float32Array(0),
      totalSamples: 2,
      startIndex: 0,
      sampleRateMhz:
        settings.interval.trim() && Number(settings.interval) > 0
          ? 1 / (Number(settings.interval) * 1000)
          : 1.0,
    };
  }, [shownBackendA, shownBackendB, localAllA, localAllB, phase, localChannel, smoothEnabled, settings.interval]);

  const totalSamples = activeTraces.totalSamples;

  // 严格遵循仓库权威公式的实时双卡尺物理测距计算
  const calc = useMemo(() => {
    const safeLength = Math.max(0.001, Number(settings.length) || 100);
    const safeVelocity = Math.max(50, Math.min(299.792458, Number(settings.speed) || 299.79));
    const safeSr = Math.max(0.05, activeTraces.sampleRateMhz);

    const deltaSamples = caliper2 - caliper1;
    const deltaUs = deltaSamples / safeSr;

    const caliperMovedFromBackend =
      Boolean(result) && (caliper1 !== algoMarkerM || caliper2 !== algoMarkerN);

    let rawDistMKm: number;
    if (result && !caliperMovedFromBackend) {
      rawDistMKm = result.distance_a_km;
    } else if (result && caliperMovedFromBackend && mode === "double") {
      const baseDeltaSamples = algoMarkerN - algoMarkerM;
      const adjustUs = (deltaSamples - baseDeltaSamples) / safeSr;
      rawDistMKm = result.distance_a_km + (safeVelocity * (adjustUs / 1000)) / 2;
    } else if (mode === "double") {
      rawDistMKm = doubleEndDistanceKm(
        safeLength,
        safeVelocity,
        caliper1 / (safeSr * 1000),
        caliper2 / (safeSr * 1000),
      ).rawAKm;
    } else {
      rawDistMKm = singleEndDistanceKm(
        safeLength,
        safeVelocity,
        caliper1 / (safeSr * 1000),
        caliper2 / (safeSr * 1000),
      ).directKm;
    }

    const outOfRange = rawDistMKm < 0 || (safeLength > 0 && rawDistMKm > safeLength);
    const clampedM = safeLength > 0 ? Math.max(0, Math.min(safeLength, rawDistMKm)) : Math.max(0, rawDistMKm);
    const clampedN = safeLength > 0 ? Math.max(0, safeLength - clampedM) : 0;
    const ratioPct = safeLength > 0 ? (clampedM / safeLength) * 100 : 50;

    const c1AbsIdx = activeTraces.startIndex + caliper1;
    const c2AbsIdx = activeTraces.startIndex + caliper2;
    const c1Ms = c1AbsIdx / (safeSr * 1000);
    const c2Ms = c2AbsIdx / (safeSr * 1000);
    const valM1 = activeTraces.traceM[Math.max(0, Math.min(totalSamples - 1, caliper1))] ?? 0;
    const valN1 = activeTraces.traceN[Math.max(0, Math.min(activeTraces.traceN.length - 1, caliper1))] ?? 0;
    const valM2 = activeTraces.traceM[Math.max(0, Math.min(totalSamples - 1, caliper2))] ?? 0;
    const valN2 = activeTraces.traceN[Math.max(0, Math.min(activeTraces.traceN.length - 1, caliper2))] ?? 0;

    return {
      safeLength,
      safeVelocity,
      safeSr,
      deltaSamples,
      deltaUs,
      rawDistMKm,
      distMKm: clampedM,
      distNKm: clampedN,
      remoteCandidateKm: mode === "single" && safeLength > clampedM ? safeLength - clampedM : null,
      ratioPct,
      outOfRange,
      c1AbsIdx,
      c2AbsIdx,
      c1Ms,
      c2Ms,
      valM1,
      valN1,
      valM2,
      valN2,
      shiftKm: (safeVelocity * (deltaUs / 1000)) / 2,
    };
  }, [
    settings.length,
    settings.speed,
    activeTraces,
    caliper1,
    caliper2,
    result,
    algoMarkerM,
    algoMarkerN,
    mode,
    totalSamples,
  ]);

  // 自动寻波头按钮
  const handleAutoDetectWavefront = useCallback(() => {
    if (!fileA) {
      pushToast("info", "请先导入本地录波文件后再执行自动寻波头。");
      return;
    }
    if (mode === "single" || fileB) {
      void runBackendAnalyze();
      return;
    }
    if (localAllA) {
      const rawM = extractPhaseFromDecodedAll(localAllA, phase);
      const detM = detectWaveheadBSpline(rawM);
      if (detM.found) {
        setAlgoMarkerM(detM.index);
        setCaliper1(detM.index);
        setViewStart(Math.max(0, detM.index - 800));
        setViewEnd(Math.min(localAllA.sampleCount - 1, detM.index + 1200));
        pushToast("info", `已定位 M 端首波头 #${detM.index}，请继续导入 N 端录波文件并执行双端计算。`);
      }
    }
  }, [fileA, fileB, mode, runBackendAnalyze, localAllA, phase, pushToast]);

  const currentBackendKey = fileA
    ? `${fileA.name}|${fileB?.name ?? ""}|${algorithm}|${protocol}|${mode}|${phase}|${settings.interval}`
    : "";

  const isCalcStale = useMemo(() => {
    if (!committedSnapshot) return true;
    if (currentBackendKey !== backendKeyCommitted) return true;
    return (
      committedSnapshot.c1AbsIdx !== calc.c1AbsIdx ||
      committedSnapshot.c2AbsIdx !== calc.c2AbsIdx ||
      Math.abs(committedSnapshot.lengthKm - calc.safeLength) > 1e-6 ||
      Math.abs(committedSnapshot.velocityKmPerMs - calc.safeVelocity) > 1e-6
    );
  }, [committedSnapshot, currentBackendKey, backendKeyCommitted, calc.c1AbsIdx, calc.c2AbsIdx, calc.safeLength, calc.safeVelocity]);

  // 显式「开始测距计算 / 重新计算测距」主按钮动作
  const handleExecuteCalculate = useCallback(() => {
    const invalid = validateManualSettings(settings, algorithm === "enhanced" && mode === "single");
    if (invalid) {
      setError(invalid);
      pushToast("warning", invalid);
      return;
    }
    setError("");

    if (!result || currentBackendKey !== backendKeyCommitted) {
      void runBackendAnalyze();
      return;
    }

    const t0 = performance.now();
    const dtMs = calc.deltaUs / 1000;
    setCommittedSnapshot({
      distMKm: calc.distMKm,
      distNKm: calc.distNKm,
      rawDistMKm: calc.rawDistMKm,
      remoteCandidateKm: calc.remoteCandidateKm,
      ratioPct: calc.ratioPct,
      outOfRange: calc.outOfRange,
      deltaSamples: calc.deltaSamples,
      deltaUs: calc.deltaUs,
      c1AbsIdx: calc.c1AbsIdx,
      c2AbsIdx: calc.c2AbsIdx,
      lengthKm: calc.safeLength,
      velocityKmPerMs: calc.safeVelocity,
      sampleRateMhz: calc.safeSr,
      elapsedMs: Math.max(1, performance.now() - t0),
      formulaStepText:
        mode === "double"
          ? `基于后端时钟基准叠加卡尺微调 ΔN=${calc.deltaSamples >= 0 ? "+" : ""}${calc.deltaSamples}点 (${calc.deltaUs >= 0 ? "+" : ""}${calc.deltaUs.toFixed(2)} μs) ⇒ d_M = ${calc.rawDistMKm.toFixed(6)} km`
          : `${calc.safeVelocity} × |${dtMs.toFixed(6)} ms| / 2 = ${calc.rawDistMKm.toFixed(6)} km`,
      methodSummary: `人工卡尺复核测距 · C1:#${calc.c1AbsIdx} / C2:#${calc.c2AbsIdx}`,
    });
    pushToast("success", `已按当前卡尺与参数完成${mode === "double" ? "双端" : "单端"}测距重算：${calc.distMKm.toFixed(3)} km`);
  }, [settings, algorithm, mode, result, currentBackendKey, backendKeyCommitted, runBackendAnalyze, calc, pushToast]);

  // 真实放入数据库闭环（POST /api/v2/manual-location/archive）
  const effectiveStationM = binding.m.trim();
  const effectiveStationN =
    mode === "single"
      ? binding.n.trim() || selectedBranch?.n_station?.trim() || ""
      : binding.n.trim();

  const canArchiveReal =
    Boolean(result?.analysis_id) &&
    Boolean(selectedBranch) &&
    Boolean(effectiveStationM) &&
    Boolean(effectiveStationN) &&
    effectiveStationM !== effectiveStationN &&
    selectedBranch?.length_km != null &&
    Math.abs(selectedBranch.length_km - Number(settings.length)) < 0.000001 &&
    !calc.outOfRange;

  const handleArchiveToDatabase = useCallback(async () => {
    if (!result?.analysis_id) {
      pushToast("warning", "请先导入录波文件并点击「开始计算」完成测距后再入库。");
      return;
    }
    if (calc.outOfRange) {
      pushToast("danger", "当前测距结果超出线路全长 [0, L] 范围，严禁越界入库，请重新校核波头或线路长度。");
      return;
    }
    if (!selectedBranch || !effectiveStationM || !effectiveStationN || effectiveStationM === effectiveStationN) {
      pushToast("warning", "请在左侧选择数据库线路，并在下拉菜单中选定不同的 M 端与 N 端场站。");
      return;
    }
    if (
      selectedBranch.length_km == null ||
      Math.abs(selectedBranch.length_km - Number(settings.length)) >= 0.000001
    ) {
      pushToast("warning", "当前填写的线路全长与所选数据库线路不一致，请保持线路全长匹配后再入库。");
      return;
    }
    if (!health.online) {
      pushToast("warning", "后台服务离线，请重连后再写入数据库。");
      return;
    }
    if (!can("faults.review")) {
      pushToast("warning", writePermissionHint("faults.review"));
      return;
    }
    if (savingRef.current || archive.savedId) return;

    savingRef.current = true;
    setArchive({ busy: true, message: "", savedId: null });
    try {
      const response = await fetchJson<{ record_id: string }>("/api/v2/manual-location/archive", token ?? "", {
        method: "POST",
        body: JSON.stringify({
          ...buildAnalyzeBody(),
          archive: {
            branch_id: selectedBranch.branch_id,
            line_name: selectedBranch.storedName ?? selectedBranch.label,
            m_station: effectiveStationM,
            n_station: effectiveStationN,
            request_id: result.analysis_id,
          },
        }),
      });
      if (response.ok) {
        setArchive({
          busy: false,
          message: `已写入故障记录（待复核）· ${response.data.record_id}`,
          savedId: response.data.record_id,
        });
        pushToast("success", `手动测距结果已入库：${response.data.record_id}`);
      } else {
        setArchive({ busy: false, message: response.failure.message, savedId: null });
        pushToast("danger", `入库失败：${response.failure.message}`);
      }
    } finally {
      savingRef.current = false;
    }
  }, [
    result,
    calc.outOfRange,
    selectedBranch,
    effectiveStationM,
    effectiveStationN,
    settings.length,
    health,
    can,
    archive.savedId,
    fetchJson,
    token,
    buildAnalyzeBody,
    pushToast,
  ]);

  // 监听 Canvas 尺寸自适应
  useEffect(() => {
    const el = canvasWrapRef.current;
    if (!el) return;
    const ro = new ResizeObserver((entries) => {
      for (const entry of entries) {
        const w = Math.max(320, Math.floor(entry.contentRect.width));
        const h = Math.max(200, Math.floor(entry.contentRect.height));
        setCanvasSize({ w, h });
      }
    });
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  const PAD_L = 54;
  const PAD_R = 16;
  const PAD_T = 24;
  const PAD_B = 24;

  const sampleToX = useCallback(
    (sample: number, width: number) => {
      const plotW = Math.max(1, width - PAD_L - PAD_R);
      return PAD_L + ((sample - viewStart) / Math.max(1, viewEnd - viewStart)) * plotW;
    },
    [viewStart, viewEnd],
  );

  const xToSample = useCallback(
    (x: number, width: number) => {
      const plotW = Math.max(1, width - PAD_L - PAD_R);
      const t = Math.max(0, Math.min(1, (x - PAD_L) / plotW));
      return Math.round(viewStart + t * (viewEnd - viewStart));
    },
    [viewStart, viewEnd],
  );

  const zoomAround = useCallback(
    (factor: number, anchorSample?: number) => {
      const span = Math.max(16, viewEnd - viewStart);
      const newSpan = Math.max(64, Math.min(totalSamples - 1, Math.round(span * factor)));
      const anchor = anchorSample ?? Math.round((viewStart + viewEnd) / 2);
      const frac = (anchor - viewStart) / Math.max(1, span);
      let nextStart = Math.round(anchor - frac * newSpan);
      let nextEnd = nextStart + newSpan;
      if (nextStart < 0) {
        nextStart = 0;
        nextEnd = Math.min(totalSamples - 1, newSpan);
      }
      if (nextEnd >= totalSamples) {
        nextEnd = totalSamples - 1;
        nextStart = Math.max(0, nextEnd - newSpan);
      }
      setViewStart(nextStart);
      setViewEnd(nextEnd);
    },
    [viewStart, viewEnd, totalSamples],
  );

  const handleFocusWavefront = useCallback(() => {
    const mid = Math.round((caliper1 + caliper2) / 2);
    const half = Math.max(240, Math.abs(caliper2 - caliper1) * 3);
    setViewStart(Math.max(0, mid - half));
    setViewEnd(Math.min(totalSamples - 1, mid + half));
  }, [caliper1, caliper2, totalSamples]);

  const handleFitView = useCallback(() => {
    setViewStart(0);
    setViewEnd(Math.max(1, totalSamples - 1));
  }, [totalSamples]);

  // 高分屏 2D 双轨精密 Canvas 渲染
  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas || !activeTraces.hasWaveform) return;
    const ctx = canvas.getContext("2d");
    if (!ctx) return;

    const dpr = Math.min(window.devicePixelRatio || 1, 2);
    const { w, h } = canvasSize;
    canvas.width = Math.floor(w * dpr);
    canvas.height = Math.floor(h * dpr);
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);

    const bg = isDark ? "#081224" : "#FAFBFD";
    const trackBg = isDark ? "#0B172C" : "#FFFFFF";
    const gridColor = isDark ? "rgba(56, 102, 168, 0.22)" : "rgba(182, 203, 232, 0.55)";
    const zeroLineColor = isDark ? "rgba(148, 163, 184, 0.26)" : "rgba(148, 163, 184, 0.45)";
    const borderColor = isDark ? "#1D3358" : "#D4E0F2";
    const labelColor = isDark ? "#8CA5CA" : "#5E708B";
    const traceMColor = isDark ? "#38BDF8" : "#165DFF";
    const traceNColor = isDark ? "#2DD4BF" : "#0891B2";
    const c1Color = isDark ? "#60A5FA" : "#165DFF";
    const c2Color = isDark ? "#FB923C" : "#EA580C";

    ctx.fillStyle = bg;
    ctx.fillRect(0, 0, w, h);

    const plotW = Math.max(1, w - PAD_L - PAD_R);
    const fileMDisplay = fileA?.name ?? "待导入 M 端文件";
    const fileNDisplay = fileB?.name ?? "待导入 N 端文件";

    const tracks =
      mode === "double"
        ? [
            {
              key: "M" as const,
              title: `M端 · ${binding.m || "未选场站"}`,
              file: fileMDisplay,
              data: activeTraces.traceM,
              hasData: Boolean(shownBackendA || localAllA),
              color: traceMColor,
              algoIdx: algoMarkerM,
            },
            {
              key: "N" as const,
              title: `N端 · ${binding.n || "未选场站"}`,
              file: fileNDisplay,
              data: activeTraces.traceN,
              hasData: Boolean(shownBackendB || localAllB),
              color: traceNColor,
              algoIdx: algoMarkerN,
            },
          ]
        : [
            {
              key: "M" as const,
              title: `M端单端分析 · ${binding.m || "未选场站"}`,
              file: fileMDisplay,
              data: activeTraces.traceM,
              hasData: Boolean(shownBackendA || localAllA),
              color: traceMColor,
              algoIdx: algoMarkerM,
            },
          ];

    const gapY = mode === "double" ? 14 : 0;
    const availH = Math.max(120, h - PAD_T - PAD_B - gapY * (tracks.length - 1));
    const trackH = availH / tracks.length;

    const startIdx = Math.max(0, Math.floor(viewStart));
    const endIdx = Math.min(totalSamples - 1, Math.ceil(viewEnd));
    const spanSamples = Math.max(1, endIdx - startIdx);

    tracks.forEach((tr, tIdx) => {
      const topY = PAD_T + tIdx * (trackH + gapY);
      ctx.fillStyle = trackBg;
      ctx.fillRect(PAD_L, topY, plotW, trackH);
      ctx.strokeStyle = borderColor;
      ctx.lineWidth = 1;
      ctx.strokeRect(PAD_L + 0.5, topY + 0.5, plotW - 1, trackH - 1);

      const safeEnd = Math.min(tr.data.length - 1, endIdx);
      let minV = Infinity;
      let maxV = -Infinity;
      if (tr.hasData && safeEnd >= startIdx) {
        const stepScan = Math.max(1, Math.floor(spanSamples / 1800));
        for (let i = startIdx; i <= safeEnd; i += stepScan) {
          const v = tr.data[i];
          if (v < minV) minV = v;
          if (v > maxV) maxV = v;
        }
      }
      if (!Number.isFinite(minV) || !Number.isFinite(maxV) || maxV - minV < 1e-4) {
        minV = -50;
        maxV = 50;
      }
      const padV = (maxV - minV) * 0.14;
      const yMin = minV - padV;
      const yMax = maxV + padV;
      const valToY = (v: number) => topY + trackH - ((v - yMin) / Math.max(1e-5, yMax - yMin)) * trackH;

      ctx.strokeStyle = gridColor;
      ctx.lineWidth = 1;
      ctx.beginPath();
      for (let k = 1; k < 6; k++) {
        const gx = Math.round(PAD_L + (plotW * k) / 6) + 0.5;
        ctx.moveTo(gx, topY);
        ctx.lineTo(gx, topY + trackH);
      }
      ctx.stroke();

      const zeroY = Math.round(valToY(0)) + 0.5;
      if (zeroY > topY + 4 && zeroY < topY + trackH - 4) {
        ctx.strokeStyle = zeroLineColor;
        ctx.setLineDash([3, 3]);
        ctx.beginPath();
        ctx.moveTo(PAD_L, zeroY);
        ctx.lineTo(PAD_L + plotW, zeroY);
        ctx.stroke();
        ctx.setLineDash([]);
      }

      if (tr.hasData && safeEnd >= startIdx) {
        const xC1 = sampleToX(caliper1, w);
        const xC2 = sampleToX(caliper2, w);
        const rx1 = Math.max(PAD_L, Math.min(PAD_L + plotW, Math.min(xC1, xC2)));
        const rx2 = Math.max(PAD_L, Math.min(PAD_L + plotW, Math.max(xC1, xC2)));
        if (rx2 - rx1 > 1) {
          ctx.fillStyle = isDark ? "rgba(56, 189, 248, 0.08)" : "rgba(22, 93, 255, 0.06)";
          ctx.fillRect(rx1, topY + 1, rx2 - rx1, trackH - 2);
        }

        ctx.save();
        ctx.beginPath();
        ctx.rect(PAD_L + 1, topY + 1, plotW - 2, trackH - 2);
        ctx.clip();

        ctx.strokeStyle = tr.color;
        ctx.lineWidth = spanSamples < 900 ? 1.65 : 1.2;
        ctx.beginPath();
        if (spanSamples <= plotW * 1.5) {
          for (let i = startIdx; i <= safeEnd; i++) {
            const px = sampleToX(i, w);
            const py = valToY(tr.data[i]);
            if (i === startIdx) ctx.moveTo(px, py);
            else ctx.lineTo(px, py);
          }
        } else {
          const pxCount = Math.floor(plotW);
          let started = false;
          for (let pxOff = 0; pxOff < pxCount; pxOff++) {
            const s0 = Math.min(safeEnd, Math.floor(startIdx + (pxOff / pxCount) * spanSamples));
            const s1 = Math.min(safeEnd, Math.floor(startIdx + ((pxOff + 1) / pxCount) * spanSamples));
            let bMin = tr.data[s0];
            let bMax = bMin;
            for (let s = s0 + 1; s <= s1; s++) {
              const v = tr.data[s];
              if (v < bMin) bMin = v;
              if (v > bMax) bMax = v;
            }
            const x = PAD_L + pxOff + 0.5;
            const yHi = valToY(bMax);
            const yLo = valToY(bMin);
            if (!started) {
              ctx.moveTo(x, yHi);
              started = true;
            } else {
              ctx.lineTo(x, yHi);
            }
            if (Math.abs(yLo - yHi) > 0.6) ctx.lineTo(x, yLo);
          }
        }
        ctx.stroke();

        const xAlgo = sampleToX(tr.algoIdx, w);
        if (xAlgo >= PAD_L && xAlgo <= PAD_L + plotW) {
          ctx.strokeStyle = isDark ? "rgba(244, 63, 94, 0.72)" : "rgba(220, 38, 38, 0.65)";
          ctx.lineWidth = 1;
          ctx.setLineDash([4, 3]);
          ctx.beginPath();
          ctx.moveTo(Math.round(xAlgo) + 0.5, topY);
          ctx.lineTo(Math.round(xAlgo) + 0.5, topY + trackH);
          ctx.stroke();
          ctx.setLineDash([]);

          ctx.fillStyle = isDark ? "#FB7185" : "#DC2626";
          ctx.font = "600 10px ui-sans-serif, system-ui, sans-serif";
          const labelX = xAlgo + 32 > PAD_L + plotW ? xAlgo - 28 : xAlgo + 4;
          ctx.fillText("波头", labelX, topY + 28);
        }

        ctx.restore();
      } else {
        ctx.font = "500 11px ui-sans-serif, system-ui, sans-serif";
        ctx.fillStyle = labelColor;
        ctx.textAlign = "center";
        ctx.fillText(
          `请点击上方「导入 ${tr.key} 端录波」选择对应录波文件`,
          PAD_L + plotW / 2,
          topY + trackH / 2 + 4,
        );
        ctx.textAlign = "left";
      }

      ctx.font = "600 11px ui-sans-serif, system-ui, sans-serif";
      ctx.fillStyle = tr.color;
      ctx.fillText(tr.title, PAD_L + 10, topY + 15);
      const titleW = ctx.measureText(tr.title).width;
      ctx.font = "400 10px ui-monospace, SFMono-Regular, Menlo, monospace";
      ctx.fillStyle = labelColor;
      ctx.fillText(`· ${tr.file}`, PAD_L + 16 + titleW, topY + 15);

      ctx.font = "500 10px ui-monospace, SFMono-Regular, Menlo, monospace";
      ctx.fillStyle = labelColor;
      ctx.textAlign = "right";
      ctx.fillText(yMax.toFixed(1), PAD_L - 6, topY + 11);
      ctx.fillText("0.0", PAD_L - 6, Math.max(topY + 22, Math.min(topY + trackH - 12, valToY(0) + 3)));
      ctx.fillText(yMin.toFixed(1), PAD_L - 6, topY + trackH - 3);
      ctx.textAlign = "left";
    });

    const drawCaliper = (sampleIdx: number, color: string, tag: string, yOffset: number) => {
      const cx = sampleToX(sampleIdx, w);
      if (cx < PAD_L || cx > PAD_L + plotW) return;
      const sx = Math.round(cx) + 0.5;
      const bottomY = PAD_T + availH + gapY * (tracks.length - 1);

      ctx.strokeStyle = color;
      ctx.lineWidth = 1.6;
      ctx.beginPath();
      ctx.moveTo(sx, PAD_T - 2);
      ctx.lineTo(sx, bottomY);
      ctx.stroke();

      ctx.font = "700 10px ui-monospace, SFMono-Regular, Menlo, monospace";
      const txt = `${tag} #${activeTraces.startIndex + sampleIdx}`;
      const tw = ctx.measureText(txt).width + 10;
      const tx = Math.max(PAD_L, Math.min(PAD_L + plotW - tw, sx - tw / 2));
      const ty = 3 + yOffset;

      ctx.fillStyle = color;
      ctx.beginPath();
      ctx.roundRect(tx, ty, tw, 15, 3);
      ctx.fill();

      ctx.fillStyle = "#FFFFFF";
      ctx.fillText(txt, tx + 5, ty + 11);
    };

    const x1 = sampleToX(caliper1, w);
    const x2 = sampleToX(caliper2, w);
    const tagCollide = Math.abs(x1 - x2) < 88;
    drawCaliper(caliper1, c1Color, "C1", 0);
    drawCaliper(caliper2, c2Color, "C2", tagCollide ? 17 : 0);

    if (hoverSample !== null && hoverSample >= viewStart && hoverSample <= viewEnd) {
      const hx = Math.round(sampleToX(hoverSample, w)) + 0.5;
      const bottomY = PAD_T + availH + gapY * (tracks.length - 1);
      ctx.strokeStyle = isDark ? "rgba(148, 163, 184, 0.35)" : "rgba(71, 88, 114, 0.3)";
      ctx.lineWidth = 1;
      ctx.setLineDash([2, 2]);
      ctx.beginPath();
      ctx.moveTo(hx, PAD_T);
      ctx.lineTo(hx, bottomY);
      ctx.stroke();
      ctx.setLineDash([]);
    }

    const axisY = h - 7;
    ctx.font = "500 10px ui-monospace, SFMono-Regular, Menlo, monospace";
    ctx.fillStyle = labelColor;
    for (let k = 0; k <= 6; k++) {
      const s = Math.round(viewStart + ((viewEnd - viewStart) * k) / 6);
      const absIdx = activeTraces.startIndex + s;
      const gx = PAD_L + (plotW * k) / 6;
      const lbl =
        xAxisMode === "samples" ? `${absIdx}` : `${(absIdx / (calc.safeSr * 1000)).toFixed(3)} ms`;
      ctx.textAlign = k === 0 ? "left" : k === 6 ? "right" : "center";
      ctx.fillText(lbl, gx, axisY);
    }
    ctx.textAlign = "left";
  }, [
    canvasSize,
    isDark,
    activeTraces,
    shownBackendA,
    shownBackendB,
    localAllA,
    localAllB,
    fileA,
    fileB,
    mode,
    binding,
    algoMarkerM,
    algoMarkerN,
    viewStart,
    viewEnd,
    totalSamples,
    caliper1,
    caliper2,
    hoverSample,
    xAxisMode,
    calc.safeSr,
    sampleToX,
  ]);

  const handleCanvasMouseDown = (e: React.MouseEvent<HTMLCanvasElement>) => {
    if (!activeTraces.hasWaveform) return;
    const rect = e.currentTarget.getBoundingClientRect();
    const x = e.clientX - rect.left;
    const x1 = sampleToX(caliper1, canvasSize.w);
    const x2 = sampleToX(caliper2, canvasSize.w);

    if (Math.abs(x - x1) <= 9) {
      setDraggingTarget("c1");
      return;
    }
    if (Math.abs(x - x2) <= 9) {
      setDraggingTarget("c2");
      return;
    }
    if (activeTool === "pan" || e.shiftKey || e.button === 1) {
      setDraggingTarget("pan");
      panOriginRef.current = { x, start: viewStart, end: viewEnd };
      return;
    }
    const s = Math.max(0, Math.min(totalSamples - 1, xToSample(x, canvasSize.w)));
    if (activeTool === "c1") {
      setCaliper1(s);
      setDraggingTarget("c1");
    } else {
      setCaliper2(s);
      setDraggingTarget("c2");
    }
  };

  const handleCanvasMouseMove = (e: React.MouseEvent<HTMLCanvasElement>) => {
    if (!activeTraces.hasWaveform) return;
    const rect = e.currentTarget.getBoundingClientRect();
    const x = e.clientX - rect.left;
    const s = Math.max(0, Math.min(totalSamples - 1, xToSample(x, canvasSize.w)));
    setHoverSample(s);

    if (draggingTarget === "c1") {
      setCaliper1(s);
      return;
    }
    if (draggingTarget === "c2") {
      setCaliper2(s);
      return;
    }
    if (draggingTarget === "pan" && panOriginRef.current) {
      const plotW = Math.max(1, canvasSize.w - PAD_L - PAD_R);
      const span = panOriginRef.current.end - panOriginRef.current.start;
      const dx = x - panOriginRef.current.x;
      const shift = Math.round((-dx / plotW) * span);
      let nextStart = panOriginRef.current.start + shift;
      let nextEnd = panOriginRef.current.end + shift;
      if (nextStart < 0) {
        nextStart = 0;
        nextEnd = Math.min(totalSamples - 1, span);
      }
      if (nextEnd >= totalSamples) {
        nextEnd = totalSamples - 1;
        nextStart = Math.max(0, nextEnd - span);
      }
      setViewStart(nextStart);
      setViewEnd(nextEnd);
    }
  };

  const handleCanvasMouseUp = () => {
    setDraggingTarget(null);
    panOriginRef.current = null;
  };

  const handleCanvasWheel = (e: React.WheelEvent<HTMLCanvasElement>) => {
    if (!activeTraces.hasWaveform) return;
    e.preventDefault();
    const rect = e.currentTarget.getBoundingClientRect();
    const anchor = xToSample(e.clientX - rect.left, canvasSize.w);
    zoomAround(e.deltaY > 0 ? 1.24 : 0.78, anchor);
  };

  const stepCaliper = (which: "c1" | "c2", delta: number) => {
    if (which === "c1") {
      setCaliper1((v) => Math.max(0, Math.min(totalSamples - 1, v + delta)));
    } else {
      setCaliper2((v) => Math.max(0, Math.min(totalSamples - 1, v + delta)));
    }
  };

  const fileMNameLabel = fileA?.name ?? "导入 M 端录波";
  const fileNNameLabel = fileB?.name ?? "导入 N 端录波";
  const invalidMsg = validateManualSettings(settings, algorithm === "enhanced" && mode === "single");
  const filesReady = Boolean(fileA && (mode === "single" || fileB));

  return (
    <div
      className={`cepri-studio-scope cepri-studio-fill flex flex-col overflow-hidden rounded-xl border select-none ${
        isDark ? "bg-[#081120] border-[#1D3050] text-slate-100" : "bg-[#F5F8FD] border-[#D4E0F2] text-slate-800"
      }`}
      data-region="manual.studio"
    >
      {/* 原生文件选择器（支持 .all / .vall 与同名 COMTRADE .cfg + .dat） */}
      <input
        ref={inputARef}
        type="file"
        hidden
        multiple={format === "comtrade"}
        accept={format === "all" ? ".all,.vall" : ".cfg,.dat"}
        onChange={(ev) => {
          void handleSelectLocalFiles(Array.from(ev.target.files ?? []), "A");
          ev.target.value = "";
        }}
      />
      <input
        ref={inputBRef}
        type="file"
        hidden
        multiple={format === "comtrade"}
        accept={format === "all" ? ".all,.vall" : ".cfg,.dat"}
        onChange={(ev) => {
          void handleSelectLocalFiles(Array.from(ev.target.files ?? []), "B");
          ev.target.value = "";
        }}
      />

      {/* 1. 顶部紧凑指令与高辨识度测距读数舱 */}
      <div
        className={`shrink-0 border-b px-4 py-2 flex flex-wrap items-center justify-between gap-3 ${
          isDark ? "bg-[#0C182C] border-[#1D3050]" : "bg-white border-[#D4E0F2]"
        }`}
      >
        {/* 左侧：单/双端切换 + 录波格式 + M/N 文件导入槽 */}
        <div className="flex flex-wrap items-center gap-2">
          <div
            role="group"
            aria-label="测距方式"
            className={`inline-flex items-center p-0.5 rounded-md border ${
              isDark ? "bg-[#13233E] border-[#243B61]" : "bg-[#EEF3FB] border-[#D4E0F2]"
            }`}
          >
            <button
              type="button"
              disabled={locked}
              onClick={() => setMode("double")}
              className={`inline-flex items-center gap-1 px-2.5 py-1 rounded text-xs font-semibold transition-colors cursor-pointer whitespace-nowrap ${
                mode === "double"
                  ? "bg-[#165DFF] text-white shadow-xs"
                  : isDark
                    ? "text-[#9BB1D1] hover:text-white"
                    : "text-[#475872] hover:text-[#0B192E]"
              }`}
            >
              <ArrowLeftRight className="w-3.5 h-3.5" />
              <span>双端测距</span>
            </button>
            <button
              type="button"
              disabled={locked}
              onClick={() => setMode("single")}
              className={`inline-flex items-center gap-1 px-2.5 py-1 rounded text-xs font-semibold transition-colors cursor-pointer whitespace-nowrap ${
                mode === "single"
                  ? "bg-[#165DFF] text-white shadow-xs"
                  : isDark
                    ? "text-[#9BB1D1] hover:text-white"
                    : "text-[#475872] hover:text-[#0B192E]"
              }`}
            >
              <Crosshair className="w-3.5 h-3.5" />
              <span>单端测距</span>
            </button>
          </div>

          <div
            role="group"
            aria-label="录波格式"
            className={`inline-flex items-center p-0.5 rounded-md border text-[11px] font-mono ${
              isDark ? "bg-[#11203A] border-[#223759]" : "bg-[#F4F7FC] border-[#DCE6F5]"
            }`}
          >
            {(["all", "comtrade"] as const).map((fmt) => (
              <button
                key={fmt}
                type="button"
                disabled={locked}
                onClick={() => {
                  setFormat(fmt);
                  handleClearFiles();
                }}
                className={`px-2 py-0.5 rounded transition-colors cursor-pointer ${
                  format === fmt
                    ? isDark
                      ? "bg-[#1C345E] text-[#38BDF8] font-bold"
                      : "bg-white text-[#165DFF] font-bold shadow-2xs"
                    : isDark
                      ? "text-[#8CA5CA] hover:text-white"
                      : "text-[#677B99] hover:text-[#0B192E]"
                }`}
              >
                {fmt === "all" ? ".all" : "COMTRADE"}
              </button>
            ))}
          </div>

          {/* M / N 真实录波文件导入按钮 */}
          <div className="flex items-center gap-1.5">
            <button
              type="button"
              disabled={locked}
              onClick={() => inputARef.current?.click()}
              title={`点击导入本地 M 端录波文件（${format === "all" ? ".all/.vall" : "同时选同名 .cfg 与 .dat"}）`}
              className={`inline-flex items-center gap-1.5 px-2.5 py-1 rounded-md border text-[11px] transition-colors cursor-pointer max-w-[240px] ${
                fileA
                  ? isDark
                    ? "border-[#38BDF8]/60 bg-[#0F274A] text-[#E6EEFC]"
                    : "border-[#93C5FD] bg-[#EFF6FF] text-[#0B192E]"
                  : isDark
                    ? "border-[#244374] bg-[#0F2240] hover:border-[#38BDF8] text-[#9BB1D1]"
                    : "border-[#C6DAFA] bg-[#F5F9FF] hover:border-[#165DFF] text-[#334663]"
              }`}
            >
              <span className="font-mono font-bold text-[#165DFF] dark:text-[#38BDF8] shrink-0">M</span>
              <span className="font-mono truncate">
                {readingSide === "A" ? "读取中…" : fileMNameLabel}
              </span>
              <FileUp className="w-3 h-3 text-[#677B99] shrink-0" />
            </button>

            {mode === "double" && (
              <button
                type="button"
                disabled={locked}
                onClick={() => inputBRef.current?.click()}
                title={`点击导入本地 N 端录波文件（${format === "all" ? ".all/.vall" : "同时选同名 .cfg 与 .dat"}）`}
                className={`inline-flex items-center gap-1.5 px-2.5 py-1 rounded-md border text-[11px] transition-colors cursor-pointer max-w-[240px] ${
                  fileB
                    ? isDark
                      ? "border-[#2DD4BF]/60 bg-[#0E2E3A] text-[#E6EEFC]"
                      : "border-[#67E8F9] bg-[#ECFEFF] text-[#0B192E]"
                    : isDark
                      ? "border-[#1B4A59] bg-[#0D2733] hover:border-[#2DD4BF] text-[#9BB1D1]"
                      : "border-[#BBE7EC] bg-[#F2FCFD] hover:border-[#0891B2] text-[#334663]"
                }`}
              >
                <span className="font-mono font-bold text-[#0891B2] dark:text-[#2DD4BF] shrink-0">N</span>
                <span className="font-mono truncate">
                  {readingSide === "B" ? "读取中…" : fileNNameLabel}
                </span>
                <FileUp className="w-3 h-3 text-[#677B99] shrink-0" />
              </button>
            )}

            {(fileA || fileB) && (
              <button
                type="button"
                disabled={locked}
                onClick={handleClearFiles}
                title="清空已导入录波文件"
                className={`inline-flex items-center gap-1 px-2 py-1 rounded-md border text-[11px] cursor-pointer ${
                  isDark
                    ? "border-[#243B61] bg-[#11203A] text-[#9BB1D1] hover:text-rose-300"
                    : "border-[#D4E0F2] bg-white text-[#5E708B] hover:text-rose-600"
                }`}
              >
                <X className="w-3 h-3" />
                <span>清空</span>
              </button>
            )}
          </div>
        </div>

        {/* 中部：仪表盘级测距结果突显舱 */}
        <div
          className={`flex items-center gap-4 px-3.5 py-1.5 rounded-xl border min-w-0 transition-all ${
            !committedSnapshot
              ? isDark
                ? "bg-[#0E1C34] border-[#22395F]"
                : "bg-[#F8FAFE] border-[#D4E0F2]"
              : committedSnapshot.outOfRange
                ? isDark
                  ? "bg-rose-950/40 border-rose-500/60"
                  : "bg-rose-50 border-rose-300"
                : isDark
                  ? "bg-gradient-to-r from-[#0F2447] via-[#0D213F] to-[#0C2636] border-[#2563EB]/60 shadow-sm"
                  : "bg-gradient-to-r from-[#EFF6FF] via-[#F5F9FF] to-[#ECFEFF] border-[#93C5FD] shadow-xs"
          }`}
        >
          {committedSnapshot ? (
            <>
              <div className="flex items-center gap-3.5 flex-wrap">
                <div className="flex items-baseline gap-1.5">
                  <span className="px-1.5 py-0.5 rounded text-[11px] font-bold bg-[#165DFF] text-white">
                    距{mode === "single" ? "测量" : "M"}端
                  </span>
                  <span
                    className={`font-mono text-[22px] leading-none font-extrabold tracking-tight ${
                      committedSnapshot.outOfRange ? "text-rose-500" : "text-[#165DFF] dark:text-[#38BDF8]"
                    }`}
                  >
                    {committedSnapshot.distMKm.toFixed(3)}
                  </span>
                  <span className="font-mono text-xs font-semibold text-[#5E708B] dark:text-[#9BB1D1]">
                    {committedSnapshot.distMKm.toFixed(6).slice(-3)} km
                  </span>
                </div>

                <div className={`h-5 w-px ${isDark ? "bg-[#233D66]" : "bg-[#C8DCF8]"}`} />

                <div className="flex items-baseline gap-1.5">
                  <span className="px-1.5 py-0.5 rounded text-[11px] font-bold bg-[#0891B2] text-white">
                    {mode === "single" ? "对端候选" : "距N端"}
                  </span>
                  <span className="font-mono text-[20px] leading-none font-extrabold tracking-tight text-[#0891B2] dark:text-[#2DD4BF]">
                    {committedSnapshot.distNKm.toFixed(3)}
                  </span>
                  <span className="font-mono text-xs font-semibold text-[#5E708B] dark:text-[#9BB1D1]">km</span>
                </div>

                {isCalcStale ? (
                  <span className="px-2 py-0.5 rounded-full bg-amber-500/20 border border-amber-500/40 text-amber-600 dark:text-amber-300 text-[11px] font-bold whitespace-nowrap">
                    参数/卡尺已变更 · 待重算
                  </span>
                ) : (
                  <span className="px-2 py-0.5 rounded-full bg-emerald-500/15 border border-emerald-500/35 text-emerald-700 dark:text-emerald-300 text-[11px] font-bold whitespace-nowrap">
                    已计算锁定
                  </span>
                )}
              </div>

              <div className="hidden xl:flex flex-col w-[216px] gap-1 pl-2 border-l border-[#C8DCF8] dark:border-[#233D66]">
                <div className="flex items-center justify-between text-[11px] font-mono">
                  <span className="truncate max-w-[96px] font-bold text-[#165DFF] dark:text-[#38BDF8]">
                    M {binding.m || "起点"}
                  </span>
                  <span className="px-1.5 rounded bg-rose-500/15 text-[#DC2626] dark:text-[#FB7185] font-extrabold">
                    {committedSnapshot.ratioPct.toFixed(1)}%
                  </span>
                  <span className="truncate max-w-[96px] text-right font-bold text-[#0891B2] dark:text-[#2DD4BF]">
                    {binding.n || "终点"} N
                  </span>
                </div>
                <div className="relative h-2 rounded-full bg-[#DCE8FA] dark:bg-[#192D4E] overflow-visible">
                  <div
                    className="h-full rounded-full bg-gradient-to-r from-[#165DFF] via-[#0EA5E9] to-[#0891B2]"
                    style={{ width: `${Math.max(2, Math.min(98, committedSnapshot.ratioPct))}%` }}
                  />
                  <span
                    className="absolute top-1/2 -translate-y-1/2 -translate-x-1/2 w-3.5 h-3.5 rounded-full bg-[#DC2626] ring-2 ring-white dark:ring-[#0C182C] shadow-sm"
                    style={{ left: `${Math.max(2, Math.min(98, committedSnapshot.ratioPct))}%` }}
                  />
                </div>
              </div>
            </>
          ) : (
            <div className="flex items-center gap-2 py-0.5 text-xs font-medium text-[#5E708B] dark:text-[#9BB1D1]">
              <Sparkles className="w-3.5 h-3.5 shrink-0 text-[#165DFF] dark:text-[#38BDF8]" />
              <span>
                {!filesReady
                  ? `请先选择线路并导入 ${mode === "double" ? "M 端与 N 端" : "M 端"}录波文件`
                  : "录波文件已导入 · 请点击右侧「开始计算」执行波头识别与测距"}
              </span>
            </div>
          )}
        </div>

        {/* 右侧：显式计算主按钮 + 查看记录 + 放入数据库 */}
        <div className="flex items-center gap-2 shrink-0">
          <button
            type="button"
            disabled={locked || !filesReady || Boolean(invalidMsg)}
            onClick={handleExecuteCalculate}
            className={`inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-lg text-white text-xs font-bold shadow-sm transition-all cursor-pointer whitespace-nowrap disabled:opacity-45 ${
              filesReady && (isCalcStale || !committedSnapshot)
                ? "bg-gradient-to-r from-[#EA580C] to-[#DC2626] hover:from-[#C2410C] hover:to-[#B91C1C]"
                : "bg-[#165DFF] hover:bg-[#0E47D1]"
            }`}
          >
            <Play className="w-3.5 h-3.5 fill-current" />
            <span>
              {busy
                ? "解析测距中…"
                : !committedSnapshot
                  ? `开始${mode === "double" ? "双端" : "单端"}计算`
                  : isCalcStale
                    ? `重新计算${mode === "double" ? "双端" : "单端"}测距`
                    : `执行${mode === "double" ? "双端" : "单端"}计算`}
            </span>
          </button>

          {archive.savedId && onJumpToFault && (
            <button
              type="button"
              onClick={() => onJumpToFault(archive.savedId!)}
              className="inline-flex items-center gap-1 px-2.5 py-1.5 rounded-md border border-[#A7F3D0] dark:border-[#115E48] bg-[#ECFDF5] dark:bg-[#0B2E26] text-[#047857] dark:text-[#34D399] text-xs font-semibold cursor-pointer whitespace-nowrap"
            >
              <Check className="w-3.5 h-3.5" />
              <span>查看故障记录</span>
            </button>
          )}

          <button
            type="button"
            disabled={locked || Boolean(archive.savedId) || !committedSnapshot}
            onClick={() => void handleArchiveToDatabase()}
            title={
              canArchiveReal
                ? "将本次真实离线测距结果与波形写入数据库（待复核）"
                : "请先完成录波计算，并关联数据库线路与 M/N 端场站后再入库"
            }
            className="inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-md bg-gradient-to-r from-[#165DFF] to-[#0E7490] hover:from-[#0E47D1] hover:to-[#0C5E75] disabled:opacity-45 text-white text-xs font-semibold shadow-xs transition-all cursor-pointer whitespace-nowrap"
          >
            <Database className="w-3.5 h-3.5" />
            <span>{archive.busy ? "正在入库…" : archive.savedId ? "已放入数据库" : "放入数据库"}</span>
          </button>
        </div>
      </div>

      {/* 2. 主体双栏单屏工作台 */}
      <div className="flex-1 min-h-0 flex overflow-hidden">
        {/* 左侧精简参数栏 */}
        <aside
          className={`w-[286px] shrink-0 border-r flex flex-col justify-between overflow-y-auto ${
            isDark ? "bg-[#0B1629] border-[#1D3050]" : "bg-white border-[#D4E0F2]"
          }`}
        >
          <div className={`divide-y ${isDark ? "divide-[#182B49]" : "divide-[#E7EFFA]"}`}>
            {/* A. 线路与场站参数（选择数据库线路后自动加载全长、波速及 M/N 场站下拉选项） */}
            <div className="p-3 space-y-2.5">
              <div className="flex items-center justify-between">
                <span className="text-[11px] font-bold">线路与场站参数</span>
                <span
                  className={`text-[10px] font-semibold ${
                    selectedBranch ? "text-emerald-500" : "text-slate-400"
                  }`}
                >
                  {selectedBranch ? "已关联线路库" : "待选择数据库线路"}
                </span>
              </div>

              <div>
                <label className="block text-[10px] font-medium text-[#5E708B] dark:text-[#8CA5CA] mb-1">
                  线路库快速关联
                </label>
                <select
                  aria-label="线路库快速关联"
                  disabled={locked}
                  value={branchId}
                  onChange={(ev) => handleSelectBranch(ev.target.value)}
                  className={`w-full px-2.5 py-1.5 text-xs rounded-md border outline-none ${
                    isDark
                      ? "border-[#243B61] bg-[#11203A] text-white"
                      : "border-[#C9D8EE] bg-[#F8FAFE] text-[#0B192E]"
                  }`}
                >
                  <option value="">-- 请选择数据库线路 --</option>
                  {branches.map((b) => (
                    <option key={b.branch_id} value={b.branch_id}>
                      {b.label}
                      {b.length_km != null ? ` (${b.length_km} km)` : ""}
                    </option>
                  ))}
                </select>
              </div>

              <div className="grid grid-cols-2 gap-2">
                <div>
                  <label className="block text-[10px] font-medium text-[#165DFF] dark:text-[#38BDF8] mb-1">
                    M 端场站
                  </label>
                  <select
                    aria-label="M 端场站"
                    disabled={locked}
                    value={binding.m}
                    onChange={(ev) => handleSelectStationM(ev.target.value)}
                    className={`w-full px-2 py-1.5 text-xs rounded-md border outline-none ${
                      isDark
                        ? "border-[#243B61] bg-[#11203A] text-white"
                        : "border-[#C9D8EE] bg-[#F8FAFE] text-[#0B192E]"
                    }`}
                  >
                    <option value="">-- 选择 M 端场站 --</option>
                    {linePairStations.length > 0 && (
                      <optgroup label="所选线路关联场站">
                        {linePairStations.map((st) => (
                          <option key={`m-pair-${st}`} value={st}>
                            {st}
                          </option>
                        ))}
                      </optgroup>
                    )}
                    {otherStationOptions.length > 0 && (
                      <optgroup label={linePairStations.length > 0 ? "数据库其余场站" : "数据库场站列表"}>
                        {otherStationOptions.map((st) => (
                          <option key={`m-all-${st}`} value={st}>
                            {st}
                          </option>
                        ))}
                      </optgroup>
                    )}
                  </select>
                </div>

                <div>
                  <label className="block text-[10px] font-medium text-[#0891B2] dark:text-[#2DD4BF] mb-1">
                    N 端场站
                  </label>
                  <select
                    aria-label="N 端场站"
                    disabled={locked || mode === "single"}
                    value={binding.n}
                    onChange={(ev) => handleSelectStationN(ev.target.value)}
                    className={`w-full px-2 py-1.5 text-xs rounded-md border outline-none disabled:opacity-45 ${
                      isDark
                        ? "border-[#243B61] bg-[#11203A] text-white"
                        : "border-[#C9D8EE] bg-[#F8FAFE] text-[#0B192E]"
                    }`}
                  >
                    <option value="">-- 选择 N 端场站 --</option>
                    {linePairStations.length > 0 && (
                      <optgroup label="所选线路关联场站">
                        {linePairStations.map((st) => (
                          <option key={`n-pair-${st}`} value={st}>
                            {st}
                          </option>
                        ))}
                      </optgroup>
                    )}
                    {otherStationOptions.length > 0 && (
                      <optgroup label={linePairStations.length > 0 ? "数据库其余场站" : "数据库场站列表"}>
                        {otherStationOptions.map((st) => (
                          <option key={`n-all-${st}`} value={st}>
                            {st}
                          </option>
                        ))}
                      </optgroup>
                    )}
                  </select>
                </div>
              </div>

              <div className="grid grid-cols-2 gap-2">
                <div>
                  <label className="block text-[10px] font-medium text-[#5E708B] dark:text-[#8CA5CA] mb-1">
                    线路全长 (km)
                  </label>
                  <input
                    type="number"
                    step="0.001"
                    min="0"
                    disabled={locked}
                    value={settings.length}
                    onChange={(ev) => setSettings((prev) => ({ ...prev, length: ev.target.value }))}
                    className={`w-full px-2 py-1 text-xs font-mono rounded-md border outline-none ${
                      isDark
                        ? "border-[#243B61] bg-[#11203A] text-white"
                        : "border-[#C9D8EE] bg-[#F8FAFE] text-[#0B192E]"
                    }`}
                  />
                </div>
                <div>
                  <label className="block text-[10px] font-medium text-[#5E708B] dark:text-[#8CA5CA] mb-1">
                    行波速度 (km/ms)
                  </label>
                  <input
                    type="number"
                    step="0.01"
                    min="50"
                    max="299.792458"
                    disabled={locked}
                    value={settings.speed}
                    onChange={(ev) => setSettings((prev) => ({ ...prev, speed: ev.target.value }))}
                    className={`w-full px-2 py-1 text-xs font-mono rounded-md border outline-none ${
                      isDark
                        ? "border-[#243B61] bg-[#11203A] text-white"
                        : "border-[#C9D8EE] bg-[#F8FAFE] text-[#0B192E]"
                    }`}
                  />
                </div>
              </div>

              <div className="grid grid-cols-2 gap-2">
                <div>
                  <label className="block text-[10px] font-medium text-[#5E708B] dark:text-[#8CA5CA] mb-1">
                    分析相别
                  </label>
                  {algorithm === "enhanced" ? (
                    <div className="py-1 px-2 rounded-md text-[11px] font-semibold bg-blue-500/15 text-blue-500 text-center">
                      AUTO 自动选相
                    </div>
                  ) : (
                    <div
                      className={`grid grid-cols-3 gap-0.5 p-0.5 rounded-md border ${
                        isDark ? "bg-[#13233E] border-[#243B61]" : "bg-[#EFF4FC] border-[#D4E0F2]"
                      }`}
                    >
                      {(["A", "B", "C"] as const).map((ph) => (
                        <button
                          key={ph}
                          type="button"
                          disabled={locked}
                          onClick={() => setPhase(ph)}
                          className={`py-0.5 rounded text-[11px] font-mono font-bold cursor-pointer transition-colors ${
                            phase === ph
                              ? "bg-[#165DFF] text-white"
                              : isDark
                                ? "text-[#9BB1D1] hover:text-white"
                                : "text-[#475872] hover:text-[#0B192E]"
                          }`}
                        >
                          {ph}
                        </button>
                      ))}
                    </div>
                  )}
                </div>

                <div>
                  <label className="block text-[10px] font-medium text-[#5E708B] dark:text-[#8CA5CA] mb-1">
                    接入协议
                  </label>
                  <select
                    aria-label="接入协议"
                    disabled={locked}
                    value={protocol}
                    onChange={(ev) =>
                      setProtocol(ev.target.value as "gbt35721" | "distributedLowPotential")
                    }
                    className={`w-full px-2 py-1 text-[11px] rounded-md border outline-none ${
                      isDark
                        ? "border-[#243B61] bg-[#11203A] text-white"
                        : "border-[#C9D8EE] bg-[#F8FAFE] text-[#0B192E]"
                    }`}
                  >
                    <option value="gbt35721">GB/T 35721</option>
                    <option value="distributedLowPotential">分布式低电位</option>
                  </select>
                </div>
              </div>

              <div>
                <label className="block text-[10px] font-medium text-[#5E708B] dark:text-[#8CA5CA] mb-1">
                  入库线路名称（随所选数据库线路自动同步）
                </label>
                <input
                  type="text"
                  readOnly
                  value={selectedBranch ? selectedBranch.label : ""}
                  placeholder="请从上方线路库选择关联线路"
                  className={`w-full px-2.5 py-1 text-xs rounded-md border outline-none cursor-default ${
                    isDark
                      ? "border-[#1E3356] bg-[#0D1A30] text-[#CBD5E1]"
                      : "border-[#DCE6F5] bg-[#F3F7FD] text-[#334663]"
                  }`}
                />
              </div>
            </div>

            {/* B. 算法与波形通道 */}
            <div className="p-3 space-y-2.5">
              <div className="flex items-center justify-between">
                <span className="text-[11px] font-bold">算法与波形通道</span>
                <button
                  type="button"
                  disabled={locked || !fileA}
                  onClick={handleAutoDetectWavefront}
                  className="inline-flex items-center gap-1 text-[11px] font-semibold text-[#165DFF] dark:text-[#38BDF8] hover:underline disabled:opacity-40 cursor-pointer"
                >
                  <Sparkles className="w-3 h-3" />
                  <span>自动寻波头</span>
                </button>
              </div>

              <div className="grid grid-cols-2 gap-2">
                <div>
                  <label className="block text-[10px] font-medium text-[#5E708B] dark:text-[#8CA5CA] mb-1">
                    算法版本
                  </label>
                  <select
                    aria-label="算法版本"
                    disabled={locked}
                    value={algorithm}
                    onChange={(ev) => setAlgorithm(ev.target.value as "legacy" | "enhanced")}
                    className={`w-full px-2 py-1 text-[11px] rounded-md border outline-none ${
                      isDark
                        ? "border-[#243B61] bg-[#11203A] text-white"
                        : "border-[#C9D8EE] bg-[#F8FAFE] text-[#0B192E]"
                    }`}
                  >
                    <option value="legacy">现有波峰法</option>
                    <option value="enhanced">ALG-PRJ-0722</option>
                  </select>
                </div>

                <div>
                  <label className="block text-[10px] font-medium text-[#5E708B] dark:text-[#8CA5CA] mb-1">
                    显示通道
                  </label>
                  {backendStages.length > 0 ? (
                    <select
                      aria-label="选择波形处理阶段"
                      value={seriesIndex}
                      onChange={(ev) => setSeriesIndex(Number(ev.target.value))}
                      className={`w-full px-2 py-1 text-[11px] rounded-md border outline-none ${
                        isDark
                          ? "border-[#243B61] bg-[#11203A] text-white"
                          : "border-[#C9D8EE] bg-[#F8FAFE] text-[#0B192E]"
                      }`}
                    >
                      {backendStages.map((s, idx) => (
                        <option key={idx} value={idx}>
                          {s.name.replace(/^A端|·A端$/g, "") || "原始通道"}
                        </option>
                      ))}
                    </select>
                  ) : (
                    <select
                      aria-label="显示通道"
                      value={localChannel}
                      onChange={(ev) => setLocalChannel(ev.target.value as LocalPreviewChannel)}
                      className={`w-full px-2 py-1 text-[11px] rounded-md border outline-none ${
                        isDark
                          ? "border-[#243B61] bg-[#11203A] text-white"
                          : "border-[#C9D8EE] bg-[#F8FAFE] text-[#0B192E]"
                      }`}
                    >
                      <option value="raw_current">原始电流</option>
                      <option value="wavelet_d1">小波细节 d1</option>
                    </select>
                  )}
                </div>
              </div>

              <details className="text-[10px] text-slate-500">
                <summary className="cursor-pointer flex items-center gap-1 font-medium select-none">
                  <ChevronDown className="w-3 h-3" /> 高级寻峰参数（时间窗 / 阈值 / 采样间隔）
                </summary>
                <div className="mt-2 grid grid-cols-3 gap-1.5">
                  <div>
                    <span className="block mb-0.5">时间窗(μs)</span>
                    <input
                      type="number"
                      disabled={locked || algorithm === "enhanced"}
                      value={settings.window}
                      onChange={(ev) => setSettings((p) => ({ ...p, window: ev.target.value }))}
                      className="w-full px-1.5 py-0.5 rounded border border-slate-300 dark:border-slate-700 bg-transparent font-mono"
                    />
                  </div>
                  <div>
                    <span className="block mb-0.5">阈值(σ)</span>
                    <input
                      type="number"
                      disabled={locked || algorithm === "enhanced"}
                      value={settings.threshold}
                      onChange={(ev) => setSettings((p) => ({ ...p, threshold: ev.target.value }))}
                      className="w-full px-1.5 py-0.5 rounded border border-slate-300 dark:border-slate-700 bg-transparent font-mono"
                    />
                  </div>
                  <div>
                    <span className="block mb-0.5">间隔(ms)</span>
                    <input
                      type="number"
                      step="any"
                      placeholder="自动"
                      disabled={locked}
                      value={settings.interval}
                      onChange={(ev) => setSettings((p) => ({ ...p, interval: ev.target.value }))}
                      className="w-full px-1.5 py-0.5 rounded border border-slate-300 dark:border-slate-700 bg-transparent font-mono"
                    />
                  </div>
                </div>
              </details>

              <div className="pt-1 flex flex-col gap-1.5">
                <button
                  type="button"
                  disabled={locked || !filesReady || Boolean(invalidMsg)}
                  onClick={handleExecuteCalculate}
                  className={`w-full inline-flex items-center justify-center gap-1.5 px-3 py-2 rounded-lg text-white text-xs font-bold shadow-xs transition-all cursor-pointer disabled:opacity-45 ${
                    filesReady && (isCalcStale || !committedSnapshot)
                      ? "bg-gradient-to-r from-[#EA580C] to-[#DC2626] hover:from-[#C2410C] hover:to-[#B91C1C]"
                      : "bg-gradient-to-r from-[#165DFF] to-[#0891B2] hover:from-[#0E47D1] hover:to-[#0E7490]"
                  }`}
                >
                  <Play className="w-3.5 h-3.5 fill-current" />
                  <span>
                    {busy
                      ? "正在执行算法解算…"
                      : !committedSnapshot
                        ? `开始${mode === "double" ? "双端" : "单端"}测距计算`
                        : isCalcStale
                          ? "确认参数并重新计算"
                          : `重新执行${mode === "double" ? "双端" : "单端"}计算`}
                  </span>
                </button>
                {result && (caliper1 !== algoMarkerM || caliper2 !== algoMarkerN) && (
                  <button
                    type="button"
                    disabled={locked}
                    onClick={() => void runBackendAnalyze()}
                    className="w-full py-1 rounded border border-[#C9D8EE] dark:border-[#243B61] text-[11px] font-semibold text-[#165DFF] dark:text-[#38BDF8] hover:bg-blue-500/10 cursor-pointer"
                  >
                    重置卡尺并重跑自动寻波头
                  </button>
                )}
              </div>
            </div>

            {/* C. 计算明细与透明可溯源公式代入过程 */}
            <div className="p-3 space-y-1.5 text-[11px]">
              <div className="flex items-center justify-between mb-1">
                <span className="text-[11px] font-bold">计算过程与明细</span>
                {isCalcStale && committedSnapshot && (
                  <span className="text-[10px] font-semibold text-amber-500">草稿预览中</span>
                )}
              </div>
              <div className="flex items-center justify-between">
                <span className="text-[#5E708B] dark:text-[#8CA5CA]">采样频率</span>
                <span className="font-mono font-semibold">
                  {activeTraces.hasWaveform
                    ? `${calc.safeSr.toFixed(2)} MHz (${(1 / calc.safeSr).toFixed(2)} μs/点)`
                    : "--"}
                </span>
              </div>
              <div className="flex items-center justify-between">
                <span className="text-[#5E708B] dark:text-[#8CA5CA]">当前卡尺 ΔN</span>
                <span className="font-mono font-semibold">
                  {activeTraces.hasWaveform
                    ? `${calc.deltaSamples >= 0 ? "+" : ""}${calc.deltaSamples} 点`
                    : "--"}
                </span>
              </div>
              <div className="flex items-center justify-between">
                <span className="text-[#5E708B] dark:text-[#8CA5CA]">当前时差 Δt</span>
                <span className="font-mono font-semibold text-[#165DFF] dark:text-[#38BDF8]">
                  {activeTraces.hasWaveform
                    ? `${calc.deltaUs >= 0 ? "+" : ""}${calc.deltaUs.toFixed(2)} μs`
                    : "--"}
                </span>
              </div>
              <div className="flex items-center justify-between">
                <span className="text-[#5E708B] dark:text-[#8CA5CA]">权威公式</span>
                <span className="font-mono text-[10px] text-[#475872] dark:text-[#9BB1D1]">
                  {mode === "double" ? "(L + v·(t_N - t_M)) / 2" : "v·|t2 - t1| / 2"}
                </span>
              </div>
              {committedSnapshot && (
                <div
                  className={`mt-1.5 p-2 rounded-lg border space-y-1 ${
                    isDark ? "bg-[#0E1E38] border-[#213A63]" : "bg-[#F2F7FF] border-[#CFE0FB]"
                  }`}
                >
                  <div className="text-[10px] font-semibold text-[#165DFF] dark:text-[#38BDF8]">
                    {committedSnapshot.methodSummary}
                  </div>
                  <div className="font-mono text-[10.5px] leading-snug break-all text-[#0B192E] dark:text-[#E6EEFC]">
                    d = {committedSnapshot.formulaStepText}
                  </div>
                </div>
              )}
              {mode === "single" && committedSnapshot?.remoteCandidateKm != null && (
                <div className="flex items-center justify-between">
                  <span className="text-[#5E708B] dark:text-[#8CA5CA]">对端反射候选</span>
                  <span className="font-mono text-[10px] text-amber-500 font-semibold">
                    {committedSnapshot.remoteCandidateKm.toFixed(3)} km
                  </span>
                </div>
              )}
              <div className="flex items-center justify-between">
                <span className="text-[#5E708B] dark:text-[#8CA5CA]">计算耗时</span>
                <span className="font-mono text-[#059669] dark:text-[#34D399] font-semibold">
                  {committedSnapshot ? `${committedSnapshot.elapsedMs.toFixed(0)} ms` : "--"}
                </span>
              </div>

              {activeTraces.hasWaveform && calc.outOfRange && (
                <div className="pt-1 flex items-start gap-1 text-[10px] font-medium text-rose-500">
                  <AlertTriangle className="w-3.5 h-3.5 shrink-0 mt-0.5" />
                  <span>
                    原始测距 {calc.rawDistMKm.toFixed(3)} km 超出 [0, {calc.safeLength} km]，禁止越界入库。请核对卡尺或线路全长。
                  </span>
                </div>
              )}
              {error && (
                <div role="alert" className="pt-1 text-[10px] font-semibold text-rose-500">
                  {error}
                </div>
              )}
              {branchError && (
                <div className="pt-1 text-[10px] text-amber-500">线路库读取提示：{branchError}</div>
              )}
              {result?.warnings.map((w, idx) => (
                <div key={idx} className="pt-0.5 text-[10px] text-amber-500">
                  · {w}
                </div>
              ))}
            </div>
          </div>

          <div
            className={`px-3 py-2 border-t text-[10px] truncate ${
              isDark
                ? "border-[#182B49] bg-[#091324] text-[#8CA5CA]"
                : "border-[#E7EFFA] bg-[#F8FAFE] text-[#5E708B]"
            }`}
          >
            {archive.message ||
              (result
                ? `真实录波计算完成 · ${result.ambiguous ? "存在歧义待复核" : "可放入数据库"}`
                : filesReady
                  ? "录波已就绪，请点击「开始计算」"
                  : "请导入录波文件并选择关联线路")}
          </div>
        </aside>

        {/* 右侧主舞台：初始空态直接导入区 / 双通道精密 Canvas 示波器 + 底部双卡尺步进坞 */}
        <section
          className={`flex-1 min-w-0 flex flex-col overflow-hidden ${
            isDark ? "bg-[#081224]" : "bg-white"
          }`}
        >
          {/* 示波器控制条 */}
          <div
            className={`h-10 shrink-0 px-3 border-b flex items-center justify-between gap-2 overflow-x-auto ${
              isDark ? "bg-[#0B172B] border-[#1D3050]" : "bg-[#F7FAFF] border-[#DCE6F5]"
            }`}
          >
            <div className="flex items-center gap-1.5 shrink-0">
              <div className={`inline-flex items-center p-0.5 rounded ${isDark ? "bg-[#13233E]" : "bg-[#E9F0FC]"}`}>
                <button
                  type="button"
                  disabled={!activeTraces.hasWaveform}
                  onClick={() => setActiveTool("c1")}
                  className={`px-2 py-0.5 rounded text-[11px] font-semibold transition-colors cursor-pointer disabled:opacity-45 whitespace-nowrap ${
                    activeTool === "c1"
                      ? "bg-[#165DFF] text-white"
                      : isDark
                        ? "text-[#9BB1D1] hover:text-white"
                        : "text-[#475872] hover:text-[#0B192E]"
                  }`}
                >
                  卡尺 1
                </button>
                <button
                  type="button"
                  disabled={!activeTraces.hasWaveform}
                  onClick={() => setActiveTool("c2")}
                  className={`px-2 py-0.5 rounded text-[11px] font-semibold transition-colors cursor-pointer disabled:opacity-45 whitespace-nowrap ${
                    activeTool === "c2"
                      ? "bg-[#EA580C] text-white"
                      : isDark
                        ? "text-[#9BB1D1] hover:text-white"
                        : "text-[#475872] hover:text-[#0B192E]"
                  }`}
                >
                  卡尺 2
                </button>
                <button
                  type="button"
                  disabled={!activeTraces.hasWaveform}
                  onClick={() => setActiveTool("pan")}
                  className={`inline-flex items-center gap-1 px-2 py-0.5 rounded text-[11px] font-semibold transition-colors cursor-pointer disabled:opacity-45 whitespace-nowrap ${
                    activeTool === "pan"
                      ? isDark
                        ? "bg-[#38BDF8] text-[#071120]"
                        : "bg-[#0B192E] text-white"
                      : isDark
                        ? "text-[#9BB1D1] hover:text-white"
                        : "text-[#475872] hover:text-[#0B192E]"
                  }`}
                >
                  <Hand className="w-3 h-3" />
                  <span>平移</span>
                </button>
              </div>

              <span className="h-4 w-px bg-[#D4E0F2] dark:bg-[#1E3357] mx-0.5" />

              <button
                type="button"
                disabled={!activeTraces.hasWaveform}
                onClick={() => zoomAround(0.65)}
                className={`inline-flex items-center gap-1 px-2 py-1 rounded border text-[11px] font-medium cursor-pointer disabled:opacity-40 whitespace-nowrap ${
                  isDark
                    ? "border-[#243B61] bg-[#11203A] text-[#CBD5E1] hover:border-[#38BDF8]"
                    : "border-[#D4E0F2] bg-white text-[#1D3252] hover:border-[#165DFF]"
                }`}
              >
                <ZoomIn className="w-3 h-3" />
                <span>放大</span>
              </button>
              <button
                type="button"
                disabled={!activeTraces.hasWaveform}
                onClick={() => zoomAround(1.55)}
                className={`inline-flex items-center gap-1 px-2 py-1 rounded border text-[11px] font-medium cursor-pointer disabled:opacity-40 whitespace-nowrap ${
                  isDark
                    ? "border-[#243B61] bg-[#11203A] text-[#CBD5E1] hover:border-[#38BDF8]"
                    : "border-[#D4E0F2] bg-white text-[#1D3252] hover:border-[#165DFF]"
                }`}
              >
                <ZoomOut className="w-3 h-3" />
                <span>缩小</span>
              </button>
              <button
                type="button"
                disabled={!activeTraces.hasWaveform}
                onClick={handleFocusWavefront}
                className={`inline-flex items-center gap-1 px-2 py-1 rounded border text-[11px] font-semibold cursor-pointer disabled:opacity-40 whitespace-nowrap ${
                  isDark
                    ? "border-[#244374] bg-[#102546] text-[#38BDF8]"
                    : "border-[#C6DAFA] bg-[#EFF6FF] text-[#165DFF]"
                }`}
              >
                <Crosshair className="w-3 h-3" />
                <span>聚焦波头</span>
              </button>
              <button
                type="button"
                disabled={!activeTraces.hasWaveform}
                onClick={handleFitView}
                className={`inline-flex items-center gap-1 px-2 py-1 rounded border text-[11px] font-medium cursor-pointer disabled:opacity-40 whitespace-nowrap ${
                  isDark
                    ? "border-[#243B61] bg-[#11203A] text-[#CBD5E1]"
                    : "border-[#D4E0F2] bg-white text-[#1D3252]"
                }`}
              >
                <Maximize2 className="w-3 h-3" />
                <span>适配视图</span>
              </button>
            </div>

            <div className="flex items-center gap-2 shrink-0">
              <span className="hidden lg:inline text-[11px] font-mono text-[#677B99] dark:text-[#8CA5CA]">
                {activeTraces.hasWaveform && hoverSample !== null
                  ? `指针 #${activeTraces.startIndex + hoverSample} · ${(
                      (activeTraces.startIndex + hoverSample) /
                      (calc.safeSr * 1000)
                    ).toFixed(4)} ms`
                  : "滚轮缩放 · 拖拽卡尺或平移 · 点击放置"}
              </span>

              <button
                type="button"
                disabled={!activeTraces.hasWaveform}
                onClick={() => setXAxisMode((v) => (v === "samples" ? "time" : "samples"))}
                className={`px-2 py-1 rounded border text-[11px] font-medium cursor-pointer disabled:opacity-40 whitespace-nowrap ${
                  isDark
                    ? "border-[#243B61] bg-[#11203A] text-[#CBD5E1]"
                    : "border-[#D4E0F2] bg-white text-[#1D3252]"
                }`}
              >
                {xAxisMode === "samples" ? "横轴:采样点" : "横轴:时间(ms)"}
              </button>

              <button
                type="button"
                disabled={!activeTraces.hasWaveform}
                onClick={() => setSmoothEnabled((v) => !v)}
                className={`inline-flex items-center gap-1 px-2 py-1 rounded text-[11px] font-medium cursor-pointer disabled:opacity-40 whitespace-nowrap ${
                  smoothEnabled
                    ? "bg-[#059669] text-white"
                    : isDark
                      ? "border border-[#243B61] bg-[#11203A] text-[#CBD5E1]"
                      : "border border-[#D4E0F2] bg-white text-[#1D3252]"
                }`}
              >
                <Waves className="w-3 h-3" />
                <span>{smoothEnabled ? "平滑开" : "平滑关"}</span>
              </button>
            </div>
          </div>

          {/* 交互式双轨 Canvas 或 初始空态直接导入引导区 */}
          <div ref={canvasWrapRef} className="flex-1 min-h-0 relative overflow-hidden">
            {activeTraces.hasWaveform ? (
              <canvas
                ref={canvasRef}
                onMouseDown={handleCanvasMouseDown}
                onMouseMove={handleCanvasMouseMove}
                onMouseUp={handleCanvasMouseUp}
                onMouseLeave={() => {
                  setHoverSample(null);
                  handleCanvasMouseUp();
                }}
                onWheel={handleCanvasWheel}
                className={`block w-full h-full ${
                  draggingTarget === "c1" || draggingTarget === "c2"
                    ? "cursor-ew-resize"
                    : draggingTarget === "pan"
                      ? "cursor-grabbing"
                      : activeTool === "pan"
                        ? "cursor-grab"
                        : "cursor-crosshair"
                }`}
              />
            ) : (
              <div className="w-full h-full flex flex-col items-center justify-center p-6">
                <div
                  className={`w-full max-w-2xl rounded-2xl border p-6 text-center space-y-5 ${
                    isDark
                      ? "bg-[#0B172C]/90 border-[#1E345A]"
                      : "bg-[#F8FBFF] border-[#D6E4F7] shadow-2xs"
                  }`}
                >
                  <div className="space-y-1.5">
                    <div className="inline-flex items-center justify-center w-11 h-11 rounded-xl bg-blue-500/12 text-[#165DFF] dark:text-[#38BDF8] mb-1">
                      <Upload className="w-5 h-5" />
                    </div>
                    <h3 className="text-sm font-bold text-[#0B192E] dark:text-[#E6EEFC]">
                      {busy
                        ? "正在解析录波文件并执行行波测距…"
                        : fileA || fileB
                          ? "已导入 COMTRADE 录波文件，请补齐文件后点击「开始计算」"
                          : "导入本地行波录波文件开始测距"}
                    </h3>
                    <p className="text-xs text-[#5E708B] dark:text-[#8CA5CA]">
                      1. 在左侧选择数据库线路（自动加载全长与 M/N 端场站） · 2. 导入录波文件 · 3. 点击「开始计算」
                    </p>
                  </div>

                  <div className={`grid gap-3 ${mode === "double" ? "grid-cols-1 sm:grid-cols-2" : "grid-cols-1 max-w-sm mx-auto"}`}>
                    <button
                      type="button"
                      disabled={locked}
                      onClick={() => inputARef.current?.click()}
                      className={`group flex flex-col items-center justify-center gap-2 p-4 rounded-xl border-2 border-dashed transition-all cursor-pointer ${
                        fileA
                          ? isDark
                            ? "border-[#38BDF8] bg-[#10294E]"
                            : "border-[#165DFF] bg-[#EFF6FF]"
                          : isDark
                            ? "border-[#27436E] hover:border-[#38BDF8] bg-[#0E1E38]/70"
                            : "border-[#C5D8F5] hover:border-[#165DFF] bg-white"
                      }`}
                    >
                      <span className="px-2 py-0.5 rounded bg-[#165DFF] text-white text-[11px] font-bold">
                        M 端录波 {binding.m ? `· ${binding.m}` : ""}
                      </span>
                      <span className="text-xs font-semibold text-[#0B192E] dark:text-[#E6EEFC] truncate max-w-full">
                        {fileA ? fileA.name : `点击选择 M 端 ${format === "all" ? ".all / .vall" : ".cfg + .dat"}`}
                      </span>
                      <span className="text-[11px] text-[#677B99] dark:text-[#8CA5CA]">
                        {fileA ? "已就绪（点击可更换）" : "支持本地离线录波直接导入"}
                      </span>
                    </button>

                    {mode === "double" && (
                      <button
                        type="button"
                        disabled={locked}
                        onClick={() => inputBRef.current?.click()}
                        className={`group flex flex-col items-center justify-center gap-2 p-4 rounded-xl border-2 border-dashed transition-all cursor-pointer ${
                          fileB
                            ? isDark
                              ? "border-[#2DD4BF] bg-[#0D2E3A]"
                              : "border-[#0891B2] bg-[#ECFEFF]"
                            : isDark
                              ? "border-[#1F4A5C] hover:border-[#2DD4BF] bg-[#0C212D]/70"
                              : "border-[#B8E3EA] hover:border-[#0891B2] bg-white"
                        }`}
                      >
                        <span className="px-2 py-0.5 rounded bg-[#0891B2] text-white text-[11px] font-bold">
                          N 端录波 {binding.n ? `· ${binding.n}` : ""}
                        </span>
                        <span className="text-xs font-semibold text-[#0B192E] dark:text-[#E6EEFC] truncate max-w-full">
                          {fileB ? fileB.name : `点击选择 N 端 ${format === "all" ? ".all / .vall" : ".cfg + .dat"}`}
                        </span>
                        <span className="text-[11px] text-[#677B99] dark:text-[#8CA5CA]">
                          {fileB ? "已就绪（点击可更换）" : "选择同一次故障对端录波"}
                        </span>
                      </button>
                    )}
                  </div>
                </div>
              </div>
            )}
          </div>

          {/* 底部双卡尺精密微调坞 */}
          <div
            className={`shrink-0 border-t px-4 py-2 grid grid-cols-1 md:grid-cols-12 gap-3 items-center ${
              isDark ? "bg-[#0B172B] border-[#1D3050]" : "bg-[#F7FAFF] border-[#D4E0F2]"
            }`}
          >
            {/* 卡尺 1 (M端/首达波) */}
            <div className="md:col-span-5 flex items-center justify-between gap-2 md:pr-3 md:border-r border-[#DCE6F5] dark:border-[#1E3357]">
              <div className="flex items-center gap-2">
                <button
                  type="button"
                  disabled={!activeTraces.hasWaveform}
                  onClick={() => setActiveTool("c1")}
                  className={`font-mono text-[11px] font-bold px-1.5 py-0.5 rounded cursor-pointer disabled:opacity-45 ${
                    activeTool === "c1"
                      ? "bg-[#165DFF] text-white"
                      : "text-[#165DFF] dark:text-[#38BDF8] bg-[#E8F1FF] dark:bg-[#13294B]"
                  }`}
                >
                  卡尺 1
                </button>
                <div
                  className={`inline-flex items-center rounded border overflow-hidden ${
                    isDark ? "border-[#243B61] bg-[#11203A]" : "border-[#C9D8EE] bg-white"
                  }`}
                >
                  <button
                    type="button"
                    disabled={!activeTraces.hasWaveform}
                    onClick={() => stepCaliper("c1", -10)}
                    className="px-1.5 py-1 text-[10px] font-mono hover:bg-blue-500/10 disabled:opacity-40 cursor-pointer"
                  >
                    -10
                  </button>
                  <button
                    type="button"
                    disabled={!activeTraces.hasWaveform}
                    onClick={() => stepCaliper("c1", -1)}
                    className="px-1 py-1 border-l border-[#E2EAF5] dark:border-[#1F3458] hover:bg-blue-500/10 disabled:opacity-40 cursor-pointer"
                  >
                    <Minus className="w-3 h-3" />
                  </button>
                  <input
                    type="number"
                    aria-label="卡尺 1 采样点"
                    disabled={!activeTraces.hasWaveform}
                    min={activeTraces.startIndex}
                    max={activeTraces.startIndex + totalSamples - 1}
                    value={activeTraces.hasWaveform ? calc.c1AbsIdx : 0}
                    onChange={(ev) => {
                      const raw = (Number(ev.target.value) || 0) - activeTraces.startIndex;
                      setCaliper1(Math.max(0, Math.min(totalSamples - 1, raw)));
                    }}
                    className="w-[70px] py-0.5 text-center text-xs font-mono font-bold bg-transparent border-x border-[#E2EAF5] dark:border-[#1F3458] outline-none disabled:opacity-40"
                  />
                  <button
                    type="button"
                    disabled={!activeTraces.hasWaveform}
                    onClick={() => stepCaliper("c1", 1)}
                    className="px-1 py-1 border-r border-[#E2EAF5] dark:border-[#1F3458] hover:bg-blue-500/10 disabled:opacity-40 cursor-pointer"
                  >
                    <Plus className="w-3 h-3" />
                  </button>
                  <button
                    type="button"
                    disabled={!activeTraces.hasWaveform}
                    onClick={() => stepCaliper("c1", 10)}
                    className="px-1.5 py-1 text-[10px] font-mono hover:bg-blue-500/10 disabled:opacity-40 cursor-pointer"
                  >
                    +10
                  </button>
                </div>
              </div>

              <div className="text-right font-mono text-[10px] leading-tight">
                <div className="font-semibold">
                  {activeTraces.hasWaveform ? `${calc.c1Ms.toFixed(6)} ms` : "-- ms"}
                </div>
                <div className="text-[#5E708B] dark:text-[#8CA5CA]">
                  M{" "}
                  <span className="text-[#165DFF] dark:text-[#38BDF8] font-semibold">
                    {activeTraces.hasWaveform ? calc.valM1.toFixed(1) : "--"}
                  </span>
                  {mode === "double" && (
                    <>
                      {" · "}N{" "}
                      <span className="text-[#0891B2] dark:text-[#2DD4BF] font-semibold">
                        {activeTraces.hasSecondTrack ? calc.valN1.toFixed(1) : "--"}
                      </span>
                    </>
                  )}
                </div>
              </div>
            </div>

            {/* 卡尺 2 (N端/反射波) */}
            <div className="md:col-span-5 flex items-center justify-between gap-2 md:pr-3 md:border-r border-[#DCE6F5] dark:border-[#1E3357]">
              <div className="flex items-center gap-2">
                <button
                  type="button"
                  disabled={!activeTraces.hasWaveform}
                  onClick={() => setActiveTool("c2")}
                  className={`font-mono text-[11px] font-bold px-1.5 py-0.5 rounded cursor-pointer disabled:opacity-45 ${
                    activeTool === "c2"
                      ? "bg-[#EA580C] text-white"
                      : "text-[#C2410C] dark:text-[#FB923C] bg-[#FFF2E8] dark:bg-[#382112]"
                  }`}
                >
                  卡尺 2
                </button>
                <div
                  className={`inline-flex items-center rounded border overflow-hidden ${
                    isDark ? "border-[#243B61] bg-[#11203A]" : "border-[#C9D8EE] bg-white"
                  }`}
                >
                  <button
                    type="button"
                    disabled={!activeTraces.hasWaveform}
                    onClick={() => stepCaliper("c2", -10)}
                    className="px-1.5 py-1 text-[10px] font-mono hover:bg-orange-500/10 disabled:opacity-40 cursor-pointer"
                  >
                    -10
                  </button>
                  <button
                    type="button"
                    disabled={!activeTraces.hasWaveform}
                    onClick={() => stepCaliper("c2", -1)}
                    className="px-1 py-1 border-l border-[#E2EAF5] dark:border-[#1F3458] hover:bg-orange-500/10 disabled:opacity-40 cursor-pointer"
                  >
                    <Minus className="w-3 h-3" />
                  </button>
                  <input
                    type="number"
                    aria-label="卡尺 2 采样点"
                    disabled={!activeTraces.hasWaveform}
                    min={activeTraces.startIndex}
                    max={activeTraces.startIndex + totalSamples - 1}
                    value={activeTraces.hasWaveform ? calc.c2AbsIdx : 0}
                    onChange={(ev) => {
                      const raw = (Number(ev.target.value) || 0) - activeTraces.startIndex;
                      setCaliper2(Math.max(0, Math.min(totalSamples - 1, raw)));
                    }}
                    className="w-[70px] py-0.5 text-center text-xs font-mono font-bold bg-transparent border-x border-[#E2EAF5] dark:border-[#1F3458] outline-none disabled:opacity-40"
                  />
                  <button
                    type="button"
                    disabled={!activeTraces.hasWaveform}
                    onClick={() => stepCaliper("c2", 1)}
                    className="px-1 py-1 border-r border-[#E2EAF5] dark:border-[#1F3458] hover:bg-orange-500/10 disabled:opacity-40 cursor-pointer"
                  >
                    <Plus className="w-3 h-3" />
                  </button>
                  <button
                    type="button"
                    disabled={!activeTraces.hasWaveform}
                    onClick={() => stepCaliper("c2", 10)}
                    className="px-1.5 py-1 text-[10px] font-mono hover:bg-orange-500/10 disabled:opacity-40 cursor-pointer"
                  >
                    +10
                  </button>
                </div>
              </div>

              <div className="text-right font-mono text-[10px] leading-tight">
                <div className="font-semibold">
                  {activeTraces.hasWaveform ? `${calc.c2Ms.toFixed(6)} ms` : "-- ms"}
                </div>
                <div className="text-[#5E708B] dark:text-[#8CA5CA]">
                  M{" "}
                  <span className="text-[#165DFF] dark:text-[#38BDF8] font-semibold">
                    {activeTraces.hasWaveform ? calc.valM2.toFixed(1) : "--"}
                  </span>
                  {mode === "double" && (
                    <>
                      {" · "}N{" "}
                      <span className="text-[#0891B2] dark:text-[#2DD4BF] font-semibold">
                        {activeTraces.hasSecondTrack ? calc.valN2.toFixed(1) : "--"}
                      </span>
                    </>
                  )}
                </div>
              </div>
            </div>

            {/* 实时差值汇总 */}
            <div className="md:col-span-2 flex items-center justify-between md:flex-col md:items-end font-mono leading-tight">
              <div className="text-[11px] font-bold">
                {activeTraces.hasWaveform
                  ? `Δt ${calc.deltaUs >= 0 ? "+" : ""}${calc.deltaUs.toFixed(2)} μs`
                  : "Δt -- μs"}
              </div>
              <div className="text-[10px] text-[#5E708B] dark:text-[#8CA5CA]">
                {activeTraces.hasWaveform
                  ? `ΔN ${calc.deltaSamples >= 0 ? "+" : ""}${calc.deltaSamples}点 · ${calc.shiftKm >= 0 ? "+" : ""}${calc.shiftKm.toFixed(2)}km`
                  : "等待导入录波"}
              </div>
            </div>
          </div>
        </section>
      </div>
    </div>
  );
}
