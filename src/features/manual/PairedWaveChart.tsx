import { useEffect, useMemo, useRef, useState } from "react";
import type { AnalysisSeries } from "./manualRequest";
import { WaveTrace } from "./WaveTrace";

export function PairedWaveChart({ a, b, names }: { a: AnalysisSeries; b: AnalysisSeries; names: [string, string] }) {
  const first = Math.min(a.start_index, b.start_index);
  const last = Math.max(a.start_index + a.values.length - 1, b.start_index + b.values.length - 1, first + 1);
  const [range, setRange] = useState<[number, number]>([first, last]);
  const [cursors, setCursors] = useState<[number, number]>([a.start_index + (a.markers[0] ?? 0), b.start_index + (b.markers[0] ?? 0)]);
  const [active, setActive] = useState<0 | 1>(0);
  const [hover, setHover] = useState<number | null>(null);
  const host = useRef<HTMLDivElement>(null);
  const drag = useRef<{ x: number; range: [number, number]; moved: boolean } | null>(null);
  const [left, right] = range;
  const x = (sample: number) => 64 + 920 * (sample - left) / Math.max(1, right - left);
  const traces = useMemo(() => [a, b].map(series => {
    const start = Math.max(0, left - series.start_index);
    const end = Math.min(series.values.length, right - series.start_index + 1);
    let min = Infinity, max = -Infinity;
    for (let i = start; i < end; i++) { min = Math.min(min, series.values[i]); max = Math.max(max, series.values[i]); }
    const stride = Math.max(1, Math.ceil((end - start) / 920));
    const points: string[] = [];
    for (let i = start; i < end; i += stride) {
      let low = i, high = i;
      for (let j = i + 1; j < Math.min(i + stride, end); j++) {
        if (series.values[j] < series.values[low]) low = j;
        if (series.values[j] > series.values[high]) high = j;
      }
      for (const index of low === high ? [low] : [Math.min(low, high), Math.max(low, high)]) {
        points.push(`${x(series.start_index + index).toFixed(2)},${(24 + 108 * (max - series.values[index]) / (max - min || 1)).toFixed(2)}`);
      }
    }
    return { min, max, points: points.join(" ") };
  }), [a, b, left, right]);
  function zoom(factor: number, anchor?: number) {
    const span = Math.min(last - first, Math.max(8, Math.round((right - left) * factor)));
    const center = anchor ?? (cursors[active] >= left && cursors[active] <= right ? cursors[active] : (left + right) / 2);
    const ratio = anchor === undefined ? .5 : (center - left) / (right - left);
    const start = Math.min(last - span, Math.max(first, Math.round(center - span * ratio)));
    setRange([start, start + span]);
  }
  function fraction(svg: SVGSVGElement, clientX: number, clientY: number) {
    const matrix = svg.getScreenCTM();
    if (!matrix) return 0;
    return (new DOMPoint(clientX, clientY).matrixTransform(matrix.inverse()).x - 64) / 920;
  }
  function sampleAt(ratio: number) { return Math.round(left + Math.max(0, Math.min(1, ratio)) * (right - left)); }
  useEffect(() => {
    const element = host.current;
    const wheel = (event: WheelEvent) => {
      const svg = (event.target as Element).closest("svg");
      if (!(svg instanceof SVGSVGElement) || !event.deltaY) return;
      event.preventDefault();
      zoom(event.deltaY > 0 ? 1.2 : 1 / 1.2, sampleAt(fraction(svg,event.clientX,event.clientY)));
    };
    element?.addEventListener("wheel", wheel, { passive: false });
    return () => element?.removeEventListener("wheel", wheel);
  });
  return <div className="manual-paired" ref={host}>
    <div className="manual-chart-tools">
      {[0, 1].map(index => <button key={index} aria-pressed={active === index} onClick={() => setActive(index as 0 | 1)}>卡尺 {index + 1}</button>)}
      <button onClick={() => zoom(.5)}>放大</button><button onClick={() => zoom(2)}>缩小</button><button onClick={() => setRange([first, last])}>适配视图</button>
    </div>
    {[a, b].map((series, side) => <div className="manual-trace" key={side} style={{color: side ? "var(--nx-cyan-deep)" : "var(--nx-brand-2)"}}>
      <strong>{side ? "N" : "M"} 端 · {names[side]}</strong>
      <svg viewBox="0 0 1000 164" role="img" aria-label={series.name}
        onPointerDown={event => {
          if(event.button !== 0) return;
          event.currentTarget.setPointerCapture(event.pointerId);
          drag.current = { x: fraction(event.currentTarget,event.clientX,event.clientY), range, moved: false };
        }}
        onPointerMove={event => {
          const ratio = fraction(event.currentTarget,event.clientX,event.clientY);
          setHover(sampleAt(ratio));
          const origin = drag.current;
          if(!origin || Math.abs(origin.x-ratio) < .004 && !origin.moved) return;
          origin.moved = true;
          const span = origin.range[1] - origin.range[0];
          const start = Math.min(last-span,Math.max(first,Math.round(origin.range[0]+(origin.x-ratio)*span)));
          setRange([start,start+span]);
        }}
        onPointerUp={event => {
          const origin = drag.current; drag.current = null;
          if(!origin || origin.moved) return;
          const sample = sampleAt(fraction(event.currentTarget,event.clientX,event.clientY));
          setCursors(previous => active === 0 ? [sample,previous[1]] : [previous[0],sample]);
        }}
        onPointerCancel={() => { drag.current = null; }}
        onPointerLeave={() => setHover(null)}>
        {Array.from({length: 6}, (_, i) => { const sample = Math.round(left + (right - left) * i / 5); return <g key={i}><line x1={x(sample)} x2={x(sample)} y1="15" y2="139" stroke="var(--nx-line-strong)"/><text x={x(sample)} y="157" textAnchor="middle">{sample}</text></g>; })}
        <text x="2" y="26">{Number.isFinite(traces[side].max) ? traces[side].max.toPrecision(4) : "—"}</text>
        <text x="2" y="134">{Number.isFinite(traces[side].min) ? traces[side].min.toPrecision(4) : "—"}</text>
        <WaveTrace points={traces[side].points}/>
        {series.markers.map(marker => marker + series.start_index).filter(sample => sample >= left && sample <= right).map(sample => <g key={sample}><line x1={x(sample)} x2={x(sample)} y1="15" y2="139" stroke="var(--nx-danger,#ce4c61)" strokeDasharray="3 4"/><text x={Math.min(957,x(sample)+4)} y="34">波头</text></g>)}
        {hover != null && hover >= left && hover <= right && <line x1={x(hover)} x2={x(hover)} y1="15" y2="139" stroke="var(--muted)" strokeDasharray="2 4"/>}
        {cursors.map((sample, i) => sample >= left && sample <= right && <g key={i}><line x1={x(sample)} x2={x(sample)} y1="15" y2="139" stroke={i ? "var(--nx-gold-deep)" : "var(--nx-brand-2)"}/><text x={x(sample)+4} y="14">{i+1}</text></g>)}
      </svg>
    </div>)}
    <div className="manual-hover-readout">{hover == null ? "滚轮缩放 · 拖动平移 · 点击放置卡尺" : <>采样点 #{hover}{[a,b].map((series,i) => <span key={i}>{i ? "N" : "M"} · {series.values[hover-series.start_index]?.toPrecision(7) ?? "无样点"} · {(hover*series.sample_interval_ms).toFixed(6)} ms</span>)}</>}</div>
    <div className="manual-cursor-readings">{cursors.map((sample, index) => <label key={index}>卡尺 {index+1} · 采样点 <input aria-label={`卡尺 ${index+1} 采样点`} type="number" min={first} max={last} value={sample} onChange={event => { const next = Math.max(first, Math.min(last, Math.round(Number(event.target.value)))); setCursors(previous => index === 0 ? [next, previous[1]] : [previous[0], next]); }}/>
      {[a,b].map((s,i) => { const value = s.values[sample - s.start_index]; return <span key={i}>{i ? "N" : "M"} · {value === undefined ? "无样点" : `${value.toPrecision(7)} · ${(sample*s.sample_interval_ms).toFixed(6)} ms`}</span>; })}
    </label>)}</div>
  </div>;
}
