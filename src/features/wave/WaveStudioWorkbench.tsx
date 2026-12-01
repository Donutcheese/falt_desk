/**
 * 波形工作台工具栏 + 画布 + 图例。
 *
 * 三种视图（原版 / 能量 / 小波）共用同一 x 轴窗口：窗口状态只在这里维护一份，
 * 视图切换不重置窗口，缩放/平移因此天然联动。
 */
import { useEffect, useMemo, useState } from "react";
import { PHASE_IDS, type PhaseId } from "./waveSignals.ts";
import {
  AUTO_DECIMATE_THRESHOLD,
  isDownsampled,
  viewAxisLabel,
  type EnergyMode,
  type ViewOptions,
  type WaveTrace,
  type WaveView,
} from "./waveTrace.ts";
import { WaveStudioChart } from "./WaveStudioChart.tsx";
import { fullWindow, zoomViewWindow, WHEEL_ZOOM_STEP } from "./waveZoom.ts";
import "./wave-studio.css";

const VIEW_TEXT: Record<WaveView, string> = { raw: "原版", energy: "能量", wavelet: "小波" };
const VIEWS: WaveView[] = ["raw", "energy", "wavelet"];
const ENERGY_WINDOWS = [11, 51, 101, 201, 501];
const ENERGY_MODE_TEXT: Record<EnergyMode, string> = { rms: "滑窗 RMS", square: "|x|²" };
const PHASE_FILTERS: Array<{ value: PhaseId | "all"; label: string }> = [
  { value: "all", label: "三相" },
  ...PHASE_IDS.map((phase) => ({ value: phase as PhaseId | "all", label: `${phase} 相` })),
];

export type WaveStudioWorkbenchProps = {
  trace: WaveTrace;
};

export function WaveStudioWorkbench({ trace }: WaveStudioWorkbenchProps) {
  const [view, setView] = useState<WaveView>("raw");
  const [options, setOptions] = useState<ViewOptions>({
    energyMode: "rms",
    energyWindow: 51,
    waveletLevel: 1,
    targetPoints: 4096,
  });
  const [viewWindow, setViewWindow] = useState<[number, number]>(() => fullWindow(trace.total));
  const [focusPhase, setFocusPhase] = useState<PhaseId | "all">("all");
  const [boxSelectMode, setBoxSelectMode] = useState(false);

  // 换录波时把窗口复位到全量，避免沿用小文件的局部窗口。
  useEffect(() => {
    setViewWindow(fullWindow(trace.total));
    setFocusPhase("all");
  }, [trace]);

  const phaseIds = useMemo(
    () => PHASE_IDS.filter((phase) => Array.isArray(trace.phases[phase])),
    [trace],
  );
  const decimated = isDownsampled(trace);
  const energyView = view === "energy";
  const waveletView = view === "wavelet";

  function zoomBy(factor: number) {
    setViewWindow((window) => zoomViewWindow(window, factor, 0.5, trace.total));
  }

  return (
    <div className="wave-workbench" data-region="wave.studio.workbench">
      <div className="wave-workbench-bar">
        <div className="wave-bar-group">
          <span className="wave-bar-label">视图</span>
          <div className="wave-capsule-group" role="group" aria-label="波形视图">
            {VIEWS.map((candidate) => (
              <button
                key={candidate}
                type="button"
                className="wave-capsule"
                data-active={view === candidate}
                data-region={`wave.studio.view.${candidate}`}
                onClick={() => setView(candidate)}
              >
                {VIEW_TEXT[candidate]}
              </button>
            ))}
          </div>
        </div>

        {phaseIds.length > 1 ? (
          <div className="wave-bar-group">
            <span className="wave-bar-label">相别</span>
            <div className="wave-capsule-group" role="group" aria-label="相别">
              {PHASE_FILTERS.map((filter) => (
                <button
                  key={filter.value}
                  type="button"
                  className="wave-capsule"
                  data-active={focusPhase === filter.value}
                  data-region={`wave.studio.phase.${filter.value}`}
                  onClick={() => setFocusPhase(filter.value)}
                >
                  {filter.label}
                </button>
              ))}
            </div>
          </div>
        ) : null}

        {energyView ? (
          <>
            <label className="wave-param">
              能量
              <select
                value={options.energyMode}
                onChange={(event) =>
                  setOptions((current) => ({
                    ...current,
                    energyMode: event.target.value === "square" ? "square" : "rms",
                  }))
                }
              >
                <option value="rms">{ENERGY_MODE_TEXT.rms}</option>
                <option value="square">{ENERGY_MODE_TEXT.square}</option>
              </select>
            </label>
            <label className="wave-param">
              窗口
              <select
                value={options.energyWindow}
                onChange={(event) =>
                  setOptions((current) => ({ ...current, energyWindow: Number(event.target.value) }))
                }
              >
                {ENERGY_WINDOWS.map((window) => (
                  <option key={window} value={window}>
                    {window} 点
                  </option>
                ))}
              </select>
            </label>
          </>
        ) : null}

        {waveletView ? (
          <div className="wave-bar-group">
            <span className="wave-bar-label">db4 分解</span>
            <div className="wave-capsule-group" role="group" aria-label="小波层数">
              <button
                type="button"
                className="wave-capsule"
                data-active={options.waveletLevel === 1}
                onClick={() => setOptions((current) => ({ ...current, waveletLevel: 1 }))}
              >
                一层
              </button>
              <button
                type="button"
                className="wave-capsule"
                data-active={options.waveletLevel === 2}
                onClick={() => setOptions((current) => ({ ...current, waveletLevel: 2 }))}
              >
                二层
              </button>
            </div>
          </div>
        ) : null}

        <span className="wave-bar-spacer" />

        <div className="wave-bar-group" role="group" aria-label="缩放">
          <button
            type="button"
            className="wave-capsule"
            data-active={boxSelectMode}
            title="框选缩放：点亮后拖出矩形，或直接按住 Shift 拖拽"
            onClick={() => setBoxSelectMode((current) => !current)}
          >
            框选
          </button>
          <button type="button" className="wave-capsule" onClick={() => zoomBy(1 / WHEEL_ZOOM_STEP)}>
            放大 ＋
          </button>
          <button type="button" className="wave-capsule" onClick={() => zoomBy(WHEEL_ZOOM_STEP)}>
            缩小 −
          </button>
          <button
            type="button"
            className="wave-capsule"
            onClick={() => setViewWindow(fullWindow(trace.total))}
          >
            复位
          </button>
        </div>
      </div>

      <WaveStudioChart
        trace={trace}
        view={view}
        options={options}
        viewWindow={viewWindow}
        focusPhase={focusPhase}
        boxSelectMode={boxSelectMode}
        onWindow={(start, end) => setViewWindow([start, end])}
      />

      <div className="wave-legend">
        {phaseIds.map((phase) => (
          <span className="wave-legend-item" key={phase}>
            <i className="wave-legend-dot" data-phase={phase} />
            {phase} 相
          </span>
        ))}
        {waveletView ? (
          <span className="wave-legend-item">
            <i className="wave-legend-dot" data-phase="detail" />
            细节
          </span>
        ) : null}
        {trace.faultIndex !== null ? (
          <span className="wave-legend-item">
            <i className="wave-legend-dot" data-phase="fault" />
            故障波头
          </span>
        ) : null}
        <span className="wave-legend-meta">
          {viewAxisLabel(view, options)} · 滚轮缩放 · 拖拽平移 · Shift/框选 · 双击复位 ·{" "}
          {trace.total} 点{trace.source === "demo" ? "（演示）" : ""}
        </span>
      </div>

      {decimated ? (
        <p className="wave-note">
          样点超过 {AUTO_DECIMATE_THRESHOLD}，绘图按像素宽度做峰值保留抽稀；能量与小波都在全分辨率上计算后再抽稀，
          读数的瞬时值仍是原生样点。
        </p>
      ) : null}
    </div>
  );
}
