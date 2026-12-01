import React, { useEffect, useMemo, useRef, useState } from "react";
import { Crosshair, Lock, Maximize2, RotateCcw, ZoomIn, ZoomOut } from "lucide-react";
import {
  computeTransientRoi75k,
  deriveD1AndEnvelope75k,
  smoothSignalZeroPhase,
  type HorizontalAxisMode,
  type StudioFaultRecord,
  type StudioWaveformRecord,
  type ThemeMode,
  type TransientRoiSpanUs,
} from "./dsp75k";

export type OscFilterMode = "raw" | "d1" | "envelope" | "overlay";

interface PrecisionCanvasOscilloscopeProps {
  primaryWaveform: StudioWaveformRecord;
  primarySamples: Float32Array;
  pairedWaveform?: StudioWaveformRecord | null;
  pairedSamples?: Float32Array | null;
  linkedFault?: StudioFaultRecord | null;
  filterMode: OscFilterMode;
  theme: ThemeMode;
  xAxisMode: HorizontalAxisMode;
  smoothEnabled: boolean;
  roiSpanUs?: TransientRoiSpanUs;
  /** 仅在开启「人工校验」模式时解锁波头游标拖拽；默认锁定防误触 */
  manualCalibrating: boolean;
  cursorT1Us: number;
  cursorT2Us: number;
  onCursorChange: (t1Us: number, t2Us: number) => void;
}

const PAD_LEFT = 56;
const PAD_RIGHT = 18;
const PAD_TOP = 26;
const PAD_BOTTOM = 28;
const TRACK_GAP = 24;

function clamp(v: number, lo: number, hi: number): number {
  return v < lo ? lo : v > hi ? hi : v;
}

function formatAxisUs(absUs: number, anchorOffsetUs: number, spanUs: number): string {
  const relUs = absUs - anchorOffsetUs;
  if (spanUs <= 2500 && Math.abs(relUs) <= 4500) {
    const sign = relUs >= 0 ? "+" : "";
    return `${sign}${relUs.toFixed(spanUs < 20 ? 1 : 0)}μs`;
  }
  return `${(absUs / 1000).toFixed(spanUs < 5000 ? 2 : 1)}ms`;
}

/**
 * 真实全量 Float32Array 驱动的 2D 精密 Canvas 示波器：
 * - 每像素 Min-Max 包络抽稀保证 75,000 点 60 FPS 满帧；
 * - 顶部 M/T1 与 N/T2 标签水平碰撞推开，测距角标停靠轨道右下角零遮挡；
 * - 仅在 manualCalibrating === true 时允许拖拽波头游标，默认只读锁定防误触。
 */
export const PrecisionCanvasOscilloscope: React.FC<PrecisionCanvasOscilloscopeProps> = ({
  primaryWaveform,
  primarySamples,
  pairedWaveform,
  pairedSamples = null,
  linkedFault,
  filterMode,
  theme,
  xAxisMode,
  smoothEnabled,
  roiSpanUs = 350,
  manualCalibrating,
  cursorT1Us,
  cursorT2Us,
  onCursorChange,
}) => {
  const containerRef = useRef<HTMLDivElement>(null);
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const minimapRef = useRef<HTMLCanvasElement>(null);

  const [zoomLabel, setZoomLabel] = useState("1×");
  const [hoverInfo, setHoverInfo] = useState<{
    absUs: number;
    relUs: number;
    absPt: number;
    valA: number;
    valB: number | null;
  } | null>(null);

  const sampleRateMhz = Math.max(0.05, primaryWaveform.sampleRateMhz || 1.25);
  const totalSamples = Math.max(2, primarySamples.length);
  const totalDurationUs = Math.max(1, (totalSamples - 1) / sampleRateMhz);
  const anchorOffsetUs = primaryWaveform.anchorOffsetUs;

  const buffers = useMemo(() => {
    const rawA = smoothEnabled ? smoothSignalZeroPhase(primarySamples, 4, 1) : primarySamples;
    const rawB =
      pairedSamples && pairedSamples.length > 1
        ? smoothEnabled
          ? smoothSignalZeroPhase(pairedSamples, 4, 1)
          : pairedSamples
        : null;

    const derivA = deriveD1AndEnvelope75k(rawA);
    const derivB = rawB ? deriveD1AndEnvelope75k(rawB) : null;
    const roi = computeTransientRoi75k(primarySamples, sampleRateMhz, roiSpanUs, anchorOffsetUs);

    return {
      rawA,
      d1A: derivA.d1,
      envA: derivA.env,
      rawB,
      d1B: derivB?.d1 ?? null,
      envB: derivB?.env ?? null,
      roi,
    };
  }, [primarySamples, pairedSamples, smoothEnabled, sampleRateMhz, roiSpanUs, anchorOffsetUs]);

  const stateRef = useRef({
    viewStartUs: buffers.roi.startUs,
    viewEndUs: buffers.roi.endUs,
    t1AbsUs: anchorOffsetUs + cursorT1Us,
    t2AbsUs: anchorOffsetUs + cursorT2Us,
    hoverAbsUs: null as number | null,
    dragMode: null as null | "pan" | "t1" | "t2",
    dragStartX: 0,
    dragOriginStart: buffers.roi.startUs,
    dragOriginEnd: buffers.roi.endUs,
    dirty: true,
  });

  const propsRef = useRef({
    primaryWaveform,
    pairedWaveform,
    linkedFault,
    filterMode,
    theme,
    xAxisMode,
    sampleRateMhz,
    totalDurationUs,
    anchorOffsetUs,
    manualCalibrating,
    buffers,
    onCursorChange,
  });
  propsRef.current = {
    primaryWaveform,
    pairedWaveform,
    linkedFault,
    filterMode,
    theme,
    xAxisMode,
    sampleRateMhz,
    totalDurationUs,
    anchorOffsetUs,
    manualCalibrating,
    buffers,
    onCursorChange,
  };

  const rafRef = useRef<number>(0);

  const scheduleDraw = () => {
    stateRef.current.dirty = true;
    if (!rafRef.current) {
      rafRef.current = requestAnimationFrame(renderFrame);
    }
  };

  const updateZoomReadout = (spanUs: number) => {
    const ratio = totalDurationUs / Math.max(1, spanUs);
    setZoomLabel(ratio >= 10 ? `${Math.round(ratio)}×` : `${ratio.toFixed(1)}×`);
  };

  useEffect(() => {
    stateRef.current.t1AbsUs = anchorOffsetUs + cursorT1Us;
    stateRef.current.t2AbsUs = anchorOffsetUs + cursorT2Us;
    scheduleDraw();
  }, [cursorT1Us, cursorT2Us, anchorOffsetUs]);

  useEffect(() => {
    stateRef.current.viewStartUs = buffers.roi.startUs;
    stateRef.current.viewEndUs = buffers.roi.endUs;
    updateZoomReadout(buffers.roi.endUs - buffers.roi.startUs);
    scheduleDraw();
  }, [primaryWaveform.id, pairedWaveform?.id, roiSpanUs, buffers.roi.startUs, buffers.roi.endUs]);

  useEffect(() => {
    scheduleDraw();
  }, [filterMode, linkedFault, theme, xAxisMode, smoothEnabled, manualCalibrating, buffers]);

  const sampleAtAbsUs = (arr: Float32Array, absUs: number, durUs: number): number => {
    if (arr.length === 0) return 0;
    const idx = clamp((absUs / Math.max(1, durUs)) * (arr.length - 1), 0, arr.length - 1);
    const i0 = Math.floor(idx);
    const i1 = Math.min(arr.length - 1, i0 + 1);
    const frac = idx - i0;
    return arr[i0] * (1 - frac) + arr[i1] * frac;
  };

  const drawTraceFast = (
    ctx: CanvasRenderingContext2D,
    arr: Float32Array,
    durUs: number,
    plotX: number,
    plotY: number,
    plotW: number,
    plotH: number,
    viewStartUs: number,
    viewEndUs: number,
    yScale: number,
    strokeStyle: string,
    lineWidth: number,
    showSampleDots: boolean,
  ) => {
    if (arr.length < 2) return;
    const midY = plotY + plotH * 0.5;
    const iStart = Math.max(0, Math.floor((viewStartUs / durUs) * (arr.length - 1)));
    const iEnd = Math.min(arr.length - 1, Math.ceil((viewEndUs / durUs) * (arr.length - 1)));
    const visibleSamples = iEnd - iStart + 1;
    const usSpan = Math.max(0.5, viewEndUs - viewStartUs);

    ctx.beginPath();
    ctx.strokeStyle = strokeStyle;
    ctx.lineWidth = lineWidth;
    ctx.lineJoin = "round";

    if (visibleSamples <= plotW * 1.6) {
      for (let i = iStart; i <= iEnd; i++) {
        const us = (i / (arr.length - 1)) * durUs;
        const x = plotX + ((us - viewStartUs) / usSpan) * plotW;
        const y = clamp(midY - arr[i] * yScale, plotY + 2, plotY + plotH - 2);
        if (i === iStart) ctx.moveTo(x, y);
        else ctx.lineTo(x, y);
      }
      ctx.stroke();

      if (showSampleDots && visibleSamples < 140) {
        ctx.fillStyle = strokeStyle;
        for (let i = iStart; i <= iEnd; i++) {
          const us = (i / (arr.length - 1)) * durUs;
          const x = plotX + ((us - viewStartUs) / usSpan) * plotW;
          const y = clamp(midY - arr[i] * yScale, plotY + 2, plotY + plotH - 2);
          ctx.beginPath();
          ctx.arc(x, y, 2.1, 0, Math.PI * 2);
          ctx.fill();
        }
      }
    } else {
      const cols = Math.max(1, Math.floor(plotW));
      for (let c = 0; c < cols; c++) {
        const cStartUs = viewStartUs + (c / cols) * usSpan;
        const cEndUs = viewStartUs + ((c + 1) / cols) * usSpan;
        const s0 = Math.max(0, Math.floor((cStartUs / durUs) * (arr.length - 1)));
        const s1 = Math.min(arr.length - 1, Math.ceil((cEndUs / durUs) * (arr.length - 1)));
        let minV = arr[s0];
        let maxV = arr[s0];
        for (let k = s0 + 1; k <= s1; k++) {
          const v = arr[k];
          if (v < minV) minV = v;
          if (v > maxV) maxV = v;
        }
        const x = plotX + c + 0.5;
        const yMax = clamp(midY - maxV * yScale, plotY + 2, plotY + plotH - 2);
        const yMin = clamp(midY - minV * yScale, plotY + 2, plotY + plotH - 2);
        if (c === 0) {
          ctx.moveTo(x, yMax);
          ctx.lineTo(x, yMin);
        } else {
          ctx.lineTo(x, yMax);
          ctx.lineTo(x, yMin);
        }
      }
      ctx.stroke();
    }
  };

  const renderFrame = () => {
    rafRef.current = 0;
    const canvas = canvasRef.current;
    const container = containerRef.current;
    if (!canvas || !container) return;

    const st = stateRef.current;
    st.dirty = false;

    const {
      primaryWaveform: wfA,
      pairedWaveform: wfB,
      linkedFault: flt,
      filterMode: fMode,
      theme: curTheme,
      xAxisMode: curXAxis,
      sampleRateMhz: sr,
      totalDurationUs: durUs,
      anchorOffsetUs: curAnchorUs,
      manualCalibrating: isCalibrating,
      buffers: buf,
    } = propsRef.current;

    const isDark = curTheme === "dark";
    const rect = container.getBoundingClientRect();
    const w = Math.max(320, Math.floor(rect.width));
    const h = Math.max(220, Math.floor(rect.height));
    const dpr = Math.min(window.devicePixelRatio || 1, 2);

    if (canvas.width !== Math.floor(w * dpr) || canvas.height !== Math.floor(h * dpr)) {
      canvas.width = Math.floor(w * dpr);
      canvas.height = Math.floor(h * dpr);
    }

    const ctx = canvas.getContext("2d");
    if (!ctx) return;
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);

    ctx.fillStyle = isDark ? "#071020" : "#FFFFFF";
    ctx.fillRect(0, 0, w, h);

    const plotX = PAD_LEFT;
    const plotW = Math.max(120, w - PAD_LEFT - PAD_RIGHT);
    const hasPaired = Boolean(wfB && buf.rawB);

    const totalPlotH = h - PAD_TOP - PAD_BOTTOM;
    const trackH = hasPaired ? Math.floor((totalPlotH - TRACK_GAP) * 0.5) : totalPlotH;
    const trackAY = PAD_TOP;
    const trackBY = hasPaired ? PAD_TOP + trackH + TRACK_GAP : 0;

    const usSpan = Math.max(0.5, st.viewEndUs - st.viewStartUs);
    const usToX = (absUs: number) => plotX + ((absUs - st.viewStartUs) / usSpan) * plotW;

    const colorPrimary = isDark ? "#38BDF8" : "#0A35B8";
    const colorPaired = isDark ? "#2DD4BF" : "#046C62";
    const colorD1 = isDark ? "#FB7185" : "#BE123C";
    const colorEnvA = isDark ? "#22D3EE" : "#0E6BA8";
    const colorEnvB = isDark ? "#818CF8" : "#3730A3";

    const peakKaA = wfA.peakCurrentKa ?? 10;
    const peakKaB = wfB?.peakCurrentKa ?? peakKaA;

    const drawTrackBackdrop = (
      ty: number,
      th: number,
      title: string,
      accent: string,
      peakKa: number,
      algoRelUs: number,
      trackAnchorUs: number,
    ) => {
      ctx.fillStyle = isDark ? "#0A162B" : "#F4F8FF";
      ctx.fillRect(plotX, ty, plotW, th);
      ctx.strokeStyle = isDark ? "#1E3356" : "#C5D6EE";
      ctx.lineWidth = 1;
      ctx.strokeRect(plotX + 0.5, ty + 0.5, plotW - 1, th - 1);

      const levels = [-1, -0.5, 0, 0.5, 1];
      ctx.font = '10px "JetBrains Mono", "Cascadia Mono", monospace';
      ctx.textAlign = "right";
      ctx.textBaseline = "middle";

      for (const lv of levels) {
        const y = ty + th * 0.5 - lv * (th * 0.42);
        ctx.beginPath();
        ctx.strokeStyle =
          lv === 0
            ? isDark
              ? "#2A446E"
              : "#B7CAE6"
            : isDark
              ? "#142442"
              : "#E2ECFA";
        ctx.setLineDash(lv === 0 ? [] : [3, 3]);
        ctx.moveTo(plotX, Math.round(y) + 0.5);
        ctx.lineTo(plotX + plotW, Math.round(y) + 0.5);
        ctx.stroke();
        ctx.setLineDash([]);

        ctx.fillStyle = isDark ? "#8CA5CA" : "#536888";
        ctx.fillText((lv * peakKa).toFixed(1), plotX - 6, y);
      }

      const divs = 8;
      for (let i = 1; i < divs; i++) {
        const x = Math.round(plotX + (i / divs) * plotW) + 0.5;
        ctx.beginPath();
        ctx.strokeStyle = isDark ? "#142442" : "#E2ECFA";
        ctx.moveTo(x, ty);
        ctx.lineTo(x, ty + th);
        ctx.stroke();
      }

      const algoAbsUs = trackAnchorUs + algoRelUs;
      if (algoAbsUs >= st.viewStartUs && algoAbsUs <= st.viewEndUs) {
        const ax = Math.round(usToX(algoAbsUs)) + 0.5;
        ctx.beginPath();
        ctx.strokeStyle = isDark ? "rgba(251, 113, 133, 0.85)" : "rgba(190, 18, 60, 0.80)";
        ctx.lineWidth = 1.3;
        ctx.setLineDash([4, 3]);
        ctx.moveTo(ax, ty);
        ctx.lineTo(ax, ty + th);
        ctx.stroke();
        ctx.setLineDash([]);

        const absPt = Math.round(algoAbsUs * sr);
        const label = `波头 +${algoRelUs.toFixed(1)}μs (#${absPt.toLocaleString()})`;
        ctx.font = '600 10px "JetBrains Mono", "Cascadia Mono", monospace';
        const tw = ctx.measureText(label).width;
        const alignRight = ax + tw + 10 > plotX + plotW;
        ctx.fillStyle = isDark ? "#FDA4AF" : "#BE123C";
        ctx.textAlign = alignRight ? "right" : "left";
        ctx.textBaseline = "top";
        ctx.fillText(label, alignRight ? ax - 5 : ax + 5, ty + 5);
      }

      ctx.fillStyle = accent;
      ctx.font = '600 11px "Plus Jakarta Sans", "Noto Sans SC", sans-serif';
      ctx.textAlign = "left";
      ctx.textBaseline = "bottom";
      ctx.fillText(title, plotX, ty - 6);
    };

    drawTrackBackdrop(
      trackAY,
      trackH,
      `${wfA.terminal} · ${wfA.deviceName} (${wfA.lineName} ${wfA.phase}相 · ${buf.rawA.length.toLocaleString()}点 @ ${wfA.sampleRateLabel})`,
      colorPrimary,
      peakKaA,
      wfA.firstWaveUs,
      curAnchorUs,
    );

    const yScaleA = trackH * 0.36;
    ctx.save();
    ctx.beginPath();
    ctx.rect(plotX, trackAY, plotW, trackH);
    ctx.clip();

    if (fMode === "raw" || fMode === "overlay") {
      drawTraceFast(ctx, buf.rawA, durUs, plotX, trackAY, plotW, trackH, st.viewStartUs, st.viewEndUs, yScaleA, colorPrimary, 1.65, true);
    }
    if (fMode === "d1" || fMode === "overlay") {
      drawTraceFast(ctx, buf.d1A, durUs, plotX, trackAY, plotW, trackH, st.viewStartUs, st.viewEndUs, yScaleA * 0.9, colorD1, fMode === "d1" ? 1.55 : 1.15, false);
    }
    if (fMode === "envelope") {
      drawTraceFast(
        ctx,
        buf.rawA,
        durUs,
        plotX,
        trackAY,
        plotW,
        trackH,
        st.viewStartUs,
        st.viewEndUs,
        yScaleA,
        isDark ? "rgba(56, 189, 248, 0.32)" : "rgba(10, 53, 184, 0.28)",
        1.1,
        false,
      );
      drawTraceFast(ctx, buf.envA, durUs, plotX, trackAY, plotW, trackH, st.viewStartUs, st.viewEndUs, yScaleA, colorEnvA, 1.85, false);
    }
    ctx.restore();

    if (hasPaired && wfB && buf.rawB && buf.d1B && buf.envB) {
      const durUsB = Math.max(1, (buf.rawB.length - 1) / Math.max(0.05, wfB.sampleRateMhz || sr));
      drawTrackBackdrop(
        trackBY,
        trackH,
        `${wfB.terminal} · ${wfB.deviceName} (${wfB.lineName} ${wfB.phase}相 · 对端同步)`,
        colorPaired,
        peakKaB,
        wfB.firstWaveUs,
        curAnchorUs,
      );
      const yScaleB = trackH * 0.36;
      ctx.save();
      ctx.beginPath();
      ctx.rect(plotX, trackBY, plotW, trackH);
      ctx.clip();

      if (fMode === "raw" || fMode === "overlay") {
        drawTraceFast(ctx, buf.rawB, durUsB, plotX, trackBY, plotW, trackH, st.viewStartUs, st.viewEndUs, yScaleB, colorPaired, 1.65, true);
      }
      if (fMode === "d1" || fMode === "overlay") {
        drawTraceFast(ctx, buf.d1B, durUsB, plotX, trackBY, plotW, trackH, st.viewStartUs, st.viewEndUs, yScaleB * 0.9, colorD1, fMode === "d1" ? 1.55 : 1.15, false);
      }
      if (fMode === "envelope") {
        drawTraceFast(
          ctx,
          buf.rawB,
          durUsB,
          plotX,
          trackBY,
          plotW,
          trackH,
          st.viewStartUs,
          st.viewEndUs,
          yScaleB,
          isDark ? "rgba(45, 212, 191, 0.32)" : "rgba(4, 108, 98, 0.28)",
          1.1,
          false,
        );
        drawTraceFast(ctx, buf.envB, durUsB, plotX, trackBY, plotW, trackH, st.viewStartUs, st.viewEndUs, yScaleB, colorEnvB, 1.85, false);
      }
      ctx.restore();
    }

    const axisY = hasPaired ? trackBY + trackH : trackAY + trackH;
    ctx.font = '10px "JetBrains Mono", "Cascadia Mono", monospace';
    ctx.fillStyle = isDark ? "#9BB1D1" : "#3B4F6E";
    ctx.textAlign = "center";
    ctx.textBaseline = "top";

    const tickCount = 8;
    for (let i = 0; i <= tickCount; i++) {
      const f = i / tickCount;
      const absUs = st.viewStartUs + f * usSpan;
      const x = plotX + f * plotW;
      const txt =
        curXAxis === "time"
          ? formatAxisUs(absUs, curAnchorUs, usSpan)
          : `#${Math.round(absUs * sr).toLocaleString()}`;
      ctx.fillText(txt, x, axisY + 7);
    }

    const xT1 = usToX(st.t1AbsUs);
    const xT2 = usToX(st.t2AbsUs);
    const bandL = Math.max(plotX, Math.min(xT1, xT2));
    const bandR = Math.min(plotX + plotW, Math.max(xT1, xT2));
    if (bandR > bandL) {
      ctx.fillStyle = isDark ? "rgba(56, 189, 248, 0.09)" : "rgba(10, 53, 184, 0.065)";
      ctx.fillRect(bandL, trackAY, bandR - bandL, axisY - trackAY);
    }

    ctx.font = '600 10px "JetBrains Mono", "Cascadia Mono", monospace';
    const buildTag = (absUs: number, label: string, color: string) => {
      if (absUs < st.viewStartUs || absUs > st.viewEndUs) return null;
      const x = Math.round(usToX(absUs)) + 0.5;
      const relUs = absUs - curAnchorUs;
      const absPt = Math.round(absUs * sr);
      const lockMark = isCalibrating ? "⇄" : "";
      const text =
        curXAxis === "time"
          ? `${label}${lockMark} ${relUs.toFixed(1)}μs (#${absPt.toLocaleString()})`
          : `${label}${lockMark} #${absPt.toLocaleString()} (${relUs.toFixed(1)}μs)`;
      const tw = ctx.measureText(text).width + 12;
      const rx = clamp(x - tw * 0.5, plotX, plotX + plotW - tw);
      return { x, rx, tw, text, color };
    };

    const tag1 = buildTag(st.t1AbsUs, "M/T1", isDark ? "#2563EB" : "#1D4ED8");
    const tag2 = buildTag(st.t2AbsUs, "N/T2", isDark ? "#D97706" : "#B45309");

    if (tag1 && tag2) {
      const leftTag = tag1.x <= tag2.x ? tag1 : tag2;
      const rightTag = tag1.x <= tag2.x ? tag2 : tag1;
      const overlap = leftTag.rx + leftTag.tw + 8 - rightTag.rx;
      if (overlap > 0) {
        leftTag.rx = Math.max(plotX, leftTag.rx - overlap * 0.5);
        rightTag.rx = Math.min(plotX + plotW - rightTag.tw, leftTag.rx + leftTag.tw + 8);
      }
    }

    const drawCaliperLineAndTag = (tag: NonNullable<ReturnType<typeof buildTag>> | null) => {
      if (!tag) return;
      ctx.beginPath();
      ctx.strokeStyle = tag.color;
      ctx.lineWidth = isCalibrating ? 2.1 : 1.5;
      ctx.moveTo(tag.x, trackAY);
      ctx.lineTo(tag.x, axisY);
      ctx.stroke();

      ctx.fillStyle = tag.color;
      ctx.beginPath();
      ctx.roundRect(tag.rx, trackAY - 20, tag.tw, 17, 4);
      ctx.fill();
      ctx.fillStyle = "#FFFFFF";
      ctx.textAlign = "center";
      ctx.textBaseline = "middle";
      ctx.fillText(tag.text, tag.rx + tag.tw * 0.5, trackAY - 11.5);
    };

    drawCaliperLineAndTag(tag1);
    drawCaliperLineAndTag(tag2);

    if (st.hoverAbsUs !== null && st.hoverAbsUs >= st.viewStartUs && st.hoverAbsUs <= st.viewEndUs) {
      const hx = Math.round(usToX(st.hoverAbsUs)) + 0.5;
      ctx.beginPath();
      ctx.strokeStyle = isDark ? "rgba(226, 232, 240, 0.36)" : "rgba(15, 29, 51, 0.35)";
      ctx.lineWidth = 1;
      ctx.setLineDash([2, 2]);
      ctx.moveTo(hx, trackAY);
      ctx.lineTo(hx, axisY);
      ctx.stroke();
      ctx.setLineDash([]);

      const vA = sampleAtAbsUs(buf.rawA, st.hoverAbsUs, durUs);
      const yA = clamp(trackAY + trackH * 0.5 - vA * yScaleA, trackAY + 2, trackAY + trackH - 2);
      ctx.fillStyle = colorPrimary;
      ctx.beginPath();
      ctx.arc(hx, yA, 3.5, 0, Math.PI * 2);
      ctx.fill();

      if (hasPaired && buf.rawB) {
        const vB = sampleAtAbsUs(buf.rawB, st.hoverAbsUs, durUs);
        const yB = clamp(trackBY + trackH * 0.5 - vB * (trackH * 0.36), trackBY + 2, trackBY + trackH - 2);
        ctx.fillStyle = colorPaired;
        ctx.beginPath();
        ctx.arc(hx, yB, 3.5, 0, Math.PI * 2);
        ctx.fill();
      }
    }

    const mini = minimapRef.current;
    if (mini) {
      const mw = Math.max(200, Math.floor(mini.clientWidth));
      const mh = Math.max(26, Math.floor(mini.clientHeight));
      if (mini.width !== Math.floor(mw * dpr) || mini.height !== Math.floor(mh * dpr)) {
        mini.width = Math.floor(mw * dpr);
        mini.height = Math.floor(mh * dpr);
      }
      const mctx = mini.getContext("2d");
      if (mctx) {
        mctx.setTransform(dpr, 0, 0, dpr, 0, 0);
        mctx.fillStyle = isDark ? "#0B162B" : "#EEF4FD";
        mctx.fillRect(0, 0, mw, mh);
        drawTraceFast(
          mctx,
          buf.rawA,
          durUs,
          0,
          2,
          mw,
          mh - 4,
          0,
          durUs,
          (mh - 4) * 0.38,
          isDark ? "#38BDF8" : "#2563EB",
          1,
          false,
        );
        const wx0 = (st.viewStartUs / durUs) * mw;
        const wx1 = (st.viewEndUs / durUs) * mw;
        const boxW = Math.max(8, wx1 - wx0);
        mctx.fillStyle = isDark ? "rgba(251, 113, 133, 0.25)" : "rgba(225, 29, 72, 0.18)";
        mctx.fillRect(wx0, 0, boxW, mh);
        mctx.strokeStyle = isDark ? "#FB7185" : "#E11D48";
        mctx.lineWidth = 1.5;
        mctx.strokeRect(wx0 + 0.5, 0.5, boxW - 1, mh - 1);
      }
    }

    if (flt && flt.distanceAKm != null) {
      ctx.font = '600 11px "JetBrains Mono", "Cascadia Mono", monospace';
      const summary = `定位: 距M端 ${flt.distanceAKm.toFixed(3)} km · ${flt.nearestTower}`;
      const sw = ctx.measureText(summary).width + 16;
      const boxY = trackAY + trackH - 25;
      ctx.fillStyle = isDark ? "rgba(69, 10, 26, 0.92)" : "rgba(255, 241, 242, 0.96)";
      ctx.strokeStyle = isDark ? "rgba(251, 113, 133, 0.52)" : "rgba(190, 18, 60, 0.42)";
      ctx.lineWidth = 1;
      ctx.beginPath();
      ctx.roundRect(plotX + plotW - sw - 6, boxY, sw, 20, 4);
      ctx.fill();
      ctx.stroke();
      ctx.fillStyle = isDark ? "#FDA4AF" : "#BE123C";
      ctx.textAlign = "center";
      ctx.textBaseline = "middle";
      ctx.fillText(summary, plotX + plotW - sw * 0.5 - 6, boxY + 10);
    }
  };

  useEffect(() => {
    const el = containerRef.current;
    if (!el) return;
    const ro = new ResizeObserver(() => scheduleDraw());
    ro.observe(el);
    scheduleDraw();
    return () => {
      ro.disconnect();
      if (rafRef.current) cancelAnimationFrame(rafRef.current);
    };
  }, []);

  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    const onWheel = (e: WheelEvent) => {
      e.preventDefault();
      const rect = canvas.getBoundingClientRect();
      const plotW = Math.max(120, rect.width - PAD_LEFT - PAD_RIGHT);
      const localX = clamp(e.clientX - rect.left - PAD_LEFT, 0, plotW);
      const ratio = localX / plotW;

      const st = stateRef.current;
      const durUs = propsRef.current.totalDurationUs;
      const span = st.viewEndUs - st.viewStartUs;
      const anchorUs = st.viewStartUs + ratio * span;
      const zoomFactor = e.deltaY < 0 ? 0.72 : 1.38;
      const nextSpan = clamp(span * zoomFactor, Math.min(8, durUs), durUs);

      let nextStart = anchorUs - ratio * nextSpan;
      let nextEnd = nextStart + nextSpan;
      if (nextStart < 0) {
        nextStart = 0;
        nextEnd = nextSpan;
      }
      if (nextEnd > durUs) {
        nextEnd = durUs;
        nextStart = Math.max(0, durUs - nextSpan);
      }

      st.viewStartUs = nextStart;
      st.viewEndUs = nextEnd;
      updateZoomReadout(nextSpan);
      scheduleDraw();
    };

    canvas.addEventListener("wheel", onWheel, { passive: false });
    return () => canvas.removeEventListener("wheel", onWheel);
  }, []);

  const getAbsUsFromClientX = (clientX: number): { absUs: number; xPx: number; plotW: number } => {
    const canvas = canvasRef.current;
    if (!canvas) return { absUs: anchorOffsetUs, xPx: 0, plotW: 100 };
    const rect = canvas.getBoundingClientRect();
    const plotW = Math.max(120, rect.width - PAD_LEFT - PAD_RIGHT);
    const xPx = clientX - rect.left - PAD_LEFT;
    const st = stateRef.current;
    const absUs = st.viewStartUs + (xPx / plotW) * (st.viewEndUs - st.viewStartUs);
    return { absUs: clamp(absUs, 0, totalDurationUs), xPx, plotW };
  };

  const handlePointerDown = (e: React.PointerEvent<HTMLCanvasElement>) => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    canvas.setPointerCapture(e.pointerId);
    const { xPx, plotW } = getAbsUsFromClientX(e.clientX);
    const st = stateRef.current;
    const usSpan = Math.max(0.5, st.viewEndUs - st.viewStartUs);
    const xT1 = ((st.t1AbsUs - st.viewStartUs) / usSpan) * plotW;
    const xT2 = ((st.t2AbsUs - st.viewStartUs) / usSpan) * plotW;

    // 严格遵循防误触要求：仅在开启「人工校验」后才可拖动算法波头！
    if (propsRef.current.manualCalibrating && Math.abs(xPx - xT1) < 12) {
      st.dragMode = "t1";
    } else if (propsRef.current.manualCalibrating && Math.abs(xPx - xT2) < 12) {
      st.dragMode = "t2";
    } else {
      st.dragMode = "pan";
      st.dragStartX = e.clientX;
      st.dragOriginStart = st.viewStartUs;
      st.dragOriginEnd = st.viewEndUs;
    }
  };

  const handlePointerMove = (e: React.PointerEvent<HTMLCanvasElement>) => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    const { absUs, xPx, plotW } = getAbsUsFromClientX(e.clientX);
    const st = stateRef.current;
    const usSpan = Math.max(0.5, st.viewEndUs - st.viewStartUs);

    if (st.dragMode === "t1") {
      st.t1AbsUs = Number(absUs.toFixed(2));
      canvas.style.cursor = "ew-resize";
      scheduleDraw();
      return;
    }
    if (st.dragMode === "t2") {
      st.t2AbsUs = Number(absUs.toFixed(2));
      canvas.style.cursor = "ew-resize";
      scheduleDraw();
      return;
    }
    if (st.dragMode === "pan") {
      const dxPx = e.clientX - st.dragStartX;
      const origSpan = st.dragOriginEnd - st.dragOriginStart;
      const deltaUs = -(dxPx / plotW) * origSpan;
      let nextStart = st.dragOriginStart + deltaUs;
      let nextEnd = st.dragOriginEnd + deltaUs;
      if (nextStart < 0) {
        nextStart = 0;
        nextEnd = origSpan;
      }
      if (nextEnd > totalDurationUs) {
        nextEnd = totalDurationUs;
        nextStart = Math.max(0, totalDurationUs - origSpan);
      }
      st.viewStartUs = nextStart;
      st.viewEndUs = nextEnd;
      canvas.style.cursor = "grabbing";
      scheduleDraw();
      return;
    }

    const xT1 = ((st.t1AbsUs - st.viewStartUs) / usSpan) * plotW;
    const xT2 = ((st.t2AbsUs - st.viewStartUs) / usSpan) * plotW;
    if (propsRef.current.manualCalibrating && (Math.abs(xPx - xT1) < 12 || Math.abs(xPx - xT2) < 12)) {
      canvas.style.cursor = "ew-resize";
    } else {
      canvas.style.cursor = "grab";
    }

    st.hoverAbsUs = absUs;
    const peakA = primaryWaveform.peakCurrentKa ?? 10;
    const peakB = pairedWaveform?.peakCurrentKa ?? peakA;
    const valA = sampleAtAbsUs(buffers.rawA, absUs, totalDurationUs) * peakA;
    const valB =
      buffers.rawB && pairedWaveform
        ? sampleAtAbsUs(buffers.rawB, absUs, totalDurationUs) * peakB
        : null;
    setHoverInfo({
      absUs,
      relUs: absUs - anchorOffsetUs,
      absPt: Math.round(absUs * sampleRateMhz),
      valA,
      valB,
    });
    scheduleDraw();
  };

  const handlePointerUp = (e: React.PointerEvent<HTMLCanvasElement>) => {
    const st = stateRef.current;
    if (st.dragMode === "t1" || st.dragMode === "t2") {
      const maxRelUs = Math.max(2, totalDurationUs - anchorOffsetUs);
      const nextRel1 = Number(clamp(st.t1AbsUs - anchorOffsetUs, -anchorOffsetUs, maxRelUs).toFixed(2));
      const nextRel2 = Number(clamp(st.t2AbsUs - anchorOffsetUs, -anchorOffsetUs, maxRelUs).toFixed(2));
      onCursorChange(nextRel1, nextRel2);
    }
    st.dragMode = null;
    try {
      canvasRef.current?.releasePointerCapture(e.pointerId);
    } catch {
      // ignore
    }
  };

  const handlePointerLeave = () => {
    stateRef.current.hoverAbsUs = null;
    setHoverInfo(null);
    scheduleDraw();
  };

  const applyZoomFactor = (factor: number) => {
    const st = stateRef.current;
    const center = (st.viewStartUs + st.viewEndUs) * 0.5;
    const nextSpan = clamp((st.viewEndUs - st.viewStartUs) * factor, Math.min(8, totalDurationUs), totalDurationUs);
    let s = center - nextSpan * 0.5;
    let e = center + nextSpan * 0.5;
    if (s < 0) {
      s = 0;
      e = nextSpan;
    }
    if (e > totalDurationUs) {
      e = totalDurationUs;
      s = Math.max(0, totalDurationUs - nextSpan);
    }
    st.viewStartUs = s;
    st.viewEndUs = e;
    updateZoomReadout(nextSpan);
    scheduleDraw();
  };

  const handleResetView = () => {
    stateRef.current.viewStartUs = 0;
    stateRef.current.viewEndUs = totalDurationUs;
    updateZoomReadout(totalDurationUs);
    scheduleDraw();
  };

  const handleFocusWavefront = () => {
    const center = anchorOffsetUs + primaryWaveform.firstWaveUs;
    const span = Math.min(totalDurationUs, 120);
    const s = clamp(center - span * 0.42, 0, Math.max(0, totalDurationUs - span));
    stateRef.current.viewStartUs = s;
    stateRef.current.viewEndUs = s + span;
    updateZoomReadout(span);
    scheduleDraw();
  };

  const handleMinimapClick = (e: React.MouseEvent<HTMLCanvasElement>) => {
    const rect = e.currentTarget.getBoundingClientRect();
    const ratio = clamp((e.clientX - rect.left) / rect.width, 0, 1);
    const centerUs = ratio * totalDurationUs;
    const st = stateRef.current;
    const span = st.viewEndUs - st.viewStartUs;
    const s = clamp(centerUs - span * 0.5, 0, Math.max(0, totalDurationUs - span));
    st.viewStartUs = s;
    st.viewEndUs = s + span;
    scheduleDraw();
  };

  return (
    <div className="w-full h-full flex flex-col bg-white dark:bg-[#071020] select-none overflow-hidden rounded-md border border-[#D4E0F2] dark:border-[#1D3050]">
      <div className="shrink-0 flex flex-wrap items-center justify-between gap-2 px-3.5 py-1.5 border-b border-[#E2EAF5] dark:border-[#1D3050] bg-[#F8FBFF] dark:bg-[#0C172A] text-[11px]">
        <div className="flex flex-wrap items-center gap-2.5 text-[#475872] dark:text-[#9BB1D1] font-mono-num">
          <span className="font-semibold text-[#0B192E] dark:text-[#E6EEFC]">
            {pairedWaveform ? "双端同步高精度示波 (M/N)" : "单相高精度示波"}
          </span>
          <span className="text-[#CBD8EC] dark:text-[#2A4064]">|</span>
          <span>
            {manualCalibrating ? "滚轮缩放 · 拖拽平移 · 可拖动波头标线" : "滚轮缩放 · 拖拽平移"}
          </span>
          {!manualCalibrating && (
            <span className="inline-flex items-center gap-1 text-[10px] text-[#677B99] dark:text-[#8CA5CA]">
              <Lock className="w-2.5 h-2.5" />
              波头已锁定
            </span>
          )}
          {hoverInfo && (
            <>
              <span className="text-[#CBD8EC] dark:text-[#2A4064]">|</span>
              <span className="text-[#0A35B8] dark:text-[#38BDF8] font-medium">
                {hoverInfo.relUs >= 0 ? "+" : ""}
                {hoverInfo.relUs.toFixed(1)}μs (#{hoverInfo.absPt.toLocaleString()}) · M:{hoverInfo.valA.toFixed(2)}kA
                {hoverInfo.valB !== null ? ` · N:${hoverInfo.valB.toFixed(2)}kA` : ""}
              </span>
            </>
          )}
        </div>

        <div className="flex items-center gap-1.5">
          <span className="font-mono-num text-[#5E708B] dark:text-[#8CA5CA] mr-1">缩放 {zoomLabel}</span>
          <button
            type="button"
            onClick={() => applyZoomFactor(0.55)}
            className="p-1 rounded border border-[#D4E0F2] dark:border-[#243B61] bg-white dark:bg-[#10203A] hover:border-[#165DFF] text-[#3B4F6E] dark:text-[#CBD5E1] cursor-pointer"
            title="放大横轴"
          >
            <ZoomIn className="w-3.5 h-3.5" />
          </button>
          <button
            type="button"
            onClick={() => applyZoomFactor(1.8)}
            className="p-1 rounded border border-[#D4E0F2] dark:border-[#243B61] bg-white dark:bg-[#10203A] hover:border-[#165DFF] text-[#3B4F6E] dark:text-[#CBD5E1] cursor-pointer"
            title="缩小横轴"
          >
            <ZoomOut className="w-3.5 h-3.5" />
          </button>
          <button
            type="button"
            onClick={handleFocusWavefront}
            className="inline-flex items-center gap-1 px-2 py-1 rounded border border-[#D4E0F2] dark:border-[#243B61] bg-white dark:bg-[#10203A] hover:border-[#165DFF] text-[#1D3252] dark:text-[#E2ECFA] font-medium cursor-pointer whitespace-nowrap"
            title="聚焦突变波头细节"
          >
            <Crosshair className="w-3 h-3" />
            聚焦突变
          </button>
          <button
            type="button"
            onClick={handleResetView}
            className="inline-flex items-center gap-1 px-2 py-1 rounded border border-[#D4E0F2] dark:border-[#243B61] bg-white dark:bg-[#10203A] hover:border-[#165DFF] text-[#1D3252] dark:text-[#E2ECFA] font-medium cursor-pointer whitespace-nowrap"
            title="查看全量录波全景"
          >
            <RotateCcw className="w-3 h-3" />
            全量全景
          </button>
        </div>
      </div>

      <div ref={containerRef} className="flex-1 min-h-0 w-full relative">
        <canvas
          ref={canvasRef}
          onPointerDown={handlePointerDown}
          onPointerMove={handlePointerMove}
          onPointerUp={handlePointerUp}
          onPointerLeave={handlePointerLeave}
          className="block w-full h-full touch-none"
        />
      </div>

      <div className="shrink-0 h-8 px-3.5 py-1 border-t border-[#E6EEF8] dark:border-[#1D3050] bg-[#F7FAFF] dark:bg-[#0C172A] flex items-center gap-2.5">
        <span className="text-[10px] font-medium font-mono-num text-[#677B99] dark:text-[#8CA5CA] whitespace-nowrap flex items-center gap-1">
          <Maximize2 className="w-3 h-3" />
          全量缩略 ({(totalDurationUs / 1000).toFixed(1)}ms)
        </span>
        <canvas
          ref={minimapRef}
          onClick={handleMinimapClick}
          className="flex-1 h-full rounded border border-[#D4E0F2] dark:border-[#243B61] cursor-pointer"
        />
      </div>
    </div>
  );
};
