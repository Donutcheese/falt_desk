import { useMemo, useState } from "react";
import { PrecisionWaveChart } from "../wave/PrecisionWaveChart";
import type { WindowPlot } from "../shared/types";
import type { AnalysisSeries } from "./manualRequest";

/** 全程保留真实样点。概览使用极值包络，精密窗口逐点绘制。 */
export function ManualWaveChart({ series }: { series: AnalysisSeries }) {
  const origin = series.start_index;
  const total = origin + series.values.length;
  const firstMarker = series.markers[0] === undefined ? origin : series.markers[0] + origin;
  const initialStart = Math.max(origin, firstMarker - 512);
  const initialEnd = series.markers[1] === undefined ? initialStart + 16384 : Math.max(firstMarker, origin + series.markers[1]) + 512;
  const [range, setRange] = useState<[number, number]>([initialStart, Math.min(total, Math.max(initialStart + 1024, initialEnd))]);
  const [a, setA] = useState(firstMarker);
  const [b, setB] = useState(series.markers[1] === undefined ? Math.min(total - 1, firstMarker + 100) : series.markers[1] + origin);
  const rate = 1000 / series.sample_interval_ms;
  const plot = useMemo<WindowPlot>(() => {
    const start = Math.max(origin, Math.min(total - 1, range[0]));
    const end = Math.min(total, Math.max(start + 1, range[1]), start + 262144);
    return { start_sample: start, end_sample_exclusive: end, sample_rate_hz: rate, mode: "samples", unit: "分析值", bins: series.values.slice(start - origin, end - origin).map((value, offset) => ({ start_index: start + offset, end_index_exclusive: start + offset + 1, min: value, max: value, min_index: start + offset, max_index: start + offset })) };
  }, [series, origin, total, range, rate]);
  const overview = useMemo<WindowPlot>(() => {
    const bins: WindowPlot["bins"] = [];
    const step = Math.max(1, Math.ceil(series.values.length / 600));
    for (let left = 0; left < series.values.length; left += step) {
      const right = Math.min(series.values.length, left + step);
      let minIndex = left, maxIndex = left;
      for (let i = left + 1; i < right; i++) {
        if (series.values[i] < series.values[minIndex]) minIndex = i;
        if (series.values[i] > series.values[maxIndex]) maxIndex = i;
      }
      bins.push({ start_index: origin + left, end_index_exclusive: origin + right, min: series.values[minIndex], max: series.values[maxIndex], min_index: origin + minIndex, max_index: origin + maxIndex });
    }
    return { start_sample: origin, end_sample_exclusive: total, sample_rate_hz: rate, mode: "envelope", unit: "分析值", bins };
  }, [series, origin, total, rate]);
  if (!series.values.length) return <p className="small-label">该处理阶段没有可显示的样点。</p>;
  const markerSummary = series.markers.slice(0, 8).map(index => index + origin).join("、") + (series.markers.length > 8 ? "…" : "");
  return <div className="manual-wave-chart"><p className="small-label">{series.name} · {series.values.length.toLocaleString()} 点 · 采样间隔 {series.sample_interval_ms} ms{series.markers.length ? ` · 标记样点 ${markerSummary}` : ""}</p><PrecisionWaveChart faultMarkers={series.markers.map(index => index + origin)} plot={plot} overview={overview} total={total} rate={rate} a={a} b={b} aValue={series.values[a - origin] ?? null} bValue={series.values[b - origin] ?? null} onWindow={(start, end) => setRange([Math.max(origin, start), Math.min(total, end)])} onCaliper={(which, index) => which === "A" ? setA(index) : setB(index)} status="real" /></div>;
}
