import { useMemo } from "react";

import type { MetricSample } from "../../api/metricHistory.ts";
import { trendEmptyText, trendLineSummary, type TrendChart, type TrendPick } from "../../api/metricTrend.ts";
import { buildTrend } from "../../api/metricTrend.ts";

const LINE_COLORS = ["#1f9d8f", "#d99a2b", "#5b6bd6"];

interface MetricTrendChartProps {
  samples: MetricSample[];
  picks: TrendPick[];
  title: string;
  region: string;
  height?: number;
}

/**
 * 一张小的 SVG 折线图：同一量纲的多条线共用 y 轴，null 断线不补 0。
 *
 * 只在有 ≥2 个采样点时才画；否则给一句人话（空白图看起来像"全是 0"）。
 */
export function MetricTrendChart({ samples, picks, title, region, height = 120 }: MetricTrendChartProps) {
  const chart: TrendChart = useMemo(
    () => buildTrend(samples, picks, { width: 720, height, padX: 10, padY: 14 }),
    [samples, picks, height],
  );
  const empty = trendEmptyText(chart.samples);
  const hasLine = chart.lines.some((line) => line.path);

  return (
    <div className="ops-trend" data-region={region} data-state={hasLine ? "real" : "empty"}>
      <div className="ops-trend-head">
        <span className="ops-trend-title">{title}</span>
        <span className="ops-trend-scale">
          {chart.max > 0
            ? `纵轴 0 – ${chart.max}${chart.lines[0]?.unit ?? ""}`
            : hasLine
              ? "这段时间一直是 0"
              : "纵轴 0 – 0"}
        </span>
      </div>

      {hasLine ? (
        <svg
          className="ops-trend-svg"
          viewBox={`0 0 ${chart.width} ${chart.height}`}
          preserveAspectRatio="none"
          role="img"
          aria-label={`${title}趋势`}
        >
          <line
            className="ops-trend-axis"
            x1={chart.padX}
            x2={chart.width - chart.padX}
            y1={chart.height - chart.padY}
            y2={chart.height - chart.padY}
          />
          {chart.lines.map((line, index) =>
            line.path ? (
              <path
                key={line.key}
                className="ops-trend-line"
                d={line.path}
                fill="none"
                stroke={LINE_COLORS[index % LINE_COLORS.length]}
                strokeWidth={1.6}
                vectorEffect="non-scaling-stroke"
                data-region={`${region}.${line.key}`}
              />
            ) : null,
          )}
          {chart.ticks.map((tick) => (
            <text
              key={`${tick.x}-${tick.label}`}
              className="ops-trend-tick"
              x={tick.x}
              y={chart.height - 2}
              textAnchor={tick.anchor}
            >
              {tick.label}
            </text>
          ))}
        </svg>
      ) : (
        <p className="small-label" data-region={`${region}.empty`}>
          {empty || "这段时间没采到这些指标的数据。"}
        </p>
      )}

      <ul className="ops-trend-legend" data-region={`${region}.legend`}>
        {chart.lines.map((line, index) => (
          <li key={line.key} data-region={`${region}.legend.${line.key}`}>
            <span
              className="ops-trend-swatch"
              style={{ background: LINE_COLORS[index % LINE_COLORS.length] }}
              aria-hidden="true"
            />
            <span className="ops-trend-name">{line.label}</span>
            <span className="small-label">{trendLineSummary(line)}</span>
          </li>
        ))}
      </ul>
    </div>
  );
}
