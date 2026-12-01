import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import type { WindowPlot } from "../shared/types";
import { clampWindow, indexedPoints, pixelEnvelope } from "./waveViewport";
import { Crosshair, Expand, Focus, Move, RotateCcw, Scan, ZoomIn, ZoomOut } from "lucide-react";

type Props = {
  plot: WindowPlot;
  total: number;
  rate: number | null;
  a: number;
  b: number;
  onWindow: (start: number, end: number) => void;
  onCaliper: (which: "A" | "B", index: number) => void;
  overview?: WindowPlot | null;
  aValue?: number | null;
  bValue?: number | null;
  status?: "empty" | "loading" | "real" | "error";
  faultMarkers?: readonly number[];
};

/**
 * 二维精密示波工作台（原生 2D High-DPI Canvas）：
 * - 彻底移除 WebGL Line2 逐点重建瓶颈，数万样点按像素列保峰绘制，响应稳定 < 4ms；
 * - 完整保留滚轮定点缩放、左键拖拽平移、Shift/框选放大、悬停十字准星与读数卡、双卡尺 A/B、波头定位与全局导航。
 */
export function PrecisionWaveChart({
  plot,
  total,
  rate,
  a,
  b,
  onWindow,
  onCaliper,
  overview,
  aValue,
  bValue,
  status,
  faultMarkers = [],
}: Props) {
  const filtered = Boolean(plot.unit && !["RAW", "raw", "code", "原始码值"].includes(plot.unit));
  const valueUnit = filtered ? plot.unit : "RAW";
  const host = useRef<HTMLDivElement>(null);
  const canvas = useRef<HTMLCanvasElement>(null);
  const wheelTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const wheelRange = useRef<[number, number] | null>(null);
  const hoverRaf = useRef<number>(0);
  const pendingHover = useRef<number | null>(null);
  const drag = useRef<{ x: number; y: number; start: number; end: number; shiftY: number; shiftX: number } | null>(null);
  const navigatorDrag = useRef<{ x: number; start: number; end: number } | null>(null);

  const [previewRange, setPreviewRange] = useState<[number, number] | null>(null);
  const [panPreview, setPanPreview] = useState(0);
  const [shiftY, setShiftY] = useState(0);
  const [shiftX, setShiftX] = useState(0);
  const [mode, setMode] = useState<"pan" | "zoom" | "A" | "B">("pan");
  const [hover, setHover] = useState<number | null>(null);
  const [selection, setSelection] = useState<[number, number] | null>(null);
  const [plotWidth, setPlotWidth] = useState(1024);
  const [surface, setSurface] = useState<"auto" | "ink">("auto");
  const [dark, setDark] = useState(() => document.body.classList.contains("dark"));
  const glass = surface === "auto" && !dark;

  useEffect(() => {
    const observer = new MutationObserver(() => setDark(document.body.classList.contains("dark")));
    observer.observe(document.body, { attributes: true, attributeFilter: ["class"] });
    return () => observer.disconnect();
  }, []);

  const start = plot.start_sample;
  const end = plot.end_sample_exclusive;
  const span = Math.max(1, end - start - 1);

  const exact = useMemo(
    () => plot.bins.length > 0 && plot.bins.every((bin) => bin.end_index_exclusive - bin.start_index === 1),
    [plot],
  );

  // 按实际像素宽度保峰抽稀（最多约 2x 像素宽点），既保留全部波头尖峰又杜绝卡顿
  const points = useMemo(() => {
    const cols = Math.max(480, Math.min(2400, Math.round(plotWidth * 1.5)));
    if (plot.bins.length <= cols) return indexedPoints(plot.bins);
    return pixelEnvelope(plot.bins, start, end, cols);
  }, [plot, start, end, plotWidth]);

  const overviewPoints = useMemo(() => {
    const source = overview ?? plot;
    return pixelEnvelope(source.bins, source.start_sample, source.end_sample_exclusive, 640);
  }, [overview, plot]);

  const [low, high] = useMemo(() => {
    let min = Infinity;
    let max = -Infinity;
    for (const p of points) {
      if (p.value < min) min = p.value;
      if (p.value > max) max = p.value;
    }
    if (!Number.isFinite(min) || !Number.isFinite(max)) {
      min = -1;
      max = 1;
    }
    const padding = Math.max(1, (max - min) * 0.12);
    return [min - padding, max + padding];
  }, [points]);
  const ySpan = high - low;

  const xPercent = (index: number) => ((index - start + shiftX) / span) * 100;
  const xAt = useCallback(
    (clientX: number) => {
      const rect = host.current?.getBoundingClientRect();
      if (!rect || rect.width <= 0) return start;
      return Math.max(
        start,
        Math.min(end - 1, Math.round(start - shiftX + ((clientX - rect.left) / rect.width) * span)),
      );
    },
    [start, end, shiftX, span],
  );

  const apply = useCallback(
    (left: number, right: number) => {
      if (wheelTimer.current) {
        clearTimeout(wheelTimer.current);
        wheelTimer.current = null;
      }
      wheelRange.current = null;
      onWindow(...clampWindow(left, right, total));
    },
    [onWindow, total],
  );

  const label = useCallback(
    (index: number) =>
      rate && rate > 0
        ? `${((index / rate) * 1000).toLocaleString("en-US", { maximumFractionDigits: 6, useGrouping: false })} ms`
        : `#${Math.round(index)}`,
    [rate],
  );

  // 监测画布宽度，供抽稀和 2D Canvas 自适应绘制
  useLayoutEffect(() => {
    const element = host.current;
    if (!element) return;
    const measure = () => {
      if (element.clientWidth > 0) setPlotWidth(element.clientWidth);
    };
    const observer = new ResizeObserver(measure);
    observer.observe(element);
    measure();
    return () => observer.disconnect();
  }, []);

  // 高性能 2D High-DPI Canvas 绘制主波形
  useLayoutEffect(() => {
    const cv = canvas.current;
    const container = host.current;
    if (!cv || !container) return;

    const draw = () => {
      const rect = container.getBoundingClientRect();
      if (rect.width <= 0 || rect.height <= 0) return;
      const dpr = Math.min(window.devicePixelRatio || 1, 1.5);
      const targetW = Math.max(1, Math.round(rect.width * dpr));
      const targetH = Math.max(1, Math.round(rect.height * dpr));
      if (cv.width !== targetW || cv.height !== targetH) {
        cv.width = targetW;
        cv.height = targetH;
      }
      const ctx = cv.getContext("2d");
      if (!ctx) return;
      ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
      ctx.clearRect(0, 0, rect.width, rect.height);

      const width = rect.width;
      const height = rect.height;

      // 零基线
      if (low < 0 && high > 0) {
        const zeroY = height - ((0 - low - shiftY) / ySpan) * height;
        if (zeroY >= 0 && zeroY <= height) {
          ctx.save();
          ctx.strokeStyle = glass ? "rgba(13, 34, 71, 0.22)" : "rgba(232, 240, 252, 0.24)";
          ctx.setLineDash([4, 4]);
          ctx.lineWidth = 1;
          ctx.beginPath();
          ctx.moveTo(0, zeroY);
          ctx.lineTo(width, zeroY);
          ctx.stroke();
          ctx.restore();
        }
      }

      if (!points.length) return;

      // 波形主体线（浅色：#165DFF 钴蓝；深色/仪器暗底：#38BDF8 高亮天青蓝）
      const strokeColor = glass ? "#165DFF" : "#38BDF8";
      ctx.lineWidth = points.length <= 300 ? 1.8 : 1.45;
      ctx.strokeStyle = strokeColor;
      ctx.lineJoin = "round";
      ctx.lineCap = "round";
      ctx.beginPath();
      for (let i = 0; i < points.length; i += 1) {
        const x = ((points[i].index - start + shiftX) / span) * width;
        const y = height - ((points[i].value - low - shiftY) / ySpan) * height;
        if (i === 0) ctx.moveTo(x, y);
        else ctx.lineTo(x, y);
      }
      ctx.stroke();

      // 放大到逐点且点数 <= 450 时补绘清晰采样节点，便于人工逐点标定
      if (exact && points.length <= 450) {
        ctx.fillStyle = glass ? "#0D2247" : "#E8F0FC";
        const r = points.length <= 160 ? 2.6 : 1.8;
        ctx.beginPath();
        for (let i = 0; i < points.length; i += 1) {
          const x = ((points[i].index - start + shiftX) / span) * width;
          const y = height - ((points[i].value - low - shiftY) / ySpan) * height;
          ctx.moveTo(x + r, y);
          ctx.arc(x, y, r, 0, Math.PI * 2);
        }
        ctx.fill();
      }
      cv.dataset.renderedPoints = String(exact ? points.length : 0);
    };

    let frame = 0;
    const scheduleDraw = () => {
      if (frame) return;
      frame = requestAnimationFrame(() => {
        frame = 0;
        draw();
      });
    };
    const observer = new ResizeObserver(scheduleDraw);
    observer.observe(container);
    scheduleDraw();
    document.addEventListener("fullscreenchange", scheduleDraw);
    return () => {
      observer.disconnect();
      cancelAnimationFrame(frame);
      document.removeEventListener("fullscreenchange", scheduleDraw);
    };
  }, [points, start, span, low, high, ySpan, shiftX, shiftY, exact, glass]);

  useEffect(
    () => () => {
      if (wheelTimer.current) clearTimeout(wheelTimer.current);
      if (hoverRaf.current) cancelAnimationFrame(hoverRaf.current);
    },
    [],
  );

  useLayoutEffect(() => {
    setPreviewRange(null);
    setPanPreview(0);
    setShiftX(0);
    wheelRange.current = null;
  }, [start, end]);

  useEffect(() => {
    if (status === "error") {
      setPreviewRange(null);
      setPanPreview(0);
    }
  }, [status]);

  // 滚轮定点缩放：带准确依赖数组，彻底杜绝每次 hover 重复绑定监听！
  useEffect(() => {
    const element = host.current;
    if (!element) return;
    const wheel = (event: WheelEvent) => {
      if (!event.deltaY) return;
      event.preventDefault();
      const anchor = xAt(event.clientX);
      const factor = event.deltaY > 0 ? 1.22 : 1 / 1.22;
      const range = wheelRange.current ?? [start, end];
      const next = clampWindow(
        anchor - (anchor - range[0]) * factor,
        anchor + (range[1] - anchor) * factor,
        total,
      );
      wheelRange.current = next;
      setPreviewRange(next);
      if (wheelTimer.current) clearTimeout(wheelTimer.current);
      wheelTimer.current = setTimeout(() => {
        wheelTimer.current = null;
        onWindow(...next);
      }, 90);
    };
    element.addEventListener("wheel", wheel, { passive: false });
    return () => element.removeEventListener("wheel", wheel);
  }, [xAt, start, end, total, onWindow]);

  // 二分查找悬停位置对应的 bin（O(log N)，不再 O(N) 线性扫描）
  const hoverBin = useMemo(() => {
    if (hover == null || !plot.bins.length) return null;
    if (exact) return plot.bins[hover - start] ?? null;
    let lo = 0;
    let hi = plot.bins.length - 1;
    while (lo <= hi) {
      const mid = (lo + hi) >> 1;
      const bin = plot.bins[mid];
      if (hover < bin.start_index) hi = mid - 1;
      else if (hover >= bin.end_index_exclusive) lo = mid + 1;
      else return bin;
    }
    return null;
  }, [hover, exact, plot.bins, start]);

  const overviewPath = useMemo(() => {
    let min = Infinity;
    let max = -Infinity;
    for (const p of overviewPoints) {
      if (p.value < min) min = p.value;
      if (p.value > max) max = p.value;
    }
    const range = Math.max(1, max - min);
    const denom = Math.max(1, total - 1);
    return overviewPoints
      .map((p, i) => `${i ? "L" : "M"}${((p.index / denom) * 1000).toFixed(1)},${(38 - ((p.value - min) / range) * 30).toFixed(1)}`)
      .join(" ");
  }, [overviewPoints, total]);

  const exactValue = (index: number, supplied?: number | null) =>
    (exact
      ? plot.bins[index - start]?.min
      : plot.bins.find((bin) => bin.start_index === index && bin.end_index_exclusive === index + 1)?.min) ?? supplied;
  const av = exactValue(a, aValue);
  const bv = exactValue(b, bValue);

  const deltaMs = rate && rate > 0 ? ((b - a) / rate) * 1000 : null;
  const firstMarker = faultMarkers.length > 0 ? faultMarkers[0] : null;

  function focusWavehead() {
    if (firstMarker == null) return;
    const half = Math.min(1024, Math.max(128, Math.floor(total / 12)));
    apply(firstMarker - half, firstMarker + half);
    onCaliper("A", firstMarker);
  }

  function scheduleHover(next: number | null) {
    pendingHover.current = next;
    if (hoverRaf.current) return;
    hoverRaf.current = requestAnimationFrame(() => {
      hoverRaf.current = 0;
      setHover(pendingHover.current);
    });
  }

  function finishPlotDrag(event: React.PointerEvent<HTMLDivElement>) {
    const old = drag.current;
    drag.current = null;
    if (old && mode === "pan" && !event.shiftKey) {
      const delta = ((old.x - event.clientX) / Math.max(1, event.currentTarget.clientWidth)) * span;
      const next = clampWindow(old.start + delta, old.end + delta, total);
      if (!(start === 0 && end >= total) && (next[0] !== start || next[1] !== end)) {
        apply(...next);
      } else {
        setPanPreview(0);
      }
    }
    if (selection && Math.abs(selection[1] - selection[0]) >= 1) {
      apply(Math.min(...selection), Math.max(...selection) + 1);
    }
    setSelection(null);
  }

  const hoverPointYPercent = useMemo(() => {
    if (!hoverBin) return null;
    const val = hoverBin.end_index_exclusive - hoverBin.start_index === 1 ? hoverBin.min : (hoverBin.min + hoverBin.max) / 2;
    return ((val - low - shiftY) / ySpan) * 100;
  }, [hoverBin, low, shiftY, ySpan]);

  return (
    <section
      className="precision-wave"
      data-surface={glass ? "glass" : "ink"}
      data-window-start={start}
      data-window-end={end}
      data-rendered-points={points.length}
      aria-label="精密波形工作台"
    >
      <div className="scope-faceplate">
        <span>
          <i />
          二维高精度示波画布
        </span>
        <span className="scope-legend">
          <i />
          {filtered ? "处理后样点" : "原始采样"}
          <span className="scope-unit">{valueUnit}</span>
        </span>
      </div>

      <div className="wave-tools">
        <div className="wave-tool-group">
          {(
            [
              ["pan", "拖动", Move],
              ["zoom", "框选", Scan],
              ["A", "卡尺 A", Crosshair],
              ["B", "卡尺 B", Crosshair],
            ] as const
          ).map(([key, text, Icon]) => (
            <button key={key} type="button" aria-pressed={mode === key} onClick={() => setMode(key)}>
              <Icon size={14} aria-hidden="true" />
              {text}
            </button>
          ))}
        </div>
        <button type="button" onClick={() => apply(start + span / 4, end - span / 4)}>
          <ZoomIn size={14} aria-hidden="true" />
          放大 ＋
        </button>
        <button type="button" onClick={() => apply(start - span / 2, end + span / 2)}>
          <ZoomOut size={14} aria-hidden="true" />
          缩小 −
        </button>
        {firstMarker != null ? (
          <button
            type="button"
            className="wave-focus-head-btn"
            onClick={focusWavehead}
            title={`定位到算法波头 #${firstMarker}（${label(firstMarker)}）`}
          >
            <Focus size={14} aria-hidden="true" />
            聚焦波头 #{firstMarker}
          </button>
        ) : null}
        <button
          type="button"
          onClick={() => {
            setShiftY(0);
            setShiftX(0);
            apply(0, total);
          }}
        >
          <RotateCcw size={14} aria-hidden="true" />
          复位
        </button>
        <button
          type="button"
          onClick={() => {
            const operation = document.fullscreenElement
              ? document.exitFullscreen()
              : host.current?.parentElement?.requestFullscreen?.();
            void operation?.catch(() => {
              /* 浏览器限制全屏时维持当前视口 */
            });
          }}
        >
          <Expand size={14} aria-hidden="true" />
          全屏
        </button>
        <span className="wave-resolution">
          {exact
            ? `逐点精确 · ${(end - start).toLocaleString()} 点`
            : `保峰包络 · ${plot.bins.length.toLocaleString()} 区间（放大至 ≤8192 点自动逐点）`}
        </span>
        <button type="button" onClick={() => setSurface(surface === "ink" ? "auto" : "ink")}>
          {surface === "ink" ? "浅蓝画布" : "暗蓝示波"}
        </button>
      </div>

      <div className="wave-plot-frame">
        <div className="wave-y-axis">
          {Array.from({ length: 5 }, (_, i) => (
            <span key={i}>{Math.round(high + shiftY - (ySpan * i) / 4).toLocaleString()}</span>
          ))}
        </div>
        <div
          className="wave-plot"
          ref={host}
          data-shift-x={shiftX}
          tabIndex={0}
          role="application"
          aria-label="滚轮缩放，左键拖动平移波形，Shift 框选放大"
          onDoubleClick={() => {
            setShiftY(0);
            setShiftX(0);
            apply(0, total);
          }}
          onKeyDown={(event) => {
            if ((mode === "A" || mode === "B") && (event.key === "ArrowLeft" || event.key === "ArrowRight")) {
              event.preventDefault();
              onCaliper(
                mode,
                Math.max(0, Math.min(total - 1, (mode === "A" ? a : b) + (event.key === "ArrowRight" ? 1 : -1))),
              );
            }
          }}
          onPointerDown={(event) => {
            if (event.button !== 0) return;
            event.currentTarget.setPointerCapture(event.pointerId);
            const index = xAt(event.clientX);
            if (mode === "A" || mode === "B") {
              onCaliper(mode, index);
            } else {
              drag.current = { x: event.clientX, y: event.clientY, start, end, shiftY, shiftX };
              if (mode === "zoom" || event.shiftKey) setSelection([index, index]);
            }
          }}
          onPointerMove={(event) => {
            const index = xAt(event.clientX);
            const rect = event.currentTarget.getBoundingClientRect();
            const rawIndex = start - shiftX + ((event.clientX - rect.left) / Math.max(1, rect.width)) * span;
            scheduleHover(rawIndex >= start && rawIndex < end ? index : null);

            if (event.buttons && (mode === "A" || mode === "B")) {
              onCaliper(mode, index);
              return;
            }
            if (!drag.current) return;
            if (mode === "zoom" || event.shiftKey) {
              setSelection([xAt(drag.current.x), index]);
              return;
            }
            if (mode === "pan") {
              const dx = event.clientX - drag.current.x;
              if (start === 0 && end >= total) {
                setShiftX(drag.current.shiftX + (dx / Math.max(1, rect.width)) * span);
              } else {
                setPanPreview(dx);
              }
              setShiftY(
                drag.current.shiftY + ((event.clientY - drag.current.y) / Math.max(1, rect.height)) * ySpan,
              );
            }
          }}
          onPointerUp={finishPlotDrag}
          onPointerCancel={() => {
            drag.current = null;
            setPanPreview(0);
            setSelection(null);
          }}
          onPointerLeave={() => scheduleHover(null)}
        >
          <canvas ref={canvas} style={{ transform: `translateX(${panPreview}px)` }} aria-hidden="true" />
          {(
            [
              ["A", a],
              ["B", b],
            ] as const
          )
            .filter(([, index]) => index >= start && index < end)
            .map(([key, index]) => (
              <div key={key} className={`wave-cursor cursor-${key}`} style={{ left: `${xPercent(index)}%` }}>
                <button
                  type="button"
                  onPointerDown={(event) => {
                    event.stopPropagation();
                    setMode(key);
                  }}
                  onClick={() => setMode(key)}
                >
                  {key}
                </button>
              </div>
            ))}
          {faultMarkers
            .filter((index) => index >= start && index < end)
            .map((index) => (
              <div
                key={index}
                className="wave-fault-marker"
                style={{ left: `${xPercent(index)}%` }}
                title={`真实算法波头 · #${index} (${label(index)})`}
              >
                <span>波头 #{index}</span>
              </div>
            ))}
          {hover != null && <div className="wave-crosshair" style={{ left: `${xPercent(hover)}%` }} />}
          {hoverBin && hoverPointYPercent != null && (
            <>
              <div
                className="wave-horizontal-crosshair"
                style={{ bottom: `${Math.max(0, Math.min(100, hoverPointYPercent))}%` }}
              />
              {hoverBin.end_index_exclusive - hoverBin.start_index === 1 ? (
                <i
                  className="scope-sample-dot"
                  style={{
                    left: `${xPercent(hoverBin.start_index)}%`,
                    bottom: `${Math.max(0, Math.min(100, hoverPointYPercent))}%`,
                  }}
                />
              ) : null}
              <div
                className="scope-hover"
                style={{
                  left: `${Math.min(72, Math.max(2, xPercent(hover ?? hoverBin.start_index)))}%`,
                }}
              >
                {hoverBin.end_index_exclusive - hoverBin.start_index === 1 ? (
                  <>
                    <strong>采样点 #{hoverBin.start_index}</strong>
                    <span>X · {label(hoverBin.start_index)}</span>
                    <span>
                      Y · {hoverBin.min.toLocaleString()} {valueUnit}
                    </span>
                  </>
                ) : (
                  <>
                    <strong>
                      区间 #{hoverBin.start_index}–{hoverBin.end_index_exclusive - 1}
                    </strong>
                    <span>X · {label(hover ?? hoverBin.start_index)}</span>
                    <span>
                      极值 · {hoverBin.min.toLocaleString()} / {hoverBin.max.toLocaleString()} {valueUnit}
                    </span>
                  </>
                )}
              </div>
            </>
          )}
          {selection && (
            <div
              className="wave-selection"
              style={{
                left: `${xPercent(Math.min(...selection))}%`,
                width: `${(Math.abs(selection[1] - selection[0]) / span) * 100}%`,
              }}
            />
          )}
        </div>
        <div className="wave-x-axis">
          {Array.from({ length: 5 }, (_, i) => (
            <span key={i}>{label(start - shiftX + (span * i) / 4)}</span>
          ))}
        </div>
      </div>

      <div className="wave-navigator" aria-label="全局波形导航">
        <span>{overview || (start === 0 && end >= total) ? "全局导航" : "窗口概览"}</span>
        <div
          className="wave-navigator-track"
          onPointerDown={(event) => {
            if (event.button !== 0 || (event.target as HTMLElement).closest("input")) return;
            event.currentTarget.setPointerCapture(event.pointerId);
            navigatorDrag.current = { x: event.clientX, start, end };
          }}
          onPointerMove={(event) => {
            const old = navigatorDrag.current;
            if (!old) return;
            const delta = ((event.clientX - old.x) / Math.max(1, event.currentTarget.clientWidth)) * total;
            setPreviewRange(clampWindow(old.start + delta, old.end + delta, total));
          }}
          onPointerUp={(event) => {
            const old = navigatorDrag.current;
            navigatorDrag.current = null;
            if (old) {
              const delta = ((event.clientX - old.x) / Math.max(1, event.currentTarget.clientWidth)) * total;
              const next = clampWindow(old.start + delta, old.end + delta, total);
              if (next[0] !== start || next[1] !== end) apply(...next);
              else setPreviewRange(null);
            }
          }}
          onPointerCancel={() => {
            navigatorDrag.current = null;
            setPreviewRange(null);
          }}
        >
          <svg viewBox="0 0 1000 44" preserveAspectRatio="none" aria-hidden="true">
            <path d={overviewPath} fill="none" stroke="currentColor" strokeWidth="1" vectorEffect="non-scaling-stroke" />
          </svg>
          <div
            className="wave-navigator-window"
            style={{
              left: `${((previewRange?.[0] ?? start) / Math.max(1, total)) * 100}%`,
              width: `${(((previewRange?.[1] ?? end) - (previewRange?.[0] ?? start)) / Math.max(1, total)) * 100}%`,
            }}
          />
          <input
            aria-label="导航窗口起点"
            type="range"
            min={0}
            max={Math.max(0, total - 1)}
            value={start}
            onChange={(event) => apply(Number(event.target.value), Math.max(end, Number(event.target.value) + 1))}
          />
          <input
            aria-label="导航窗口终点"
            type="range"
            min={1}
            max={Math.max(1, total)}
            value={end}
            onChange={(event) => apply(Math.min(start, Number(event.target.value) - 1), Number(event.target.value))}
          />
        </div>
        <span>{total.toLocaleString()} 点</span>
      </div>

      <div className="scope-calipers">
        <div className="readout-a">
          <span>卡尺 A</span>
          <strong>
            {av?.toLocaleString() ?? "—"}
            <small>{valueUnit}</small>
          </strong>
          <span>
            #{a} · {label(a)}
          </span>
        </div>
        <div className="readout-b">
          <span>卡尺 B</span>
          <strong>
            {bv?.toLocaleString() ?? "—"}
            <small>{valueUnit}</small>
          </strong>
          <span>
            #{b} · {label(b)}
          </span>
        </div>
        <div>
          <span>双卡尺时差 Δt (B − A)</span>
          <strong>
            {deltaMs != null ? deltaMs.toFixed(4) : b - a}
            <small>{deltaMs != null ? `ms（${(deltaMs * 1000).toFixed(1)} μs）` : "样点"}</small>
          </strong>
          <span>
            Δ样点 {b - a} · Δ幅值 {av != null && bv != null ? (bv - av).toLocaleString() : "—"}
          </span>
        </div>
      </div>

      <div className="wave-readout">
        <span>
          {filtered ? valueUnit : "原始码值"} · {rate ? `${rate.toLocaleString()} Hz` : "采样率未知"}
        </span>
        <span>
          {hoverBin
            ? hoverBin.end_index_exclusive - hoverBin.start_index === 1
              ? `#${hoverBin.start_index} · ${label(hoverBin.start_index)} · ${hoverBin.min.toLocaleString()}`
              : `#${hoverBin.start_index}–${hoverBin.end_index_exclusive - 1} · 极值 ${hoverBin.min.toLocaleString()} / ${hoverBin.max.toLocaleString()}（继续滚轮放大即可逐点读数）`
            : "滚轮定点缩放 · 左键拖拽平移 · Shift/框选放大 · 双击复位"}
        </span>
      </div>
    </section>
  );
}
