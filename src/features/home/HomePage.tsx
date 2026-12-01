import { useEffect, useMemo, useState } from "react";
import { useViewedFaults } from "../fault/viewedFaults";
import { aggregateChecks, type OperationalCheck } from "../../state/operational";
import type { ViewId } from "../../app/nav";
import type { OverviewData } from "./useOverview";
import { DeviceRealtimePanel } from "./DeviceRealtimePanel";
import { HaPanel } from "./HaPanel";
import { HomeClassicPanels } from "./HomeClassicPanels.tsx";
export { StatusDot } from "./StatusDot.tsx";
import { NingxiaMapStage } from "../ningxia-map/NingxiaMapStage.tsx";
import { selectUnviewedLineFaults } from "../ningxia-map/network/faultHighlight.ts";
import { LINX_LITE, LOW_PERF } from "../ningxia-map/perf.ts";
import { OverviewCards } from "../ningxia-map/components/OverviewCards.tsx";
import { WeatherOverlay } from "../ningxia-map/weather/WeatherOverlay.tsx";
import { useCityWeather } from "../weather/useNingxiaWeather.ts";
import { DEFAULT_CITY_ID, ningxiaCityOf } from "../../api/weather.ts";

/**
 * 低性能模式的地图替身：一张预渲染静态图。
 * 无 GPU 加速的现场机器上，three.js 每帧都要 llvmpipe 软件光栅化，
 * 实测会把一个核吃满（WebKitWebProcess 130%+）。静态图直接把 WebGL 归零，
 * 保留静态天气和地图缩放，避免软件光栅持续绘制。
 */
function LowFxMapStill() {
  const weather = useCityWeather(ningxiaCityOf(DEFAULT_CITY_ID));
  const [zoomed, setZoomed] = useState(false);
  return (
    <div className="nx-stage nx-stage-still" aria-label="宁夏地形沙盘（静态）">
      <img className="nx-still-img" src="lowfx-home-map.jpg" alt="宁夏电网地形示意" style={{ transform: zoomed ? "scale(1.3)" : undefined }} />
      <WeatherOverlay kind={weather.kind} intensity={1} />
      <div className="nx-map-scale"><button type="button" aria-pressed={zoomed} onClick={() => setZoomed(value => !value)}>{zoomed ? "恢复原比例" : "放大 1.3×"}</button></div>
    </div>
  );
}

const modules = [["overview", "工作总览"], ["activity", "近期记录与待办"], ["realtime", "装置实时状态"], ["ha", "高可用详情"]] as const;
type ModuleId = (typeof modules)[number][0];

export function HomePage({ data, checks, busy, refresh, navigate, selectFault }: { data: OverviewData; checks: OperationalCheck[]; busy: boolean; refresh: () => void; navigate: (view: ViewId) => void; selectFault: (id: string) => void }) {
  const [module, setModule] = useState<ModuleId>("overview");
  const [fullOpen, setFullOpen] = useState(false);
  const [mapDetail, setMapDetail] = useState(false);
  const overall = aggregateChecks(checks);
  const classic = fullOpen || module === "activity";
  const sheet = module === "realtime" || module === "ha" || classic;
  const viewed = useViewedFaults();
  const faultRecords = useMemo(
    () => (data.faults.status === "ready" ? selectUnviewedLineFaults(data.faults.value?.records ?? [], viewed) : []),
    [data.faults.status, data.faults.value, viewed],
  );
  const latestFault = faultRecords.find(record => record.line_id && record.distance_a_km != null && record.distance_b_km != null);

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || !sheet) return;
      setFullOpen(false);
      setModule("overview");
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [sheet]);

  if (LINX_LITE) {
    return (
      <div className="home-overview" data-region="home.overview">
        <div className="linx-home-tabs" role="group" aria-label="运行入口">
          <button type="button" aria-pressed={module === "overview"} onClick={() => setModule("overview")}>运行总览</button>
          <button type="button" aria-pressed={module === "realtime"} onClick={() => setModule("realtime")}>装置实时状态</button>
          <button type="button" aria-pressed={module === "ha"} onClick={() => setModule("ha")}>高可用详情</button>
        </div>
        {module === "overview" && <HomeClassicPanels data={data} checks={checks} overall={overall} busy={busy} refresh={refresh} navigate={navigate} selectFault={selectFault} />}
        {module === "realtime" && <DeviceRealtimePanel />}
        {module === "ha" && <HaPanel />}
      </div>
    );
  }

  return (
    <div className="home-overview home-map-root" data-region="home.overview">
      {LOW_PERF ? <LowFxMapStill /> : <NingxiaMapStage overlayOpen={sheet} navigate={navigate} onDetailChange={setMapDetail} onSelectFault={selectFault} latestFault={latestFault} faultRecords={faultRecords} />}
      <div className="nx-hud">
        <div className="nx-top">
          <details className="nx-menu">
            <summary>运行入口</summary>
            <button type="button" onClick={() => { setModule("overview"); setFullOpen(true); }}>完整总览</button>
            {modules.filter(([key]) => key !== "overview").map(([key, text]) => (
              <button type="button" key={key} onClick={() => { setModule(key); setFullOpen(false); }}>{text}</button>
            ))}
          </details>
        </div>
        {module === "overview" && !fullOpen && !mapDetail ? <OverviewCards data={data} checks={checks} overall={overall} navigate={navigate} selectFault={selectFault} openOverview={() => setFullOpen(true)} /> : null}
        {classic ? (
          <div className={`nx-sheet ${module === "activity" ? "home-mode-activity" : "nx-sheet-full"}`} role="dialog" aria-label={module === "activity" ? "近期记录与待办" : "完整总览"}>
            <button type="button" className="nx-close" onClick={() => { setFullOpen(false); setModule("overview"); }}>关闭</button>
            <HomeClassicPanels data={data} checks={checks} overall={overall} busy={busy} refresh={refresh} navigate={navigate} selectFault={selectFault} />
          </div>
        ) : null}
        {module === "realtime" ? <div className="nx-sheet" role="dialog" aria-label="装置实时状态"><button type="button" className="nx-close" onClick={() => setModule("overview")}>关闭</button><DeviceRealtimePanel /></div> : null}
        {module === "ha" ? <div className="nx-sheet" role="dialog" aria-label="高可用详情"><button type="button" className="nx-close" onClick={() => setModule("overview")}>关闭</button><HaPanel /></div> : null}
      </div>
    </div>
  );
}
