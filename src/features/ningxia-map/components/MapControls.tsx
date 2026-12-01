import { ACTIVE_LINES, ACTIVE_STATIONS } from "../network/activeNetwork.ts";
import { MAP_THEME } from "../terrain/theme.ts";

export function MapControls({
  reduced,
  onReset,
  onExportDiagnostic,
  diagExportEnabled = false,
}: {
  reduced: boolean;
  onReset: () => void;
  onExportDiagnostic?: () => void;
  diagExportEnabled?: boolean;
}) {
  return (
    <div className="nx-controls">
      <span className="nx-admin-note">行政区划示意 · 精简站区 v0.1.1 · {ACTIVE_STATIONS.length}终端/{ACTIVE_LINES.length}线路</span>
      <span className="nx-legend" aria-label="线路展示图例">
        <span className="nx-legend-item nx-legend-overhead" style={{ ["--swatch" as string]: MAP_THEME.overheadWire }}>架空</span>
        <span className="nx-legend-item nx-legend-cable" style={{ ["--swatch" as string]: MAP_THEME.cableChannel }}>地缆</span>
        <span className="nx-legend-item nx-legend-fault" style={{ ["--swatch" as string]: MAP_THEME.fault }}>故障线路</span>
        <span className="nx-legend-note">仅真实故障线路标红</span>
      </span>
      <button type="button" onClick={onReset}>回到总览</button>
      {diagExportEnabled && onExportDiagnostic ? (
        <button type="button" className="nx-diag-export" onClick={onExportDiagnostic}>
          导出渲染诊断
        </button>
      ) : null}
      {reduced ? <span className="nx-admin-note nx-controls-reduced">省电档</span> : null}
    </div>
  );
}
