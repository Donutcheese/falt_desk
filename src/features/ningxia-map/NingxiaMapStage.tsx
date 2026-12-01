import { useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";
import { subscribeDatabase, viewDatabaseId } from "../../runtime/databaseContext.ts";
import { useAppSession } from "../../state/index.ts";
import { readTopologyDocument, type TopoBody } from "../topology/topologyDocument.ts";
import { MAP_THEME } from "./terrain/theme.ts";
import { MapDetailCard, type MapSelection } from "./components/MapDetailCard.tsx";
import type { MapFaultRecord } from "./network/faultHighlight.ts";
import { LOW_PERF } from "./perf.ts";
import { useCityWeather } from "../weather/useNingxiaWeather.ts";
import { useCurrentRegion } from "../shared/useCurrentRegion.ts";
import { provinceCity, DEFAULT_CITY_ID, ningxiaCityOf } from "../../api/weather.ts";
import type { ViewId } from "../../app/nav.ts";
import {
  NingxiaTerrainScene,
  type NingxiaSceneHandle,
  type OverviewCameraPreset,
  type TerrainRenderMode,
} from "./studio/NingxiaTerrainScene.tsx";
import {
  buildDynamicStudioTopology,
  mapRealWeatherToStudioMode,
  resolveStudioFaultOverlay,
  type BranchTopologyRow,
  type StudioActiveFaultPin,
  type StudioSubstationNode,
  type WeatherMode,
} from "./studio/ningxiaStudioTopology.ts";
import type { MapProbe } from "./mapProbeTypes.ts";
import "./ningxia-map.css";

export type { MapProbe } from "./mapProbeTypes.ts";

const WEATHER_MODE_LABEL: Record<WeatherMode, string> = {
  sunny: "晴空晨曦",
  cloudy: "多云流云",
  rain_storm: "雷雨湿润",
  sandstorm: "风沙扬尘",
  snow: "降雪覆霜",
  fog: "山谷晨雾",
};

function detectDarkTheme(): boolean {
  if (typeof document === "undefined") return false;
  return (
    document.body.classList.contains("dark") ||
    document.documentElement.classList.contains("dark") ||
    document.documentElement.dataset.theme === "dark"
  );
}

const EMPTY_PROBE: MapProbe = {
  phase: "loading",
  userPaused: false,
  tourRunning: false,
  pixelRatio: 1,
  width: 0,
  height: 0,
  triangles: 0,
  calls: 0,
  geometries: 0,
  textures: 0,
  frameMs: 0,
  gpu: "",
  shell: "absent",
  samples: 0,
  rendererCreations: 0,
  box: null,
  camera: null,
  frameP50: 0,
  frameP95: 0,
  frameMax: 0,
  elapsed: 0,
  animating: false,
  pan: 0,
  yaw: 0,
  pitchOffset: 0,
  administrativeCoverage: null,
  rootMatrix: null,
  labelAnchors: [],
  networkPicks: [],
  corridorKinds: { overhead: 15, cable: 3 },
};

export function NingxiaMapStage({
  overlayOpen = false,
  navigate,
  onDetailChange,
  onSelectFault,
  latestFault,
  faultRecords,
}: {
  overlayOpen?: boolean;
  navigate: (view: ViewId) => void;
  onDetailChange?: (open: boolean) => void;
  onSelectFault?: (id: string) => void;
  latestFault?: MapFaultRecord;
  faultRecords?: readonly MapFaultRecord[];
}) {
  const sceneRef = useRef<NingxiaSceneHandle | null>(null);
  const { token, fetchJson } = useAppSession();
  const region = useCurrentRegion();
  const databaseId = useSyncExternalStore(subscribeDatabase, viewDatabaseId, viewDatabaseId);
  const showNingxiaFault =
    region.province?.code === "ningxia" &&
    (!databaseId || region.region?.database_id === databaseId);

  const [dbTopoDoc, setDbTopoDoc] = useState<TopoBody | null>(null);
  const [dbBranches, setDbBranches] = useState<BranchTopologyRow[]>([]);

  // 实时读取当前数据库的线路拓扑（/api/v2/topology）与支路台账（/api/v2/parameters/branches）
  useEffect(() => {
    if (!token) {
      setDbTopoDoc(null);
      setDbBranches([]);
      return;
    }
    const controller = new AbortController();
    void fetchJson<unknown>("/api/v2/topology", token, { signal: controller.signal }).then((res) => {
      if (controller.signal.aborted) return;
      setDbTopoDoc(res.ok ? readTopologyDocument(res.data) : null);
    });
    void fetchJson<{ records?: BranchTopologyRow[] }>("/api/v2/parameters/branches?limit=200", token, {
      signal: controller.signal,
    }).then((res) => {
      if (controller.signal.aborted) return;
      if (!res.ok) {
        setDbBranches([]);
        return;
      }
      const raw = res.data as unknown;
      const list = Array.isArray(raw)
        ? (raw as BranchTopologyRow[])
        : Array.isArray((raw as { records?: unknown })?.records)
          ? (raw as { records: BranchTopologyRow[] }).records
          : [];
      setDbBranches(list);
    });
    return () => controller.abort();
  }, [token, databaseId, fetchJson]);

  const dynamicTopology = useMemo(
    () => buildDynamicStudioTopology(dbTopoDoc, dbBranches),
    [dbTopoDoc, dbBranches],
  );

  const weatherPlace = useMemo(
    () => (region.province ? provinceCity(region.province) : ningxiaCityOf(DEFAULT_CITY_ID)),
    [region.province],
  );
  const weather = useCityWeather(weatherPlace);

  // 直接由天气卡片获取的真实天气与风速自动驱动 Studio 3D 天气系统（无人工切换按钮）
  const studioWeatherMode = useMemo(
    () => mapRealWeatherToStudioMode(weather.kind, weather.snapshot?.windSpeedKph),
    [weather.kind, weather.snapshot?.windSpeedKph],
  );

  const [theme, setTheme] = useState<"light" | "dark">(() => (detectDarkTheme() ? "dark" : "light"));
  const [phase, setPhase] = useState<"loading" | "ready" | "error">("loading");
  const [message, setMessage] = useState("正在构建宁夏三维地形沙盘");
  const [reduced, setReduced] = useState(
    () => window.matchMedia("(prefers-reduced-motion: reduce)").matches || LOW_PERF,
  );
  const [renderMode, setRenderMode] = useState<TerrainRenderMode>("daylight");
  const [showContours, setShowContours] = useState(true);
  const [activePreset, setActivePreset] = useState<OverviewCameraPreset>("overview");
  const [selection, setSelection] = useState<MapSelection | null>(null);
  const [selectedStudioStationId, setSelectedStudioStationId] = useState<string | null>(null);
  const [demoFaultOverride, setDemoFaultOverride] = useState<{
    faultedCorridorIds: Set<string>;
    primaryFault: StudioActiveFaultPin | null;
  } | null>(null);

  // 监听全局深浅色切换
  useEffect(() => {
    const syncTheme = () => setTheme(detectDarkTheme() ? "dark" : "light");
    syncTheme();
    const observer = new MutationObserver(syncTheme);
    observer.observe(document.body, { attributes: true, attributeFilter: ["class", "data-theme"] });
    observer.observe(document.documentElement, {
      attributes: true,
      attributeFilter: ["class", "data-theme"],
    });
    return () => observer.disconnect();
  }, []);

  // 监听系统减少动态效果偏好
  useEffect(() => {
    const media = window.matchMedia("(prefers-reduced-motion: reduce)");
    const onChange = () => setReduced(media.matches || LOW_PERF);
    media.addEventListener("change", onChange);
    return () => media.removeEventListener("change", onChange);
  }, []);

  // 通知父级 HomePage 切换右侧概览卡片显隐（打开场站详情时隐藏右侧概览卡防重叠）
  useEffect(() => {
    onDetailChange?.(selection !== null);
  }, [selection, onDetailChange]);

  // 解析真实数据库未读故障走廊与落点
  const realFaultOverlay = useMemo(() => {
    const records = faultRecords ?? (latestFault ? [latestFault] : []);
    return resolveStudioFaultOverlay(records, showNingxiaFault, dynamicTopology.corridors);
  }, [faultRecords, latestFault, showNingxiaFault, dynamicTopology.corridors]);

  const effectiveFaultOverlay = demoFaultOverride ?? realFaultOverlay;

  const handleSelectStation = useCallback((station: StudioSubstationNode | null) => {
    if (!station) {
      setSelectedStudioStationId(null);
      setSelection(null);
      return;
    }
    setSelectedStudioStationId(station.id);
    setSelection({ kind: "station", id: station.rtu });
  }, []);

  const handleCloseDetail = useCallback(() => {
    setSelectedStudioStationId(null);
    setSelection(null);
    setActivePreset("overview");
    sceneRef.current?.flyToPreset("overview");
  }, []);

  const handlePreset = useCallback((preset: OverviewCameraPreset) => {
    setActivePreset(preset);
    if (preset === "overview") {
      setSelectedStudioStationId(null);
      setSelection(null);
      setDemoFaultOverride(null);
    }
    sceneRef.current?.flyToPreset(preset);
  }, []);

  const handleOpenFaultRecord = useCallback(
    (faultId: string) => {
      if (onSelectFault) {
        onSelectFault(faultId);
      } else {
        navigate("fault");
      }
    },
    [navigate, onSelectFault],
  );

  const handlePhaseChange = useCallback((nextPhase: "loading" | "ready" | "error", text: string) => {
    setPhase(nextPhase);
    setMessage(text);
  }, []);

  // 挂载全局诊断与视觉验收钩子
  useEffect(() => {
    const host = window as Window & {
      __ningxiaMapProbe?: () => MapProbe;
      __ningxiaMapSeek?: (seconds: number) => void;
      __ningxiaMapZoom?: (factor: number) => void;
      __ningxiaMapDemoFault?: (
        lineId?: string,
        ratio?: number,
      ) => { x: number; y: number; z: number } | null;
    };
    const prevProbe = host.__ningxiaMapProbe;
    const prevSeek = host.__ningxiaMapSeek;

    const probe = (): MapProbe => sceneRef.current?.getProbe() ?? EMPTY_PROBE;
    host.__ningxiaMapProbe = probe;
    host.__ningxiaMapSeek = () => {
      sceneRef.current?.triggerFaultPulse();
    };
    host.__ningxiaMapZoom = (factor: number) => {
      sceneRef.current?.zoomBy(factor);
    };
    host.__ningxiaMapDemoFault = (lineId?: string, ratio = 0.42) => {
      const wanted = lineId?.trim() ?? "";
      const corridor =
        dynamicTopology.corridors.find(
          (c) =>
            Boolean(wanted) && (c.id === wanted || c.memberLineIds.includes(wanted)),
        ) ?? dynamicTopology.corridors[0];
      if (!corridor) return null;
      const fromSt = dynamicTopology.stations.find((s) => s.id === corridor.fromId);
      const toSt = dynamicTopology.stations.find((s) => s.id === corridor.toId);
      if (!fromSt || !toSt) return null;
      const clampedRatio = Math.max(0.08, Math.min(0.92, ratio));
      const distAKm = corridor.lengthKm * clampedRatio;
      const pin: StudioActiveFaultPin = {
        recordId: "DEMO-FAULT",
        corridorId: corridor.id,
        lineId: wanted || (corridor.memberLineIds[0] ?? corridor.id),
        lineName: corridor.name,
        distanceAKm: distAKm,
        totalLengthKm: corridor.lengthKm,
        ratio: clampedRatio,
        nearestTower: `#${Math.max(1, Math.round(distAKm / 0.45))} 号杆塔`,
      };
      setDemoFaultOverride({
        faultedCorridorIds: new Set([corridor.id]),
        primaryFault: pin,
      });
      sceneRef.current?.flyToFault(pin);
      return {
        x: fromSt.x + (toSt.x - fromSt.x) * clampedRatio,
        y: 1.2,
        z: fromSt.z + (toSt.z - fromSt.z) * clampedRatio,
      };
    };

    return () => {
      if (host.__ningxiaMapProbe === probe) host.__ningxiaMapProbe = prevProbe;
      host.__ningxiaMapSeek = prevSeek;
      host.__ningxiaMapZoom = undefined;
      host.__ningxiaMapDemoFault = undefined;
    };
  }, [dynamicTopology.corridors, dynamicTopology.stations]);

  return (
    <div className="nx-stage">
      <div className="nx-sky" />

      <div
        className="nx-studio-viewport"
        style={{
          position: "absolute",
          left: 0,
          right: 0,
          top: 0,
          bottom: "var(--nx-bottom-bar)",
          overflow: "hidden",
          borderRadius: "14px",
        }}
      >
        <NingxiaTerrainScene
          ref={sceneRef}
          renderMode={renderMode}
          weather={studioWeatherMode}
          theme={theme}
          showContours={showContours}
          showPowerFlow={!reduced}
          showFaultWave={Boolean(effectiveFaultOverlay.primaryFault)}
          lowPerfMode={reduced}
          overlayPaused={overlayOpen}
          primaryFault={effectiveFaultOverlay.primaryFault}
          faultedCorridorIds={effectiveFaultOverlay.faultedCorridorIds}
          stations={dynamicTopology.stations}
          corridors={dynamicTopology.corridors}
          selectedStationId={selectedStudioStationId}
          onSelectStation={handleSelectStation}
          onOpenFaultRecord={handleOpenFaultRecord}
          onPhaseChange={handlePhaseChange}
        />
      </div>

      {phase === "ready" ? (
        <div className="nx-map-scale" role="group" aria-label="沙盘缩放">
          <button type="button" onClick={() => sceneRef.current?.zoomBy(1 / 1.25)}>
            放大
          </button>
          <button type="button" onClick={() => sceneRef.current?.zoomBy(1.25)}>
            缩小
          </button>
        </div>
      ) : (
        <div className="nx-status nx-card" role="status">
          <strong>{phase === "error" ? "地形没有显示出来" : "正在准备沙盘"}</strong>
          <p>{message}</p>
        </div>
      )}

      {selection ? (
        <MapDetailCard
          selection={selection}
          navigate={navigate}
          onClose={handleCloseDetail}
        />
      ) : null}

      <div className="nx-controls">
        <span className="nx-admin-note" title={dynamicTopology.sourceLabel}>
          {dynamicTopology.sourceLabel}
        </span>
        <span className="nx-legend" aria-label="线路展示图例">
          <span
            className="nx-legend-item nx-legend-overhead"
            style={{ ["--swatch" as string]: "#EAB308" }}
          >
            架空单线
          </span>
          <span
            className="nx-legend-item nx-legend-cable"
            style={{ ["--swatch" as string]: "#06B6D4" }}
          >
            地缆单线
          </span>
          <span
            className="nx-legend-item nx-legend-fault"
            style={{ ["--swatch" as string]: MAP_THEME.fault }}
          >
            故障标红
          </span>
          <span className="nx-legend-note" title="根据右侧天气卡片实时气象自动驱动三维大气与地表材质">
            实况气象：{weatherPlace.name} · {WEATHER_MODE_LABEL[studioWeatherMode]}
          </span>
        </span>

        <button
          type="button"
          style={{ marginLeft: "auto" }}
          aria-pressed={activePreset === "overview" && selection === null}
          onClick={() => handlePreset("overview")}
        >
          回到全景
        </button>
        <button
          type="button"
          style={{ marginLeft: 0 }}
          aria-pressed={activePreset === "ningdong"}
          onClick={() => handlePreset("ningdong")}
        >
          宁东基地
        </button>
        <button
          type="button"
          style={{ marginLeft: 0 }}
          aria-pressed={activePreset === "plant_closeup"}
          onClick={() => handlePreset("plant_closeup")}
        >
          电厂特写
        </button>
        <button
          type="button"
          style={{ marginLeft: 0 }}
          aria-pressed={activePreset === "guyuan"}
          onClick={() => handlePreset("guyuan")}
        >
          六盘山区
        </button>
        <button
          type="button"
          style={{ marginLeft: 0 }}
          aria-pressed={renderMode === "blueprint"}
          onClick={() => setRenderMode((m) => (m === "daylight" ? "blueprint" : "daylight"))}
        >
          {renderMode === "blueprint" ? "实景地貌" : "工程蓝图"}
        </button>
        <button
          type="button"
          style={{ marginLeft: 0 }}
          aria-pressed={showContours}
          onClick={() => setShowContours((v) => !v)}
        >
          {showContours ? "等高线:开" : "等高线:关"}
        </button>
        {reduced ? <span className="nx-admin-note nx-controls-reduced">省电档</span> : null}
      </div>
    </div>
  );
}
