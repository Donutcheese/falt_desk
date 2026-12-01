/**
 * 波形工作台画布：三视图共用同一 x 轴窗口。
 *
 * - 视图：原版 / 能量 / 小波（派生序列由 `waveTrace.buildViewCurves` 纯函数给出）；
 * - 交互：滚轮定点缩放、拖拽平移、Shift 或工具栏「框选」进入框选缩放、双击复位；
 * - 读数：hover 十字准星 + 浮动卡片（时间、序号、各相瞬时值、窗口幅值），
 *   右下角常驻「点数 / 采样率 / 时窗」。
 */
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { formatSampleRate, indexToTimeMs } from "../shared/format";
import { PHASE_IDS, type PhaseId } from "./waveSignals.ts";
import {
  buildViewCurves,
  phaseValueAt,
  type ViewOptions,
  type ViewCurve,
  type WaveTrace,
  type WaveView,
} from "./waveTrace.ts";
import {
  boxViewWindow,
  formatDurationMs,
  fullWindow,
  panViewWindow,
  ratioToIndex,
  wheelZoomFactor,
  windowDurationMs,
  zoomViewWindow,
} from "./waveZoom.ts";

const PHASE_STROKE: Record<PhaseId, string> = { A: "#1DB8C9", B: "#FFC34D", C: "#E85D3A" };
const GRID_STROKE = "rgba(255,255,255,.06)";
const AXIS_TEXT = "rgba(234,247,244,.52)";
const FAULT_STROKE = "#E85D3A";

/** 画布内边距：左侧留 y 轴刻度、底部留时间刻度。 */
const PAD = { left: 62, right: 16, top: 18, bottom: 30 };

type Size = { width: number; height: number };

type DragState =
  | { kind: "pan"; pointerX: number; startWindow: [number, number] }
  | { kind: "box"; startX: number; endX: number };

type Hover = { index: number; x: number; y: number };

export type WaveStudioChartProps = {
  trace: WaveTrace;
  view: WaveView;
  options: ViewOptions;
  /** 原生样点序号窗口 [start, end)。 */
  viewWindow: [number, number];
  focusPhase: PhaseId | "all";
  boxSelectMode: boolean;
  onWindow: (start: number, end: number) => void;
};

function plotRect(size: Size) {
  return {
    left: PAD.left,
    top: PAD.top,
    width: Math.max(1, size.width - PAD.left - PAD.right),
    height: Math.max(1, size.height - PAD.top - PAD.bottom),
  };
}

/** 码值缩写：轴刻度与读数都要短，但不要科学计数法满屏。 */
function trimFixed(value: number, digits: number): string {
  return value.toFixed(digits).replace(/\.?0+$/, "");
}

function formatCode(value: number | null | undefined): string {
  if (value == null || !Number.isFinite(value)) return "—";
  const abs = Math.abs(value);
  if (abs >= 1_000_000) return `${(value / 1_000_000).toFixed(2)}M`;
  if (abs >= 10_000) return `${(value / 1_000).toFixed(1)}k`;
  if (abs >= 100) return value.toFixed(0);
  if (abs >= 1) return value.toFixed(2);
  // 小波细节系数在 0.0x 量级：优先写成 0.011，别显示 1.1e-2。
  if (abs < 0.01) return "0";
  return trimFixed(value, 2);
}

/** 在已抽稀的曲线上找离 `index` 最近的绘制点。 */
function nearestPoint(curve: ViewCurve, index: number): { index: number; value: number } | null {
  const points = curve.points;
  if (points.length === 0) return null;
  let low = 0;
  let high = points.length - 1;
  while (low < high) {
    const middle = (low + high) >> 1;
    if (points[middle].index < index) low = middle + 1;
    else high = middle;
  }
  const candidates = [points[Math.max(0, low - 1)], points[low], points[Math.min(points.length - 1, low + 1)]];
  let best = candidates[0];
  for (const point of candidates) {
    if (Math.abs(point.index - index) < Math.abs(best.index - index)) best = point;
  }
  return best;
}

export function WaveStudioChart({
  trace,
  view,
  options,
  viewWindow,
  focusPhase,
  boxSelectMode,
  onWindow,
}: WaveStudioChartProps) {
  const shellRef = useRef<HTMLDivElement | null>(null);
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const dragRef = useRef<DragState | null>(null);
  const [size, setSize] = useState<Size>({ width: 0, height: 0 });
  const [hover, setHover] = useState<Hover | null>(null);
  const [box, setBox] = useState<{ startX: number; endX: number } | null>(null);

  const plot = plotRect(size);
  const targetPoints = Math.max(400, Math.min(4096, Math.round(plot.width)));

  const curves = useMemo(
    () => buildViewCurves(trace, view, { ...options, targetPoints }),
    [trace, view, options, targetPoints],
  );

  const yDomain = useMemo((): [number, number] => {
    let low = Number.POSITIVE_INFINITY;
    let high = Number.NEGATIVE_INFINITY;
    const [start, end] = viewWindow;
    for (const curve of curves) {
      for (const point of curve.points) {
        if (point.index < start || point.index >= end) continue;
        if (point.value < low) low = point.value;
        if (point.value > high) high = point.value;
      }
    }
    if (!Number.isFinite(low) || !Number.isFinite(high)) return [-1, 1];
    if (high - low < 1e-9) {
      const pad = Math.max(1, Math.abs(high) * 0.1);
      return [low - pad, high + pad];
    }
    const pad = (high - low) * 0.08;
    return [low - pad, high + pad];
  }, [curves, viewWindow]);

  const amplitude = useMemo(() => {
    let peak = 0;
    let seen = false;
    for (const curve of curves) {
      if (curve.role !== "main") continue;
      for (const point of curve.points) {
        if (point.index < viewWindow[0] || point.index >= viewWindow[1]) continue;
        const magnitude = Math.abs(point.value);
        if (!Number.isFinite(magnitude)) continue;
        seen = true;
        if (magnitude > peak) peak = magnitude;
      }
    }
    return seen ? peak : null;
  }, [curves, viewWindow]);

  // 画布尺寸跟随容器（devicePixelRatio 在绘制时处理）。
  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    const observer = new ResizeObserver(() => {
      setSize({ width: canvas.clientWidth, height: canvas.clientHeight });
    });
    observer.observe(canvas);
    setSize({ width: canvas.clientWidth, height: canvas.clientHeight });
    return () => observer.disconnect();
  }, []);

  const xOf = useCallback(
    (index: number) => plot.left + ((index - viewWindow[0]) / Math.max(1, viewWindow[1] - viewWindow[0])) * plot.width,
    [plot.left, plot.width, viewWindow],
  );
  const yOf = useCallback(
    (value: number) => plot.top + (1 - (value - yDomain[0]) / Math.max(1e-9, yDomain[1] - yDomain[0])) * plot.height,
    [plot.top, plot.height, yDomain],
  );

  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas || size.width <= 0 || size.height <= 0) return;
    const context = canvas.getContext("2d");
    if (!context) return;
    const ratio = Math.min(2, window.devicePixelRatio || 1);
    canvas.width = Math.round(size.width * ratio);
    canvas.height = Math.round(size.height * ratio);
    context.setTransform(ratio, 0, 0, ratio, 0, 0);
    context.clearRect(0, 0, size.width, size.height);
    context.fillStyle = "#12211C";
    context.fillRect(0, 0, size.width, size.height);

    const [start, end] = viewWindow;
    const rate = trace.sampleRateHz;

    // 网格 + 刻度
    context.lineWidth = 1;
    context.strokeStyle = GRID_STROKE;
    context.fillStyle = AXIS_TEXT;
    context.font = '10px "Cascadia Mono", ui-monospace, monospace';
    context.textBaseline = "middle";
    context.textAlign = "right";
    for (let tick = 0; tick <= 4; tick += 1) {
      const value = yDomain[0] + ((yDomain[1] - yDomain[0]) * tick) / 4;
      const y = yOf(value);
      context.beginPath();
      context.moveTo(plot.left, y);
      context.lineTo(plot.left + plot.width, y);
      context.stroke();
      context.fillText(formatCode(value), plot.left - 8, y);
    }
    context.textAlign = "center";
    context.textBaseline = "top";
    for (let tick = 0; tick <= 5; tick += 1) {
      const ratio = tick / 5;
      const x = plot.left + plot.width * ratio;
      context.beginPath();
      context.moveTo(x, plot.top);
      context.lineTo(x, plot.top + plot.height);
      context.stroke();
      context.textAlign = tick === 0 ? "left" : tick === 5 ? "right" : "center";
      const index = Math.round(start + (end - start) * ratio);
      const label = indexToTimeMs(index, rate) ?? `#${index}`;
      context.fillText(label, x, plot.top + plot.height + 9);
    }
    context.textAlign = "center";

    // 故障时刻标记
    const fault = trace.faultIndex;
    if (fault !== null && fault >= start && fault < end) {
      const x = xOf(fault);
      context.save();
      context.setLineDash([4, 4]);
      context.strokeStyle = FAULT_STROKE;
      context.beginPath();
      context.moveTo(x, plot.top);
      context.lineTo(x, plot.top + plot.height);
      context.stroke();
      context.restore();
      context.fillStyle = FAULT_STROKE;
      context.textAlign = "left";
      context.textBaseline = "top";
      context.fillText("故障", x + 4, plot.top + 2);
    }

    // 曲线
    context.save();
    context.beginPath();
    context.rect(plot.left, plot.top, plot.width, plot.height);
    context.clip();
    for (const curve of curves) {
      const dimmed = focusPhase !== "all" && curve.phase !== focusPhase;
      context.beginPath();
      context.lineWidth = curve.role === "detail" ? 1 : 1.6;
      context.strokeStyle = PHASE_STROKE[curve.phase];
      context.globalAlpha = dimmed ? 0.22 : curve.role === "detail" ? 0.75 : 1;
      context.setLineDash(curve.role === "detail" ? [5, 3] : []);
      let drawing = false;
      for (const point of curve.points) {
        if (point.index < start) continue;
        if (point.index >= end) break;
        const x = xOf(point.index);
        const y = yOf(point.value);
        if (drawing) context.lineTo(x, y);
        else {
          context.moveTo(x, y);
          drawing = true;
        }
      }
      if (drawing) context.stroke();
    }
    context.restore();
    context.globalAlpha = 1;
    context.setLineDash([]);

    // 框选矩形
    if (box) {
      const left = Math.min(box.startX, box.endX);
      const width = Math.abs(box.endX - box.startX);
      context.fillStyle = "rgba(126,243,232,.14)";
      context.fillRect(left, plot.top, width, plot.height);
      context.strokeStyle = "rgba(126,243,232,.7)";
      context.lineWidth = 1;
      context.strokeRect(left + 0.5, plot.top + 0.5, width, plot.height - 1);
    }

    // 十字准星 + 各相落点
    if (hover && hover.index >= start && hover.index < end) {
      const x = xOf(hover.index);
      context.save();
      context.setLineDash([3, 4]);
      context.strokeStyle = "rgba(234,247,244,.42)";
      context.beginPath();
      context.moveTo(x, plot.top);
      context.lineTo(x, plot.top + plot.height);
      context.moveTo(plot.left, hover.y);
      context.lineTo(plot.left + plot.width, hover.y);
      context.stroke();
      context.restore();
      for (const curve of curves) {
        if (curve.role !== "main") continue;
        const point = nearestPoint(curve, hover.index);
        if (!point) continue;
        const pointY = yOf(point.value);
        if (pointY < plot.top || pointY > plot.top + plot.height) continue;
        const dimmed = focusPhase !== "all" && curve.phase !== focusPhase;
        context.globalAlpha = dimmed ? 0.4 : 1;
        context.fillStyle = PHASE_STROKE[curve.phase];
        context.beginPath();
        context.arc(x, pointY, 3, 0, Math.PI * 2);
        context.fill();
      }
      context.globalAlpha = 1;
    }
  }, [size, curves, viewWindow, yDomain, focusPhase, hover, box, trace, xOf, yOf, plot.left, plot.top, plot.width, plot.height]);

  // 滚轮缩放：非 passive 才能阻止页面滚动；锚点取光标下的样点。
  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    const onWheel = (event: WheelEvent) => {
      event.preventDefault();
      const rect = canvas.getBoundingClientRect();
      const plotWidth = Math.max(1, rect.width - PAD.left - PAD.right);
      const ratio = Math.max(0, Math.min(1, (event.clientX - rect.left - PAD.left) / plotWidth));
      onWindow(...zoomViewWindow(viewWindow, wheelZoomFactor(event.deltaY), ratio, trace.total));
    };
    canvas.addEventListener("wheel", onWheel, { passive: false });
    return () => canvas.removeEventListener("wheel", onWheel);
  }, [onWindow, viewWindow, trace.total]);

  function ratioAt(clientX: number): number {
    const canvas = canvasRef.current;
    if (!canvas) return 0;
    const rect = canvas.getBoundingClientRect();
    const plotWidth = Math.max(1, rect.width - PAD.left - PAD.right);
    return Math.max(0, Math.min(1, (clientX - rect.left - PAD.left) / plotWidth));
  }

  function indexAt(clientX: number): number {
    return ratioToIndex(viewWindow, ratioAt(clientX), trace.total);
  }

  function onPointerDown(event: React.PointerEvent<HTMLCanvasElement>) {
    if (event.button !== 0) return;
    event.currentTarget.setPointerCapture(event.pointerId);
    if (boxSelectMode || event.shiftKey) {
      const x = ratioAt(event.clientX);
      dragRef.current = { kind: "box", startX: x, endX: x };
      setBox({ startX: x, endX: x });
      return;
    }
    dragRef.current = { kind: "pan", pointerX: event.clientX, startWindow: [viewWindow[0], viewWindow[1]] };
  }

  function onPointerMove(event: React.PointerEvent<HTMLCanvasElement>) {
    const canvas = canvasRef.current;
    if (!canvas) return;
    const rect = canvas.getBoundingClientRect();
    const x = event.clientX - rect.left;
    const y = event.clientY - rect.top;
    setHover({ index: indexAt(event.clientX), x, y });

    const drag = dragRef.current;
    if (!drag) return;
    if (drag.kind === "pan") {
      const plotWidth = Math.max(1, rect.width - PAD.left - PAD.right);
      const deltaRatio = -(event.clientX - drag.pointerX) / plotWidth;
      onWindow(...panViewWindow(drag.startWindow, deltaRatio, trace.total));
      return;
    }
    setBox({ startX: drag.startX, endX: ratioAt(event.clientX) });
  }

  function onPointerUp(event: React.PointerEvent<HTMLCanvasElement>) {
    const drag = dragRef.current;
    dragRef.current = null;
    if (event.currentTarget.hasPointerCapture(event.pointerId)) {
      event.currentTarget.releasePointerCapture(event.pointerId);
    }
    if (!drag || drag.kind !== "box") return;
    const endX = ratioAt(event.clientX);
    setBox(null);
    if (Math.abs(endX - drag.startX) * Math.max(1, plot.width) < 6) return;
    onWindow(...boxViewWindow(viewWindow, drag.startX, endX, trace.total));
  }

  function onPointerLeave() {
    setHover(null);
    if (dragRef.current?.kind === "pan") dragRef.current = null;
  }

  const stats = [
    ["点数", String(trace.total)],
    ["采样率", formatSampleRate(trace.sampleRateHz)],
    ["时窗", formatDurationMs(windowDurationMs(viewWindow, trace.sampleRateHz))],
  ] as const;

  if (trace.total <= 0) {
    return (
      <div className="wave-plot-shell" data-region="wave.studio.plot">
        <div className="wave-plot-empty">这份录波没有可绘制的样点</div>
      </div>
    );
  }

  const cardLeft = hover ? Math.min(Math.max(8, hover.x + 16), Math.max(8, size.width - 196)) : 0;
  const cardTop = hover ? Math.min(Math.max(8, hover.y - 24), Math.max(8, size.height - 150)) : 0;

  return (
    <div
      className="wave-plot-shell"
      ref={shellRef}
      data-region="wave.studio.plot"
      data-window={`${viewWindow[0]}:${viewWindow[1]}`}
      data-drag={dragRef.current?.kind ?? "none"}
      data-hover-index={hover?.index ?? ""}
    >
      <canvas
        className="wave-plot-canvas"
        ref={canvasRef}
        role="img"
        aria-label={`${trace.label}：${trace.total} 点，${formatSampleRate(trace.sampleRateHz)}，横轴 ${formatDurationMs(windowDurationMs(viewWindow, trace.sampleRateHz))}`}
        onPointerDown={onPointerDown}
        onPointerMove={onPointerMove}
        onPointerUp={onPointerUp}
        onPointerLeave={onPointerLeave}
        onDoubleClick={() => onWindow(...fullWindow(trace.total))}
      />
      {hover && trace.total > 0 ? (
        <div className="wave-hover-card" style={{ left: cardLeft, top: cardTop }} data-region="wave.studio.hover">
          <p className="wave-hover-title">采样读数</p>
          <dl>
            <dt>时间</dt>
            <dd>{indexToTimeMs(hover.index, trace.sampleRateHz) ?? "采样率未知"}</dd>
            <dt>序号</dt>
            <dd>{hover.index}</dd>
            {PHASE_IDS.map((phase) => {
              const value = phaseValueAt(trace, phase, hover.index);
              return (
                <span key={phase} style={{ display: "contents" }}>
                  <dt>{phase} 相</dt>
                  <dd>{formatCode(value)}</dd>
                </span>
              );
            })}
            <dt>窗口幅值</dt>
            <dd>{formatCode(amplitude)}</dd>
          </dl>
        </div>
      ) : null}
      <div className="wave-stats" data-region="wave.studio.stats">
        {stats.map(([label, value], index) => (
          <span key={label}>
            {index > 0 ? " · " : ""}
            {label} <b>{value}</b>
          </span>
        ))}
      </div>
    </div>
  );
}
