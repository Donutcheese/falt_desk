import React, { useEffect, useImperativeHandle, useMemo, useRef, useState } from "react";
import * as THREE from "three";
import { OrbitControls } from "three/examples/jsm/controls/OrbitControls.js";
import {
  buildFull75kOverviewProfile,
  computeTransientRoi75k,
  deriveD1AndEnvelope75k,
  doubleEndDistanceKm,
  extractPeakPreserving3DSeries,
  shiftSignalByUs,
  singleEndDistanceKm,
  smoothSignalZeroPhase,
  usToSamplePoint,
  type HorizontalAxisMode,
  type StudioFaultRecord,
  type StudioWaveformRecord,
  type ThemeMode,
  type TransientRoiSpanUs,
  type TransientRoiWindow,
} from "./dsp75k";
import { computeBSplineScalogram } from "./bsplineWavelet";
import { createStudioRenderer, detectSoftwareWebGL, scheduleAfterDraw } from "./threeStudio";

export type Waveform3DMode = "surface" | "raw" | "multiscale" | "spectrogram";
export type Waveform3DCameraPreset = "parallel" | "perspective" | "top";
export type Waveform3DCompareLayout = "overlay" | "side-by-side";

export interface Waveform3DHandle {
  setViewMode: (mode: Waveform3DMode) => void;
  setCameraPreset: (preset: Waveform3DCameraPreset) => void;
  replayAlgorithm: () => void;
  captureScreenshot: () => string | null;
}

interface Waveform3DSceneProps {
  waveform: StudioWaveformRecord;
  primarySamples: Float32Array;
  pairedWaveform?: StudioWaveformRecord | null;
  pairedSamples?: Float32Array | null;
  linkedFault?: StudioFaultRecord | null;
  compareWaveform?: StudioWaveformRecord | null;
  compareSamples?: Float32Array | null;
  compareLayout?: Waveform3DCompareLayout;
  compareAlignment?: "absolute" | "aligned";
  roiSpanUs?: TransientRoiSpanUs;
  onChangeRoiSpanUs?: (span: TransientRoiSpanUs) => void;
  viewMode: Waveform3DMode;
  cameraPreset: Waveform3DCameraPreset;
  theme: ThemeMode;
  xAxisMode: HorizontalAxisMode;
  smoothEnabled: boolean;
  /** 仅在点击「人工校验」进入标定模式后才解锁算法波头球拖拽 */
  manualCalibrating: boolean;
  committedT1Us: number;
  committedT2Us: number;
  draftT1Us: number;
  draftT2Us: number;
  isDirty: boolean;
  calipersEnabled: boolean;
  caliperC1Us: number;
  caliperC2Us: number;
  waveVelocityKmPerMs: number;
  lowPerfMode?: boolean;
  onDragAlgoPoints: (nextT1Us: number, nextT2Us: number) => void;
  onDragCalipers: (nextC1Us: number, nextC2Us: number) => void;
}

const TIME_STEPS = 96;
const FREQ_BANDS = 34;
/** 480 ≥ 350 μs 窗口的真实样点数（≈438），保证默认窗口是逐点真实样点，而不是分桶极值造成的锯齿。 */
const CURVE_SAMPLES = 480;
const SPAN_X = 16.4;
const SPAN_Z = 7.4;
const SIDE_GAP_HALF = 0.36;
const SIDE_BAY_SPAN = SPAN_X * 0.5 - SIDE_GAP_HALF;

/** 把 freq-major 网格沿时间轴平移 shiftSteps 列（线性插值，越界补 0），用于双波「对齐波头」对比。 */
function shiftGridColumns(grid: Float32Array, timeSteps: number, freqBands: number, shiftSteps: number): Float32Array {
  if (!Number.isFinite(shiftSteps) || Math.abs(shiftSteps) < 1e-6) return grid;
  const out = new Float32Array(grid.length);
  for (let f = 0; f < freqBands; f++) {
    for (let i = 0; i < timeSteps; i++) {
      const src = i - shiftSteps;
      const i0 = Math.floor(src);
      const frac = src - i0;
      const a = i0 >= 0 && i0 < timeSteps ? grid[f * timeSteps + i0] : 0;
      const b = i0 + 1 >= 0 && i0 + 1 < timeSteps ? grid[f * timeSteps + i0 + 1] : 0;
      out[f * timeSteps + i] = a * (1 - frac) + b * frac;
    }
  }
  return out;
}

interface ScenePalette {
  bgHex: number;
  bgCss: string;
  fogDensity: number;
  hemiSky: number;
  hemiGround: number;
  hemiIntensity: number;
  keyIntensity: number;
  rimColor: number;
  rimIntensity: number;
  frameColor: number;
  bezelColor: number;
  bezelEmissive: number;
  primaryWave: number;
  pairedWave: number;
  compareBWave: number;
  compareDiffWave: number;
  d1Color: number;
  d2Color: number;
  d3Color: number;
  tubeEmissiveIntensity: number;
  tubeRadiusMain: number;
  tubeRadiusMulti: number;
  curtainOpacityMain: number;
  curtainOpacityMulti: number;
  curtainWhiteMix: number;
  pin1Color: number;
  pin2Color: number;
  pinHaloColor: number;
  bridgeColor: number;
  cal1Color: number;
  cal2Color: number;
  calGlassOpacity: number;
  scannerColor: number;
  isDarkFloat: number;
}

function getScenePalette(theme: ThemeMode): ScenePalette {
  if (theme === "dark") {
    return {
      bgHex: 0x060e1d,
      bgCss: "#060E1D",
      fogDensity: 0.0082,
      hemiSky: 0x3b82f6,
      hemiGround: 0x050a14,
      hemiIntensity: 0.85,
      keyIntensity: 1.45,
      rimColor: 0x38bdf8,
      rimIntensity: 1.15,
      frameColor: 0x13223b,
      bezelColor: 0x2563eb,
      bezelEmissive: 0x1d4ed8,
      primaryWave: 0x38bdf8,
      pairedWave: 0x2dd4bf,
      compareBWave: 0xf59e0b,
      compareDiffWave: 0xfb7185,
      d1Color: 0xfb7185,
      d2Color: 0x818cf8,
      d3Color: 0x22d3ee,
      tubeEmissiveIntensity: 0.68,
      tubeRadiusMain: 0.024,
      tubeRadiusMulti: 0.02,
      curtainOpacityMain: 0.26,
      curtainOpacityMulti: 0.22,
      curtainWhiteMix: 0.28,
      pin1Color: 0xf43f5e,
      pin2Color: 0x2dd4bf,
      pinHaloColor: 0xffffff,
      bridgeColor: 0xfbbf24,
      cal1Color: 0x60a5fa,
      cal2Color: 0xfbbf24,
      calGlassOpacity: 0.12,
      scannerColor: 0x38bdf8,
      isDarkFloat: 1.0,
    };
  }
  return {
    bgHex: 0xeef4fc,
    bgCss: "#EEF4FC",
    fogDensity: 0.0042,
    hemiSky: 0xffffff,
    hemiGround: 0xcbd9ee,
    hemiIntensity: 1.18,
    keyIntensity: 1.25,
    rimColor: 0x2563eb,
    rimIntensity: 0.55,
    frameColor: 0xcbd9ee,
    bezelColor: 0x2563eb,
    bezelEmissive: 0x1d4ed8,
    primaryWave: 0x165dff,
    pairedWave: 0x0d9488,
    compareBWave: 0xd97706,
    compareDiffWave: 0xe11d48,
    d1Color: 0xdc2626,
    d2Color: 0x4f46e5,
    d3Color: 0x0284c7,
    tubeEmissiveIntensity: 0.42,
    tubeRadiusMain: 0.026,
    tubeRadiusMulti: 0.022,
    curtainOpacityMain: 0.24,
    curtainOpacityMulti: 0.2,
    curtainWhiteMix: 0.12,
    pin1Color: 0xe11d48,
    pin2Color: 0x0d9488,
    pinHaloColor: 0x1e293b,
    bridgeColor: 0xd97706,
    cal1Color: 0x1d4ed8,
    cal2Color: 0xd97706,
    calGlassOpacity: 0.14,
    scannerColor: 0x0284c7,
    isDarkFloat: 0.0,
  };
}

function relUsToRoiFrac(relUs: number, roi: TransientRoiWindow): number {
  const absUs = roi.anchorOffsetUs + relUs;
  return THREE.MathUtils.clamp((absUs - roi.startUs) / Math.max(0.5, roi.windowDurationUs), 0, 1);
}

function roiFracToRelUs(frac: number, roi: TransientRoiWindow): number {
  const absUs = roi.startUs + THREE.MathUtils.clamp(frac, 0, 1) * roi.windowDurationUs;
  const minRel = roi.startUs - roi.anchorOffsetUs;
  const maxRel = roi.endUs - roi.anchorOffsetUs;
  return THREE.MathUtils.clamp(absUs - roi.anchorOffsetUs, minRel, maxRel);
}

function relUsToWorldX(relUs: number, roi: TransientRoiWindow): number {
  return (relUsToRoiFrac(relUs, roi) - 0.5) * SPAN_X;
}

function relUsToSideWorldX(relUs: number, bay: "left" | "right", roi: TransientRoiWindow): number {
  const frac = relUsToRoiFrac(relUs, roi);
  if (bay === "left") return -SPAN_X * 0.5 + frac * SIDE_BAY_SPAN;
  return SIDE_GAP_HALF + frac * SIDE_BAY_SPAN;
}

function sideWorldXToRelUs(x: number, bay: "left" | "right", roi: TransientRoiWindow): number {
  const frac = bay === "left" ? (x + SPAN_X * 0.5) / SIDE_BAY_SPAN : (x - SIDE_GAP_HALF) / SIDE_BAY_SPAN;
  return roiFracToRelUs(frac, roi);
}

function worldXToRelUs(x: number, roi: TransientRoiWindow): number {
  return roiFracToRelUs(x / SPAN_X + 0.5, roi);
}

function formatAxisTimeTick(absUs: number, roi: TransientRoiWindow): string {
  if (roi.windowDurationUs >= 10000) return `${(absUs / 1000).toFixed(0)}ms`;
  if (roi.windowDurationUs <= 500) return `${Math.round(absUs - roi.anchorOffsetUs)}μs`;
  return `${(absUs / 1000).toFixed(2)}ms`;
}

function formatAxisSampleTick(absIdx: number, roi: TransientRoiWindow): string {
  if (roi.totalSamples >= 20000 && roi.roiSpanUs >= 60000) {
    return absIdx === 0 ? "#0" : `#${(absIdx / 1000).toFixed(0)}k`;
  }
  return `#${Math.round(absIdx)}`;
}

function createCalibratedDeckTexture(
  maxAniso: number,
  hasPaired: boolean,
  theme: ThemeMode,
  xAxisMode: HorizontalAxisMode,
  sampleRateMhz: number,
  roi: TransientRoiWindow,
  compareModeKind: "none" | Waveform3DCompareLayout = "none",
): THREE.CanvasTexture {
  const w = 1536;
  const h = 768;
  const canvas = document.createElement("canvas");
  canvas.width = w;
  canvas.height = h;
  const ctx = canvas.getContext("2d")!;
  const isDark = theme === "dark";

  const bg = ctx.createLinearGradient(0, 0, 0, h);
  if (isDark) {
    bg.addColorStop(0, "#040a16");
    bg.addColorStop(0.5, "#081428");
    bg.addColorStop(1, "#040a16");
  } else {
    bg.addColorStop(0, "#f5f9ff");
    bg.addColorStop(0.5, "#ebf3fe");
    bg.addColorStop(1, "#f5f9ff");
  }
  ctx.fillStyle = bg;
  ctx.fillRect(0, 0, w, h);

  ctx.strokeStyle = isDark ? "rgba(56, 189, 248, 0.09)" : "rgba(37, 99, 235, 0.08)";
  ctx.lineWidth = 1;
  for (let g = 0; g <= 35; g++) {
    const x = (g / 35) * w;
    ctx.beginPath();
    ctx.moveTo(x, 0);
    ctx.lineTo(x, h);
    ctx.stroke();
  }
  for (let r = 0; r <= 12; r++) {
    const y = (r / 12) * h;
    ctx.beginPath();
    ctx.moveTo(0, y);
    ctx.lineTo(w, y);
    ctx.stroke();
  }

  ctx.strokeStyle = isDark ? "rgba(96, 165, 250, 0.28)" : "rgba(37, 99, 235, 0.20)";
  ctx.lineWidth = 1.6;
  ctx.fillStyle = isDark ? "rgba(224, 242, 254, 0.92)" : "rgba(15, 23, 42, 0.86)";
  ctx.font = '600 20px "JetBrains Mono", "Cascadia Mono", monospace';
  ctx.textAlign = "center";

  if (compareModeKind === "side-by-side") {
    const drawHalfAxis = (xStart: number, spanPx: number, accent: string, title: string) => {
      ctx.fillStyle = accent;
      ctx.font = '700 20px "Plus Jakarta Sans", "Noto Sans SC", sans-serif';
      ctx.textAlign = "left";
      ctx.fillText(title, xStart + 22, 34);

      ctx.strokeStyle = isDark ? "rgba(96, 165, 250, 0.28)" : "rgba(37, 99, 235, 0.20)";
      ctx.fillStyle = isDark ? "rgba(224, 242, 254, 0.92)" : "rgba(15, 23, 42, 0.86)";
      ctx.font = '600 16px "JetBrains Mono", "Cascadia Mono", monospace';
      ctx.textAlign = "center";
      const ticks = 5;
      for (let t = 0; t <= ticks; t++) {
        const frac = t / ticks;
        const x = xStart + frac * spanPx;
        const absUs = roi.startUs + frac * roi.windowDurationUs;
        const absIdx = roi.startIdx + frac * (roi.endIdx - roi.startIdx);
        ctx.beginPath();
        ctx.moveTo(x, 0);
        ctx.lineTo(x, h);
        ctx.stroke();
        const label = xAxisMode === "time" ? formatAxisTimeTick(absUs, roi) : formatAxisSampleTick(absIdx, roi);
        ctx.fillText(label, Math.max(xStart + 38, Math.min(xStart + spanPx - 38, x)), h - 18);
      }
    };
    const gapPx = (SIDE_GAP_HALF / (SPAN_X * 0.5)) * (w * 0.5);
    const halfSpan = w * 0.5 - gapPx;
    drawHalfAxis(0, halfSpan, isDark ? "#38BDF8" : "#1D4ED8", "LEFT BAY · 基准波形 A");
    drawHalfAxis(w * 0.5 + gapPx, halfSpan, isDark ? "#F59E0B" : "#B45309", "RIGHT BAY · 对比波形 B");
    ctx.fillStyle = isDark ? "rgba(251, 113, 133, 0.22)" : "rgba(225, 29, 72, 0.14)";
    ctx.fillRect(w * 0.5 - gapPx, 0, gapPx * 2, h);
  } else {
    const ticks = 7;
    for (let t = 0; t <= ticks; t++) {
      const frac = t / ticks;
      const x = frac * w;
      const absUs = roi.startUs + frac * roi.windowDurationUs;
      const absIdx = roi.startIdx + frac * (roi.endIdx - roi.startIdx);
      ctx.beginPath();
      ctx.moveTo(x, 0);
      ctx.lineTo(x, h);
      ctx.stroke();

      const labelX = Math.max(62, Math.min(w - 62, x));
      const primaryLabel = xAxisMode === "time" ? formatAxisTimeTick(absUs, roi) : formatAxisSampleTick(absIdx, roi);
      const secondaryLabel = xAxisMode === "time" ? formatAxisSampleTick(absIdx, roi) : formatAxisTimeTick(absUs, roi);

      ctx.fillStyle = isDark ? "rgba(224, 242, 254, 0.92)" : "rgba(15, 23, 42, 0.88)";
      ctx.font = '600 19px "JetBrains Mono", "Cascadia Mono", monospace';
      ctx.fillText(primaryLabel, labelX, h - 18);
      ctx.fillStyle = isDark ? "rgba(148, 163, 184, 0.72)" : "rgba(71, 85, 105, 0.78)";
      ctx.font = '500 15px "JetBrains Mono", "Cascadia Mono", monospace';
      ctx.fillText(secondaryLabel, labelX, 26);
    }

    ctx.strokeStyle = isDark ? "rgba(56, 189, 248, 0.25)" : "rgba(37, 99, 235, 0.22)";
    ctx.setLineDash([8, 6]);
    if (compareModeKind === "overlay") {
      const yA = h * 0.42;
      const yB = h * 0.58;
      const yD = h * 0.79;
      ctx.beginPath();
      ctx.moveTo(0, yA);
      ctx.lineTo(w, yA);
      ctx.moveTo(0, yB);
      ctx.lineTo(w, yB);
      ctx.moveTo(0, yD);
      ctx.lineTo(w, yD);
      ctx.stroke();
      ctx.setLineDash([]);
    } else if (hasPaired) {
      const yM = h * 0.3;
      const yN = h * 0.7;
      ctx.beginPath();
      ctx.moveTo(0, yM);
      ctx.lineTo(w, yM);
      ctx.moveTo(0, yN);
      ctx.lineTo(w, yN);
      ctx.stroke();
      ctx.setLineDash([]);
      ctx.textAlign = "left";
      ctx.font = '600 18px "Plus Jakarta Sans", "Noto Sans SC", sans-serif';
      ctx.fillStyle = isDark ? "rgba(56, 189, 248, 0.88)" : "rgba(22, 93, 255, 0.88)";
      ctx.fillText("LANE A · M端单相主波", 18, yM - 10);
      ctx.fillStyle = isDark ? "rgba(45, 212, 191, 0.88)" : "rgba(13, 148, 136, 0.88)";
      ctx.fillText("LANE B · N端同相对端", 18, yN - 10);
    } else {
      const yC = h * 0.5;
      ctx.beginPath();
      ctx.moveTo(0, yC);
      ctx.lineTo(w, yC);
      ctx.stroke();
      ctx.setLineDash([]);
      ctx.textAlign = "left";
      ctx.font = '600 17px "Plus Jakarta Sans", "Noto Sans SC", sans-serif';
      ctx.fillStyle = isDark ? "rgba(56, 189, 248, 0.88)" : "rgba(22, 93, 255, 0.86)";
      ctx.fillText(
        `${roi.totalSamples.toLocaleString()} 点 (${sampleRateMhz.toFixed(2)} MHz) · 当前3D窗口 #${roi.startIdx}–#${roi.endIdx} (${roi.windowSamples} 点)`,
        18,
        yC - 10,
      );
    }
  }

  ctx.strokeStyle = isDark ? "rgba(56, 189, 248, 0.45)" : "rgba(37, 99, 235, 0.36)";
  ctx.lineWidth = 3;
  ctx.strokeRect(2, 2, w - 4, h - 4);

  const tex = new THREE.CanvasTexture(canvas);
  tex.colorSpace = THREE.SRGBColorSpace;
  tex.anisotropy = Math.min(8, maxAniso);
  return tex;
}

function createBackGridTexture(
  maxAniso: number,
  theme: ThemeMode,
  xAxisMode: HorizontalAxisMode,
  peakKa: number,
  roi: TransientRoiWindow,
  compareModeKind: "none" | Waveform3DCompareLayout = "none",
): THREE.CanvasTexture {
  const w = 1536;
  const h = 448;
  const canvas = document.createElement("canvas");
  canvas.width = w;
  canvas.height = h;
  const ctx = canvas.getContext("2d")!;
  const isDark = theme === "dark";

  const grad = ctx.createLinearGradient(0, 0, 0, h);
  if (isDark) {
    grad.addColorStop(0, "rgba(8, 20, 42, 0.35)");
    grad.addColorStop(1, "rgba(8, 20, 42, 0.72)");
  } else {
    grad.addColorStop(0, "rgba(186, 204, 230, 0.36)");
    grad.addColorStop(1, "rgba(148, 174, 212, 0.56)");
  }
  ctx.fillStyle = grad;
  ctx.fillRect(0, 0, w, h);

  for (let r = 1; r < 6; r++) {
    const y = (r / 6) * h;
    ctx.beginPath();
    ctx.strokeStyle =
      r === 3
        ? isDark
          ? "rgba(56, 189, 248, 0.36)"
          : "rgba(15, 36, 74, 0.36)"
        : isDark
          ? "rgba(56, 189, 248, 0.14)"
          : "rgba(15, 36, 74, 0.16)";
    ctx.lineWidth = r === 3 ? 1.8 : 1;
    ctx.moveTo(0, y);
    ctx.lineTo(w, y);
    ctx.stroke();
  }

  ctx.strokeStyle = isDark ? "rgba(56, 189, 248, 0.22)" : "rgba(15, 36, 74, 0.24)";
  ctx.lineWidth = 1.25;
  ctx.fillStyle = isDark ? "rgba(186, 230, 253, 0.88)" : "rgba(11, 25, 46, 0.86)";
  ctx.font = '600 18px "JetBrains Mono", "Cascadia Mono", monospace';
  ctx.textAlign = "center";

  if (compareModeKind === "side-by-side") {
    const gapPx = (SIDE_GAP_HALF / (SPAN_X * 0.5)) * (w * 0.5);
    const halfSpan = w * 0.5 - gapPx;
    const drawHalfTicks = (xStart: number) => {
      const ticks = 5;
      for (let t = 0; t <= ticks; t++) {
        const frac = t / ticks;
        const x = xStart + frac * halfSpan;
        const absUs = roi.startUs + frac * roi.windowDurationUs;
        const absIdx = roi.startIdx + frac * (roi.endIdx - roi.startIdx);
        ctx.beginPath();
        ctx.moveTo(x, 0);
        ctx.lineTo(x, h);
        ctx.stroke();
        const lx = Math.max(xStart + 38, Math.min(xStart + halfSpan - 38, x));
        ctx.fillText(xAxisMode === "time" ? formatAxisTimeTick(absUs, roi) : formatAxisSampleTick(absIdx, roi), lx, h - 14);
      }
    };
    drawHalfTicks(0);
    drawHalfTicks(w * 0.5 + gapPx);
  } else {
    const ticks = 7;
    for (let t = 0; t <= ticks; t++) {
      const frac = t / ticks;
      const x = frac * w;
      const absUs = roi.startUs + frac * roi.windowDurationUs;
      const absIdx = roi.startIdx + frac * (roi.endIdx - roi.startIdx);
      ctx.beginPath();
      ctx.moveTo(x, 0);
      ctx.lineTo(x, h);
      ctx.stroke();
      const lx = Math.max(54, Math.min(w - 54, x));
      ctx.fillText(xAxisMode === "time" ? formatAxisTimeTick(absUs, roi) : formatAxisSampleTick(absIdx, roi), lx, h - 14);
    }
  }

  ctx.textAlign = "left";
  ctx.fillStyle = isDark ? "rgba(186, 230, 253, 0.90)" : "rgba(11, 25, 46, 0.90)";
  ctx.font = '700 18px "JetBrains Mono", "Cascadia Mono", monospace';
  const peak = Math.max(1, Number(peakKa.toFixed(1)));
  ctx.fillText(`+${peak} kA`, 14, 34);
  ctx.fillText("  0 kA", 14, h * 0.5 + 6);
  ctx.fillText(`-${peak} kA`, 14, h - 42);

  ctx.strokeStyle = isDark ? "rgba(56, 189, 248, 0.32)" : "rgba(15, 36, 74, 0.30)";
  ctx.lineWidth = 2;
  ctx.strokeRect(1, 1, w - 2, h - 2);

  const tex = new THREE.CanvasTexture(canvas);
  tex.colorSpace = THREE.SRGBColorSpace;
  tex.anisotropy = Math.min(8, maxAniso);
  return tex;
}

function buildVolumetricCurtain(
  pts: THREE.Vector3[],
  yBase: number,
  colorHex: number,
  uScanX: { value: number },
  opacityScale: number,
  whiteMix: number,
): THREE.Mesh {
  const n = pts.length;
  const positions = new Float32Array(n * 2 * 3);
  const uvs = new Float32Array(n * 2 * 2);
  const indices: number[] = [];

  for (let i = 0; i < n; i++) {
    const p = pts[i];
    const u = i / (n - 1);
    positions[i * 2 * 3] = p.x;
    positions[i * 2 * 3 + 1] = p.y;
    positions[i * 2 * 3 + 2] = p.z;
    uvs[i * 2 * 2] = u;
    uvs[i * 2 * 2 + 1] = 1.0;

    positions[(i * 2 + 1) * 3] = p.x;
    positions[(i * 2 + 1) * 3 + 1] = yBase;
    positions[(i * 2 + 1) * 3 + 2] = p.z;
    uvs[(i * 2 + 1) * 2] = u;
    uvs[(i * 2 + 1) * 2 + 1] = 0.0;

    if (i < n - 1) {
      const a = i * 2;
      const b = i * 2 + 1;
      const c = (i + 1) * 2;
      const d = (i + 1) * 2 + 1;
      indices.push(a, b, c, b, d, c);
    }
  }

  const geo = new THREE.BufferGeometry();
  geo.setAttribute("position", new THREE.BufferAttribute(positions, 3));
  geo.setAttribute("uv", new THREE.BufferAttribute(uvs, 2));
  geo.setIndex(indices);

  const mat = new THREE.ShaderMaterial({
    transparent: true,
    depthWrite: false,
    side: THREE.DoubleSide,
    blending: THREE.NormalBlending,
    uniforms: {
      uColor: { value: new THREE.Color(colorHex) },
      uScanX,
      uOpacity: { value: opacityScale },
      uWhiteMix: { value: whiteMix },
    },
    vertexShader: `
      varying vec2 vUv;
      varying float vWorldX;
      void main() {
        vUv = uv;
        vWorldX = position.x;
        gl_Position = projectionMatrix * modelViewMatrix * vec4(position, 1.0);
      }
    `,
    fragmentShader: `
      uniform vec3 uColor;
      uniform float uScanX;
      uniform float uOpacity;
      uniform float uWhiteMix;
      varying vec2 vUv;
      varying float vWorldX;
      void main() {
        float reveal = 1.0 - smoothstep(uScanX - 0.18, uScanX + 0.06, vWorldX);
        if (reveal < 0.01) discard;
        float grad = pow(vUv.y, 1.55);
        float scanEdge = exp(-pow((vWorldX - uScanX) * 5.0, 2.0)) * 0.55;
        float fineGrid = 0.93 + 0.07 * sin(vUv.y * 28.0);
        vec3 col = mix(uColor, vec3(1.0), vUv.y * uWhiteMix + scanEdge * 0.42);
        float alpha = (grad * uOpacity + scanEdge * 0.25) * reveal * fineGrid;
        gl_FragColor = vec4(col, alpha);
      }
    `,
  });

  return new THREE.Mesh(geo, mat);
}

function buildAlgoPin(
  colorHex: number,
  haloHex: number,
  dragId: "algo1" | "algo2",
): {
  group: THREE.Group;
  head: THREE.Group;
  stem: THREE.Mesh;
  shockRing: THREE.Mesh;
  haloMesh: THREE.Mesh;
  hitTarget: THREE.Mesh;
  setColors: (mainHex: number, ringHex: number) => void;
} {
  const group = new THREE.Group();
  const head = new THREE.Group();
  const coreMat = new THREE.MeshStandardMaterial({
    color: colorHex,
    emissive: colorHex,
    emissiveIntensity: 0.42,
    roughness: 0.2,
    metalness: 0.45,
  });
  const diamond = new THREE.Mesh(new THREE.OctahedronGeometry(0.19, 0), coreMat);
  head.add(diamond);

  const haloMat = new THREE.MeshBasicMaterial({ color: haloHex, transparent: true, opacity: 0.9 });
  const haloMesh = new THREE.Mesh(new THREE.TorusGeometry(0.28, 0.025, 10, 28), haloMat);
  head.add(haloMesh);

  const capMat = new THREE.MeshStandardMaterial({
    color: 0xffffff,
    emissive: colorHex,
    emissiveIntensity: 0.28,
    roughness: 0.25,
    metalness: 0.6,
  });
  const handleCap = new THREE.Mesh(new THREE.CylinderGeometry(0.14, 0.05, 0.16, 16), capMat);
  handleCap.position.y = 0.29;
  head.add(handleCap);
  group.add(head);

  const stemGeo = new THREE.CylinderGeometry(0.021, 0.021, 1.0, 8);
  stemGeo.translate(0, 0.5, 0);
  const stemMat = new THREE.MeshBasicMaterial({ color: colorHex, transparent: true, opacity: 0.9 });
  const stem = new THREE.Mesh(stemGeo, stemMat);
  stem.position.y = 0.03;
  group.add(stem);

  const reticleMat = new THREE.MeshBasicMaterial({
    color: colorHex,
    side: THREE.DoubleSide,
    transparent: true,
    opacity: 0.94,
  });
  const reticle = new THREE.Mesh(new THREE.RingGeometry(0.16, 0.23, 24), reticleMat);
  reticle.rotation.x = -Math.PI / 2;
  reticle.position.y = 0.035;
  group.add(reticle);

  const shockMat = new THREE.MeshBasicMaterial({
    color: colorHex,
    side: THREE.DoubleSide,
    transparent: true,
    opacity: 0,
    depthWrite: false,
  });
  const shockRing = new THREE.Mesh(new THREE.RingGeometry(0.24, 0.33, 28), shockMat);
  shockRing.rotation.x = -Math.PI / 2;
  shockRing.position.y = 0.04;
  group.add(shockRing);

  const hitTarget = new THREE.Mesh(
    new THREE.CylinderGeometry(0.46, 0.46, 4.8, 12),
    new THREE.MeshBasicMaterial({ visible: false }),
  );
  hitTarget.position.y = 2.4;
  hitTarget.userData.dragId = dragId;
  group.add(hitTarget);

  const setColors = (mainHex: number, ringHex: number) => {
    coreMat.color.setHex(mainHex);
    coreMat.emissive.setHex(mainHex);
    capMat.emissive.setHex(mainHex);
    stemMat.color.setHex(mainHex);
    reticleMat.color.setHex(mainHex);
    shockMat.color.setHex(mainHex);
    haloMat.color.setHex(ringHex);
  };

  return { group, head, stem, shockRing, haloMesh, hitTarget, setColors };
}

function buildCaliperPlane(
  colorHex: number,
  glassOpacity: number,
  dragId: "cal1" | "cal2",
): {
  group: THREE.Group;
  hitTarget: THREE.Mesh;
  setStyle: (hex: number, opacity: number) => void;
} {
  const group = new THREE.Group();
  const glassMat = new THREE.MeshBasicMaterial({
    color: colorHex,
    transparent: true,
    opacity: glassOpacity,
    side: THREE.DoubleSide,
    depthWrite: false,
  });
  const glass = new THREE.Mesh(new THREE.PlaneGeometry(SPAN_Z + 0.3, 4.35), glassMat);
  glass.rotation.y = Math.PI / 2;
  glass.position.y = 2.2;
  group.add(glass);

  const edgeMat = new THREE.MeshBasicMaterial({ color: colorHex, transparent: true, opacity: 0.96 });
  const frontEdge = new THREE.Mesh(new THREE.BoxGeometry(0.036, 4.4, 0.036), edgeMat);
  frontEdge.position.set(0, 2.2, (SPAN_Z + 0.3) * 0.5);
  group.add(frontEdge);

  const backEdge = new THREE.Mesh(new THREE.BoxGeometry(0.036, 4.4, 0.036), edgeMat);
  backEdge.position.set(0, 2.2, -(SPAN_Z + 0.3) * 0.5);
  group.add(backEdge);

  const railMat = new THREE.MeshStandardMaterial({
    color: colorHex,
    emissive: colorHex,
    emissiveIntensity: 0.34,
    roughness: 0.25,
    metalness: 0.5,
  });
  const topRail = new THREE.Mesh(new THREE.BoxGeometry(0.095, 0.095, SPAN_Z + 0.4), railMat);
  topRail.position.y = 4.42;
  group.add(topRail);

  const baseRail = new THREE.Mesh(new THREE.BoxGeometry(0.05, 0.032, SPAN_Z + 0.32), edgeMat);
  baseRail.position.y = 0.03;
  group.add(baseRail);

  const hitTarget = new THREE.Mesh(
    new THREE.BoxGeometry(0.65, 4.6, SPAN_Z + 0.4),
    new THREE.MeshBasicMaterial({ visible: false }),
  );
  hitTarget.position.y = 2.3;
  hitTarget.userData.dragId = dragId;
  group.add(hitTarget);

  const setStyle = (hex: number, opacity: number) => {
    glassMat.color.setHex(hex);
    glassMat.opacity = opacity;
    edgeMat.color.setHex(hex);
    railMat.color.setHex(hex);
    railMat.emissive.setHex(hex);
  };

  return { group, hitTarget, setStyle };
}

/**
 * 生产级真实 75k 采样点 3D 光学波形与柔和起伏小波面引擎：
 * - 3 层零遮挡屏幕空间 AABB 防碰撞排布 + SVG 折线引出线；
 * - 严格按需渲染（静止零 rAF 占用）；
 * - 仅在 manualCalibrating === true 时解锁算法波头 3D 标点拖拽。
 */
export const Waveform3DScene = React.forwardRef<Waveform3DHandle, Waveform3DSceneProps>(
  function Waveform3DScene(
    {
      waveform,
      primarySamples,
      pairedWaveform = null,
      pairedSamples = null,
      linkedFault = null,
      compareWaveform = null,
      compareSamples = null,
      compareLayout = "overlay",
      compareAlignment = "absolute",
      roiSpanUs = 350,
      onChangeRoiSpanUs,
      viewMode,
      cameraPreset,
      theme,
      xAxisMode,
      smoothEnabled,
      manualCalibrating,
      committedT1Us,
      committedT2Us,
      draftT1Us,
      draftT2Us,
      isDirty,
      calipersEnabled,
      caliperC1Us,
      caliperC2Us,
      waveVelocityKmPerMs,
      lowPerfMode = false,
      onDragAlgoPoints,
      onDragCalipers,
    },
    ref,
  ) {
    const mountRef = useRef<HTMLDivElement>(null);
    const labelA1Ref = useRef<HTMLDivElement>(null);
    const labelA2Ref = useRef<HTMLDivElement>(null);
    const labelBridgeRef = useRef<HTMLDivElement>(null);
    const labelCalRef = useRef<HTMLDivElement>(null);
    const statusBarRef = useRef<HTMLDivElement>(null);
    const leaderA1Ref = useRef<SVGPolylineElement>(null);
    const leaderA2Ref = useRef<SVGPolylineElement>(null);
    const dotA1Ref = useRef<SVGCircleElement>(null);
    const dotA2Ref = useRef<SVGCircleElement>(null);

    const [activeHoverId, setActiveHoverId] = useState<"algo1" | "algo2" | "cal1" | "cal2" | null>(null);
    const [draggingId, setDraggingId] = useState<"algo1" | "algo2" | "cal1" | "cal2" | null>(null);
    const [animPlaying, setAnimPlaying] = useState(true);

    const full75kData = useMemo(() => {
      const sr = Math.max(0.05, waveform.sampleRateMhz || 1.25);
      const roi = computeTransientRoi75k(primarySamples, sr, roiSpanUs, waveform.anchorOffsetUs);
      const overview = buildFull75kOverviewProfile(primarySamples, 180);
      return { raw75k: primarySamples, roi, overview };
    }, [primarySamples, waveform.sampleRateMhz, waveform.anchorOffsetUs, roiSpanUs]);

    const propsRef = useRef({
      waveform,
      primarySamples,
      pairedWaveform,
      pairedSamples,
      linkedFault,
      compareWaveform,
      compareSamples,
      compareLayout,
      compareAlignment,
      roiSpanUs,
      roi: full75kData.roi,
      viewMode,
      cameraPreset,
      theme,
      xAxisMode,
      smoothEnabled,
      manualCalibrating,
      committedT1Us,
      committedT2Us,
      draftT1Us,
      draftT2Us,
      isDirty,
      calipersEnabled,
      caliperC1Us,
      caliperC2Us,
      waveVelocityKmPerMs,
      onDragAlgoPoints,
      onDragCalipers,
    });
    propsRef.current = {
      waveform,
      primarySamples,
      pairedWaveform,
      pairedSamples,
      linkedFault,
      compareWaveform,
      compareSamples,
      compareLayout,
      compareAlignment,
      roiSpanUs,
      roi: full75kData.roi,
      viewMode,
      cameraPreset,
      theme,
      xAxisMode,
      smoothEnabled,
      manualCalibrating,
      committedT1Us,
      committedT2Us,
      draftT1Us,
      draftT2Us,
      isDirty,
      calipersEnabled,
      caliperC1Us,
      caliperC2Us,
      waveVelocityKmPerMs,
      onDragAlgoPoints,
      onDragCalipers,
    };

    const cameraTargetRef = useRef({
      active: false,
      pos: new THREE.Vector3(0, 2.55, 22.8),
      target: new THREE.Vector3(0, 1.85, 0),
    });

    const rendererRef = useRef<THREE.WebGLRenderer | null>(null);
    const sceneRef = useRef<THREE.Scene | null>(null);
    const cameraRef = useRef<THREE.PerspectiveCamera | null>(null);
    const triggerRenderRef = useRef<() => void>(() => {});
    const triggerReplayRef = useRef<() => void>(() => {});

    const applyCameraPreset = (preset: Waveform3DCameraPreset) => {
      if (preset === "parallel") {
        cameraTargetRef.current.pos.set(0, 2.55, 22.8);
        cameraTargetRef.current.target.set(0, 1.85, 0);
      } else if (preset === "perspective") {
        cameraTargetRef.current.pos.set(11.4, 7.6, 14.2);
        cameraTargetRef.current.target.set(0, 1.65, 0);
      } else {
        cameraTargetRef.current.pos.set(0.01, 22.6, 1.2);
        cameraTargetRef.current.target.set(0, 0.4, 0);
      }
      cameraTargetRef.current.active = true;
      triggerRenderRef.current();
    };

    useImperativeHandle(ref, () => ({
      setViewMode(mode) {
        if (mode === "spectrogram") applyCameraPreset("top");
        else if (mode === "raw") applyCameraPreset("parallel");
        else applyCameraPreset(propsRef.current.cameraPreset);
      },
      setCameraPreset(preset) {
        applyCameraPreset(preset);
      },
      replayAlgorithm() {
        triggerReplayRef.current();
      },
      captureScreenshot() {
        if (!rendererRef.current || !sceneRef.current || !cameraRef.current) return null;
        rendererRef.current.render(sceneRef.current, cameraRef.current);
        return rendererRef.current.domElement.toDataURL("image/png");
      },
    }));

    useEffect(() => {
      applyCameraPreset(cameraPreset);
    }, [cameraPreset]);

    useEffect(() => {
      if (viewMode === "spectrogram") applyCameraPreset("top");
      else triggerRenderRef.current();
    }, [viewMode]);

    useEffect(() => {
      triggerReplayRef.current();
    }, [waveform.id, pairedWaveform?.id, compareWaveform?.id]);

    useEffect(() => {
      triggerRenderRef.current();
    }, [
      primarySamples,
      pairedSamples,
      compareSamples,
      theme,
      xAxisMode,
      smoothEnabled,
      manualCalibrating,
      roiSpanUs,
      compareLayout,
      compareAlignment,
      committedT1Us,
      committedT2Us,
      draftT1Us,
      draftT2Us,
      isDirty,
      calipersEnabled,
      caliperC1Us,
      caliperC2Us,
    ]);

    useEffect(() => {
      const container = mountRef.current;
      if (!container) return;

      const isSoftwareGl = detectSoftwareWebGL();
      let renderer: THREE.WebGLRenderer;
      let envTexture: THREE.Texture;
      try {
        const studio = createStudioRenderer(container, isSoftwareGl, lowPerfMode, false);
        renderer = studio.renderer;
        envTexture = studio.envTexture;
      } catch {
        return;
      }
      rendererRef.current = renderer;

      const canvas = renderer.domElement;
      canvas.style.display = "block";
      canvas.style.width = "100%";
      canvas.style.height = "100%";
      container.appendChild(canvas);

      const initPal = getScenePalette(propsRef.current.theme);
      const scene = new THREE.Scene();
      sceneRef.current = scene;
      scene.background = new THREE.Color(initPal.bgHex);
      scene.fog = new THREE.FogExp2(initPal.bgHex, initPal.fogDensity);
      scene.environment = envTexture;

      const camera = new THREE.PerspectiveCamera(
        22,
        (container.clientWidth || 960) / (container.clientHeight || 460),
        0.1,
        160,
      );
      cameraRef.current = camera;
      camera.position.set(0, 2.55, 22.8);

      const controls = new OrbitControls(camera, canvas);
      controls.target.set(0, 1.85, 0);
      controls.enableDamping = !(isSoftwareGl || lowPerfMode);
      controls.dampingFactor = 0.085;
      controls.maxPolarAngle = Math.PI * 0.49;
      controls.minDistance = 9.0;
      controls.maxDistance = 38.0;
      controls.update();

      const hemiLight = new THREE.HemisphereLight(initPal.hemiSky, initPal.hemiGround, initPal.hemiIntensity);
      scene.add(hemiLight);
      const keyLight = new THREE.DirectionalLight(0xffffff, initPal.keyIntensity);
      keyLight.position.set(10, 18, 16);
      scene.add(keyLight);
      const rimLight = new THREE.DirectionalLight(initPal.rimColor, initPal.rimIntensity);
      rimLight.position.set(-14, 10, -12);
      scene.add(rimLight);

      const chassisGroup = new THREE.Group();
      scene.add(chassisGroup);

      const outerFrameMat = new THREE.MeshStandardMaterial({
        color: initPal.frameColor,
        roughness: 0.34,
        metalness: 0.52,
      });
      const outerFrame = new THREE.Mesh(
        new THREE.BoxGeometry(SPAN_X + 0.72, 0.34, SPAN_Z + 0.72),
        outerFrameMat,
      );
      outerFrame.position.y = -0.18;
      chassisGroup.add(outerFrame);

      const bezelMat = new THREE.MeshStandardMaterial({
        color: initPal.bezelColor,
        emissive: initPal.bezelEmissive,
        emissiveIntensity: 0.32,
        roughness: 0.24,
        metalness: 0.72,
      });
      const bezelRim = new THREE.Mesh(new THREE.BoxGeometry(SPAN_X + 0.24, 0.05, SPAN_Z + 0.24), bezelMat);
      bezelRim.position.y = -0.015;
      chassisGroup.add(bezelRim);

      let deckTex = createCalibratedDeckTexture(
        renderer.capabilities.getMaxAnisotropy(),
        Boolean(propsRef.current.pairedWaveform),
        propsRef.current.theme,
        propsRef.current.xAxisMode,
        propsRef.current.waveform.sampleRateMhz || 1.25,
        propsRef.current.roi,
      );
      const deckMat = new THREE.MeshBasicMaterial({ map: deckTex });
      const deckPlane = new THREE.Mesh(new THREE.PlaneGeometry(SPAN_X, SPAN_Z), deckMat);
      deckPlane.rotation.x = -Math.PI / 2;
      deckPlane.position.y = 0.016;
      chassisGroup.add(deckPlane);

      let backGridTex = createBackGridTexture(
        renderer.capabilities.getMaxAnisotropy(),
        propsRef.current.theme,
        propsRef.current.xAxisMode,
        propsRef.current.waveform.peakCurrentKa ?? 10,
        propsRef.current.roi,
      );
      const backGridMat = new THREE.MeshBasicMaterial({
        map: backGridTex,
        transparent: true,
        opacity: 0.88,
        side: THREE.DoubleSide,
        depthWrite: false,
      });
      const backGridWall = new THREE.Mesh(new THREE.PlaneGeometry(SPAN_X, 4.35), backGridMat);
      backGridWall.position.set(0, 2.18, -SPAN_Z * 0.5);
      chassisGroup.add(backGridWall);

      const uScanX = { value: -SPAN_X * 0.5 };
      const uIsDark = { value: initPal.isDarkFloat };

      const surfaceGeo = new THREE.PlaneGeometry(SPAN_X, SPAN_Z, TIME_STEPS - 1, FREQ_BANDS - 1);
      surfaceGeo.rotateX(-Math.PI / 2);

      const surfaceMat = new THREE.MeshStandardMaterial({
        color: 0xffffff,
        roughness: 0.3,
        metalness: 0.18,
        transparent: true,
        opacity: 0.9,
        side: THREE.DoubleSide,
      });

      surfaceMat.onBeforeCompile = (shader) => {
        shader.uniforms.uScanX = uScanX;
        shader.uniforms.uIsDark = uIsDark;
        shader.vertexShader =
          `uniform float uScanX;
           varying vec3 vLocalPos;
           varying float vRevealed;\n` +
          shader.vertexShader.replace(
            "#include <begin_vertex>",
            `#include <begin_vertex>
             float rev = 1.0 - smoothstep(uScanX - 0.55, uScanX + 0.12, transformed.x);
             vRevealed = rev;
             transformed.y *= mix(0.015, 1.0, rev);
             vLocalPos = transformed;`,
          );
        shader.fragmentShader =
          `uniform float uScanX;
           uniform float uIsDark;
           varying vec3 vLocalPos;
           varying float vRevealed;\n` +
          shader.fragmentShader.replace(
            "#include <color_fragment>",
            `#include <color_fragment>
             float e = clamp(vLocalPos.y / 2.2, 0.0, 1.0);
             vec3 c0 = mix(vec3(0.92, 0.96, 1.0), vec3(0.02, 0.06, 0.14), uIsDark);
             vec3 c1 = mix(vec3(0.22, 0.56, 0.98), vec3(0.08, 0.36, 0.88), uIsDark);
             vec3 c2 = mix(vec3(0.06, 0.76, 0.82), vec3(0.04, 0.72, 0.85), uIsDark);
             vec3 c3 = mix(vec3(0.96, 0.64, 0.12), vec3(0.96, 0.65, 0.10), uIsDark);
             vec3 c4 = mix(vec3(0.94, 0.24, 0.42), vec3(0.96, 0.22, 0.38), uIsDark);

             vec3 col = mix(c0, c1, smoothstep(0.04, 0.24, e));
             col = mix(col, c2, smoothstep(0.22, 0.50, e));
             col = mix(col, c3, smoothstep(0.48, 0.76, e));
             col = mix(col, c4, smoothstep(0.74, 0.96, e));

             float iso = abs(fract(e * 8.0 - 0.5) - 0.5) / max(fwidth(e * 8.0), 0.002);
             float isoLine = (1.0 - min(iso, 1.0)) * smoothstep(0.06, 0.22, e);
             vec3 isoCol = mix(vec3(1.0, 1.0, 1.0), vec3(0.75, 0.95, 1.0), uIsDark);
             col = mix(col, isoCol, isoLine * 0.28 * vRevealed);

             float scanGlow = exp(-pow((vLocalPos.x - uScanX) * 3.8, 2.0));
             col = mix(col, vec3(0.18, 0.78, 1.0), scanGlow * 0.65);

             diffuseColor.rgb *= mix(c0, col, vRevealed);
             diffuseColor.a *= mix(0.18 + 0.76 * smoothstep(0.02, 0.28, e), 0.35 + 0.60 * smoothstep(0.02, 0.28, e), uIsDark);`,
          );
      };

      const surfaceMesh = new THREE.Mesh(surfaceGeo, surfaceMat);
      surfaceMesh.position.y = 0.03;
      scene.add(surfaceMesh);

      const mainWaveGroup = new THREE.Group();
      const multiScaleGroup = new THREE.Group();
      scene.add(mainWaveGroup, multiScaleGroup);

      const scannerGroup = new THREE.Group();
      const scannerPlaneMat = new THREE.MeshBasicMaterial({
        color: initPal.scannerColor,
        transparent: true,
        opacity: 0.16,
        side: THREE.DoubleSide,
        depthWrite: false,
      });
      const scannerPlane = new THREE.Mesh(new THREE.PlaneGeometry(SPAN_Z + 0.15, 4.35), scannerPlaneMat);
      scannerPlane.rotation.y = Math.PI / 2;
      scannerPlane.position.y = 2.2;
      scannerGroup.add(scannerPlane);

      const scannerBeamMat = new THREE.MeshBasicMaterial({
        color: initPal.scannerColor,
        transparent: true,
        opacity: 0.95,
      });
      const scannerBeam = new THREE.Mesh(new THREE.BoxGeometry(0.055, 0.04, SPAN_Z + 0.2), scannerBeamMat);
      scannerBeam.position.y = 0.04;
      scannerGroup.add(scannerBeam);
      scene.add(scannerGroup);

      const algoPin1 = buildAlgoPin(initPal.pin1Color, initPal.pinHaloColor, "algo1");
      const algoPin2 = buildAlgoPin(initPal.pin2Color, initPal.pinHaloColor, "algo2");
      scene.add(algoPin1.group, algoPin2.group);

      const makeGhostMarker = (colorHex: number) => {
        const g = new THREE.Group();
        const lineMat = new THREE.MeshBasicMaterial({ color: colorHex, transparent: true, opacity: 0.48 });
        const line = new THREE.Mesh(new THREE.CylinderGeometry(0.015, 0.015, 3.8, 8), lineMat);
        line.position.y = 1.92;
        g.add(line);
        const ringMat = new THREE.MeshBasicMaterial({
          color: colorHex,
          transparent: true,
          opacity: 0.62,
          side: THREE.DoubleSide,
        });
        const ring = new THREE.Mesh(new THREE.RingGeometry(0.11, 0.16, 20), ringMat);
        ring.rotation.x = -Math.PI / 2;
        ring.position.y = 0.045;
        g.add(ring);
        g.visible = false;
        return { group: g, lineMat, ringMat };
      };
      const ghostPin1 = makeGhostMarker(initPal.pin1Color);
      const ghostPin2 = makeGhostMarker(initPal.pin2Color);
      scene.add(ghostPin1.group, ghostPin2.group);

      const bridgeGroup = new THREE.Group();
      const bridgeLinePositions = new Float32Array(4 * 3);
      const bridgeLineGeo = new THREE.BufferGeometry();
      bridgeLineGeo.setAttribute("position", new THREE.BufferAttribute(bridgeLinePositions, 3));
      const bridgeBarMat = new THREE.LineBasicMaterial({
        color: initPal.bridgeColor,
        transparent: true,
        opacity: 0.92,
      });
      const bridgeSpanLine = new THREE.Line(bridgeLineGeo, bridgeBarMat);
      bridgeGroup.add(bridgeSpanLine);
      const bridgeDrop1Mat = new THREE.MeshBasicMaterial({ color: initPal.pin1Color, transparent: true, opacity: 0.95 });
      const bridgeDrop1 = new THREE.Mesh(new THREE.SphereGeometry(0.048, 12, 12), bridgeDrop1Mat);
      const bridgeDrop2Mat = new THREE.MeshBasicMaterial({ color: initPal.pin2Color, transparent: true, opacity: 0.95 });
      const bridgeDrop2 = new THREE.Mesh(new THREE.SphereGeometry(0.048, 12, 12), bridgeDrop2Mat);
      bridgeGroup.add(bridgeDrop1, bridgeDrop2);
      scene.add(bridgeGroup);

      const cal1 = buildCaliperPlane(initPal.cal1Color, initPal.calGlassOpacity, "cal1");
      const cal2 = buildCaliperPlane(initPal.cal2Color, initPal.calGlassOpacity, "cal2");
      scene.add(cal1.group, cal2.group);

      let sigPrimary: Float32Array = new Float32Array(CURVE_SAMPLES);
      let sigPaired: Float32Array | null = null;
      let builtWaveKey = "";
      let builtDeckKey = "";
      let appliedTheme: ThemeMode | null = null;
      const animatedTubes: Array<{ mesh: THREE.Mesh; totalIndices: number }> = [];

      const getLaneZ = (which: 1 | 2, hasPaired: boolean, cmpKind: "none" | Waveform3DCompareLayout): number => {
        if (cmpKind === "overlay") return which === 1 ? -0.58 : 0.58;
        if (cmpKind === "side-by-side") return -0.95;
        if (!hasPaired) return 0;
        return which === 1 ? -1.48 : 1.48;
      };

      const getWaveBaseY = (mode: Waveform3DMode): number => (mode === "raw" ? 2.15 : 2.52);
      const getWaveAmp = (mode: Waveform3DMode): number => (mode === "raw" ? 1.02 : 0.9);

      const sampleCurveY = (
        which: 1 | 2,
        relUs: number,
        mode: Waveform3DMode,
        roi: TransientRoiWindow,
      ): { y: number; valNorm: number } => {
        const arr = which === 2 && sigPaired ? sigPaired : sigPrimary;
        const fracInRoi = relUsToRoiFrac(relUs, roi);
        const fIdx = THREE.MathUtils.clamp(fracInRoi * (arr.length - 1), 0, arr.length - 1);
        const i0 = Math.floor(fIdx);
        const i1 = Math.min(arr.length - 1, i0 + 1);
        const frac = fIdx - i0;
        const valNorm = arr[i0] * (1 - frac) + arr[i1] * frac;
        return {
          y: getWaveBaseY(mode) + valNorm * getWaveAmp(mode),
          valNorm,
        };
      };

      const clearGroup = (grp: THREE.Group) => {
        while (grp.children.length > 0) {
          const ch = grp.children[0];
          grp.remove(ch);
          if (ch instanceof THREE.Mesh) {
            ch.geometry.dispose();
            if (Array.isArray(ch.material)) ch.material.forEach((m) => m.dispose());
            else ch.material.dispose();
          }
        }
      };

      const applyThemeToStaticRig = (themeMode: ThemeMode) => {
        appliedTheme = themeMode;
        const pal = getScenePalette(themeMode);
        (scene.background as THREE.Color).setHex(pal.bgHex);
        (scene.fog as THREE.FogExp2).color.setHex(pal.bgHex);
        (scene.fog as THREE.FogExp2).density = pal.fogDensity;

        hemiLight.color.setHex(pal.hemiSky);
        hemiLight.groundColor.setHex(pal.hemiGround);
        hemiLight.intensity = pal.hemiIntensity;
        keyLight.intensity = pal.keyIntensity;
        rimLight.color.setHex(pal.rimColor);
        rimLight.intensity = pal.rimIntensity;

        outerFrameMat.color.setHex(pal.frameColor);
        bezelMat.color.setHex(pal.bezelColor);
        bezelMat.emissive.setHex(pal.bezelEmissive);
        uIsDark.value = pal.isDarkFloat;

        scannerPlaneMat.color.setHex(pal.scannerColor);
        scannerBeamMat.color.setHex(pal.scannerColor);

        algoPin1.setColors(pal.pin1Color, pal.pinHaloColor);
        algoPin2.setColors(pal.pin2Color, pal.pinHaloColor);
        ghostPin1.lineMat.color.setHex(pal.pin1Color);
        ghostPin1.ringMat.color.setHex(pal.pin1Color);
        ghostPin2.lineMat.color.setHex(pal.pin2Color);
        ghostPin2.ringMat.color.setHex(pal.pin2Color);

        bridgeBarMat.color.setHex(pal.bridgeColor);
        bridgeDrop1Mat.color.setHex(pal.pin1Color);
        bridgeDrop2Mat.color.setHex(pal.pin2Color);

        cal1.setStyle(pal.cal1Color, pal.calGlassOpacity);
        cal2.setStyle(pal.cal2Color, pal.calGlassOpacity);
      };

      const rebuildDeckAndBackWall = (st: typeof propsRef.current) => {
        const hasPaired = Boolean(st.pairedWaveform && st.pairedSamples);
        const cmpKind: "none" | Waveform3DCompareLayout = st.compareWaveform ? st.compareLayout : "none";
        const sr = st.waveform.sampleRateMhz || 1.25;
        builtDeckKey = `${hasPaired}::${st.theme}::${st.xAxisMode}::${sr}::${Math.round(st.waveform.peakCurrentKa ?? 10)}::${st.roi.startIdx}:${st.roi.endIdx}::${cmpKind}`;

        deckTex.dispose();
        deckTex = createCalibratedDeckTexture(
          renderer.capabilities.getMaxAnisotropy(),
          hasPaired,
          st.theme,
          st.xAxisMode,
          sr,
          st.roi,
          cmpKind,
        );
        deckMat.map = deckTex;
        deckMat.needsUpdate = true;

        backGridTex.dispose();
        backGridTex = createBackGridTexture(
          renderer.capabilities.getMaxAnisotropy(),
          st.theme,
          st.xAxisMode,
          st.waveform.peakCurrentKa ?? 10,
          st.roi,
          cmpKind,
        );
        backGridMat.map = backGridTex;
        backGridMat.needsUpdate = true;
      };

      const rebuildWaveformGeometry = (st: typeof propsRef.current) => {
        const wf = st.waveform;
        const peer = st.pairedWaveform;
        const cmpWf = st.compareWaveform;
        const cmpLayout = st.compareLayout;
        const cmpAlign = st.compareAlignment;
        const roi = st.roi;
        const mode = st.viewMode;
        const themeMode = st.theme;
        const smoothOn = st.smoothEnabled;

        builtWaveKey = [
          wf.id,
          st.primarySamples.length,
          peer?.id || "none",
          st.pairedSamples?.length || 0,
          cmpWf?.id || "none",
          st.compareSamples?.length || 0,
          cmpLayout,
          cmpAlign,
          roi.startIdx,
          roi.endIdx,
          mode,
          themeMode,
          smoothOn,
        ].join("::");

        const pal = getScenePalette(themeMode);
        const isComparing = Boolean(cmpWf && st.compareSamples && st.compareSamples.length > 4);
        const hasPaired = Boolean(peer && st.pairedSamples && st.pairedSamples.length > 4);

        const rawPrimary = extractPeakPreserving3DSeries(st.primarySamples, roi, CURVE_SAMPLES);
        sigPrimary = smoothOn ? smoothSignalZeroPhase(rawPrimary, 4, 2) : rawPrimary;

        const gridA = computeBSplineScalogram(st.primarySamples, roi.startIdx, roi.endIdx, TIME_STEPS, FREQ_BANDS);
        const pos = surfaceGeo.attributes.position;

        let rawCmpForGeometry: Float32Array | null = null;
        if (isComparing && cmpWf && st.compareSamples) {
          const cmpRoi = computeTransientRoi75k(
            st.compareSamples,
            cmpWf.sampleRateMhz || 1.25,
            st.roiSpanUs,
            cmpWf.anchorOffsetUs,
          );
          const rawCmpBase = extractPeakPreserving3DSeries(st.compareSamples, cmpRoi, CURVE_SAMPLES);
          const shiftBUs = cmpAlign === "aligned" ? wf.firstWaveUs - cmpWf.firstWaveUs : 0;
          rawCmpForGeometry = shiftSignalByUs(rawCmpBase, shiftBUs, roi.windowDurationUs);
          const gridB = shiftGridColumns(
            computeBSplineScalogram(st.compareSamples, cmpRoi.startIdx, cmpRoi.endIdx, TIME_STEPS, FREQ_BANDS),
            TIME_STEPS,
            FREQ_BANDS,
            (shiftBUs / Math.max(1, roi.windowDurationUs)) * TIME_STEPS,
          );

          if (cmpLayout === "side-by-side") {
            const midStep = Math.floor(TIME_STEPS / 2);
            for (let f = 0; f < FREQ_BANDS; f++) {
              for (let i = 0; i < TIME_STEPS; i++) {
                const idx = f * TIME_STEPS + i;
                if (Math.abs(i - midStep) <= 1) {
                  pos.setY(idx, 0.01);
                } else if (i < midStep) {
                  const srcI = Math.min(TIME_STEPS - 1, Math.round((i / Math.max(1, midStep - 2)) * (TIME_STEPS - 1)));
                  pos.setY(idx, gridA[f * TIME_STEPS + srcI] * 1.92);
                } else {
                  const srcI = Math.min(
                    TIME_STEPS - 1,
                    Math.round(((i - midStep - 1) / Math.max(1, TIME_STEPS - 1 - midStep - 1)) * (TIME_STEPS - 1)),
                  );
                  pos.setY(idx, gridB[f * TIME_STEPS + srcI] * 1.92);
                }
              }
            }
          } else {
            for (let f = 0; f < FREQ_BANDS; f++) {
              for (let i = 0; i < TIME_STEPS; i++) {
                const idx = f * TIME_STEPS + i;
                const diffEnergy = Math.abs(gridA[idx] - gridB[idx]) * 1.52 + 0.16 * Math.max(gridA[idx], gridB[idx]);
                pos.setY(idx, Math.min(1.42, diffEnergy) * 1.95);
              }
            }
          }
        } else {
          for (let f = 0; f < FREQ_BANDS; f++) {
            for (let i = 0; i < TIME_STEPS; i++) {
              const idx = f * TIME_STEPS + i;
              pos.setY(idx, gridA[idx] * 1.95);
            }
          }
        }
        pos.needsUpdate = true;
        surfaceGeo.computeVertexNormals();

        clearGroup(mainWaveGroup);
        clearGroup(multiScaleGroup);
        animatedTubes.length = 0;

        const baseY = getWaveBaseY(mode);
        const amp = getWaveAmp(mode);

        const buildTraceWithCurtain = (
          targetGroup: THREE.Group,
          sig: Float32Array,
          zPos: number,
          yBase: number,
          scaleAmp: number,
          colorHex: number,
          radius: number,
          curtainOpacity: number,
          xStart = -SPAN_X * 0.5,
          xSpan = SPAN_X,
        ) => {
          const pts: THREE.Vector3[] = [];
          for (let i = 0; i < sig.length; i++) {
            const x = xStart + (i / (sig.length - 1)) * xSpan;
            const y = yBase + sig[i] * scaleAmp;
            pts.push(new THREE.Vector3(x, y, zPos));
          }

          const baseRail = new THREE.Mesh(
            new THREE.BoxGeometry(xSpan, 0.018, 0.024),
            new THREE.MeshBasicMaterial({
              color: colorHex,
              transparent: true,
              opacity: themeMode === "dark" ? 0.35 : 0.45,
            }),
          );
          baseRail.position.set(xStart + xSpan * 0.5, yBase, zPos);
          targetGroup.add(baseRail);

          targetGroup.add(buildVolumetricCurtain(pts, yBase, colorHex, uScanX, curtainOpacity, pal.curtainWhiteMix));

          const curve = new THREE.CatmullRomCurve3(pts, false, "centripetal", 0.5);
          const tubeGeo = new THREE.TubeGeometry(curve, sig.length, radius, 12, false);
          // 采用无油腻塑料白斑的自发光数字示波线材质，深浅两套主题均清晰锐利
          const tubeMat = new THREE.MeshBasicMaterial({
            color: colorHex,
          });
          const tubeMesh = new THREE.Mesh(tubeGeo, tubeMat);
          const totalIndices = tubeGeo.index ? tubeGeo.index.count : 0;
          targetGroup.add(tubeMesh);
          animatedTubes.push({ mesh: tubeMesh, totalIndices });

          // 仅在深色暗室模式下叠加加法混合荧光光晕，浅色模式保持纯净锐利不发灰
          if (themeMode === "dark") {
            const haloGeo = new THREE.TubeGeometry(curve, sig.length, radius * 2.5, 8, false);
            const haloMat = new THREE.MeshBasicMaterial({
              color: colorHex,
              transparent: true,
              opacity: 0.16,
              blending: THREE.AdditiveBlending,
              depthWrite: false,
            });
            const haloMesh = new THREE.Mesh(haloGeo, haloMat);
            haloMesh.renderOrder = 1;
            targetGroup.add(haloMesh);
            animatedTubes.push({ mesh: haloMesh, totalIndices: haloGeo.index ? haloGeo.index.count : 0 });
          }
        };

        if (isComparing && cmpWf && rawCmpForGeometry) {
          sigPaired = smoothOn ? smoothSignalZeroPhase(rawCmpForGeometry, 4, 2) : rawCmpForGeometry;
          const sigDiff = new Float32Array(CURVE_SAMPLES);
          for (let i = 0; i < CURVE_SAMPLES; i++) sigDiff[i] = sigPrimary[i] - sigPaired[i];

          if (cmpLayout === "side-by-side") {
            buildTraceWithCurtain(mainWaveGroup, sigPrimary, -0.95, baseY, amp, pal.primaryWave, pal.tubeRadiusMain, pal.curtainOpacityMain * 0.92, -SPAN_X * 0.5, SIDE_BAY_SPAN);
            buildTraceWithCurtain(mainWaveGroup, sigPaired, -0.95, baseY, amp, pal.compareBWave, pal.tubeRadiusMain, pal.curtainOpacityMain * 0.92, SIDE_GAP_HALF, SIDE_BAY_SPAN);
            const dividerMat = new THREE.MeshBasicMaterial({
              color: pal.compareDiffWave,
              transparent: true,
              opacity: themeMode === "dark" ? 0.32 : 0.38,
              side: THREE.DoubleSide,
              depthWrite: false,
            });
            const divider = new THREE.Mesh(new THREE.PlaneGeometry(SPAN_Z * 0.65, 3.85), dividerMat);
            divider.rotation.y = Math.PI / 2;
            divider.position.set(0, 1.95, -0.95);
            mainWaveGroup.add(divider);
            buildTraceWithCurtain(mainWaveGroup, sigDiff, 2.22, 1.72, amp * 0.78, pal.compareDiffWave, pal.tubeRadiusMulti * 1.06, pal.curtainOpacityMain * 0.98);
          } else {
            buildTraceWithCurtain(mainWaveGroup, sigPrimary, -0.58, baseY, amp, pal.primaryWave, pal.tubeRadiusMain, pal.curtainOpacityMain * 0.85);
            buildTraceWithCurtain(mainWaveGroup, sigPaired, 0.58, baseY, amp, pal.compareBWave, pal.tubeRadiusMain, pal.curtainOpacityMain * 0.85);
            buildTraceWithCurtain(mainWaveGroup, sigDiff, 2.15, 1.72, amp * 0.8, pal.compareDiffWave, pal.tubeRadiusMulti * 1.08, pal.curtainOpacityMain * 1.02);
          }

          algoPin1.setColors(pal.primaryWave, pal.pinHaloColor);
          algoPin2.setColors(pal.compareBWave, pal.pinHaloColor);
          bridgeDrop1Mat.color.setHex(pal.primaryWave);
          bridgeDrop2Mat.color.setHex(pal.compareBWave);

          const d1A = deriveD1AndEnvelope75k(sigPrimary).d1;
          const d1B = deriveD1AndEnvelope75k(sigPaired).d1;
          const d1Diff = new Float32Array(CURVE_SAMPLES);
          for (let i = 0; i < CURVE_SAMPLES; i++) d1Diff[i] = d1A[i] - d1B[i];
          buildTraceWithCurtain(multiScaleGroup, d1A, -2.05, 2.25, 1.04, pal.primaryWave, pal.tubeRadiusMulti, pal.curtainOpacityMulti);
          buildTraceWithCurtain(multiScaleGroup, d1B, 0.0, 2.25, 1.04, pal.compareBWave, pal.tubeRadiusMulti, pal.curtainOpacityMulti);
          buildTraceWithCurtain(multiScaleGroup, d1Diff, 2.05, 2.25, 0.92, pal.compareDiffWave, pal.tubeRadiusMulti, pal.curtainOpacityMulti);
        } else {
          let rawPaired: Float32Array | null = null;
          if (hasPaired && peer && st.pairedSamples) {
            // 强制对端波形严格截取与主波相同的 [roi.startUs, roi.endUs] 微秒区间，保证双端 3D 波道与波头标点同轴零错位
            const peerSr = Math.max(0.05, peer.sampleRateMhz || wf.sampleRateMhz || 1.25);
            const peerTotal = st.pairedSamples.length;
            const peerStartIdx = Math.max(0, Math.min(peerTotal - 1, Math.floor(roi.startUs * peerSr)));
            const peerEndIdx = Math.max(peerStartIdx, Math.min(peerTotal - 1, Math.ceil(roi.endUs * peerSr)));
            const peerAlignedRoi: TransientRoiWindow = {
              ...roi,
              totalSamples: peerTotal,
              startIdx: peerStartIdx,
              endIdx: peerEndIdx,
              windowSamples: Math.max(2, peerEndIdx - peerStartIdx + 1),
            };
            rawPaired = extractPeakPreserving3DSeries(st.pairedSamples, peerAlignedRoi, CURVE_SAMPLES);
          }
          sigPaired = rawPaired ? (smoothOn ? smoothSignalZeroPhase(rawPaired, 4, 2) : rawPaired) : null;

          algoPin1.setColors(pal.pin1Color, pal.pinHaloColor);
          algoPin2.setColors(pal.pin2Color, pal.pinHaloColor);
          bridgeDrop1Mat.color.setHex(pal.pin1Color);
          bridgeDrop2Mat.color.setHex(pal.pin2Color);

          const zM = getLaneZ(1, hasPaired, "none");
          buildTraceWithCurtain(mainWaveGroup, sigPrimary, zM, baseY, amp, pal.primaryWave, pal.tubeRadiusMain, pal.curtainOpacityMain);

          if (sigPaired) {
            const zN = getLaneZ(2, true, "none");
            buildTraceWithCurtain(mainWaveGroup, sigPaired, zN, baseY, amp, pal.pairedWave, pal.tubeRadiusMain, pal.curtainOpacityMain * 0.96);
          }

          // 真实样点多尺度分量分解（d1 高频细节 / d2 中频带通 / d3 瞬态能量包络）
          const deriv = deriveD1AndEnvelope75k(sigPrimary);
          const lowPass = smoothSignalZeroPhase(sigPrimary, 6, 2);
          const d2Sig = new Float32Array(CURVE_SAMPLES);
          for (let i = 0; i < CURVE_SAMPLES; i++) d2Sig[i] = sigPrimary[i] - lowPass[i];

          buildTraceWithCurtain(multiScaleGroup, deriv.d1, -2.15, 2.25, 1.08, pal.d1Color, pal.tubeRadiusMulti, pal.curtainOpacityMulti);
          buildTraceWithCurtain(multiScaleGroup, d2Sig, 0.0, 2.25, 0.98, pal.d2Color, pal.tubeRadiusMulti, pal.curtainOpacityMulti * 0.92);
          buildTraceWithCurtain(multiScaleGroup, deriv.env, 2.15, 2.25, 0.88, pal.d3Color, pal.tubeRadiusMulti, pal.curtainOpacityMulti * 0.88);
        }
      };

      applyThemeToStaticRig(propsRef.current.theme);
      rebuildDeckAndBackWall(propsRef.current);
      rebuildWaveformGeometry(propsRef.current);

      let sweepProgress = 0;
      let sweepActive = true;
      let lockPulse1 = 0;
      let lockPulse2 = 0;
      let activeDrag: "algo1" | "algo2" | "cal1" | "cal2" | null = null;
      const raycaster = new THREE.Raycaster();
      const pointerNdc = new THREE.Vector2();
      const dragPlane = new THREE.Plane(new THREE.Vector3(0, 0, 1), 0);
      const dragHit = new THREE.Vector3();
      const projVec = new THREE.Vector3();
      const tmpVec = new THREE.Vector3();

      let frameId = 0;
      let disposed = false;
      let renderBusy = false;
      let renderDirty = false;
      let lastTime = performance.now();

      const projectToScreen = (x: number, y: number, z: number, cw: number, ch: number) => {
        tmpVec.set(x, y, z);
        projVec.copy(tmpVec).project(camera);
        return {
          visible: projVec.z <= 1.0 && projVec.z >= -1.0,
          sx: (projVec.x * 0.5 + 0.5) * cw,
          sy: (-projVec.y * 0.5 + 0.5) * ch,
        };
      };

      const hideEl = (el: HTMLDivElement | null) => {
        if (!el) return;
        el.style.opacity = "0";
        el.style.pointerEvents = "none";
      };

      const hideSvgLeader = (poly: SVGPolylineElement | null, dot: SVGCircleElement | null) => {
        if (poly) poly.style.opacity = "0";
        if (dot) dot.style.opacity = "0";
      };

      const setSvgElbow = (
        poly: SVGPolylineElement | null,
        dot: SVGCircleElement | null,
        cardCx: number,
        cardBottomY: number,
        pinX: number,
        pinY: number,
      ) => {
        if (poly) {
          const midY = cardBottomY + Math.max(8, Math.min(22, (pinY - cardBottomY) * 0.42));
          poly.setAttribute(
            "points",
            `${cardCx.toFixed(1)},${cardBottomY.toFixed(1)} ${cardCx.toFixed(1)},${midY.toFixed(1)} ${pinX.toFixed(1)},${pinY.toFixed(1)}`,
          );
          poly.style.opacity = "1";
        }
        if (dot) {
          dot.setAttribute("cx", pinX.toFixed(1));
          dot.setAttribute("cy", pinY.toFixed(1));
          dot.style.opacity = "1";
        }
      };

      const layoutCalloutsZeroOcclusion = (
        p1World: { x: number; y: number; z: number; visible: boolean },
        p2World: { x: number; y: number; z: number; visible: boolean },
        bridgeWorld: { x: number; y: number; z: number; visible: boolean },
      ) => {
        const cw = container.clientWidth || 960;
        const ch = container.clientHeight || 460;
        const marginX = 10;
        const bottomSafe = ch - 66;

        const sbEl = statusBarRef.current;
        const sbRight = sbEl ? sbEl.offsetLeft + sbEl.offsetWidth + 12 : 340;
        const sbBottom = sbEl ? sbEl.offsetTop + sbEl.offsetHeight + 8 : 42;

        const el1 = labelA1Ref.current;
        const el2 = labelA2Ref.current;
        const elB = labelBridgeRef.current;

        const s1 = p1World.visible ? projectToScreen(p1World.x, p1World.y, p1World.z, cw, ch) : { visible: false, sx: 0, sy: 0 };
        const s2 = p2World.visible ? projectToScreen(p2World.x, p2World.y, p2World.z, cw, ch) : { visible: false, sx: 0, sy: 0 };
        const sB = bridgeWorld.visible ? projectToScreen(bridgeWorld.x, bridgeWorld.y, bridgeWorld.z, cw, ch) : { visible: false, sx: 0, sy: 0 };

        const w1 = el1?.offsetWidth || 132;
        const h1 = el1?.offsetHeight || 46;
        const w2 = el2?.offsetWidth || 132;
        const h2 = el2?.offsetHeight || 46;
        const wB = elB?.offsetWidth || 236;
        const hB = elB?.offsetHeight || 24;

        interface Box {
          left: number;
          top: number;
          w: number;
          h: number;
          ax: number;
          ay: number;
          active: boolean;
        }

        const topMinForPins = sB.visible ? sbBottom + hB + 12 : sbBottom + 4;

        const box1: Box = {
          left: THREE.MathUtils.clamp(s1.sx - w1 * 0.5, marginX, cw - marginX - w1),
          top: THREE.MathUtils.clamp(s1.sy - h1 - 36, topMinForPins, Math.max(topMinForPins, bottomSafe - h1)),
          w: w1,
          h: h1,
          ax: s1.sx,
          ay: s1.sy,
          active: s1.visible,
        };

        const box2: Box = {
          left: THREE.MathUtils.clamp(s2.sx - w2 * 0.5, marginX, cw - marginX - w2),
          top: THREE.MathUtils.clamp(s2.sy - h2 - 36, topMinForPins, Math.max(topMinForPins, bottomSafe - h2)),
          w: w2,
          h: h2,
          ax: s2.sx,
          ay: s2.sy,
          active: s2.visible,
        };

        if (box1.active && box2.active) {
          const leftBox = box1.ax <= box2.ax ? box1 : box2;
          const rightBox = box1.ax <= box2.ax ? box2 : box1;
          const GAP_X = 18;
          const overlapX = leftBox.left + leftBox.w + GAP_X - rightBox.left;
          const overlapY = !(leftBox.top + leftBox.h + 8 < rightBox.top || rightBox.top + rightBox.h + 8 < leftBox.top);

          if (overlapX > 0 && overlapY) {
            const half = overlapX * 0.5;
            leftBox.left -= half;
            rightBox.left += half;

            if (leftBox.left < marginX) {
              const push = marginX - leftBox.left;
              leftBox.left = marginX;
              rightBox.left = Math.min(cw - marginX - rightBox.w, rightBox.left + push);
            }
            if (rightBox.left + rightBox.w > cw - marginX) {
              const push = rightBox.left + rightBox.w - (cw - marginX);
              rightBox.left = cw - marginX - rightBox.w;
              leftBox.left = Math.max(marginX, leftBox.left - push);
            }
            if (leftBox.left + leftBox.w + 10 > rightBox.left) {
              rightBox.top = Math.min(bottomSafe - rightBox.h, leftBox.top + leftBox.h + 10);
            }
          }
        }

        if (elB && sB.visible) {
          let bLeft = THREE.MathUtils.clamp(sB.sx - wB * 0.5, marginX, cw - marginX - wB);
          const highestPinTop =
            box1.active && box2.active
              ? Math.min(box1.top, box2.top)
              : box1.active
                ? box1.top
                : box2.active
                  ? box2.top
                  : sB.sy - 28;
          let bTop = highestPinTop - hB - 10;
          if (bTop < sbBottom && bLeft < sbRight) {
            if (sbRight + wB <= cw - marginX) bLeft = sbRight;
            else bTop = sbBottom + 4;
          }
          if (bTop < 10) bTop = 10;

          const minAllowedPinTop = bTop + hB + 10;
          if (box1.active && box1.top < minAllowedPinTop) box1.top = Math.min(bottomSafe - box1.h, minAllowedPinTop);
          if (box2.active && box2.top < minAllowedPinTop) box2.top = Math.min(bottomSafe - box2.h, minAllowedPinTop);

          elB.style.opacity = "1";
          elB.style.transform = `translate3d(${bLeft.toFixed(1)}px, ${bTop.toFixed(1)}px, 0)`;
        } else {
          hideEl(elB);
        }

        if (el1 && box1.active) {
          el1.style.opacity = "1";
          el1.style.transform = `translate3d(${box1.left.toFixed(1)}px, ${box1.top.toFixed(1)}px, 0)`;
          setSvgElbow(leaderA1Ref.current, dotA1Ref.current, box1.left + box1.w * 0.5, box1.top + box1.h, box1.ax, box1.ay);
        } else {
          hideEl(el1);
          hideSvgLeader(leaderA1Ref.current, dotA1Ref.current);
        }

        if (el2 && box2.active) {
          el2.style.opacity = "1";
          el2.style.transform = `translate3d(${box2.left.toFixed(1)}px, ${box2.top.toFixed(1)}px, 0)`;
          setSvgElbow(leaderA2Ref.current, dotA2Ref.current, box2.left + box2.w * 0.5, box2.top + box2.h, box2.ax, box2.ay);
        } else {
          hideEl(el2);
          hideSvgLeader(leaderA2Ref.current, dotA2Ref.current);
        }
      };

      const drawFrame = () => {
        if (disposed) return;
        renderDirty = false;
        const now = performance.now();
        const dt = Math.min((now - lastTime) * 0.001, 0.065);
        lastTime = now;

        const st = propsRef.current;
        if (appliedTheme !== st.theme) applyThemeToStaticRig(st.theme);

        const hasPaired = Boolean(st.pairedWaveform && st.pairedSamples);
        const cmpKind: "none" | Waveform3DCompareLayout = st.compareWaveform ? st.compareLayout : "none";
        const sr = st.waveform.sampleRateMhz || 1.25;
        const desiredDeckKey = `${hasPaired}::${st.theme}::${st.xAxisMode}::${sr}::${Math.round(st.waveform.peakCurrentKa ?? 10)}::${st.roi.startIdx}:${st.roi.endIdx}::${cmpKind}`;
        if (desiredDeckKey !== builtDeckKey) rebuildDeckAndBackWall(st);

        const desiredWaveKey = [
          st.waveform.id,
          st.primarySamples.length,
          st.pairedWaveform?.id || "none",
          st.pairedSamples?.length || 0,
          st.compareWaveform?.id || "none",
          st.compareSamples?.length || 0,
          st.compareLayout,
          st.compareAlignment,
          st.roi.startIdx,
          st.roi.endIdx,
          st.viewMode,
          st.theme,
          st.smoothEnabled,
        ].join("::");
        if (desiredWaveKey !== builtWaveKey) rebuildWaveformGeometry(st);

        let needsMore = false;
        if (sweepActive) {
          sweepProgress = Math.min(1.0, sweepProgress + dt * (lowPerfMode ? 0.85 : 0.49));
          if (sweepProgress >= 1.0) {
            sweepActive = false;
            setAnimPlaying(false);
          } else {
            needsMore = true;
          }
        }

        const scanX = sweepProgress * SPAN_X - SPAN_X * 0.5;
        uScanX.value = sweepActive ? scanX : SPAN_X * 0.5 + 1.5;

        scannerGroup.visible = sweepActive;
        scannerGroup.position.x = scanX;

        const tubeFactor = sweepActive ? THREE.MathUtils.clamp(sweepProgress, 0.01, 1.0) : 1.0;
        for (let i = 0; i < animatedTubes.length; i++) {
          const { mesh, totalIndices } = animatedTubes[i];
          const count = Math.floor((totalIndices * tubeFactor) / 6) * 6;
          mesh.geometry.setDrawRange(0, Math.max(6, count));
        }

        surfaceMesh.visible = st.viewMode === "surface" || st.viewMode === "spectrogram";
        mainWaveGroup.visible = st.viewMode === "surface" || st.viewMode === "raw";
        multiScaleGroup.visible = st.viewMode === "multiscale";
        backGridWall.visible = st.viewMode !== "spectrogram";

        const z1 = getLaneZ(1, hasPaired, cmpKind);
        const z2 = getLaneZ(2, hasPaired, cmpKind);
        const effT2Us =
          st.compareWaveform && st.compareAlignment === "aligned" ? st.draftT1Us : st.draftT2Us;
        const x1 =
          cmpKind === "side-by-side"
            ? relUsToSideWorldX(st.draftT1Us, "left", st.roi)
            : relUsToWorldX(st.draftT1Us, st.roi);
        const x2 =
          cmpKind === "side-by-side"
            ? relUsToSideWorldX(effT2Us, "right", st.roi)
            : relUsToWorldX(effT2Us, st.roi);
        const s1 = sampleCurveY(1, st.draftT1Us, st.viewMode, st.roi);
        const s2 = sampleCurveY(2, effT2Us, st.viewMode, st.roi);

        const pin1Revealed = !sweepActive || scanX >= x1;
        const pin2Revealed = !sweepActive || scanX >= x2;

        algoPin1.group.visible = pin1Revealed;
        algoPin1.group.position.set(x1, 0, z1);
        algoPin1.head.position.y = s1.y;
        algoPin1.stem.scale.y = Math.max(0.1, s1.y - 0.03);

        algoPin2.group.visible = pin2Revealed;
        algoPin2.group.position.set(x2, 0, z2);
        algoPin2.head.position.y = s2.y;
        algoPin2.stem.scale.y = Math.max(0.1, s2.y - 0.03);

        const scaleBoost = st.manualCalibrating ? 1.15 : 1.0;
        if (pin1Revealed && lockPulse1 < 1.0) {
          lockPulse1 = Math.min(1.0, lockPulse1 + dt * 1.9);
          algoPin1.shockRing.scale.setScalar(1.0 + lockPulse1 * 3.4);
          (algoPin1.shockRing.material as THREE.MeshBasicMaterial).opacity = (1.0 - lockPulse1) * 0.85;
          algoPin1.head.scale.setScalar(1.0 + Math.sin(lockPulse1 * Math.PI) * 0.45);
          needsMore = true;
        } else {
          (algoPin1.shockRing.material as THREE.MeshBasicMaterial).opacity = 0;
          algoPin1.head.scale.setScalar(activeDrag === "algo1" ? 1.32 : scaleBoost);
        }

        if (pin2Revealed && lockPulse2 < 1.0) {
          lockPulse2 = Math.min(1.0, lockPulse2 + dt * 1.9);
          algoPin2.shockRing.scale.setScalar(1.0 + lockPulse2 * 3.4);
          (algoPin2.shockRing.material as THREE.MeshBasicMaterial).opacity = (1.0 - lockPulse2) * 0.85;
          algoPin2.head.scale.setScalar(1.0 + Math.sin(lockPulse2 * Math.PI) * 0.45);
          needsMore = true;
        } else {
          (algoPin2.shockRing.material as THREE.MeshBasicMaterial).opacity = 0;
          algoPin2.head.scale.setScalar(activeDrag === "algo2" ? 1.32 : scaleBoost);
        }

        ghostPin1.group.visible = !st.compareWaveform && st.isDirty && Math.abs(st.draftT1Us - st.committedT1Us) > 0.08;
        ghostPin1.group.position.set(relUsToWorldX(st.committedT1Us, st.roi), 0, z1);
        ghostPin2.group.visible = !st.compareWaveform && st.isDirty && Math.abs(st.draftT2Us - st.committedT2Us) > 0.08;
        ghostPin2.group.position.set(relUsToWorldX(st.committedT2Us, st.roi), 0, z2);

        const bothRevealed = pin1Revealed && pin2Revealed;
        bridgeGroup.visible = bothRevealed;
        const bridgeY = Math.max(s1.y, s2.y) + 0.56;
        const midX = (x1 + x2) * 0.5;
        const midZ = (z1 + z2) * 0.5;
        // 三维空间测量桥：两端严格锚定在 (x1, s1.y, z1) 与 (x2, s2.y, z2) 正上方，消除透视悬空错位
        bridgeLinePositions[0] = x1;
        bridgeLinePositions[1] = s1.y + 0.24;
        bridgeLinePositions[2] = z1;
        bridgeLinePositions[3] = x1;
        bridgeLinePositions[4] = bridgeY;
        bridgeLinePositions[5] = z1;
        bridgeLinePositions[6] = x2;
        bridgeLinePositions[7] = bridgeY;
        bridgeLinePositions[8] = z2;
        bridgeLinePositions[9] = x2;
        bridgeLinePositions[10] = s2.y + 0.24;
        bridgeLinePositions[11] = z2;
        bridgeLineGeo.attributes.position.needsUpdate = true;
        bridgeDrop1.position.set(x1, bridgeY, z1);
        bridgeDrop2.position.set(x2, bridgeY, z2);

        cal1.group.visible = st.calipersEnabled;
        cal2.group.visible = st.calipersEnabled;
        cal1.group.position.x = relUsToWorldX(st.caliperC1Us, st.roi);
        cal2.group.position.x = relUsToWorldX(st.caliperC2Us, st.roi);

        if (cameraTargetRef.current.active) {
          const factor = 1 - Math.exp(-6.8 * dt);
          camera.position.lerp(cameraTargetRef.current.pos, factor);
          controls.target.lerp(cameraTargetRef.current.target, factor);
          if (
            camera.position.distanceTo(cameraTargetRef.current.pos) < 0.03 &&
            controls.target.distanceTo(cameraTargetRef.current.target) < 0.03
          ) {
            camera.position.copy(cameraTargetRef.current.pos);
            camera.lookAt(cameraTargetRef.current.target);
            controls.target.copy(cameraTargetRef.current.target);
            cameraTargetRef.current.active = false;
          } else {
            needsMore = true;
          }
        }

        if (controls.update()) needsMore = true;
        renderer.render(scene, camera);

        layoutCalloutsZeroOcclusion(
          { x: x1, y: s1.y + 0.14, z: z1, visible: pin1Revealed },
          { x: x2, y: s2.y + 0.14, z: z2, visible: pin2Revealed },
          { x: midX, y: bridgeY + 0.18, z: midZ, visible: bothRevealed },
        );

        const done = () => {
          renderBusy = false;
          if (!disposed && (renderDirty || needsMore)) requestRender();
        };

        if (isSoftwareGl) {
          scheduleAfterDraw(renderer, done, (id) => {
            frameId = id;
          });
        } else {
          done();
        }
      };

      const requestRender = () => {
        if (disposed) return;
        if (renderBusy) {
          renderDirty = true;
          return;
        }
        renderBusy = true;
        frameId = requestAnimationFrame(drawFrame);
      };

      triggerRenderRef.current = requestRender;
      triggerReplayRef.current = () => {
        sweepProgress = 0;
        sweepActive = true;
        lockPulse1 = 0;
        lockPulse2 = 0;
        lastTime = performance.now();
        setAnimPlaying(true);
        requestRender();
      };

      const setPointerFromEvent = (e: PointerEvent) => {
        const rect = canvas.getBoundingClientRect();
        pointerNdc.x = ((e.clientX - rect.left) / rect.width) * 2 - 1;
        pointerNdc.y = -((e.clientY - rect.top) / rect.height) * 2 + 1;
      };

      // 防误触：仅当开启「人工校验」时才把 algoPin1 / algoPin2 加入射线拖拽拾取目标！
      const getPickTargets = (): THREE.Object3D[] => {
        const list: THREE.Object3D[] = [];
        if (propsRef.current.manualCalibrating && !propsRef.current.compareWaveform) {
          list.push(algoPin1.hitTarget, algoPin2.hitTarget);
        }
        if (propsRef.current.calipersEnabled) {
          list.push(cal1.hitTarget, cal2.hitTarget);
        }
        return list;
      };

      const onPointerDown = (e: PointerEvent) => {
        if (e.button !== 0) return;
        setPointerFromEvent(e);
        raycaster.setFromCamera(pointerNdc, camera);
        const hits = raycaster.intersectObjects(getPickTargets(), false);
        if (hits.length > 0) {
          const dragId = hits[0].object.userData.dragId as "algo1" | "algo2" | "cal1" | "cal2";
          activeDrag = dragId;
          setDraggingId(dragId);
          controls.enabled = false;
          cameraTargetRef.current.active = false;

          const camDir = new THREE.Vector3();
          camera.getWorldDirection(camDir);
          if (Math.abs(camDir.y) > 0.78) {
            dragPlane.setFromNormalAndCoplanarPoint(new THREE.Vector3(0, 1, 0), hits[0].point);
          } else {
            dragPlane.setFromNormalAndCoplanarPoint(new THREE.Vector3(0, 0, 1), hits[0].point);
          }
          canvas.setPointerCapture(e.pointerId);
          canvas.style.cursor = "grabbing";
          requestRender();
        }
      };

      const onPointerMove = (e: PointerEvent) => {
        setPointerFromEvent(e);
        raycaster.setFromCamera(pointerNdc, camera);

        if (activeDrag) {
          if (raycaster.ray.intersectPlane(dragPlane, dragHit)) {
            const st = propsRef.current;
            const isSideCmp = Boolean(st.compareWaveform && st.compareLayout === "side-by-side");
            if (activeDrag === "algo1") {
              const nextUs = Number(
                (isSideCmp ? sideWorldXToRelUs(dragHit.x, "left", st.roi) : worldXToRelUs(dragHit.x, st.roi)).toFixed(2),
              );
              st.onDragAlgoPoints(nextUs, st.draftT2Us);
            } else if (activeDrag === "algo2") {
              const nextUs = Number(
                (isSideCmp ? sideWorldXToRelUs(dragHit.x, "right", st.roi) : worldXToRelUs(dragHit.x, st.roi)).toFixed(2),
              );
              st.onDragAlgoPoints(st.draftT1Us, nextUs);
            } else if (activeDrag === "cal1") {
              const nextUs = Number(worldXToRelUs(dragHit.x, st.roi).toFixed(2));
              st.onDragCalipers(nextUs, st.caliperC2Us);
            } else if (activeDrag === "cal2") {
              const nextUs = Number(worldXToRelUs(dragHit.x, st.roi).toFixed(2));
              st.onDragCalipers(st.caliperC1Us, nextUs);
            }
            requestRender();
          }
          return;
        }

        const targets = getPickTargets();
        const hits = targets.length > 0 ? raycaster.intersectObjects(targets, false) : [];
        if (hits.length > 0) {
          const hitId = hits[0].object.userData.dragId as "algo1" | "algo2" | "cal1" | "cal2";
          canvas.style.cursor = "ew-resize";
          setActiveHoverId((prev) => (prev === hitId ? prev : hitId));
        } else {
          canvas.style.cursor = "grab";
          setActiveHoverId((prev) => (prev === null ? prev : null));
        }
      };

      const onPointerUp = (e: PointerEvent) => {
        if (!activeDrag) return;
        activeDrag = null;
        setDraggingId(null);
        controls.enabled = true;
        if (canvas.hasPointerCapture(e.pointerId)) canvas.releasePointerCapture(e.pointerId);
        canvas.style.cursor = "grab";
        requestRender();
      };

      canvas.addEventListener("pointerdown", onPointerDown);
      canvas.addEventListener("pointermove", onPointerMove);
      canvas.addEventListener("pointerup", onPointerUp);
      canvas.addEventListener("pointercancel", onPointerUp);

      const onControlStart = () => {
        cameraTargetRef.current.active = false;
        requestRender();
      };
      const onControlChange = () => requestRender();
      controls.addEventListener("start", onControlStart);
      controls.addEventListener("change", onControlChange);

      const resizeObserver = new ResizeObserver(() => {
        const w = container.clientWidth;
        const h = container.clientHeight;
        if (w <= 0 || h <= 0) return;
        camera.aspect = w / h;
        camera.updateProjectionMatrix();
        renderer.setSize(w, h);
        requestRender();
      });
      resizeObserver.observe(container);

      requestRender();

      return () => {
        disposed = true;
        triggerRenderRef.current = () => {};
        triggerReplayRef.current = () => {};
        cancelAnimationFrame(frameId);
        clearTimeout(frameId);
        resizeObserver.disconnect();
        canvas.removeEventListener("pointerdown", onPointerDown);
        canvas.removeEventListener("pointermove", onPointerMove);
        canvas.removeEventListener("pointerup", onPointerUp);
        canvas.removeEventListener("pointercancel", onPointerUp);
        controls.removeEventListener("start", onControlStart);
        controls.removeEventListener("change", onControlChange);
        controls.dispose();
        scene.traverse((o) => {
          if (o instanceof THREE.Mesh) {
            o.geometry.dispose();
            if (Array.isArray(o.material)) o.material.forEach((m) => m.dispose());
            else o.material.dispose();
          }
        });
        deckTex.dispose();
        backGridTex.dispose();
        envTexture.dispose();
        renderer.dispose();
        if (canvas.parentElement === container) container.removeChild(canvas);
      };
    }, [lowPerfMode]);

    const hasPaired = Boolean(pairedWaveform && pairedSamples);
    const sr = Math.max(0.05, waveform.sampleRateMhz || 1.25);
    const triggerPtBase = Math.round(waveform.anchorOffsetUs * sr);
    const t1Pt = usToSamplePoint(draftT1Us, sr);
    const t2Pt = usToSamplePoint(draftT2Us, sr);
    const t1AbsPt = triggerPtBase + t1Pt;
    const t2AbsPt = triggerPtBase + t2Pt;
    const commit1Pt = usToSamplePoint(committedT1Us, sr);
    const commit2Pt = usToSamplePoint(committedT2Us, sr);
    const offset1Us = draftT1Us - committedT1Us;
    const offset2Us = draftT2Us - committedT2Us;
    const offset1Pt = t1Pt - commit1Pt;
    const offset2Pt = t2Pt - commit2Pt;

    const deltaTUs = draftT2Us - draftT1Us;
    const deltaNPts = Math.abs(t1Pt - t2Pt);

    const cal1Pt = usToSamplePoint(caliperC1Us, sr);
    const cal2Pt = usToSamplePoint(caliperC2Us, sr);
    const calDeltaUs = Math.abs(caliperC2Us - caliperC1Us);
    const calDeltaPts = Math.abs(cal2Pt - cal1Pt);
    const calReflectKm = (waveVelocityKmPerMs * calDeltaUs) / 2000;
    const calFreqKhz = calDeltaUs > 0.2 ? 1000 / calDeltaUs : 0;

    const bridgeDistanceKm = useMemo(() => {
      if (!linkedFault) return null;
      if (hasPaired) {
        return doubleEndDistanceKm(
          linkedFault.totalLengthKm,
          waveVelocityKmPerMs,
          draftT1Us / 1000,
          draftT2Us / 1000,
        ).clampedAKm;
      }
      return singleEndDistanceKm(
        linkedFault.totalLengthKm,
        waveVelocityKmPerMs,
        draftT1Us / 1000,
        draftT2Us / 1000,
      ).clampedDirectKm;
    }, [linkedFault, hasPaired, waveVelocityKmPerMs, draftT1Us, draftT2Us]);

    const pal = getScenePalette(theme);
    const isDark = theme === "dark";

    const { roi, overview } = full75kData;
    const roiLeftPct = (roi.startIdx / Math.max(1, roi.totalSamples)) * 100;
    const roiWidthPct = Math.max(1.4, (roi.windowSamples / Math.max(1, roi.totalSamples)) * 100);
    const miniSvgPath = useMemo(() => {
      const n = overview.min.length;
      const parts: string[] = [];
      for (let i = 0; i < n; i++) {
        const x = (i / Math.max(1, n - 1)) * 1000;
        const yMax = 14 - overview.max[i] * 12;
        const yMin = 14 - overview.min[i] * 12;
        parts.push(`M${x.toFixed(1)},${yMax.toFixed(1)} L${x.toFixed(1)},${yMin.toFixed(1)}`);
      }
      return parts.join(" ");
    }, [overview]);

    return (
      <div className="relative w-full h-full overflow-hidden select-none" style={{ backgroundColor: pal.bgCss }}>
        <div ref={mountRef} className="w-full h-full" />

        <svg className="absolute inset-0 w-full h-full z-10 pointer-events-none">
          <polyline
            ref={leaderA1Ref}
            fill="none"
            stroke={compareWaveform ? "#38BDF8" : "#F43F5E"}
            strokeWidth="1.35"
            strokeDasharray="3 2"
            style={{ opacity: 0 }}
          />
          <circle
            ref={dotA1Ref}
            r="3.2"
            fill={compareWaveform ? "#38BDF8" : "#F43F5E"}
            stroke="#FFFFFF"
            strokeWidth="1.2"
            style={{ opacity: 0 }}
          />
          <polyline
            ref={leaderA2Ref}
            fill="none"
            stroke={compareWaveform ? "#F59E0B" : "#14B8A6"}
            strokeWidth="1.35"
            strokeDasharray="3 2"
            style={{ opacity: 0 }}
          />
          <circle
            ref={dotA2Ref}
            r="3.2"
            fill={compareWaveform ? "#F59E0B" : "#14B8A6"}
            stroke="#FFFFFF"
            strokeWidth="1.2"
            style={{ opacity: 0 }}
          />
        </svg>

        {/* 第 1 层：标点 1 信息框（零遮挡 AABB 实时防撞） */}
        <div
          ref={labelA1Ref}
          style={{ opacity: 0, left: 0, top: 0 }}
          className="absolute z-20 pointer-events-none transition-opacity duration-150"
        >
          <div
            className={`px-2 py-1 rounded-md border shadow-md font-mono-num text-[10px] leading-tight whitespace-nowrap ${
              draggingId === "algo1" || activeHoverId === "algo1"
                ? "bg-[#881337] border-[#FDA4AF] text-white scale-105"
                : "bg-[#091529]/95 border-[#F43F5E]/85 text-white"
            }`}
          >
            <div className="flex items-center gap-1.5 font-sans font-semibold text-[10px]">
              <span className={`w-1.5 h-1.5 rounded-full inline-block ${compareWaveform ? "bg-[#38BDF8]" : "bg-[#FB7185]"}`} />
              <span>
                {compareWaveform
                  ? `基准 A · ${waveform.lineName}`
                  : Math.abs(offset1Us) > 0.08
                    ? "人工校验点 M*"
                    : hasPaired
                      ? "算法首波点 M"
                      : "算法首波点 T1"}
              </span>
            </div>
            {xAxisMode === "time" ? (
              <>
                <div className="text-[#FDA4AF] font-bold mt-0.5">
                  {draftT1Us.toFixed(2)} μs
                  {!compareWaveform && Math.abs(offset1Us) > 0.08 && (
                    <span className="ml-1 text-[#FDE047]">
                      ({offset1Us > 0 ? "+" : ""}
                      {offset1Us.toFixed(2)})
                    </span>
                  )}
                </div>
                <div className="text-sky-200/90 text-[9.5px]">
                  #{t1AbsPt.toLocaleString()} (相对#{t1Pt})
                </div>
              </>
            ) : (
              <>
                <div className="text-[#FDA4AF] font-bold mt-0.5">
                  #{t1AbsPt.toLocaleString()} 点
                  {!compareWaveform && offset1Pt !== 0 && (
                    <span className="ml-1 text-[#FDE047]">
                      ({offset1Pt > 0 ? "+" : ""}
                      {offset1Pt})
                    </span>
                  )}
                </div>
                <div className="text-sky-200/90 text-[9.5px]">时刻 +{draftT1Us.toFixed(2)} μs</div>
              </>
            )}
            {manualCalibrating && (draggingId === "algo1" || activeHoverId === "algo1") && (
              <div className="text-[9px] text-slate-300 mt-0.5 font-sans">左右拖动微调波头 · {waveform.deviceId}</div>
            )}
          </div>
        </div>

        {/* 第 1 层：标点 2 信息框 */}
        <div
          ref={labelA2Ref}
          style={{ opacity: 0, left: 0, top: 0 }}
          className="absolute z-20 pointer-events-none transition-opacity duration-150"
        >
          <div
            className={`px-2 py-1 rounded-md border shadow-md font-mono-num text-[10px] leading-tight whitespace-nowrap ${
              draggingId === "algo2" || activeHoverId === "algo2"
                ? compareWaveform
                  ? "bg-[#7C2D12] border-[#FDBA74] text-white scale-105"
                  : "bg-[#115E59] border-[#5EEAD4] text-white scale-105"
                : compareWaveform
                  ? "bg-[#091529]/95 border-[#F59E0B]/85 text-white"
                  : "bg-[#091529]/95 border-[#14B8A6]/85 text-white"
            }`}
          >
            <div className="flex items-center gap-1.5 font-sans font-semibold text-[10px]">
              <span className={`w-1.5 h-1.5 rounded-full inline-block ${compareWaveform ? "bg-[#F59E0B]" : "bg-[#2DD4BF]"}`} />
              <span>
                {compareWaveform
                  ? `对比 B · ${compareWaveform.lineName}`
                  : Math.abs(offset2Us) > 0.08
                    ? "人工校验点 N*"
                    : hasPaired
                      ? "算法对端波头 N"
                      : "算法反射波头 T2"}
              </span>
            </div>
            {xAxisMode === "time" ? (
              <>
                <div className={`${compareWaveform ? "text-[#FCD34D]" : "text-[#5EEAD4]"} font-bold mt-0.5`}>
                  {draftT2Us.toFixed(2)} μs
                  {!compareWaveform && Math.abs(offset2Us) > 0.08 && (
                    <span className="ml-1 text-[#FDE047]">
                      ({offset2Us > 0 ? "+" : ""}
                      {offset2Us.toFixed(2)})
                    </span>
                  )}
                </div>
                <div className="text-teal-200/90 text-[9.5px]">
                  #{t2AbsPt.toLocaleString()} (相对#{t2Pt})
                </div>
              </>
            ) : (
              <>
                <div className={`${compareWaveform ? "text-[#FCD34D]" : "text-[#5EEAD4]"} font-bold mt-0.5`}>
                  #{t2AbsPt.toLocaleString()} 点
                  {!compareWaveform && offset2Pt !== 0 && (
                    <span className="ml-1 text-[#FDE047]">
                      ({offset2Pt > 0 ? "+" : ""}
                      {offset2Pt})
                    </span>
                  )}
                </div>
                <div className="text-teal-200/90 text-[9.5px]">时刻 +{draftT2Us.toFixed(2)} μs</div>
              </>
            )}
            {manualCalibrating && (draggingId === "algo2" || activeHoverId === "algo2") && (
              <div className="text-[9px] text-slate-300 mt-0.5 font-sans">
                左右拖动微调波头 · {pairedWaveform ? pairedWaveform.deviceId : "反射极值"}
              </div>
            )}
          </div>
        </div>

        {/* 第 2 层：桥接测距条（严格在两个标点框正上方并避让左上角状态条） */}
        <div
          ref={labelBridgeRef}
          style={{ opacity: 0, left: 0, top: 0 }}
          className="absolute z-20 pointer-events-none transition-opacity duration-150"
        >
          <div className="px-2.5 py-0.5 rounded bg-[#0A1933]/96 border border-[#F59E0B]/85 text-[#FDE68A] font-mono-num text-[10px] font-semibold whitespace-nowrap shadow-md">
            {compareWaveform ? (
              <>
                A/B 波头差 Δt={Math.abs(deltaTUs).toFixed(2)} μs · ΔN={deltaNPts} 点
                <span className="ml-1.5 text-[#FDA4AF]">
                  · {compareLayout === "side-by-side" ? "并排差异对比" : "重叠差异对比"}
                </span>
              </>
            ) : (
              <>
                {xAxisMode === "time"
                  ? `Δt=${Math.abs(deltaTUs).toFixed(2)} μs · ΔN=${deltaNPts} 点`
                  : `ΔN=${deltaNPts} 点 · Δt=${Math.abs(deltaTUs).toFixed(2)} μs`}
                {bridgeDistanceKm !== null && (
                  <span className="ml-1.5 text-white">· 距M端 {bridgeDistanceKm.toFixed(3)} km</span>
                )}
              </>
            )}
          </div>
        </div>

        {/* 第 3 层：右上角独立 3D 卡尺面板 */}
        {calipersEnabled && (
          <div ref={labelCalRef} className="absolute top-2.5 right-3 z-20 pointer-events-none">
            <div className="px-2.5 py-1 rounded bg-[#102759]/96 border border-[#60A5FA] text-white font-mono-num text-[10px] whitespace-nowrap shadow-md leading-snug">
              <div className="flex items-center gap-1.5">
                <span className="text-[#93C5FD] font-sans font-semibold">3D卡尺</span>
                <span>C1: {caliperC1Us.toFixed(1)}μs (#{cal1Pt}点)</span>
                <span className="text-sky-400">·</span>
                <span>C2: {caliperC2Us.toFixed(1)}μs (#{cal2Pt}点)</span>
              </div>
              <div className="text-[10px] mt-0.5 flex items-center gap-2">
                <span className="text-[#FDE047] font-bold">
                  Δt={calDeltaUs.toFixed(2)} μs · ΔN={calDeltaPts} 点
                </span>
                <span className="text-emerald-300">
                  ({calReflectKm.toFixed(2)} km · {calFreqKhz.toFixed(1)} kHz)
                </span>
              </div>
            </div>
          </div>
        )}

        {/* 左上角静态状态条 */}
        <div
          ref={statusBarRef}
          className={`absolute top-2.5 left-3 z-20 flex items-center gap-2 px-2.5 py-1 rounded border text-[11px] shadow-xs pointer-events-none ${
            isDark
              ? "bg-[#0A162B]/94 border-[#233A5E] text-[#CBD5E1]"
              : "bg-white/95 border-[#B7CAE6] text-[#1E3252]"
          }`}
        >
          <span
            className={`w-2 h-2 rounded-full ${
              compareWaveform
                ? "bg-[#C2410C]"
                : animPlaying
                  ? "bg-[#0891B2]"
                  : manualCalibrating
                    ? "bg-[#D97706]"
                    : "bg-[#059669]"
            }`}
          />
          <span className="font-medium">
            {compareWaveform
              ? `多波形差异比对 (${compareLayout === "side-by-side" ? "并排" : "重叠"} + 残差 A−B)`
              : animPlaying
                ? "正在执行 B 样条小波 (BdWTF3) 模极大波头检测…"
                : manualCalibrating
                  ? isDirty
                    ? "人工校验中：已拖动波头 · 点击「保存」生效或「返回」撤销"
                    : "人工校验已开启 · 左右拖动三维波头标点进行微调"
                  : "算法波头已锁定防误触 · 点击顶栏「人工校验」解锁微调"}
          </span>
          <span className="opacity-40">|</span>
          <span className="font-mono-num text-[10.5px]">
            {xAxisMode === "time" ? "时间(μs)" : "采样点(点)"} · {smoothEnabled ? "平滑开" : "原始"}
          </span>
        </div>

        {/* 底部全量录波缩略条与自适应突变 ROI 切换 */}
        <div
          className={`absolute bottom-2 left-3 right-3 z-20 px-2.5 py-1.5 rounded-md border flex flex-wrap items-center justify-between gap-2.5 text-[10.5px] ${
            isDark
              ? "bg-[#091428]/95 border-[#21385C] text-[#CBD5E1]"
              : "bg-white/95 border-[#B9CCE8] text-[#1E3252]"
          }`}
        >
          <div className="flex items-center gap-2 shrink-0 font-mono-num">
            <span className="font-sans font-semibold text-[#165DFF] dark:text-[#38BDF8]">全量录波窗</span>
            <span className="text-[#566C8E] dark:text-[#9BB1D1]">
              总点 <strong className="text-[#0B192E] dark:text-white">{roi.totalSamples.toLocaleString()}</strong>
            </span>
            <span className="opacity-35">→</span>
            <span className="text-[#059669] dark:text-[#34D399] font-semibold">
              突变ROI {roi.windowSamples.toLocaleString()} 点
            </span>
            <span className="hidden xl:inline text-[#647B9E] dark:text-[#8CA5CA]">
              (#{roi.startIdx.toLocaleString()}~#{roi.endIdx.toLocaleString()} → 3D 480顶点高保真曲线)
            </span>
          </div>

          <div className="relative flex-1 min-w-[140px] h-6 rounded border border-[#C8D9F2] dark:border-[#1E3356] bg-[#EFF5FE] dark:bg-[#0B1830] overflow-hidden">
            <svg viewBox="0 0 1000 28" preserveAspectRatio="none" className="w-full h-full block">
              <line x1="0" y1="14" x2="1000" y2="14" stroke={isDark ? "#1E355C" : "#C9D9F0"} strokeWidth="1" />
              <path
                d={miniSvgPath}
                stroke={isDark ? "#38BDF8" : "#0A35B8"}
                strokeWidth="3.2"
                opacity="0.72"
                fill="none"
              />
            </svg>
            <div
              className="absolute top-0 bottom-0 border-x-2 border-[#E11D48] dark:border-[#FB7185] bg-[#F43F5E]/22 pointer-events-none"
              style={{ left: `${roiLeftPct.toFixed(2)}%`, width: `${roiWidthPct.toFixed(2)}%` }}
            />
          </div>

          {onChangeRoiSpanUs && (
            <div className="flex items-center gap-1 shrink-0 font-mono-num">
              {(
                [
                  { span: 350, label: "突变350μs" },
                  { span: 800, label: "扩展800μs" },
                  { span: 2000, label: "宽窗2ms" },
                  { span: 60000, label: "全量75k" },
                ] as const
              ).map((opt) => (
                <button
                  key={opt.span}
                  type="button"
                  onClick={() => onChangeRoiSpanUs(opt.span)}
                  className={`px-1.5 py-0.5 rounded text-[10px] font-semibold transition-colors cursor-pointer whitespace-nowrap ${
                    roiSpanUs === opt.span
                      ? "bg-[#165DFF] text-white"
                      : isDark
                        ? "bg-[#122442] text-[#9BB1D1] hover:text-white"
                        : "bg-[#EDF3FC] text-[#3B4F6E] hover:bg-[#DCE8FA]"
                  }`}
                >
                  {opt.label}
                </button>
              ))}
            </div>
          )}
        </div>
      </div>
    );
  },
);
