import React, { useEffect, useImperativeHandle, useRef, useState } from "react";
import * as THREE from "three";
import { OrbitControls } from "three/examples/jsm/controls/OrbitControls.js";
import { mergeGeometries } from "three/examples/jsm/utils/BufferGeometryUtils.js";
import type { MapProbe } from "../mapProbeTypes";
import {
  STUDIO_CORRIDORS,
  STUDIO_NINGXIA_CITIES,
  STUDIO_SUBSTATIONS,
  type StudioActiveFaultPin,
  type StudioCorridor,
  type StudioSubstationNode,
  type WeatherMode,
} from "./ningxiaStudioTopology";
import {
  createCloudPuffTexture,
  createSnowflakeTexture,
  createSteamPuffTexture,
  createStudioRenderer,
  detectedGpuRendererName,
  detectSoftwareWebGL,
  distanceToNingxiaBorder,
  getNingxiaBiomeInfo,
  getNingxiaElevation,
  HULU_RIVER_POINTS,
  isInsideNingxia,
  JING_RIVER_POINTS,
  KUSHUI_RIVER_POINTS,
  NINGXIA_POLYGON,
  QINGSHUI_RIVER_POINTS,
  scheduleAfterDraw,
  YELLOW_RIVER_POINTS,
} from "./terrainWebglUtils";

export type TerrainRenderMode = "daylight" | "blueprint" | "gridfocus";
export type OverviewCameraPreset = "overview" | "plant_closeup" | "ningdong" | "fault_corridor" | "guyuan";
export type CorridorTypeFilter = "all" | "overhead" | "cable";

export interface NingxiaSceneHandle {
  flyToPreset: (preset: OverviewCameraPreset) => void;
  flyToStation: (stationId: string) => void;
  flyToFault: (fault: StudioActiveFaultPin) => void;
  triggerFaultPulse: () => void;
  zoomBy: (factor: number) => void;
  captureScreenshot: () => string | null;
  getProbe: () => MapProbe;
}

export interface NingxiaTerrainSceneProps {
  renderMode?: TerrainRenderMode;
  lineFilter?: CorridorTypeFilter;
  weather: WeatherMode;
  theme: "light" | "dark";
  showContours?: boolean;
  showPowerFlow?: boolean;
  showFaultWave?: boolean;
  lowPerfMode?: boolean;
  overlayPaused?: boolean;
  primaryFault: StudioActiveFaultPin | null;
  faultedCorridorIds: ReadonlySet<string>;
  stations?: readonly StudioSubstationNode[];
  corridors?: readonly StudioCorridor[];
  selectedStationId: string | null;
  onSelectStation: (station: StudioSubstationNode | null, anchor?: { x: number; y: number }) => void;
  onOpenFaultRecord?: (faultId: string) => void;
  onPhaseChange?: (phase: "loading" | "ready" | "error", message: string) => void;
}

const CAMERA_PRESETS: Record<
  OverviewCameraPreset,
  { pos: [number, number, number]; target: [number, number, number] }
> = {
  // 全景目标向东北方向微偏，让宁夏版图（含石嘴山）自然落在左侧开阔视野中，避让右侧模块栏
  overview: { pos: [25.6, 15.8, 10.6], target: [0.65, 0.95, -1.65] },
  plant_closeup: { pos: [9.2, 4.2, -1.2], target: [4.55, 1.05, -4.05] },
  ningdong: { pos: [12.8, 6.8, 2.2], target: [3.2, 1.0, -3.6] },
  fault_corridor: { pos: [12.4, 6.8, 6.2], target: [1.3, 1.0, -0.4] },
  guyuan: { pos: [11.2, 7.6, 13.8], target: [-1.2, 1.65, 7.2] },
};

interface WeatherAtmosphereProfile {
  skyLeft: number;
  skyMid: number;
  skySun: number;
  sunRays: number;
  fogColor: number;
  fogDensity: number;
  sunColor: number;
  sunIntensity: number;
  hemiSky: number;
  hemiGround: number;
  hemiIntensity: number;
  rimColor: number;
  rimIntensity: number;
  cloudColor: number;
  cloudOpacity: number;
  cloudSpeed: number;
  snowCover: number;
  wetness: number;
  dustTint: number;
  exposure: number;
}

function getWeatherProfile(weather: WeatherMode, isDark: boolean): WeatherAtmosphereProfile {
  if (isDark) {
    switch (weather) {
      case "sunny":
        return {
          skyLeft: 0x071020,
          skyMid: 0x0d1b33,
          skySun: 0x26293d,
          sunRays: 0.45,
          fogColor: 0x0d1b33,
          fogDensity: 0.0055,
          sunColor: 0xffe4b8,
          sunIntensity: 2.05,
          hemiSky: 0x7cb3f7,
          hemiGround: 0x162338,
          hemiIntensity: 1.02,
          rimColor: 0x38bdf8,
          rimIntensity: 1.15,
          cloudColor: 0x6280ad,
          cloudOpacity: 0.14,
          cloudSpeed: 0.25,
          snowCover: 0.0,
          wetness: 0.0,
          dustTint: 0.0,
          exposure: 1.08,
        };
      case "cloudy":
        return {
          skyLeft: 0x0b1322,
          skyMid: 0x18253a,
          skySun: 0x24344d,
          sunRays: 0.12,
          fogColor: 0x1a273c,
          fogDensity: 0.0085,
          sunColor: 0xd0deef,
          sunIntensity: 1.38,
          hemiSky: 0x8ea6c8,
          hemiGround: 0x162233,
          hemiIntensity: 1.08,
          rimColor: 0x7ba1cc,
          rimIntensity: 0.85,
          cloudColor: 0x5c7191,
          cloudOpacity: 0.46,
          cloudSpeed: 0.45,
          snowCover: 0.0,
          wetness: 0.08,
          dustTint: 0.0,
          exposure: 1.04,
        };
      case "rain_storm":
        return {
          skyLeft: 0x060b16,
          skyMid: 0x101c30,
          skySun: 0x1c2b45,
          sunRays: 0.04,
          fogColor: 0x122036,
          fogDensity: 0.0125,
          sunColor: 0xa2c1e6,
          sunIntensity: 0.98,
          hemiSky: 0x6285b3,
          hemiGround: 0x0e1828,
          hemiIntensity: 0.92,
          rimColor: 0x60a5fa,
          rimIntensity: 1.08,
          cloudColor: 0x2b3d57,
          cloudOpacity: 0.68,
          cloudSpeed: 0.88,
          snowCover: 0.0,
          wetness: 0.88,
          dustTint: 0.0,
          exposure: 0.98,
        };
      case "sandstorm":
        return {
          skyLeft: 0x24170c,
          skyMid: 0x4c3218,
          skySun: 0x7c5328,
          sunRays: 0.35,
          fogColor: 0x56391c,
          fogDensity: 0.0145,
          sunColor: 0xffc670,
          sunIntensity: 1.65,
          hemiSky: 0xdba05c,
          hemiGround: 0x3b2614,
          hemiIntensity: 1.02,
          rimColor: 0xf59e0b,
          rimIntensity: 0.82,
          cloudColor: 0xa6743c,
          cloudOpacity: 0.48,
          cloudSpeed: 1.35,
          snowCover: 0.0,
          wetness: 0.0,
          dustTint: 0.82,
          exposure: 1.02,
        };
      case "snow":
        return {
          skyLeft: 0x0f1a2d,
          skyMid: 0x1f324f,
          skySun: 0x385275,
          sunRays: 0.22,
          fogColor: 0x243854,
          fogDensity: 0.0105,
          sunColor: 0xe6f2ff,
          sunIntensity: 1.56,
          hemiSky: 0xb7d4f5,
          hemiGround: 0x22334d,
          hemiIntensity: 1.15,
          rimColor: 0xbae6fd,
          rimIntensity: 0.95,
          cloudColor: 0x7b95b5,
          cloudOpacity: 0.42,
          cloudSpeed: 0.36,
          snowCover: 0.9,
          wetness: 0.15,
          dustTint: 0.0,
          exposure: 1.05,
        };
      case "fog":
        return {
          skyLeft: 0x182538,
          skyMid: 0x2a3d57,
          skySun: 0x3d5472,
          sunRays: 0.12,
          fogColor: 0x2e425c,
          fogDensity: 0.0165,
          sunColor: 0xdbe7f5,
          sunIntensity: 1.12,
          hemiSky: 0x9bb2cf,
          hemiGround: 0x243347,
          hemiIntensity: 1.12,
          rimColor: 0x93c5fd,
          rimIntensity: 0.65,
          cloudColor: 0x6f84a1,
          cloudOpacity: 0.38,
          cloudSpeed: 0.18,
          snowCover: 0.0,
          wetness: 0.22,
          dustTint: 0.0,
          exposure: 1.02,
        };
    }
  }

  switch (weather) {
    case "sunny":
      return {
        skyLeft: 0xdde8f8,
        skyMid: 0xeef3fb,
        skySun: 0xf7d188,
        sunRays: 1.0,
        fogColor: 0xe8eff9,
        fogDensity: 0.0038,
        sunColor: 0xfff1cf,
        sunIntensity: 1.98,
        hemiSky: 0xedf4ff,
        hemiGround: 0xa89472,
        hemiIntensity: 0.96,
        rimColor: 0x9ecaff,
        rimIntensity: 0.65,
        cloudColor: 0xffffff,
        cloudOpacity: 0.16,
        cloudSpeed: 0.22,
        snowCover: 0.0,
        wetness: 0.0,
        dustTint: 0.0,
        exposure: 1.02,
      };
    case "cloudy":
      return {
        skyLeft: 0xcbd8ea,
        skyMid: 0xdfe7f2,
        skySun: 0xdbe4ef,
        sunRays: 0.14,
        fogColor: 0xd8e2ee,
        fogDensity: 0.0075,
        sunColor: 0xf0f5fc,
        sunIntensity: 1.58,
        hemiSky: 0xe4edf7,
        hemiGround: 0xa4acb5,
        hemiIntensity: 1.24,
        rimColor: 0xc4d8ed,
        rimIntensity: 0.62,
        cloudColor: 0xf0f5fa,
        cloudOpacity: 0.56,
        cloudSpeed: 0.44,
        snowCover: 0.0,
        wetness: 0.06,
        dustTint: 0.0,
        exposure: 1.02,
      };
    case "rain_storm":
      return {
        skyLeft: 0x4b5f7a,
        skyMid: 0x6b7f9a,
        skySun: 0x7d90aa,
        sunRays: 0.04,
        fogColor: 0x6b7f9a,
        fogDensity: 0.0125,
        sunColor: 0xd2e1f2,
        sunIntensity: 1.12,
        hemiSky: 0x9bb1cc,
        hemiGround: 0x4e5c70,
        hemiIntensity: 1.06,
        rimColor: 0x93c5fd,
        rimIntensity: 0.9,
        cloudColor: 0x5c6f8a,
        cloudOpacity: 0.74,
        cloudSpeed: 0.88,
        snowCover: 0.0,
        wetness: 0.88,
        dustTint: 0.0,
        exposure: 0.98,
      };
    case "sandstorm":
      return {
        skyLeft: 0xd9b37c,
        skyMid: 0xe8c996,
        skySun: 0xf4cf8e,
        sunRays: 0.48,
        fogColor: 0xe2be88,
        fogDensity: 0.0155,
        sunColor: 0xffe0a3,
        sunIntensity: 1.88,
        hemiSky: 0xf7ddb0,
        hemiGround: 0xb08654,
        hemiIntensity: 1.15,
        rimColor: 0xfbbf24,
        rimIntensity: 0.68,
        cloudColor: 0xdec092,
        cloudOpacity: 0.54,
        cloudSpeed: 1.38,
        snowCover: 0.0,
        wetness: 0.0,
        dustTint: 0.82,
        exposure: 1.02,
      };
    case "snow":
      return {
        skyLeft: 0xc2d5eb,
        skyMid: 0xe1ecf8,
        skySun: 0xf0f6fd,
        sunRays: 0.28,
        fogColor: 0xdde8f5,
        fogDensity: 0.0095,
        sunColor: 0xf5faff,
        sunIntensity: 1.82,
        hemiSky: 0xf4f9ff,
        hemiGround: 0xbac9dc,
        hemiIntensity: 1.28,
        rimColor: 0xdbeafe,
        rimIntensity: 0.85,
        cloudColor: 0xf3f8fd,
        cloudOpacity: 0.52,
        cloudSpeed: 0.34,
        snowCover: 0.9,
        wetness: 0.12,
        dustTint: 0.0,
        exposure: 1.04,
      };
    case "fog":
      return {
        skyLeft: 0xc7d4e2,
        skyMid: 0xdde6ef,
        skySun: 0xecf1f6,
        sunRays: 0.18,
        fogColor: 0xdce5ef,
        fogDensity: 0.0165,
        sunColor: 0xf6f9fc,
        sunIntensity: 1.32,
        hemiSky: 0xeef3f9,
        hemiGround: 0xb9c4d1,
        hemiIntensity: 1.25,
        rimColor: 0xdbeafe,
        rimIntensity: 0.55,
        cloudColor: 0xe6eef6,
        cloudOpacity: 0.44,
        cloudSpeed: 0.18,
        snowCover: 0.0,
        wetness: 0.2,
        dustTint: 0.0,
        exposure: 1.02,
      };
  }
}

const _projVec = new THREE.Vector3();

function buildNingxiaTerrainGeometry(reduced: boolean): {
  topGeometry: THREE.BufferGeometry;
  skirtGeometry: THREE.BufferGeometry;
} {
  const xMin = -6.7;
  const xMax = 7.4;
  const zMin = -11.9;
  const zMax = 11.7;
  const nx = reduced ? 132 : 204;
  const nz = reduced ? 172 : 264;

  const gridIdx = new Int32Array((nx + 1) * (nz + 1)).fill(-1);
  const positions: number[] = [];
  const uvs: number[] = [];
  const biomes: number[] = [];

  for (let iz = 0; iz <= nz; iz++) {
    const z = zMin + (iz / nz) * (zMax - zMin);
    for (let ix = 0; ix <= nx; ix++) {
      const x = xMin + (ix / nx) * (xMax - xMin);
      const sd = distanceToNingxiaBorder(x, z);
      if (sd <= 0.12) {
        const y = getNingxiaElevation(x, z);
        const bm = getNingxiaBiomeInfo(x, z);
        gridIdx[iz * (nx + 1) + ix] = positions.length / 3;
        positions.push(x, y, z);
        uvs.push((x - xMin) / (xMax - xMin), (z - zMin) / (zMax - zMin));
        biomes.push(bm.oasisWeight, bm.desertWeight, bm.plateauWeight, bm.grasslandWeight);
      }
    }
  }

  const indices: number[] = [];
  for (let iz = 0; iz < nz; iz++) {
    for (let ix = 0; ix < nx; ix++) {
      const a = gridIdx[iz * (nx + 1) + ix];
      const b = gridIdx[iz * (nx + 1) + (ix + 1)];
      const c = gridIdx[(iz + 1) * (nx + 1) + ix];
      const d = gridIdx[(iz + 1) * (nx + 1) + (ix + 1)];
      if (a !== -1 && b !== -1 && c !== -1 && d !== -1) {
        const cx = xMin + ((ix + 0.5) / nx) * (xMax - xMin);
        const cz = zMin + ((iz + 0.5) / nz) * (zMax - zMin);
        if (isInsideNingxia(cx, cz)) {
          indices.push(a, c, b);
          indices.push(b, c, d);
        }
      }
    }
  }

  const topGeometry = new THREE.BufferGeometry();
  topGeometry.setAttribute("position", new THREE.Float32BufferAttribute(positions, 3));
  topGeometry.setAttribute("uv", new THREE.Float32BufferAttribute(uvs, 2));
  topGeometry.setAttribute("aBiome", new THREE.Float32BufferAttribute(biomes, 4));
  topGeometry.setIndex(indices);
  topGeometry.computeVertexNormals();

  const borderPts: THREE.Vector2[] = [];
  const poly = NINGXIA_POLYGON;
  for (let i = 0; i < poly.length; i++) {
    const p0 = poly[i];
    const p1 = poly[(i + 1) % poly.length];
    const segLen = Math.hypot(p1[0] - p0[0], p1[1] - p0[1]);
    const steps = Math.max(8, Math.ceil(segLen * 12));
    for (let s = 0; s < steps; s++) {
      const t = s / steps;
      borderPts.push(new THREE.Vector2(p0[0] + (p1[0] - p0[0]) * t, p0[1] + (p1[1] - p0[1]) * t));
    }
  }

  const skirtPos: number[] = [];
  const skirtUv: number[] = [];
  const skirtIdx: number[] = [];
  const baseY = -1.72;
  const nB = borderPts.length;

  for (let i = 0; i <= nB; i++) {
    const pt = borderPts[i % nB];
    const topY = getNingxiaElevation(pt.x, pt.y) - 0.012;
    const u = i / nB;
    const dropDepth = baseY + Math.sin(u * Math.PI * 34.0) * 0.16 + Math.cos(u * Math.PI * 19.0) * 0.12;
    skirtPos.push(pt.x, topY, pt.y);
    skirtUv.push(u, 1.0);
    skirtPos.push(pt.x, THREE.MathUtils.lerp(topY, dropDepth, 0.55), pt.y);
    skirtUv.push(u, 0.45);
    skirtPos.push(pt.x, dropDepth, pt.y);
    skirtUv.push(u, 0.0);
  }

  for (let i = 0; i < nB; i++) {
    const i0 = i * 3;
    const i1 = (i + 1) * 3;
    skirtIdx.push(i0, i0 + 1, i1);
    skirtIdx.push(i1, i0 + 1, i1 + 1);
    skirtIdx.push(i0 + 1, i0 + 2, i1 + 1);
    skirtIdx.push(i1 + 1, i0 + 2, i1 + 2);
  }

  const skirtGeometry = new THREE.BufferGeometry();
  skirtGeometry.setAttribute("position", new THREE.Float32BufferAttribute(skirtPos, 3));
  skirtGeometry.setAttribute("uv", new THREE.Float32BufferAttribute(skirtUv, 2));
  skirtGeometry.setIndex(skirtIdx);
  skirtGeometry.computeVertexNormals();

  return { topGeometry, skirtGeometry };
}

function buildOverheadTowerGeometry(): THREE.BufferGeometry {
  const parts: THREE.BufferGeometry[] = [];

  const foot = new THREE.BoxGeometry(0.16, 0.05, 0.16);
  foot.translate(0, 0.025, 0);
  parts.push(foot);

  const legPositions: [number, number][] = [
    [-0.058, -0.058],
    [0.058, -0.058],
    [-0.058, 0.058],
    [0.058, 0.058],
  ];
  for (const [lx, lz] of legPositions) {
    const leg = new THREE.CylinderGeometry(0.008, 0.015, 0.56, 5);
    leg.translate(lx * 0.55, 0.3, lz * 0.55);
    leg.rotateZ(lx > 0 ? 0.075 : -0.075);
    leg.rotateX(lz > 0 ? -0.075 : 0.075);
    parts.push(leg);
  }

  for (const ry of [0.18, 0.34, 0.48]) {
    const w = THREE.MathUtils.lerp(0.11, 0.055, ry / 0.55);
    const ring = new THREE.BoxGeometry(w, 0.012, w);
    ring.translate(0, ry, 0);
    parts.push(ring);
  }

  const lowerArm = new THREE.BoxGeometry(0.38, 0.022, 0.032);
  lowerArm.translate(0, 0.48, 0);
  parts.push(lowerArm);

  for (const s of [-1, 1]) {
    const brace = new THREE.BoxGeometry(0.14, 0.014, 0.018);
    brace.rotateZ(s * 0.42);
    brace.translate(s * 0.09, 0.44, 0);
    parts.push(brace);
  }

  const upperArm = new THREE.BoxGeometry(0.26, 0.018, 0.026);
  upperArm.translate(0, 0.57, 0);
  parts.push(upperArm);

  const spire = new THREE.ConeGeometry(0.024, 0.11, 4);
  spire.translate(0, 0.635, 0);
  parts.push(spire);

  for (const s of [-1, 1]) {
    const insLower = new THREE.CylinderGeometry(0.009, 0.012, 0.068, 6);
    insLower.translate(s * 0.165, 0.435, 0);
    parts.push(insLower);

    const insUpper = new THREE.CylinderGeometry(0.008, 0.01, 0.055, 6);
    insUpper.translate(s * 0.115, 0.535, 0);
    parts.push(insUpper);
  }

  const merged = mergeGeometries(parts, false) ?? new THREE.BoxGeometry(0.12, 0.56, 0.12);
  parts.forEach((g) => g.dispose());
  merged.computeVertexNormals();
  return merged;
}

function buildCableVaultGeometry(): THREE.BufferGeometry {
  const parts: THREE.BufferGeometry[] = [];
  const base = new THREE.CylinderGeometry(0.11, 0.13, 0.045, 8);
  base.translate(0, 0.022, 0);
  parts.push(base);

  const hatch = new THREE.CylinderGeometry(0.085, 0.09, 0.02, 8);
  hatch.translate(0, 0.052, 0);
  parts.push(hatch);

  const marker = new THREE.BoxGeometry(0.03, 0.055, 0.03);
  marker.translate(0.08, 0.045, 0);
  parts.push(marker);

  const merged = mergeGeometries(parts, false) ?? new THREE.CylinderGeometry(0.11, 0.13, 0.05, 8);
  parts.forEach((g) => g.dispose());
  merged.computeVertexNormals();
  return merged;
}

function createHyperboloidCoolingTowerGeo(scale: number): THREE.LatheGeometry {
  const pts: THREE.Vector2[] = [];
  const h = 0.66 * scale;
  const rBase = 0.175 * scale;
  const rThroat = 0.098 * scale;
  const rTop = 0.122 * scale;
  const steps = 16;
  for (let i = 0; i <= steps; i++) {
    const t = i / steps;
    const y = t * h;
    let r: number;
    if (t <= 0.72) {
      const k = t / 0.72;
      r = rThroat + (rBase - rThroat) * Math.pow(1 - k, 1.65);
    } else {
      const k = (t - 0.72) / 0.28;
      r = rThroat + (rTop - rThroat) * Math.pow(k, 1.45);
    }
    pts.push(new THREE.Vector2(r, y));
  }
  pts.push(new THREE.Vector2(rTop - 0.016 * scale, h));
  pts.push(new THREE.Vector2(rTop - 0.018 * scale, h - 0.06 * scale));
  return new THREE.LatheGeometry(pts, 24);
}

interface SteamPlumeRef {
  sprite: THREE.Sprite;
  basePos: THREE.Vector3;
  phase: number;
  scale: number;
}

function buildDetailedPowerPlant(
  station: StudioSubstationNode,
  steamTex: THREE.Texture,
  steamPlumesOut: SteamPlumeRef[],
): THREE.Group {
  const group = new THREE.Group();
  const s = station.voltageKv === 750 ? 1.1 : 0.9;

  const concreteMat = new THREE.MeshStandardMaterial({ color: 0xf4f8fc, roughness: 0.72, metalness: 0.04 });
  const darkBaseMat = new THREE.MeshStandardMaterial({ color: 0x2b456d, roughness: 0.45, metalness: 0.42 });
  const hallMat = new THREE.MeshStandardMaterial({ color: 0xf8fbff, roughness: 0.32, metalness: 0.25 });
  const roofMat = new THREE.MeshStandardMaterial({ color: 0x255085, roughness: 0.28, metalness: 0.68 });
  const steelMat = new THREE.MeshStandardMaterial({ color: 0x6282a8, roughness: 0.26, metalness: 0.8 });
  const coolingMat = new THREE.MeshStandardMaterial({ color: 0xf0f5fb, roughness: 0.65, metalness: 0.08 });
  const bushMat = new THREE.MeshStandardMaterial({ color: 0xc9643b, roughness: 0.22, metalness: 0.14 });
  const windowGlowMat = new THREE.MeshStandardMaterial({
    color: 0xe0f2fe,
    emissive: new THREE.Color(0x38bdf8),
    emissiveIntensity: 0.55,
    roughness: 0.16,
    metalness: 0.15,
  });
  const collarColor = !station.online ? 0xf59e0b : 0x38bdf8;

  const collar = new THREE.Mesh(
    new THREE.BoxGeometry(1.16 * s, 0.04, 0.88 * s),
    new THREE.MeshStandardMaterial({
      color: collarColor,
      roughness: 0.25,
      metalness: 0.38,
      emissive: new THREE.Color(collarColor),
      emissiveIntensity: 0.35,
    }),
  );
  collar.position.y = 0.02;
  group.add(collar);

  const pad = new THREE.Mesh(new THREE.BoxGeometry(1.06 * s, 0.08, 0.78 * s), concreteMat);
  pad.position.y = 0.058;
  pad.castShadow = true;
  pad.receiveShadow = true;
  group.add(pad);

  const coolingGeo = createHyperboloidCoolingTowerGeo(s);
  const towerOffsets: [number, number][] = [
    [-0.31 * s, -0.17 * s],
    [-0.31 * s, 0.18 * s],
  ];
  towerOffsets.forEach(([tx, tz], idx) => {
    const basin = new THREE.Mesh(new THREE.CylinderGeometry(0.185 * s, 0.195 * s, 0.045, 20), darkBaseMat);
    basin.position.set(tx, 0.105, tz);
    group.add(basin);

    const tower = new THREE.Mesh(coolingGeo, coolingMat);
    tower.position.set(tx, 0.12, tz);
    tower.castShadow = true;
    tower.receiveShadow = true;
    group.add(tower);

    const throat = new THREE.Mesh(
      new THREE.CircleGeometry(0.105 * s, 18),
      new THREE.MeshBasicMaterial({ color: 0x162238 }),
    );
    throat.rotation.x = -Math.PI / 2;
    throat.position.set(tx, 0.12 + 0.62 * s, tz);
    group.add(throat);

    for (let p = 0; p < 2; p++) {
      const spMat = new THREE.SpriteMaterial({
        map: steamTex,
        transparent: true,
        opacity: 0.45,
        depthWrite: false,
      });
      const sprite = new THREE.Sprite(spMat);
      const basePos = new THREE.Vector3(tx, 0.12 + 0.67 * s, tz);
      sprite.position.copy(basePos);
      sprite.scale.set(0.24 * s, 0.24 * s, 1);
      group.add(sprite);
      steamPlumesOut.push({
        sprite,
        basePos,
        phase: idx * 0.47 + p * 0.5,
        scale: s,
      });
    }
  });

  const stackX = 0.02 * s;
  const stackZ = -0.24 * s;
  const stackBody = new THREE.Mesh(
    new THREE.CylinderGeometry(0.032 * s, 0.068 * s, 0.94 * s, 16),
    new THREE.MeshStandardMaterial({ color: 0xf8fafc, roughness: 0.45, metalness: 0.15 }),
  );
  stackBody.position.set(stackX, 0.095 + 0.47 * s, stackZ);
  stackBody.castShadow = true;
  group.add(stackBody);

  const stripeRedMat = new THREE.MeshStandardMaterial({ color: 0xdc2626, roughness: 0.4, metalness: 0.12 });
  for (const frac of [0.58, 0.74, 0.89]) {
    const rBand = THREE.MathUtils.lerp(0.068, 0.032, frac) * s * 1.03;
    const band = new THREE.Mesh(new THREE.CylinderGeometry(rBand * 0.96, rBand, 0.065 * s, 16), stripeRedMat);
    band.position.set(stackX, 0.095 + frac * 0.94 * s, stackZ);
    group.add(band);
  }
  const aviationLight = new THREE.Mesh(
    new THREE.SphereGeometry(0.022 * s, 8, 8),
    new THREE.MeshBasicMaterial({ color: 0xff3b30 }),
  );
  aviationLight.position.set(stackX, 0.095 + 0.96 * s, stackZ);
  group.add(aviationLight);

  const turbineHall = new THREE.Mesh(new THREE.BoxGeometry(0.36 * s, 0.24 * s, 0.34 * s), hallMat);
  turbineHall.position.set(0.06 * s, 0.095 + 0.12 * s, 0.11 * s);
  turbineHall.castShadow = true;
  turbineHall.receiveShadow = true;
  group.add(turbineHall);

  const turbineRoof = new THREE.Mesh(new THREE.BoxGeometry(0.38 * s, 0.032 * s, 0.36 * s), roofMat);
  turbineRoof.position.set(0.06 * s, 0.095 + 0.25 * s, 0.11 * s);
  group.add(turbineRoof);

  const skylight = new THREE.Mesh(
    new THREE.BoxGeometry(0.28 * s, 0.045 * s, 0.09 * s),
    new THREE.MeshPhysicalMaterial({
      color: 0xbae6fd,
      roughness: 0.12,
      metalness: 0.35,
      clearcoat: 1.0,
    }),
  );
  skylight.position.set(0.06 * s, 0.095 + 0.28 * s, 0.11 * s);
  group.add(skylight);

  const winStrip = new THREE.Mesh(new THREE.BoxGeometry(0.37 * s, 0.045 * s, 0.28 * s), windowGlowMat);
  winStrip.position.set(0.06 * s, 0.095 + 0.16 * s, 0.11 * s);
  group.add(winStrip);

  const boilerHouse = new THREE.Mesh(new THREE.BoxGeometry(0.24 * s, 0.38 * s, 0.22 * s), darkBaseMat);
  boilerHouse.position.set(0.08 * s, 0.095 + 0.19 * s, -0.09 * s);
  boilerHouse.castShadow = true;
  group.add(boilerHouse);

  for (const sx of [-0.08, 0.0]) {
    const silo = new THREE.Mesh(new THREE.CylinderGeometry(0.048 * s, 0.048 * s, 0.26 * s, 12), steelMat);
    silo.position.set(sx * s, 0.095 + 0.13 * s, -0.14 * s);
    silo.castShadow = true;
    group.add(silo);
  }

  const steamPipe = new THREE.Mesh(new THREE.CylinderGeometry(0.018 * s, 0.018 * s, 0.2 * s, 8), steelMat);
  steamPipe.rotation.x = Math.PI / 2;
  steamPipe.position.set(0.11 * s, 0.095 + 0.27 * s, 0.0);
  group.add(steamPipe);

  const xfrmGeo = new THREE.BoxGeometry(0.09 * s, 0.11 * s, 0.075 * s);
  const bushGeo = new THREE.CylinderGeometry(0.01 * s, 0.014 * s, 0.12 * s, 6);
  for (let b = -1; b <= 1; b++) {
    const tz = b * 0.12 * s;
    const xfrm = new THREE.Mesh(xfrmGeo, steelMat);
    xfrm.position.set(0.32 * s, 0.095 + 0.055 * s, tz);
    xfrm.castShadow = true;
    group.add(xfrm);

    const bush = new THREE.Mesh(bushGeo, bushMat);
    bush.position.set(0.35 * s, 0.095 + 0.14 * s, tz);
    bush.rotation.z = -0.25;
    group.add(bush);
  }

  const mastGeo = new THREE.CylinderGeometry(0.015 * s, 0.022 * s, 0.46 * s, 6);
  for (const gz of [-0.22 * s, 0.22 * s]) {
    const mast = new THREE.Mesh(mastGeo, steelMat);
    mast.position.set(0.44 * s, 0.095 + 0.23 * s, gz);
    mast.castShadow = true;
    group.add(mast);
  }
  const gantryBeam = new THREE.Mesh(new THREE.BoxGeometry(0.032 * s, 0.032 * s, 0.5 * s), steelMat);
  gantryBeam.position.set(0.44 * s, 0.095 + 0.42 * s, 0);
  group.add(gantryBeam);

  const beacon = new THREE.Mesh(
    new THREE.OctahedronGeometry(0.08 * s, 0),
    new THREE.MeshStandardMaterial({
      color: collarColor,
      roughness: 0.14,
      metalness: 0.35,
      emissive: new THREE.Color(collarColor),
      emissiveIntensity: 0.55,
    }),
  );
  beacon.position.set(0.04 * s, 1.18 * s, 0);
  beacon.name = "stationBeacon";
  group.add(beacon);

  const hitProxy = new THREE.Mesh(
    new THREE.SphereGeometry(0.75, 8, 8),
    new THREE.MeshBasicMaterial({ visible: false }),
  );
  hitProxy.position.y = 0.42;
  hitProxy.layers.set(1);
  hitProxy.userData = { stationId: station.id };
  group.add(hitProxy);

  const elev = getNingxiaElevation(station.x, station.z);
  group.position.set(station.x, elev - 0.015, station.z);
  // 适度缩小电厂体量，使 23 座场站与宁夏山体、河谷比例协调清爽
  group.scale.setScalar(0.58);
  group.userData = { stationId: station.id, baseY: elev - 0.015 };
  return group;
}

function buildDetailedSubstation(station: StudioSubstationNode): THREE.Group {
  const group = new THREE.Group();
  const is750 = station.voltageKv === 750;
  const s = is750 ? 0.66 : 0.56;

  const collarColor = !station.online ? 0xf59e0b : is750 ? 0x22b8cf : 0x38bdf8;
  const collar = new THREE.Mesh(
    new THREE.BoxGeometry(0.78 * s, 0.038, 0.64 * s),
    new THREE.MeshStandardMaterial({
      color: collarColor,
      roughness: 0.24,
      metalness: 0.35,
      emissive: new THREE.Color(collarColor),
      emissiveIntensity: 0.36,
    }),
  );
  collar.position.y = 0.019;
  group.add(collar);

  const pad = new THREE.Mesh(
    new THREE.BoxGeometry(0.68 * s, 0.075, 0.54 * s),
    new THREE.MeshStandardMaterial({ color: 0xf5f9fe, roughness: 0.72, metalness: 0.05 }),
  );
  pad.position.y = 0.054;
  pad.castShadow = true;
  pad.receiveShadow = true;
  group.add(pad);

  const hall = new THREE.Mesh(
    new THREE.BoxGeometry(0.32 * s, 0.21 * s, 0.28 * s),
    new THREE.MeshStandardMaterial({ color: 0xf7fbff, roughness: 0.3, metalness: 0.35 }),
  );
  hall.position.set(-0.13 * s, 0.088 + 0.105 * s, 0);
  hall.castShadow = true;
  group.add(hall);

  const glassBand = new THREE.Mesh(
    new THREE.BoxGeometry(0.33 * s, 0.055 * s, 0.22 * s),
    new THREE.MeshPhysicalMaterial({
      color: 0x38bdf8,
      emissive: new THREE.Color(0x0284c7),
      emissiveIntensity: 0.3,
      roughness: 0.12,
      metalness: 0.4,
      clearcoat: 1.0,
    }),
  );
  glassBand.position.set(-0.13 * s, 0.088 + 0.14 * s, 0);
  group.add(glassBand);

  const roof = new THREE.Mesh(
    new THREE.BoxGeometry(0.35 * s, 0.032 * s, 0.3 * s),
    new THREE.MeshStandardMaterial({ color: 0x243e66, roughness: 0.25, metalness: 0.8 }),
  );
  roof.position.set(-0.13 * s, 0.088 + 0.225 * s, 0);
  group.add(roof);

  const dome = new THREE.Mesh(
    new THREE.SphereGeometry(0.036 * s, 12, 8),
    new THREE.MeshStandardMaterial({ color: 0xffffff, roughness: 0.22, metalness: 0.2 }),
  );
  dome.position.set(-0.18 * s, 0.088 + 0.26 * s, -0.07 * s);
  group.add(dome);

  const steelMat = new THREE.MeshStandardMaterial({ color: 0x7388a8, roughness: 0.26, metalness: 0.86 });
  const bushMat = new THREE.MeshStandardMaterial({ color: 0xc96b4b, roughness: 0.18, metalness: 0.12 });
  const xfrmGeo = new THREE.BoxGeometry(0.075 * s, 0.1 * s, 0.07 * s);
  const bushGeo = new THREE.CylinderGeometry(0.011 * s, 0.015 * s, 0.13 * s, 6);

  for (let b = -1; b <= 1; b++) {
    const bz = b * 0.115 * s;
    const xfrm = new THREE.Mesh(xfrmGeo, steelMat);
    xfrm.position.set(0.08 * s, 0.088 + 0.05 * s, bz);
    xfrm.castShadow = true;
    group.add(xfrm);

    const bush = new THREE.Mesh(bushGeo, bushMat);
    bush.position.set(0.11 * s, 0.088 + 0.135 * s, bz);
    bush.rotation.z = -0.22;
    group.add(bush);
  }

  const mastGeo = new THREE.CylinderGeometry(0.014 * s, 0.02 * s, 0.44 * s, 6);
  for (const mx of [0.16 * s, 0.28 * s]) {
    for (const mz of [-0.18 * s, 0.18 * s]) {
      const mast = new THREE.Mesh(mastGeo, steelMat);
      mast.position.set(mx, 0.088 + 0.22 * s, mz);
      group.add(mast);
    }
    const beam = new THREE.Mesh(new THREE.BoxGeometry(0.026 * s, 0.026 * s, 0.4 * s), steelMat);
    beam.position.set(mx, 0.088 + 0.4 * s, 0);
    group.add(beam);
  }

  for (let b = -1; b <= 1; b++) {
    const bus = new THREE.Mesh(new THREE.CylinderGeometry(0.007 * s, 0.007 * s, 0.15 * s, 6), steelMat);
    bus.rotation.z = Math.PI / 2;
    bus.position.set(0.22 * s, 0.088 + 0.36 * s, b * 0.115 * s);
    group.add(bus);
  }

  const beacon = new THREE.Mesh(
    new THREE.OctahedronGeometry(0.075 * s, 0),
    new THREE.MeshStandardMaterial({
      color: collarColor,
      roughness: 0.14,
      metalness: 0.3,
      emissive: new THREE.Color(collarColor),
      emissiveIntensity: 0.5,
    }),
  );
  beacon.position.set(0, 0.72 * s, 0);
  beacon.name = "stationBeacon";
  group.add(beacon);

  const hitProxy = new THREE.Mesh(
    new THREE.SphereGeometry(0.58, 8, 8),
    new THREE.MeshBasicMaterial({ visible: false }),
  );
  hitProxy.position.y = 0.36;
  hitProxy.layers.set(1);
  hitProxy.userData = { stationId: station.id };
  group.add(hitProxy);

  const elev = getNingxiaElevation(station.x, station.z);
  group.position.set(station.x, elev - 0.015, station.z);
  group.userData = { stationId: station.id, baseY: elev - 0.015 };

  return group;
}

function buildRiverRibbonMesh(
  points: [number, number][],
  halfWidth: number,
  samples = 130,
): {
  mesh: THREE.Mesh;
  uniforms: { uTime: { value: number }; uDark: { value: number }; uStorm: { value: number } };
} {
  const curvePts = points.map(([x, z]) => new THREE.Vector3(x, getNingxiaElevation(x, z) + 0.036, z));
  const curve = new THREE.CatmullRomCurve3(curvePts);

  const positions: number[] = [];
  const uvs: number[] = [];
  const indices: number[] = [];

  for (let i = 0; i <= samples; i++) {
    const t = i / samples;
    const p = curve.getPoint(t);
    const tangent = curve.getTangent(t);
    const side = new THREE.Vector3(-tangent.z, 0, tangent.x).normalize();
    const w = halfWidth * (0.72 + 0.45 * Math.sin(t * Math.PI));

    const left = p.clone().addScaledVector(side, -w);
    const right = p.clone().addScaledVector(side, w);
    left.y = getNingxiaElevation(left.x, left.z) + 0.042;
    right.y = getNingxiaElevation(right.x, right.z) + 0.042;

    positions.push(left.x, left.y, left.z, right.x, right.y, right.z);
    uvs.push(0, t * 10, 1, t * 10);

    if (i < samples) {
      const base = i * 2;
      indices.push(base, base + 2, base + 1);
      indices.push(base + 1, base + 2, base + 3);
    }
  }

  const geo = new THREE.BufferGeometry();
  geo.setAttribute("position", new THREE.Float32BufferAttribute(positions, 3));
  geo.setAttribute("uv", new THREE.Float32BufferAttribute(uvs, 2));
  geo.setIndex(indices);
  geo.computeVertexNormals();

  const uniforms = { uTime: { value: 0 }, uDark: { value: 0 }, uStorm: { value: 0 } };
  const mat = new THREE.ShaderMaterial({
    uniforms,
    transparent: true,
    depthWrite: false,
    polygonOffset: true,
    polygonOffsetFactor: -2,
    vertexShader: `
      varying vec2 vUv;
      void main() {
        vUv = uv;
        gl_Position = projectionMatrix * modelViewMatrix * vec4(position, 1.0);
      }
    `,
    fragmentShader: `
      uniform float uTime;
      uniform float uDark;
      uniform float uStorm;
      varying vec2 vUv;
      void main() {
        float edge = smoothstep(0.0, 0.24, vUv.x) * smoothstep(1.0, 0.76, vUv.x);
        float core = smoothstep(0.18, 0.5, vUv.x) * smoothstep(0.82, 0.5, vUv.x);
        float flow = sin(vUv.y * 6.0 - uTime * (2.0 + uStorm * 1.4)) * 0.5 + 0.5;
        float ripple = sin(vUv.y * 16.0 - uTime * (3.6 + uStorm * 2.2) + vUv.x * 7.0) * 0.5 + 0.5;
        vec3 bankLight = vec3(0.32, 0.64, 0.84);
        vec3 deepLight = vec3(0.11, 0.43, 0.68);
        vec3 shimLight = vec3(0.76, 0.91, 0.98);
        vec3 bankDark  = vec3(0.08, 0.30, 0.52);
        vec3 deepDark  = vec3(0.06, 0.42, 0.68);
        vec3 shimDark  = vec3(0.42, 0.82, 0.98);
        vec3 water = mix(mix(bankLight, deepLight, core), mix(bankDark, deepDark, core), uDark);
        vec3 shimmer = mix(shimLight, shimDark, uDark);
        vec3 col = mix(water, shimmer, (flow * 0.20 + ripple * (0.16 + uStorm * 0.20)) * core);
        gl_FragColor = vec4(col, edge * 0.94);
      }
    `,
  });

  const mesh = new THREE.Mesh(geo, mat);
  mesh.renderOrder = 2;
  return { mesh, uniforms };
}

export const NingxiaTerrainScene = React.forwardRef<NingxiaSceneHandle, NingxiaTerrainSceneProps>(
  function NingxiaTerrainScene(
    {
      renderMode = "daylight",
      lineFilter = "all",
      weather,
      theme,
      showContours = false,
      showPowerFlow = true,
      showFaultWave = true,
      lowPerfMode = false,
      overlayPaused = false,
      primaryFault,
      faultedCorridorIds,
      stations = STUDIO_SUBSTATIONS,
      corridors = STUDIO_CORRIDORS,
      selectedStationId,
      onSelectStation,
      onOpenFaultRecord,
      onPhaseChange,
    },
    ref,
  ) {
    const activeStations = stations.length > 0 ? stations : STUDIO_SUBSTATIONS;
    const activeCorridors = corridors.length > 0 ? corridors : STUDIO_CORRIDORS;
    const topologySignature = `${activeStations.map((s) => `${s.id}:${s.x.toFixed(2)},${s.z.toFixed(2)}`).join("|")}__${activeCorridors.map((c) => `${c.id}:${c.fromId}-${c.toId}:${c.type}`).join("|")}`;
    const mountRef = useRef<HTMLDivElement>(null);
    const canvasRef = useRef<HTMLCanvasElement>(null);
    const [hoveredStationId, setHoveredStationId] = useState<string | null>(null);
    const [contextLost, setContextLost] = useState(false);
    const [enginePhase, setEnginePhase] = useState<"loading" | "ready" | "error">("loading");

    const labelDomMapRef = useRef<Map<string, HTMLElement>>(new Map());
    const setLabelEl = (id: string) => (el: HTMLElement | null) => {
      if (el) labelDomMapRef.current.set(id, el);
      else labelDomMapRef.current.delete(id);
    };

    const propsRef = useRef({
      renderMode,
      lineFilter,
      weather,
      theme,
      showContours,
      showPowerFlow,
      showFaultWave,
      overlayPaused,
      selectedStationId,
      hoveredStationId,
      primaryFault,
      faultedCorridorIds,
      onSelectStation,
      onOpenFaultRecord,
      onPhaseChange,
    });
    propsRef.current = {
      renderMode,
      lineFilter,
      weather,
      theme,
      showContours,
      showPowerFlow,
      showFaultWave,
      overlayPaused,
      selectedStationId,
      hoveredStationId,
      primaryFault,
      faultedCorridorIds,
      onSelectStation,
      onOpenFaultRecord,
      onPhaseChange,
    };

    const cameraTargetRef = useRef<{
      active: boolean;
      pos: THREE.Vector3;
      target: THREE.Vector3;
    }>({
      active: false,
      pos: new THREE.Vector3(...CAMERA_PRESETS.overview.pos),
      target: new THREE.Vector3(...CAMERA_PRESETS.overview.target),
    });

    const faultWaveStartRef = useRef<number>(0);
    const rendererRef = useRef<THREE.WebGLRenderer | null>(null);
    const sceneRef = useRef<THREE.Scene | null>(null);
    const cameraRef = useRef<THREE.PerspectiveCamera | null>(null);
    const controlsRef = useRef<OrbitControls | null>(null);
    const corridorCurvesRef = useRef<Map<string, THREE.CatmullRomCurve3>>(new Map());
    const frameTimingRef = useRef<{ lastMs: number; elapsed: number }>({ lastMs: 16.6, elapsed: 0 });

    useImperativeHandle(ref, () => ({
      flyToPreset(preset) {
        const cfg = CAMERA_PRESETS[preset];
        cameraTargetRef.current.pos.set(...cfg.pos);
        cameraTargetRef.current.target.set(...cfg.target);
        cameraTargetRef.current.active = true;
      },
      flyToStation(stationId) {
        const st =
          activeStations.find((s) => s.id === stationId) ??
          activeStations.find((s) => s.rtu === stationId);
        if (!st) return;
        const elev = getNingxiaElevation(st.x, st.z);
        const isPlant = st.kind === "powerplant";
        cameraTargetRef.current.target.set(st.x, elev + (isPlant ? 0.35 : 0.25), st.z);
        cameraTargetRef.current.pos.set(
          st.x + (isPlant ? 4.4 : 5.4),
          elev + (isPlant ? 2.8 : 3.6),
          st.z + (isPlant ? 2.6 : 3.4),
        );
        cameraTargetRef.current.active = true;
      },
      flyToFault(fault) {
        const curve = corridorCurvesRef.current.get(fault.corridorId);
        if (!curve) return;
        const t = THREE.MathUtils.clamp(fault.ratio, 0.05, 0.95);
        const pt = curve.getPointAt(t);
        faultWaveStartRef.current = performance.now() * 0.001;
        cameraTargetRef.current.target.copy(pt);
        cameraTargetRef.current.pos.set(pt.x + 6.8, pt.y + 4.4, pt.z + 4.0);
        cameraTargetRef.current.active = true;
      },
      triggerFaultPulse() {
        faultWaveStartRef.current = performance.now() * 0.001;
        const pf = propsRef.current.primaryFault;
        const curve = pf ? corridorCurvesRef.current.get(pf.corridorId) : null;
        if (pf && curve) {
          const t = THREE.MathUtils.clamp(pf.ratio, 0.05, 0.95);
          const pt = curve.getPointAt(t);
          cameraTargetRef.current.target.copy(pt);
          cameraTargetRef.current.pos.set(pt.x + 6.8, pt.y + 4.4, pt.z + 4.0);
          cameraTargetRef.current.active = true;
        }
      },
      zoomBy(factor) {
        const cam = cameraRef.current;
        const ctrl = controlsRef.current;
        if (!cam || !ctrl) return;
        const offset = cam.position.clone().sub(ctrl.target);
        const nextLen = THREE.MathUtils.clamp(offset.length() * factor, ctrl.minDistance, ctrl.maxDistance);
        offset.setLength(nextLen);
        cameraTargetRef.current.target.copy(ctrl.target);
        cameraTargetRef.current.pos.copy(ctrl.target).add(offset);
        cameraTargetRef.current.active = true;
      },
      captureScreenshot() {
        const renderer = rendererRef.current;
        const scene = sceneRef.current;
        const camera = cameraRef.current;
        if (!renderer || !scene || !camera) return null;
        renderer.render(scene, camera);
        return renderer.domElement.toDataURL("image/png");
      },
      getProbe(): MapProbe {
        const renderer = rendererRef.current;
        const camera = cameraRef.current;
        const canvas = canvasRef.current;
        const rect = canvas?.getBoundingClientRect();
        const overheadCount = activeCorridors.filter((c) => c.type === "overhead").length;
        const cableCount = activeCorridors.filter((c) => c.type === "cable").length;
        const networkPicks =
          camera && rect
            ? activeStations.map((st) => {
                const p = new THREE.Vector3(st.x, getNingxiaElevation(st.x, st.z) + 0.4, st.z).project(camera);
                return {
                  kind: "station",
                  id: st.rtu,
                  x: rect.left + (p.x * 0.5 + 0.5) * rect.width,
                  y: rect.top + (-p.y * 0.5 + 0.5) * rect.height,
                };
              })
            : [];

        return {
          phase: enginePhase,
          userPaused: false,
          tourRunning: enginePhase === "ready",
          pixelRatio: renderer?.getPixelRatio() ?? 1,
          width: canvas?.clientWidth ?? 0,
          height: canvas?.clientHeight ?? 0,
          triangles: renderer?.info.render.triangles ?? 0,
          calls: renderer?.info.render.calls ?? 0,
          geometries: renderer?.info.memory.geometries ?? 0,
          textures: renderer?.info.memory.textures ?? 0,
          frameMs: Number(frameTimingRef.current.lastMs.toFixed(2)),
          frameP50: Number(frameTimingRef.current.lastMs.toFixed(2)),
          frameP95: Number(frameTimingRef.current.lastMs.toFixed(2)),
          frameMax: Number(frameTimingRef.current.lastMs.toFixed(2)),
          elapsed: Number(frameTimingRef.current.elapsed.toFixed(2)),
          animating: enginePhase === "ready",
          pan: 0,
          yaw: 0,
          pitchOffset: 0,
          administrativeCoverage: { cities: STUDIO_NINGXIA_CITIES.length },
          rootMatrix: null,
          labelAnchors: STUDIO_NINGXIA_CITIES.map((c) => ({
            code: c.name,
            position: [c.x, getNingxiaElevation(c.x, c.z), c.z],
          })),
          networkPicks,
          corridorKinds: { overhead: overheadCount, cable: cableCount },
          gpu: detectedGpuRendererName(),
          shell: "studio-procedural-v6",
          samples: 0,
          rendererCreations: renderer ? 1 : 0,
          box: [14.1, 4.2, 23.6],
          camera: camera
            ? [
                Number(camera.position.x.toFixed(1)),
                Number(camera.position.y.toFixed(1)),
                Number(camera.position.z.toFixed(1)),
              ]
            : null,
        };
      },
    }));

    useEffect(() => {
      const container = mountRef.current;
      const canvas = canvasRef.current;
      if (!container || !canvas) return;

      let renderer: THREE.WebGLRenderer;
      let envTexture: THREE.Texture;
      const isSoftwareGl = detectSoftwareWebGL();
      const reduced = isSoftwareGl || lowPerfMode;

      try {
        const created = createStudioRenderer(container, isSoftwareGl, lowPerfMode, true, canvas);
        renderer = created.renderer;
        envTexture = created.envTexture;
      } catch (err) {
        setEnginePhase("error");
        propsRef.current.onPhaseChange?.(
          "error",
          err instanceof Error ? err.message : "浏览器未提供可用的 WebGL 渲染上下文",
        );
        return;
      }

      rendererRef.current = renderer;

      const handleContextLost = (e: Event) => {
        e.preventDefault();
        setContextLost(true);
      };
      const handleContextRestored = () => setContextLost(false);
      canvas.addEventListener("webglcontextlost", handleContextLost);
      canvas.addEventListener("webglcontextrestored", handleContextRestored);

      const scene = new THREE.Scene();
      sceneRef.current = scene;

      const initProfile = getWeatherProfile(propsRef.current.weather, propsRef.current.theme === "dark");
      scene.background = new THREE.Color(initProfile.skyMid);
      const sceneFog = new THREE.FogExp2(initProfile.fogColor, initProfile.fogDensity);
      scene.fog = sceneFog;
      scene.environment = envTexture;

      const width = container.clientWidth || 1024;
      const height = container.clientHeight || 680;
      const camera = new THREE.PerspectiveCamera(27, width / height, 0.1, 240);
      cameraRef.current = camera;
      camera.position.set(...CAMERA_PRESETS.overview.pos);

      const controls = new OrbitControls(camera, canvas);
      controlsRef.current = controls;
      controls.target.set(...CAMERA_PRESETS.overview.target);
      controls.enableDamping = !reduced;
      controls.dampingFactor = 0.065;
      controls.maxPolarAngle = Math.PI * 0.46;
      controls.minPolarAngle = 0.22;
      controls.minDistance = 5.2;
      controls.maxDistance = 42;
      controls.update();

      const onControlStart = () => {
        cameraTargetRef.current.active = false;
      };
      controls.addEventListener("start", onControlStart);

      // 1. 全屏大气晨曦天空与太阳光束着色器
      const skyUniforms = {
        uSkyLeft: { value: new THREE.Color(initProfile.skyLeft) },
        uSkyMid: { value: new THREE.Color(initProfile.skyMid) },
        uSkySun: { value: new THREE.Color(initProfile.skySun) },
        uSunRays: { value: initProfile.sunRays },
        uFlash: { value: 0.0 },
        uTime: { value: 0.0 },
      };
      const skyMat = new THREE.ShaderMaterial({
        uniforms: skyUniforms,
        depthWrite: false,
        depthTest: false,
        fog: false,
        vertexShader: `
          varying vec2 vUv;
          void main() {
            vUv = position.xy * 0.5 + 0.5;
            gl_Position = vec4(position.xy, 0.9999, 1.0);
          }
        `,
        fragmentShader: `
          uniform vec3 uSkyLeft;
          uniform vec3 uSkyMid;
          uniform vec3 uSkySun;
          uniform float uSunRays;
          uniform float uFlash;
          uniform float uTime;
          varying vec2 vUv;

          void main() {
            vec3 col = mix(uSkyLeft, uSkyMid, smoothstep(0.05, 0.72, vUv.x * 0.75 + vUv.y * 0.35));
            vec2 sunCenter = vec2(1.04, 0.96);
            vec2 delta = vUv - sunCenter;
            float dist = length(delta * vec2(1.0, 0.78));
            float warmGlow = exp(-dist * 1.95);
            float coreGlow = exp(-dist * 4.4);

            float ang = atan(delta.y, delta.x);
            float ray1 = sin(ang * 19.0 + uTime * 0.08) * 0.5 + 0.5;
            float ray2 = sin(ang * 31.0 - uTime * 0.05 + 1.4) * 0.5 + 0.5;
            float rays = pow(ray1 * 0.65 + ray2 * 0.35, 2.2) * exp(-dist * 1.35) * uSunRays;

            col = mix(col, uSkySun, clamp(warmGlow * (0.68 + uSunRays * 0.25), 0.0, 0.95));
            col += (uSkySun * 0.14 + vec3(0.06, 0.04, 0.01)) * (rays * 0.65 + coreGlow * 0.35 * uSunRays);
            col = mix(col, uSkyLeft * 0.96, (1.0 - smoothstep(0.0, 0.32, vUv.y)) * 0.35);
            col += vec3(0.68, 0.84, 1.0) * uFlash * 0.55;
            gl_FragColor = vec4(col, 1.0);
          }
        `,
      });
      const skyQuad = new THREE.Mesh(new THREE.PlaneGeometry(2, 2), skyMat);
      skyQuad.frustumCulled = false;
      skyQuad.renderOrder = -100;
      scene.add(skyQuad);

      // 2. 天气驱动三点制图布光 + 雷暴动态闪电点光
      const hemiLight = new THREE.HemisphereLight(
        initProfile.hemiSky,
        initProfile.hemiGround,
        initProfile.hemiIntensity,
      );
      scene.add(hemiLight);

      const keyLight = new THREE.DirectionalLight(initProfile.sunColor, initProfile.sunIntensity);
      keyLight.position.set(16, 20, -10);
      keyLight.castShadow = !(isSoftwareGl || lowPerfMode);
      keyLight.shadow.mapSize.set(2048, 2048);
      keyLight.shadow.camera.left = -16;
      keyLight.shadow.camera.right = 16;
      keyLight.shadow.camera.top = 16;
      keyLight.shadow.camera.bottom = -16;
      keyLight.shadow.bias = -0.0004;
      keyLight.shadow.normalBias = 0.024;
      scene.add(keyLight);

      const rimLight = new THREE.DirectionalLight(initProfile.rimColor, initProfile.rimIntensity);
      rimLight.position.set(-19, 10, -15);
      scene.add(rimLight);

      const lightningLight = new THREE.PointLight(0x9bd3ff, 0, 42, 1.5);
      lightningLight.position.set(0, 8, -2);
      scene.add(lightningLight);

      // 3. 高精度宁夏分层设色浮雕地形与微侵蚀法线着色器
      const { topGeometry, skirtGeometry } = buildNingxiaTerrainGeometry(reduced);
      const terrainUniforms = {
        uRenderMode: { value: 0 },
        uShowContours: { value: 0.0 },
        uDarkTheme: { value: propsRef.current.theme === "dark" ? 1.0 : 0.0 },
        uSnowCover: { value: initProfile.snowCover },
        uWetness: { value: initProfile.wetness },
        uDustTint: { value: initProfile.dustTint },
        uTime: { value: 0.0 },
      };

      const terrainMat = new THREE.MeshStandardMaterial({
        color: 0xffffff,
        roughness: 0.9,
        metalness: 0.01,
      });

      terrainMat.onBeforeCompile = (shader) => {
        shader.uniforms.uRenderMode = terrainUniforms.uRenderMode;
        shader.uniforms.uShowContours = terrainUniforms.uShowContours;
        shader.uniforms.uDarkTheme = terrainUniforms.uDarkTheme;
        shader.uniforms.uSnowCover = terrainUniforms.uSnowCover;
        shader.uniforms.uWetness = terrainUniforms.uWetness;
        shader.uniforms.uDustTint = terrainUniforms.uDustTint;
        shader.uniforms.uTime = terrainUniforms.uTime;

        shader.vertexShader =
          `attribute vec4 aBiome;\nvarying vec3 vWorldPos;\nvarying vec3 vWorldNorm;\nvarying vec4 vBiome;\n` +
          shader.vertexShader.replace(
            "#include <begin_vertex>",
            `#include <begin_vertex>
             vec4 wp = modelMatrix * vec4(transformed, 1.0);
             vWorldPos = wp.xyz;
             vWorldNorm = normalize(mat3(modelMatrix) * objectNormal);
             vBiome = aBiome;`,
          );

        shader.fragmentShader =
          `uniform float uRenderMode;
           uniform float uShowContours;
           uniform float uDarkTheme;
           uniform float uSnowCover;
           uniform float uWetness;
           uniform float uDustTint;
           uniform float uTime;
           varying vec3 vWorldPos;
           varying vec3 vWorldNorm;
           varying vec4 vBiome;

           vec3 toLin(vec3 srgb) {
             return pow(max(srgb, vec3(0.0)), vec3(2.2));
           }
           float sHash(vec2 p) {
             return fract(sin(dot(p, vec2(127.1, 311.7))) * 43758.5453123);
           }
           float sNoise(vec2 p) {
             vec2 i = floor(p);
             vec2 f = fract(p);
             f = f * f * (3.0 - 2.0 * f);
             return mix(
               mix(sHash(i), sHash(i + vec2(1.0, 0.0)), f.x),
               mix(sHash(i + vec2(0.0, 1.0)), sHash(i + vec2(1.0, 1.0)), f.x),
               f.y
             );
           }
           float sFbm(vec2 p) {
             float sum = 0.0;
             float amp = 0.5;
             mat2 m = mat2(0.80, -0.60, 0.60, 0.80);
             for (int i = 0; i < 4; i++) {
               sum += sNoise(p) * amp;
               p = m * p * 2.08 + vec2(4.3, -1.9);
               amp *= 0.5;
             }
             return sum;
           }
           float ridgedDetail(vec2 p) {
             float sum = 0.0;
             float amp = 0.55;
             for (int i = 0; i < 4; i++) {
               float n = 1.0 - abs(sNoise(p) * 2.0 - 1.0);
               sum += n * n * amp;
               p = p * 2.18 + vec2(3.7, -2.1);
               amp *= 0.48;
             }
             return sum;
           }
           float loessGully(vec2 p) {
             vec2 warp = vec2(sFbm(p * 0.55 + vec2(2.4, -3.1)), sFbm(p * 0.55 + vec2(-4.2, 5.7))) - 0.5;
             vec2 wp = p + warp * 1.45;
             float g1 = abs(sNoise(wp * 1.55) * 2.0 - 1.0);
             float g2 = abs(sNoise(wp * 3.35 + vec2(7.1, -2.8)) * 2.0 - 1.0);
             float branch = smoothstep(0.0, 0.16, g1) * (0.72 + 0.28 * smoothstep(0.0, 0.18, g2));
             return branch;
           }
           float duneWave(vec2 p) {
             float warp = sFbm(p * 0.45) * 2.8;
             float w1 = sin(dot(p, vec2(2.6, 1.7)) + warp) * 0.5 + 0.5;
             float w2 = sin(dot(p, vec2(5.4, 3.1)) - warp * 1.3) * 0.5 + 0.5;
             return pow(w1, 1.45) * 0.72 + w2 * 0.28;
           }\n` +
          shader.fragmentShader.replace(
            "#include <color_fragment>",
            `#include <color_fragment>
             float h = clamp((vWorldPos.y - 0.18) / 3.45, 0.0, 1.0);
             float slope = 1.0 - clamp(vWorldNorm.y, 0.0, 1.0);
             vec2 xz = vWorldPos.xz;

             float riverMask   = clamp(vBiome.x, 0.0, 1.0);
             float desertMask  = clamp(vBiome.y, 0.0, 1.0);
             float plateauMask = clamp(vBiome.z, 0.0, 1.0);
             float grassMask   = clamp(vBiome.w, 0.0, 1.0);

             float macroPatch = sFbm(xz * 0.42 + vec2(1.7, -2.9));
             float meadowPatch = sFbm(xz * 1.45 + vec2(-3.2, 4.1));
             float fineGrain = sNoise(xz * 8.5) * 0.65 + sNoise(xz * 19.0) * 0.35;

             float rDetail = ridgedDetail(xz * 2.35);
             float rDx = ridgedDetail((xz + vec2(0.045, 0.0)) * 2.35) - rDetail;
             float rDz = ridgedDetail((xz + vec2(0.0, 0.045)) * 2.35) - rDetail;

             float gully = loessGully(xz * 1.18);
             float gDx = loessGully((xz + vec2(0.045, 0.0)) * 1.18) - gully;
             float gDz = loessGully((xz + vec2(0.0, 0.045)) * 1.18) - gully;
             float terraceWave = sin(vWorldPos.y * 28.0 + macroPatch * 4.2) * 0.5 + 0.5;
             float terraceBand = smoothstep(0.28, 0.78, terraceWave);

             float dune = duneWave(xz * 1.45);
             float dDx = duneWave((xz + vec2(0.04, 0.0)) * 1.45) - dune;
             float dDz = duneWave((xz + vec2(0.0, 0.04)) * 1.45) - dune;

             float mDx = sFbm((xz + vec2(0.055, 0.0)) * 1.45 + vec2(-3.2, 4.1)) - meadowPatch;
             float mDz = sFbm((xz + vec2(0.0, 0.055)) * 1.45 + vec2(-3.2, 4.1)) - meadowPatch;

             float mtnStrength = smoothstep(0.10, 0.38, h + slope * 0.45);
             vec3 microDelta =
               vec3(-rDx, 0.0, -rDz) * (3.35 * mtnStrength) +
               vec3(-gDx, 0.0, -gDz) * (2.25 * plateauMask * (1.0 - mtnStrength * 0.45)) +
               vec3(-dDx, 0.0, -dDz) * (1.65 * desertMask * (1.0 - mtnStrength * 0.6)) +
               vec3(-mDx, 0.0, -mDz) * (1.55 * (1.0 - mtnStrength * 0.55));
             vec3 microN = normalize(vWorldNorm + microDelta);

             vec3 sunDir = normalize(vec3(0.58, 0.62, -0.52));
             float ndotl = dot(microN, sunDir);
             float hillshade = clamp(ndotl * 0.62 + 0.44, 0.34, 1.18);
             float ravineAO = mix(1.0, 0.70 + rDetail * 0.40, mtnStrength * 0.85);
             float gullyAO  = mix(1.0, 0.74 + gully * 0.30, plateauMask * 0.82);

             vec3 deepMeadow   = toLin(vec3(0.24, 0.50, 0.25));
             vec3 lushGrass    = toLin(vec3(0.36, 0.61, 0.29));
             vec3 sunlitSteppe = toLin(vec3(0.51, 0.67, 0.33));
             vec3 dryGrassGold = toLin(vec3(0.64, 0.68, 0.35));

             vec3 grassCol = mix(deepMeadow, lushGrass, smoothstep(0.22, 0.76, meadowPatch));
             grassCol = mix(grassCol, sunlitSteppe, smoothstep(0.36, 0.82, macroPatch) * 0.68);
             mat2 farmRot = mat2(0.92, -0.39, 0.39, 0.92);
             vec2 farmUv = farmRot * xz * 2.35;
             vec2 farmCell = floor(farmUv);
             vec2 farmFrac = fract(farmUv);
             float parcelTone = sHash(farmCell);
             float hedgeX = smoothstep(0.0, 0.08, farmFrac.x) * smoothstep(1.0, 0.92, farmFrac.x);
             float hedgeY = smoothstep(0.0, 0.08, farmFrac.y) * smoothstep(1.0, 0.92, farmFrac.y);
             float hedgeLine = 1.0 - hedgeX * hedgeY;
             float flatPlainMask = grassMask * (1.0 - smoothstep(0.06, 0.20, h)) * (1.0 - smoothstep(0.04, 0.14, slope));
             vec3 parcelCol = mix(
               toLin(vec3(0.29, 0.55, 0.27)),
               mix(toLin(vec3(0.45, 0.66, 0.31)), toLin(vec3(0.62, 0.68, 0.36)), smoothstep(0.55, 0.95, parcelTone)),
               parcelTone
             );
             grassCol = mix(grassCol, parcelCol, flatPlainMask * 0.44);
             grassCol = mix(grassCol, toLin(vec3(0.18, 0.41, 0.20)), hedgeLine * flatPlainMask * 0.34);
             float woodCluster = smoothstep(0.66, 0.86, meadowPatch * 0.65 + fineGrain * 0.35) * flatPlainMask;
             grassCol = mix(grassCol, toLin(vec3(0.16, 0.39, 0.21)), woodCluster * 0.48);

             vec3 plateauSteppe  = toLin(vec3(0.50, 0.59, 0.31));
             vec3 plateauLoess   = toLin(vec3(0.71, 0.60, 0.33));
             vec3 plateauTerrace = toLin(vec3(0.61, 0.44, 0.23));
             vec3 gullyShade     = toLin(vec3(0.43, 0.31, 0.16));

             vec3 plateauCol = mix(plateauSteppe, plateauLoess, smoothstep(0.24, 0.72, macroPatch * 0.65 + terraceBand * 0.35));
             plateauCol = mix(plateauCol, plateauTerrace, smoothstep(0.42, 0.85, terraceBand) * 0.42 + smoothstep(0.05, 0.22, slope) * 0.45);
             plateauCol = mix(gullyShade, plateauCol, smoothstep(0.08, 0.68, gully));

             vec3 duneCrest  = toLin(vec3(0.83, 0.70, 0.42));
             vec3 duneTrough = toLin(vec3(0.67, 0.51, 0.27));
             vec3 scrubDot   = toLin(vec3(0.36, 0.48, 0.24));
             vec3 desertCol = mix(duneTrough, duneCrest, smoothstep(0.18, 0.86, dune));
             float scrubPatch = smoothstep(0.66, 0.84, sNoise(xz * 4.8 + vec2(3.1, -5.2)) * 0.6 + fineGrain * 0.4);
             desertCol = mix(desertCol, scrubDot, scrubPatch * 0.35);

             vec3 col = mix(dryGrassGold, grassCol, clamp(0.38 + grassMask * 0.62, 0.0, 1.0));
             col = mix(col, plateauCol, clamp(plateauMask * 0.88, 0.0, 0.88));
             col = mix(col, desertCol, clamp(desertMask * 0.84, 0.0, 0.84));

             vec3 piedmontPine = toLin(vec3(0.21, 0.43, 0.24));
             vec3 foothillGold = toLin(vec3(0.75, 0.62, 0.32));
             vec3 ridgeOchre   = toLin(vec3(0.69, 0.45, 0.18));
             vec3 peakSienna   = toLin(vec3(0.50, 0.29, 0.11));
             vec3 ridgeHighlight = toLin(vec3(0.90, 0.74, 0.40));

             float pineBand = smoothstep(0.08, 0.22, h) * (1.0 - smoothstep(0.24, 0.44, h)) * smoothstep(0.35, 0.78, meadowPatch);
             col = mix(col, piedmontPine, pineBand * (0.48 + grassMask * 0.22) * (1.0 - desertMask * 0.7));

             col = mix(col, foothillGold, smoothstep(0.18, 0.40, h + slope * 0.20));
             col = mix(col, ridgeOchre, smoothstep(0.34, 0.60, h + slope * 0.24));
             col = mix(col, peakSienna, smoothstep(0.54, 0.86, h + slope * 0.30));

             float riverOasis = clamp(riverMask * 1.1, 0.0, 1.0);
             vec3 riparianLush = toLin(vec3(0.18, 0.48, 0.25));
             vec3 alluvialGreen = toLin(vec3(0.26, 0.57, 0.29));
             col = mix(col, alluvialGreen, smoothstep(0.10, 0.65, riverOasis) * 0.52);
             col = mix(col, riparianLush, smoothstep(0.48, 0.95, riverOasis) * 0.46);

             float shahuD = length((xz - vec2(2.42, -7.85)) * vec2(1.0, 0.85));
             float yuehaiD = length((xz - vec2(1.62, -4.82)) * vec2(1.15, 0.92));
             float lakeEdgeNoise = (meadowPatch - 0.5) * 0.14;
             float lakeMask = max(
               1.0 - smoothstep(0.14, 0.24, shahuD + lakeEdgeNoise),
               1.0 - smoothstep(0.11, 0.19, yuehaiD + lakeEdgeNoise * 0.8)
             );
             col = mix(col, toLin(vec3(0.16, 0.48, 0.72)), clamp(lakeMask, 0.0, 1.0) * 0.92);

             col *= (0.93 + fineGrain * 0.14);
             float crestGlow = smoothstep(0.60, 0.95, ndotl) * smoothstep(0.18, 0.65, h);
             col = mix(col, ridgeHighlight, crestGlow * 0.28);
             col *= hillshade * ravineAO * gullyAO;

             vec3 darkCol = col * vec3(0.42, 0.50, 0.66);
             darkCol = mix(darkCol, toLin(vec3(0.10, 0.42, 0.66)), clamp(lakeMask, 0.0, 1.0) * 0.72);

             vec3 blueprintLight = toLin(mix(vec3(0.92, 0.96, 1.0), vec3(0.68, 0.81, 0.96), h)) * (0.76 + hillshade * 0.28);
             vec3 blueprintDark  = toLin(mix(vec3(0.08, 0.16, 0.28), vec3(0.18, 0.36, 0.58), h)) * (0.74 + hillshade * 0.34);

             vec3 focusLight = toLin(mix(vec3(0.86, 0.91, 0.96), vec3(0.66, 0.74, 0.84), h)) * (0.78 + hillshade * 0.24);
             vec3 focusDark  = toLin(mix(vec3(0.10, 0.17, 0.26), vec3(0.22, 0.31, 0.42), h)) * (0.74 + hillshade * 0.30);

             vec3 baseCol = mix(col, darkCol, uDarkTheme);
             if (uRenderMode > 0.5 && uRenderMode < 1.5) {
               baseCol = mix(blueprintLight, blueprintDark, uDarkTheme);
             } else if (uRenderMode >= 1.5) {
               baseCol = mix(focusLight, focusDark, uDarkTheme);
             }

             if (uSnowCover > 0.01) {
               float weatherSnow = smoothstep(0.05, 0.44, h + rDetail * 0.26 + meadowPatch * 0.14) * (1.0 - smoothstep(0.55, 0.92, slope));
               vec3 freshSnow = mix(toLin(vec3(0.93, 0.96, 1.0)), toLin(vec3(0.60, 0.74, 0.89)), uDarkTheme);
               baseCol = mix(baseCol, freshSnow, clamp(weatherSnow * uSnowCover * 0.9, 0.0, 0.9));
             }
             if (uWetness > 0.01) {
               baseCol *= (1.0 - uWetness * 0.22);
             }
             if (uDustTint > 0.01) {
               vec3 dustCol = mix(toLin(vec3(0.84, 0.65, 0.38)), toLin(vec3(0.45, 0.32, 0.19)), uDarkTheme);
               baseCol = mix(baseCol, dustCol, uDustTint * 0.38);
             }

             if (uShowContours > 0.5) {
               float freq = 8.0;
               float f = fract(vWorldPos.y * freq);
               float df = max(fwidth(vWorldPos.y * freq), 0.001);
               float minorLine = 1.0 - smoothstep(0.0, df * 1.35, min(f, 1.0 - f));
               float majorF = fract(vWorldPos.y * (freq / 4.0));
               float majorDf = max(fwidth(vWorldPos.y * (freq / 4.0)), 0.001);
               float majorLine = 1.0 - smoothstep(0.0, majorDf * 1.7, min(majorF, 1.0 - majorF));
               vec3 contourCol = mix(toLin(vec3(0.24, 0.19, 0.12)), toLin(vec3(0.32, 0.78, 0.98)), uDarkTheme);
               float cStr = uDarkTheme > 0.5 ? 0.36 : (uRenderMode > 0.5 && uRenderMode < 1.5 ? 0.52 : 0.24);
               baseCol = mix(baseCol, contourCol, clamp(minorLine * cStr + majorLine * cStr * 1.4, 0.0, 0.68));
             }

             diffuseColor.rgb *= baseCol;`,
          );
      };

      const terrainMesh = new THREE.Mesh(topGeometry, terrainMat);
      terrainMesh.receiveShadow = true;
      terrainMesh.castShadow = true;
      scene.add(terrainMesh);

      // 4. 象牙白清漆陶瓷地质雕纹立面裙边（对齐 Studio(8) MeshPhysicalMaterial 质感）
      const skirtUniforms = { uDark: { value: propsRef.current.theme === "dark" ? 1.0 : 0.0 } };
      const skirtMat = new THREE.MeshPhysicalMaterial({
        color: 0xffffff,
        roughness: 0.72,
        metalness: 0.04,
        clearcoat: 0.65,
        clearcoatRoughness: 0.22,
        side: THREE.DoubleSide,
        transparent: true,
      });
      skirtMat.onBeforeCompile = (shader) => {
        shader.uniforms.uDark = skirtUniforms.uDark;
        shader.vertexShader =
          `varying vec2 vSkirtUv;\n` +
          shader.vertexShader.replace("#include <begin_vertex>", `#include <begin_vertex>\nvSkirtUv = uv;`);
        shader.fragmentShader =
          `uniform float uDark;\nvarying vec2 vSkirtUv;\n` +
          shader.fragmentShader.replace(
            "#include <color_fragment>",
            `#include <color_fragment>
             float flute = sin(vSkirtUv.x * 540.0) * 0.5 + 0.5;
             float fineFlute = sin(vSkirtUv.x * 1240.0 + 1.3) * 0.5 + 0.5;
             float shade = 0.86 + flute * 0.10 + fineFlute * 0.06;
             vec3 topLight = vec3(0.84, 0.86, 0.86);
             vec3 botLight = vec3(0.75, 0.80, 0.86);
             vec3 topDark  = vec3(0.20, 0.28, 0.40);
             vec3 botDark  = vec3(0.08, 0.14, 0.24);
             vec3 cliffCol = mix(mix(botLight, topLight, vSkirtUv.y), mix(botDark, topDark, vSkirtUv.y), uDark);
             diffuseColor.rgb *= cliffCol * shade;
             diffuseColor.a *= smoothstep(0.0, 0.26, vSkirtUv.y);`,
          );
      };
      const skirtMesh = new THREE.Mesh(skirtGeometry, skirtMat);
      skirtMesh.receiveShadow = true;
      scene.add(skirtMesh);

      // 5. 全境黄河干支流水系动态波光带
      const _mat4 = new THREE.Matrix4();
      const _pos = new THREE.Vector3();
      const _quat = new THREE.Quaternion();
      const _scale = new THREE.Vector3(1, 1, 1);
      const _yAxis = new THREE.Vector3(0, 1, 0);

      const riverMeshes = [
        buildRiverRibbonMesh(YELLOW_RIVER_POINTS, 0.095, 160),
        buildRiverRibbonMesh(QINGSHUI_RIVER_POINTS, 0.036, 110),
        buildRiverRibbonMesh(KUSHUI_RIVER_POINTS, 0.026, 80),
        buildRiverRibbonMesh(HULU_RIVER_POINTS, 0.022, 60),
        buildRiverRibbonMesh(JING_RIVER_POINTS, 0.022, 50),
      ];
      riverMeshes.forEach((r) => scene.add(r.mesh));

      // 6. 发电厂与 750kV/330kV 变电站枢纽
      const steamTex = createSteamPuffTexture();
      const cloudTex = createCloudPuffTexture();
      const snowTex = createSnowflakeTexture();
      const steamPlumes: SteamPlumeRef[] = [];
      const stationGroups: THREE.Group[] = [];
      const stationMap = new Map<string, StudioSubstationNode>();
      activeStations.forEach((st) => {
        stationMap.set(st.id, st);
        const grp =
          st.kind === "powerplant"
            ? buildDetailedPowerPlant(st, steamTex, steamPlumes)
            : buildDetailedSubstation(st);
        scene.add(grp);
        stationGroups.push(grp);
      });

      const selectionHalo = new THREE.Mesh(
        new THREE.RingGeometry(0.36, 0.48, 36),
        new THREE.MeshBasicMaterial({
          color: 0x38bdf8,
          side: THREE.DoubleSide,
          transparent: true,
          opacity: 0.88,
        }),
      );
      selectionHalo.rotation.x = -Math.PI / 2;
      selectionHalo.visible = false;
      scene.add(selectionHalo);

      // 7. 架空走廊（合批 InstancedMesh 铁塔）与地缆走廊（合批检查井）
      interface CorridorRuntime {
        id: string;
        type: "overhead" | "cable";
        lengthKm: number;
        curve: THREE.CatmullRomCurve3;
        group: THREE.Group;
        uniforms: {
          uTime: { value: number };
          uFlowVisible: { value: number };
          uBaseColor: { value: THREE.Color };
          uPulseColor: { value: THREE.Color };
          uSpeed: { value: number };
          uIsCable: { value: number };
        };
      }

      const corridorRuntimes: CorridorRuntime[] = [];
      const overheadTowerMatrices: THREE.Matrix4[] = [];
      const cableVaultMatrices: THREE.Matrix4[] = [];

      const colorFaultRed = new THREE.Color(0xef4444);
      const colorFaultPulse = new THREE.Color(0xfff5d6);
      // 常态架空线采用明亮暖金黄光效（绝不泛橙红），与青色地缆、红色实时故障形成鲜明区分
      const colorOverhead = new THREE.Color(0xeab308);
      const colorOverheadPulse = new THREE.Color(0xfffef0);
      const colorCable = new THREE.Color(0x06b6d4);
      const colorCablePulse = new THREE.Color(0xcffafe);

      const conduitSleeveMat = new THREE.MeshStandardMaterial({
        color: 0x1e293b,
        roughness: 0.42,
        metalness: 0.65,
        transparent: true,
        opacity: 0.58,
      });
      const riserMat = new THREE.MeshStandardMaterial({
        color: 0x0891b2,
        roughness: 0.28,
        metalness: 0.72,
      });

      corridorCurvesRef.current.clear();

      activeCorridors.forEach((corridor) => {
        const a = stationMap.get(corridor.fromId);
        const b = stationMap.get(corridor.toId);
        if (!a || !b) return;

        const corridorGroup = new THREE.Group();
        scene.add(corridorGroup);

        const dx = b.x - a.x;
        const dz = b.z - a.z;
        const horizDist = Math.hypot(dx, dz);
        const dirX = dx / Math.max(0.001, horizDist);
        const dirZ = dz / Math.max(0.001, horizDist);
        const towerYaw = Math.atan2(dirX, dirZ);

        const uniforms = {
          uTime: { value: 0 },
          uFlowVisible: { value: 1.0 },
          uBaseColor: { value: (corridor.type === "overhead" ? colorOverhead : colorCable).clone() },
          uPulseColor: { value: (corridor.type === "overhead" ? colorOverheadPulse : colorCablePulse).clone() },
          uSpeed: { value: 0.38 + (corridor.lengthKm % 5) * 0.05 },
          uIsCable: { value: corridor.type === "cable" ? 1.0 : 0.0 },
        };

        const corridorMat = new THREE.ShaderMaterial({
          uniforms,
          vertexShader: `
            varying vec2 vUv;
            void main() {
              vUv = uv;
              gl_Position = projectionMatrix * modelViewMatrix * vec4(position, 1.0);
            }
          `,
          fragmentShader: `
            uniform float uTime;
            uniform float uFlowVisible;
            uniform vec3 uBaseColor;
            uniform vec3 uPulseColor;
            uniform float uSpeed;
            uniform float uIsCable;
            varying vec2 vUv;
            void main() {
              float wave = fract(vUv.x * 3.2 - uTime * uSpeed);
              float packet = smoothstep(0.56, 0.90, wave) * (1.0 - smoothstep(0.90, 1.0, wave));
              if (uIsCable > 0.5) {
                float seg = step(0.28, fract(vUv.x * 20.0 - uTime * uSpeed * 0.65));
                vec3 baseC = mix(uBaseColor * 0.66, uBaseColor * 1.12, seg);
                vec3 col = mix(baseC, uPulseColor, packet * 0.86 * uFlowVisible);
                gl_FragColor = vec4(col, 1.0);
              } else {
                // 架空线带柔和金黄流光辉光感
                vec3 glowBase = uBaseColor * (0.96 + 0.14 * sin(vUv.x * 12.0 - uTime * uSpeed * 2.0));
                vec3 col = mix(glowBase, uPulseColor, packet * 0.92 * uFlowVisible);
                gl_FragColor = vec4(col, 1.0);
              }
            }
          `,
        });

        let mainCurve: THREE.CatmullRomCurve3;

        if (corridor.type === "overhead") {
          // 架空线统一渲染为清爽单根悬链线（不画三相/双排多线），并按跨距精简铁塔密度
          const spans = Math.max(2, Math.min(4, Math.round(horizDist / 2.6)));
          const towerTopPts: THREE.Vector3[] = [];
          const towerScale = corridor.voltageKv === 750 ? 0.92 : 0.78;
          const armH = 0.44 * towerScale;

          for (let s = 0; s <= spans; s++) {
            const t = s / spans;
            const tx = THREE.MathUtils.lerp(a.x, b.x, t);
            const tz = THREE.MathUtils.lerp(a.z, b.z, t);
            const ground = getNingxiaElevation(tx, tz);
            towerTopPts.push(new THREE.Vector3(tx, ground + armH, tz));

            if (s > 0 && s < spans && horizDist >= 1.9) {
              _pos.set(tx, ground - 0.015, tz);
              _quat.setFromAxisAngle(_yAxis, towerYaw);
              _scale.set(towerScale, towerScale, towerScale);
              _mat4.compose(_pos, _quat, _scale);
              overheadTowerMatrices.push(_mat4.clone());
            }
          }

          const catenaryCenterPts: THREE.Vector3[] = [];
          const subSteps = 6;
          for (let s = 0; s < spans; s++) {
            const p0 = towerTopPts[s];
            const p1 = towerTopPts[s + 1];
            const spanSag = 0.12 * towerScale;
            for (let k = 0; k < subSteps; k++) {
              const u = k / subSteps;
              const px = THREE.MathUtils.lerp(p0.x, p1.x, u);
              const pz = THREE.MathUtils.lerp(p0.z, p1.z, u);
              const sag = 4 * u * (1 - u) * spanSag;
              const py = Math.max(
                getNingxiaElevation(px, pz) + 0.14,
                THREE.MathUtils.lerp(p0.y, p1.y, u) - sag,
              );
              catenaryCenterPts.push(new THREE.Vector3(px, py, pz));
            }
          }
          catenaryCenterPts.push(towerTopPts[spans].clone());
          mainCurve = new THREE.CatmullRomCurve3(catenaryCenterPts);

          const radius = corridor.voltageKv === 750 ? 0.03 : 0.024;
          const tubeGeo = new THREE.TubeGeometry(mainCurve, Math.max(24, spans * 12), radius, 7, false);
          corridorGroup.add(new THREE.Mesh(tubeGeo, corridorMat));
        } else {
          // 地缆同样渲染为清爽贴地单根青色线，配合少量极简电缆井标点
          const samples = 24;
          const groundPts: THREE.Vector3[] = [];
          for (let i = 0; i <= samples; i++) {
            const t = i / samples;
            const x = THREE.MathUtils.lerp(a.x, b.x, t);
            const z = THREE.MathUtils.lerp(a.z, b.z, t);
            const ground = getNingxiaElevation(x, z);
            const endRise = (t < 0.06 ? (0.06 - t) / 0.06 : t > 0.94 ? (t - 0.94) / 0.06 : 0) * 0.18;
            groundPts.push(new THREE.Vector3(x, ground + 0.048 + endRise, z));

            if (i > 3 && i < samples - 3 && i % 8 === 0) {
              _pos.set(x, ground - 0.005, z);
              _quat.setFromAxisAngle(_yAxis, towerYaw);
              _scale.set(0.85, 0.85, 0.85);
              _mat4.compose(_pos, _quat, _scale);
              cableVaultMatrices.push(_mat4.clone());
            }
          }

          mainCurve = new THREE.CatmullRomCurve3(groundPts);
          corridorGroup.add(new THREE.Mesh(new THREE.TubeGeometry(mainCurve, 56, 0.034, 7, false), corridorMat));

          for (const endPt of [groundPts[1], groundPts[groundPts.length - 2]]) {
            const riser = new THREE.Mesh(new THREE.CylinderGeometry(0.026, 0.036, 0.24, 8), riserMat);
            riser.position.set(endPt.x, getNingxiaElevation(endPt.x, endPt.z) + 0.12, endPt.z);
            corridorGroup.add(riser);
          }
        }

        corridorCurvesRef.current.set(corridor.id, mainCurve);
        corridorRuntimes.push({
          id: corridor.id,
          type: corridor.type,
          lengthKm: corridor.lengthKm,
          curve: mainCurve,
          group: corridorGroup,
          uniforms,
        });
      });

      let instancedPylons: THREE.InstancedMesh | null = null;
      if (overheadTowerMatrices.length > 0) {
        const pylonGeo = buildOverheadTowerGeometry();
        instancedPylons = new THREE.InstancedMesh(
          pylonGeo,
          new THREE.MeshStandardMaterial({ color: 0x7e94b5, roughness: 0.3, metalness: 0.84 }),
          overheadTowerMatrices.length,
        );
        overheadTowerMatrices.forEach((m, idx) => instancedPylons!.setMatrixAt(idx, m));
        instancedPylons.instanceMatrix.needsUpdate = true;
        instancedPylons.castShadow = !(isSoftwareGl || lowPerfMode);
        instancedPylons.computeBoundingSphere();
        scene.add(instancedPylons);
      }

      let instancedVaults: THREE.InstancedMesh | null = null;
      if (cableVaultMatrices.length > 0) {
        const vaultGeo = buildCableVaultGeometry();
        instancedVaults = new THREE.InstancedMesh(
          vaultGeo,
          new THREE.MeshStandardMaterial({
            color: 0x0e7490,
            roughness: 0.34,
            metalness: 0.72,
            emissive: new THREE.Color(0x06b6d4),
            emissiveIntensity: 0.25,
          }),
          cableVaultMatrices.length,
        );
        cableVaultMatrices.forEach((m, idx) => instancedVaults!.setMatrixAt(idx, m));
        instancedVaults.instanceMatrix.needsUpdate = true;
        instancedVaults.computeBoundingSphere();
        scene.add(instancedVaults);
      }

      // 8. 沉浸式真实天气 3D 粒子系统（体积云层、山谷雾、斜雨与闪电、雪花、风沙）
      const seededRand = (seed: number) => {
        const x = Math.sin(seed * 127.1 + 311.7) * 43758.5453;
        return x - Math.floor(x);
      };
      const weatherGroup = new THREE.Group();
      scene.add(weatherGroup);

      interface CloudSlot {
        sprite: THREE.Sprite;
        baseY: number;
        speedMult: number;
      }
      const cloudSlots: CloudSlot[] = [];
      const cloudMatShared = new THREE.SpriteMaterial({
        map: cloudTex,
        color: initProfile.cloudColor,
        transparent: true,
        opacity: initProfile.cloudOpacity,
        depthWrite: false,
      });
      for (let i = 0; i < 24; i++) {
        const sp = new THREE.Sprite(cloudMatShared);
        const cx = -18 + seededRand(i * 19.3 + 4) * 36;
        const cz = -16 + seededRand(i * 23.1 + 7) * 32;
        const cy = 6.2 + seededRand(i * 13.7 + 9) * 2.5;
        const sx = 4.6 + seededRand(i * 7.7) * 4.8;
        const sy = sx * (0.45 + seededRand(i * 3.9) * 0.22);
        sp.position.set(cx, cy, cz);
        sp.scale.set(sx, sy, 1);
        sp.renderOrder = 4;
        weatherGroup.add(sp);
        cloudSlots.push({
          sprite: sp,
          baseY: cy,
          speedMult: 0.65 + seededRand(i * 5.1) * 0.7,
        });
      }

      interface MistSlot {
        sprite: THREE.Sprite;
        phase: number;
        speed: number;
      }
      const mistSlots: MistSlot[] = [];
      const mistMat = new THREE.SpriteMaterial({
        map: cloudTex,
        color: 0xe6eff8,
        transparent: true,
        opacity: 0,
        depthWrite: false,
      });
      for (let i = 0; i < 16; i++) {
        const sp = new THREE.Sprite(mistMat);
        const mx = -9 + seededRand(i * 29.1 + 3) * 18;
        const mz = -11 + seededRand(i * 31.7 + 5) * 22;
        sp.position.set(mx, 0.9 + seededRand(i * 6.3) * 1.15, mz);
        const ms = 5.4 + seededRand(i * 9.7) * 4.5;
        sp.scale.set(ms, ms * 0.44, 1);
        sp.renderOrder = 3;
        weatherGroup.add(sp);
        mistSlots.push({ sprite: sp, phase: seededRand(i * 2.1) * Math.PI * 2, speed: 0.25 + seededRand(i * 8.3) * 0.35 });
      }

      const rainCount = reduced ? 280 : 620;
      const rainPos = new Float32Array(rainCount * 6);
      const rainSpeeds = new Float32Array(rainCount);
      for (let i = 0; i < rainCount; i++) {
        const rx = (Math.random() - 0.5) * 28;
        const ry = Math.random() * 12;
        const rz = (Math.random() - 0.5) * 32;
        const len = 0.55 + Math.random() * 0.45;
        rainPos[i * 6] = rx;
        rainPos[i * 6 + 1] = ry;
        rainPos[i * 6 + 2] = rz;
        rainPos[i * 6 + 3] = rx - 0.14;
        rainPos[i * 6 + 4] = ry - len;
        rainPos[i * 6 + 5] = rz + 0.08;
        rainSpeeds[i] = 11.5 + Math.random() * 6.5;
      }
      const rainGeo = new THREE.BufferGeometry();
      rainGeo.setAttribute("position", new THREE.BufferAttribute(rainPos, 3));
      const rainMat = new THREE.LineBasicMaterial({
        color: 0xc8e4ff,
        transparent: true,
        opacity: 0.52,
        depthWrite: false,
      });
      const rainMesh = new THREE.LineSegments(rainGeo, rainMat);
      rainMesh.visible = false;
      rainMesh.frustumCulled = false;
      weatherGroup.add(rainMesh);

      const lightningSegs = 12;
      const lightningArr = new Float32Array((lightningSegs + 1) * 3);
      const lightningGeo = new THREE.BufferGeometry();
      lightningGeo.setAttribute("position", new THREE.BufferAttribute(lightningArr, 3));
      const lightningMat = new THREE.LineBasicMaterial({
        color: 0xe6f7ff,
        transparent: true,
        opacity: 0,
        depthWrite: false,
      });
      const lightningBolt = new THREE.Line(lightningGeo, lightningMat);
      lightningBolt.visible = false;
      lightningBolt.frustumCulled = false;
      weatherGroup.add(lightningBolt);
      let nextLightningAt = 1.8;
      let lightningFlash = 0;

      const snowCount = reduced ? 360 : 780;
      const snowPos = new Float32Array(snowCount * 3);
      const snowMeta = new Float32Array(snowCount * 2);
      for (let i = 0; i < snowCount; i++) {
        snowPos[i * 3] = (Math.random() - 0.5) * 30;
        snowPos[i * 3 + 1] = Math.random() * 12;
        snowPos[i * 3 + 2] = (Math.random() - 0.5) * 34;
        snowMeta[i * 2] = 1.15 + Math.random() * 1.25;
        snowMeta[i * 2 + 1] = Math.random() * Math.PI * 2;
      }
      const snowGeo = new THREE.BufferGeometry();
      snowGeo.setAttribute("position", new THREE.BufferAttribute(snowPos, 3));
      const snowMat = new THREE.PointsMaterial({
        map: snowTex,
        color: 0xffffff,
        size: 0.24,
        transparent: true,
        opacity: 0.88,
        depthWrite: false,
        sizeAttenuation: true,
      });
      const snowPoints = new THREE.Points(snowGeo, snowMat);
      snowPoints.visible = false;
      snowPoints.frustumCulled = false;
      weatherGroup.add(snowPoints);

      const sandCount = reduced ? 320 : 620;
      const sandPos = new Float32Array(sandCount * 3);
      const sandSpeed = new Float32Array(sandCount);
      for (let i = 0; i < sandCount; i++) {
        sandPos[i * 3] = (Math.random() - 0.5) * 34;
        sandPos[i * 3 + 1] = 0.25 + Math.random() * 6.5;
        sandPos[i * 3 + 2] = (Math.random() - 0.5) * 34;
        sandSpeed[i] = 7.2 + Math.random() * 6.8;
      }
      const sandGeo = new THREE.BufferGeometry();
      sandGeo.setAttribute("position", new THREE.BufferAttribute(sandPos, 3));
      const sandMat = new THREE.PointsMaterial({
        map: snowTex,
        color: 0xe6b873,
        size: 0.32,
        transparent: true,
        opacity: 0.62,
        depthWrite: false,
      });
      const sandPoints = new THREE.Points(sandGeo, sandMat);
      sandPoints.visible = false;
      sandPoints.frustumCulled = false;
      weatherGroup.add(sandPoints);

      // 9. 真实故障落点信标与双端行波脉冲包
      const faultGroup = new THREE.Group();
      scene.add(faultGroup);

      const faultBeacon = new THREE.Mesh(
        new THREE.OctahedronGeometry(0.2, 1),
        new THREE.MeshStandardMaterial({
          color: 0xef4444,
          emissive: 0xdc2626,
          emissiveIntensity: 0.9,
          roughness: 0.18,
          metalness: 0.3,
        }),
      );
      faultGroup.add(faultBeacon);

      const shockRings: THREE.Mesh[] = [];
      for (let r = 0; r < 2; r++) {
        const ring = new THREE.Mesh(
          new THREE.RingGeometry(0.18, 0.28, 36),
          new THREE.MeshBasicMaterial({
            color: 0xef4444,
            transparent: true,
            opacity: 0.75,
            side: THREE.DoubleSide,
            depthWrite: false,
          }),
        );
        ring.rotation.x = -Math.PI / 2;
        faultGroup.add(ring);
        shockRings.push(ring);
      }

      const wavePacketGeo = new THREE.SphereGeometry(0.14, 12, 12);
      const wavePacketA = new THREE.Mesh(wavePacketGeo, new THREE.MeshBasicMaterial({ color: 0xff3b30 }));
      const wavePacketB = new THREE.Mesh(wavePacketGeo, new THREE.MeshBasicMaterial({ color: 0x38bdf8 }));
      faultGroup.add(wavePacketA, wavePacketB);

      // 10. 专用 Layer 1 碰撞球极速射线检测（55ms 限频，零网格深度遍历）
      const raycaster = new THREE.Raycaster();
      raycaster.layers.set(1);
      const pointerNdc = new THREE.Vector2();
      let lastRayTime = 0;
      let downPos = { x: 0, y: 0 };

      const onPointerDown = (ev: PointerEvent) => {
        downPos = { x: ev.clientX, y: ev.clientY };
      };

      const onPointerMove = (ev: PointerEvent) => {
        if (propsRef.current.overlayPaused) return;
        const now = performance.now();
        if (now - lastRayTime < 55) return;
        lastRayTime = now;
        const rect = canvas.getBoundingClientRect();
        if (rect.width <= 0 || rect.height <= 0) return;
        pointerNdc.x = ((ev.clientX - rect.left) / rect.width) * 2 - 1;
        pointerNdc.y = -((ev.clientY - rect.top) / rect.height) * 2 + 1;
        raycaster.setFromCamera(pointerNdc, camera);
        const hits = raycaster.intersectObjects(stationGroups, true);
        const hitId = hits.length > 0 ? (hits[0].object.userData.stationId as string) : null;
        canvas.style.cursor = hitId ? "pointer" : "grab";
        setHoveredStationId((prev) => (prev === hitId ? prev : hitId));
      };

      const onClick = (ev: MouseEvent) => {
        if (propsRef.current.overlayPaused) return;
        if (Math.hypot(ev.clientX - downPos.x, ev.clientY - downPos.y) > 6) return;
        const rect = canvas.getBoundingClientRect();
        if (rect.width <= 0 || rect.height <= 0) return;
        pointerNdc.x = ((ev.clientX - rect.left) / rect.width) * 2 - 1;
        pointerNdc.y = -((ev.clientY - rect.top) / rect.height) * 2 + 1;
        raycaster.setFromCamera(pointerNdc, camera);
        const hits = raycaster.intersectObjects(stationGroups, true);
        if (hits.length > 0) {
          const hitId = hits[0].object.userData.stationId as string;
          const st = stationMap.get(hitId) || null;
          propsRef.current.onSelectStation(st, {
            x: ev.clientX - rect.left + 14,
            y: ev.clientY - rect.top + 14,
          });
          if (st) {
            const elev = getNingxiaElevation(st.x, st.z);
            const isPlant = st.kind === "powerplant";
            cameraTargetRef.current.target.set(st.x, elev + (isPlant ? 0.35 : 0.25), st.z);
            cameraTargetRef.current.pos.set(
              st.x + (isPlant ? 3.2 : 4.2),
              elev + (isPlant ? 2.3 : 3.2),
              st.z + (isPlant ? 3.8 : 4.8),
            );
            cameraTargetRef.current.active = true;
          }
        }
      };

      canvas.addEventListener("pointerdown", onPointerDown);
      canvas.addEventListener("pointermove", onPointerMove);
      canvas.addEventListener("click", onClick);

      const resizeObserver = new ResizeObserver(() => {
        const w = container.clientWidth;
        const h = container.clientHeight;
        if (w <= 0 || h <= 0) return;
        camera.aspect = w / h;
        camera.updateProjectionMatrix();
        renderer.setSize(w, h, false);
      });
      resizeObserver.observe(container);

      if (!isSoftwareGl && !lowPerfMode) {
        renderer.compile(scene, camera);
      }

      setEnginePhase("ready");
      propsRef.current.onPhaseChange?.("ready", "地形已就绪");

      const _cSkyLeft = new THREE.Color();
      const _cSkyMid = new THREE.Color();
      const _cSkySun = new THREE.Color();
      const _cFog = new THREE.Color();
      const _cSun = new THREE.Color();
      const _cHemiSky = new THREE.Color();
      const _cHemiGnd = new THREE.Color();
      const _cRim = new THREE.Color();
      const _cCloud = new THREE.Color();

      const clock = new THREE.Clock();
      let frameId = 0;
      let disposed = false;
      const faultPoint3D = new THREE.Vector3(1.6, 1.2, -0.5);

      const projectToEl = (
        elId: string,
        wx: number,
        wy: number,
        wz: number,
        w: number,
        h: number,
        yShift: string,
      ) => {
        const el = labelDomMapRef.current.get(elId);
        if (!el) return;
        _projVec.set(wx, wy, wz).project(camera);
        if (_projVec.z >= 1 || _projVec.z < -1) {
          el.style.opacity = "0";
          return;
        }
        const sx = (_projVec.x * 0.5 + 0.5) * w;
        const sy = (-_projVec.y * 0.5 + 0.5) * h;
        // 若地图标签投影落入右侧模块栏区域（默认宽约 326px），自动隐藏或截断，确保文字绝不覆盖右侧卡片栏
        const rightHudWidth = w > 720 ? 336 : 0;
        if (rightHudWidth > 0 && sx > w - rightHudWidth - 18) {
          el.style.opacity = "0";
          return;
        }
        el.style.opacity = "1";
        el.style.transform = `translate3d(${sx.toFixed(1)}px, ${sy.toFixed(1)}px, 0) translate(-50%, ${yShift})`;
      };

      const tick = () => {
        if (disposed) return;
        if (document.hidden) {
          frameId = window.setTimeout(tick, 250);
          return;
        }

        const rawDt = clock.getDelta();
        const dt = Math.min(rawDt, 0.08);
        const elapsed = clock.getElapsedTime();
        frameTimingRef.current = { lastMs: rawDt * 1000, elapsed };

        const p = propsRef.current;
        const isDark = p.theme === "dark";
        const prof = getWeatherProfile(p.weather, isDark);
        const dampK = 1 - Math.exp(-3.4 * dt);

        _cSkyLeft.setHex(prof.skyLeft);
        _cSkyMid.setHex(prof.skyMid);
        _cSkySun.setHex(prof.skySun);
        _cFog.setHex(prof.fogColor);
        _cSun.setHex(prof.sunColor);
        _cHemiSky.setHex(prof.hemiSky);
        _cHemiGnd.setHex(prof.hemiGround);
        _cRim.setHex(prof.rimColor);
        _cCloud.setHex(prof.cloudColor);

        skyUniforms.uSkyLeft.value.lerp(_cSkyLeft, dampK);
        skyUniforms.uSkyMid.value.lerp(_cSkyMid, dampK);
        skyUniforms.uSkySun.value.lerp(_cSkySun, dampK);
        skyUniforms.uSunRays.value = THREE.MathUtils.lerp(skyUniforms.uSunRays.value, prof.sunRays, dampK);
        skyUniforms.uTime.value = elapsed;

        (scene.background as THREE.Color).lerp(_cSkyMid, dampK);
        sceneFog.color.lerp(_cFog, dampK);
        sceneFog.density = THREE.MathUtils.lerp(sceneFog.density, prof.fogDensity, dampK);

        hemiLight.color.lerp(_cHemiSky, dampK);
        hemiLight.groundColor.lerp(_cHemiGnd, dampK);
        hemiLight.intensity = THREE.MathUtils.lerp(hemiLight.intensity, prof.hemiIntensity, dampK);

        keyLight.color.lerp(_cSun, dampK);
        keyLight.intensity = THREE.MathUtils.lerp(keyLight.intensity, prof.sunIntensity, dampK) + lightningFlash * 2.1;

        rimLight.color.lerp(_cRim, dampK);
        rimLight.intensity = THREE.MathUtils.lerp(rimLight.intensity, prof.rimIntensity, dampK);
        renderer.toneMappingExposure = THREE.MathUtils.lerp(renderer.toneMappingExposure, prof.exposure, dampK);

        terrainUniforms.uRenderMode.value =
          p.renderMode === "daylight" ? 0 : p.renderMode === "blueprint" ? 1 : 2;
        terrainUniforms.uShowContours.value = p.showContours ? 1.0 : 0.0;
        terrainUniforms.uDarkTheme.value = THREE.MathUtils.lerp(terrainUniforms.uDarkTheme.value, isDark ? 1.0 : 0.0, dampK);
        terrainUniforms.uSnowCover.value = THREE.MathUtils.lerp(terrainUniforms.uSnowCover.value, prof.snowCover, dampK * 0.75);
        terrainUniforms.uWetness.value = THREE.MathUtils.lerp(terrainUniforms.uWetness.value, prof.wetness, dampK);
        terrainUniforms.uDustTint.value = THREE.MathUtils.lerp(terrainUniforms.uDustTint.value, prof.dustTint, dampK);
        terrainUniforms.uTime.value = elapsed;
        terrainMat.roughness = THREE.MathUtils.lerp(terrainMat.roughness, 0.86 - prof.wetness * 0.42, dampK);
        skirtUniforms.uDark.value = terrainUniforms.uDarkTheme.value;

        const stormTarget = p.weather === "rain_storm" ? 1.0 : 0.0;
        for (let i = 0; i < riverMeshes.length; i++) {
          const ru = riverMeshes[i].uniforms;
          ru.uTime.value = elapsed;
          ru.uDark.value = terrainUniforms.uDarkTheme.value;
          ru.uStorm.value = THREE.MathUtils.lerp(ru.uStorm.value, stormTarget, dampK);
        }

        cloudMatShared.color.lerp(_cCloud, dampK);
        cloudMatShared.opacity = THREE.MathUtils.lerp(cloudMatShared.opacity, prof.cloudOpacity, dampK);
        for (let i = 0; i < cloudSlots.length; i++) {
          const cs = cloudSlots[i];
          cs.sprite.position.x += dt * prof.cloudSpeed * cs.speedMult;
          if (cs.sprite.position.x > 20) cs.sprite.position.x = -20;
          cs.sprite.position.y = cs.baseY + Math.sin(elapsed * 0.35 + i) * 0.14;
        }

        const targetMistOpacity =
          p.weather === "fog" ? (isDark ? 0.36 : 0.54) : p.weather === "rain_storm" ? 0.14 : 0.0;
        mistMat.opacity = THREE.MathUtils.lerp(mistMat.opacity, targetMistOpacity, dampK);
        mistMat.color.lerp(_cSkyMid, dampK);
        if (mistMat.opacity > 0.01) {
          for (let i = 0; i < mistSlots.length; i++) {
            const ms = mistSlots[i];
            ms.sprite.visible = true;
            ms.sprite.position.x += dt * ms.speed;
            if (ms.sprite.position.x > 12) ms.sprite.position.x = -12;
            ms.sprite.position.z += Math.sin(elapsed * 0.25 + ms.phase) * dt * 0.08;
          }
        } else {
          for (let i = 0; i < mistSlots.length; i++) mistSlots[i].sprite.visible = false;
        }

        const isRain = p.weather === "rain_storm";
        rainMesh.visible = isRain;
        if (isRain) {
          const arr = (rainGeo.attributes.position as THREE.BufferAttribute).array as Float32Array;
          for (let i = 0; i < rainCount; i++) {
            const spd = rainSpeeds[i] * dt;
            let yTop = arr[i * 6 + 1] - spd;
            let xTop = arr[i * 6] - spd * 0.16;
            let zTop = arr[i * 6 + 2] + spd * 0.08;
            if (yTop < 0.0) {
              xTop = (Math.random() - 0.5) * 28;
              yTop = 10.5 + Math.random() * 2.5;
              zTop = (Math.random() - 0.5) * 32;
            }
            arr[i * 6] = xTop;
            arr[i * 6 + 1] = yTop;
            arr[i * 6 + 2] = zTop;
            arr[i * 6 + 3] = xTop - 0.14;
            arr[i * 6 + 4] = yTop - 0.62;
            arr[i * 6 + 5] = zTop + 0.07;
          }
          rainGeo.attributes.position.needsUpdate = true;

          if (elapsed >= nextLightningAt) {
            nextLightningAt = elapsed + 2.4 + Math.random() * 3.1;
            lightningFlash = 1.0;
            const bx = -4.0 + Math.random() * 9.5;
            const bz = -8.0 + Math.random() * 15.0;
            const groundY = getNingxiaElevation(bx, bz);
            const topY = 7.4;
            const lArr = (lightningGeo.attributes.position as THREE.BufferAttribute).array as Float32Array;
            let cx = bx;
            let cz = bz;
            for (let s = 0; s <= lightningSegs; s++) {
              const t = s / lightningSegs;
              const y = THREE.MathUtils.lerp(topY, groundY, t);
              if (s > 0 && s < lightningSegs) {
                cx += (Math.random() - 0.5) * 0.72;
                cz += (Math.random() - 0.5) * 0.72;
              }
              lArr[s * 3] = cx;
              lArr[s * 3 + 1] = y;
              lArr[s * 3 + 2] = cz;
            }
            lightningGeo.attributes.position.needsUpdate = true;
            lightningLight.position.set(bx, topY * 0.72, bz);
            lightningBolt.visible = true;
          }
        }

        if (lightningFlash > 0.005) {
          lightningFlash *= Math.exp(-9.5 * dt);
          lightningMat.opacity = Math.min(1, lightningFlash * 1.4);
          lightningLight.intensity = lightningFlash * 16.0;
          skyUniforms.uFlash.value = lightningFlash * 0.65;
        } else {
          lightningFlash = 0;
          lightningBolt.visible = false;
          lightningLight.intensity = 0;
          skyUniforms.uFlash.value = 0;
        }

        const isSnow = p.weather === "snow";
        snowPoints.visible = isSnow;
        if (isSnow) {
          const arr = (snowGeo.attributes.position as THREE.BufferAttribute).array as Float32Array;
          for (let i = 0; i < snowCount; i++) {
            const fall = snowMeta[i * 2] * dt;
            const ph = snowMeta[i * 2 + 1];
            arr[i * 3] += Math.sin(elapsed * 0.9 + ph) * dt * 0.45 + dt * 0.22;
            arr[i * 3 + 1] -= fall;
            arr[i * 3 + 2] += Math.cos(elapsed * 0.7 + ph) * dt * 0.25;
            if (arr[i * 3 + 1] < 0.0) {
              arr[i * 3] = (Math.random() - 0.5) * 30;
              arr[i * 3 + 1] = 10.5 + Math.random() * 2.5;
              arr[i * 3 + 2] = (Math.random() - 0.5) * 34;
            }
          }
          snowGeo.attributes.position.needsUpdate = true;
        }

        const isSand = p.weather === "sandstorm";
        sandPoints.visible = isSand;
        if (isSand) {
          const pArr = (sandGeo.attributes.position as THREE.BufferAttribute).array as Float32Array;
          for (let i = 0; i < sandCount; i++) {
            const spd = sandSpeed[i] * dt;
            pArr[i * 3] += spd;
            pArr[i * 3 + 1] += Math.sin(elapsed * 2.4 + i) * dt * 0.45;
            pArr[i * 3 + 2] += spd * 0.48;
            if (pArr[i * 3] > 17 || pArr[i * 3 + 2] > 18) {
              pArr[i * 3] = -17 + Math.random() * 6;
              pArr[i * 3 + 1] = 0.25 + Math.random() * 6.2;
              pArr[i * 3 + 2] = -17 + Math.random() * 26;
            }
          }
          sandGeo.attributes.position.needsUpdate = true;
        }

        const windTilt = isSand ? 0.55 : isRain ? 0.32 : 0.14;
        for (let i = 0; i < steamPlumes.length; i++) {
          const pl = steamPlumes[i];
          const cyc = (elapsed * 0.24 + pl.phase) % 1.0;
          pl.sprite.position.set(
            pl.basePos.x + Math.sin(elapsed * 0.6 + i) * 0.05 + cyc * windTilt,
            pl.basePos.y + cyc * 0.42 * pl.scale,
            pl.basePos.z + (isSand ? cyc * 0.22 : -cyc * 0.08),
          );
          const sc = (0.18 + cyc * 0.34) * pl.scale;
          pl.sprite.scale.set(sc, sc, 1);
          (pl.sprite.material as THREE.SpriteMaterial).opacity = Math.sin(cyc * Math.PI) * (isDark ? 0.34 : 0.52);
        }

        if (instancedPylons) instancedPylons.visible = p.lineFilter !== "cable";
        if (instancedVaults) instancedVaults.visible = p.lineFilter !== "overhead";

        for (let i = 0; i < corridorRuntimes.length; i++) {
          const cr = corridorRuntimes[i];
          const visible = p.lineFilter === "all" || p.lineFilter === cr.type;
          cr.group.visible = visible;
          if (!visible) continue;

          const isFaulted = p.faultedCorridorIds.has(cr.id);
          cr.uniforms.uTime.value = elapsed;
          cr.uniforms.uFlowVisible.value = p.showPowerFlow ? 1.0 : 0.0;
          if (isFaulted) {
            cr.uniforms.uBaseColor.value.copy(colorFaultRed);
            cr.uniforms.uPulseColor.value.copy(colorFaultPulse);
            cr.uniforms.uSpeed.value = 1.35;
          } else if (cr.type === "overhead") {
            cr.uniforms.uBaseColor.value.copy(colorOverhead);
            cr.uniforms.uPulseColor.value.copy(colorOverheadPulse);
            cr.uniforms.uSpeed.value = 0.38 + (cr.lengthKm % 5) * 0.05;
          } else {
            cr.uniforms.uBaseColor.value.copy(colorCable);
            cr.uniforms.uPulseColor.value.copy(colorCablePulse);
            cr.uniforms.uSpeed.value = 0.38 + (cr.lengthKm % 5) * 0.05;
          }
        }

        if (cameraTargetRef.current.active) {
          const factor = 1 - Math.exp(-4.8 * dt);
          camera.position.lerp(cameraTargetRef.current.pos, factor);
          controls.target.lerp(cameraTargetRef.current.target, factor);
          if (
            camera.position.distanceTo(cameraTargetRef.current.pos) < 0.05 &&
            controls.target.distanceTo(cameraTargetRef.current.target) < 0.04
          ) {
            cameraTargetRef.current.active = false;
          }
        }
        controls.update();

        for (let i = 0; i < stationGroups.length; i++) {
          const beacon = stationGroups[i].getObjectByName("stationBeacon");
          if (beacon) beacon.rotation.y = elapsed * 1.15 + i * 0.4;
        }

        const selNode = p.selectedStationId
          ? stationMap.get(p.selectedStationId) ?? activeStations.find((s) => s.rtu === p.selectedStationId)
          : undefined;
        if (selNode) {
          selectionHalo.visible = true;
          selectionHalo.position.set(selNode.x, getNingxiaElevation(selNode.x, selNode.z) + 0.06, selNode.z);
          const sc = 1 + Math.sin(elapsed * 3.0) * 0.08;
          selectionHalo.scale.set(sc, sc, 1);
        } else {
          selectionHalo.visible = false;
        }

        const activeFault = p.primaryFault;
        const activeCurve = activeFault ? corridorCurvesRef.current.get(activeFault.corridorId) : null;
        const activeCorridorObj = activeFault
          ? activeCorridors.find((c) => c.id === activeFault.corridorId)
          : null;
        const activeCorridorVisible =
          !activeCorridorObj || p.lineFilter === "all" || p.lineFilter === activeCorridorObj.type;

        faultGroup.visible = Boolean(p.showFaultWave && activeFault && activeCurve && activeCorridorVisible);
        if (faultGroup.visible && activeFault && activeCurve) {
          const faultT = THREE.MathUtils.clamp(activeFault.ratio, 0.04, 0.96);
          faultPoint3D.copy(activeCurve.getPointAt(faultT));
          faultBeacon.position.copy(faultPoint3D);
          faultBeacon.rotation.y = elapsed * 2.2;

          const groundY = getNingxiaElevation(faultPoint3D.x, faultPoint3D.z) + 0.08;
          const waveCycle = ((elapsed - faultWaveStartRef.current) * 0.45) % 1.0;

          shockRings.forEach((ring, idx) => {
            ring.position.set(faultPoint3D.x, groundY, faultPoint3D.z);
            const ph = (waveCycle + idx * 0.5) % 1.0;
            const sc = 1.0 + ph * 6.5;
            ring.scale.set(sc, sc, 1);
            (ring.material as THREE.MeshBasicMaterial).opacity = (1.0 - ph) * 0.68;
          });

          const tA = Math.max(0, faultT * (1.0 - waveCycle));
          wavePacketA.position.copy(activeCurve.getPointAt(tA));

          const tB = Math.min(1, faultT + (1.0 - faultT) * waveCycle);
          wavePacketB.position.copy(activeCurve.getPointAt(tB));
        }

        renderer.render(scene, camera);

        // 零重排 GPU 合成矩阵投影地市大字与悬停场站标签
        const w = container.clientWidth;
        const h = container.clientHeight;
        for (const city of STUDIO_NINGXIA_CITIES) {
          const elev = getNingxiaElevation(city.x, city.z);
          projectToEl(`city-${city.name}`, city.x, elev + 0.52, city.z, w, h, "-50%");
        }
        for (const st of activeStations) {
          const isSel = st.id === p.selectedStationId || st.rtu === p.selectedStationId;
          if (!isSel && st.id !== p.hoveredStationId) {
            const el = labelDomMapRef.current.get(`st-${st.id}`);
            if (el) el.style.opacity = "0";
            continue;
          }
          const elev = getNingxiaElevation(st.x, st.z);
          projectToEl(`st-${st.id}`, st.x, elev + (st.kind === "powerplant" ? 1.48 : 1.02), st.z, w, h, "-100%");
        }
        if (faultGroup.visible) {
          projectToEl("fault-primary", faultPoint3D.x, faultPoint3D.y + 0.58, faultPoint3D.z, w, h, "-100%");
        } else {
          const fel = labelDomMapRef.current.get("fault-primary");
          if (fel) fel.style.opacity = "0";
        }

        if (isSoftwareGl) {
          scheduleAfterDraw(renderer, tick, (id) => {
            frameId = id;
          });
        } else {
          frameId = requestAnimationFrame(tick);
        }
      };

      tick();

      return () => {
        disposed = true;
        cancelAnimationFrame(frameId);
        clearTimeout(frameId);
        resizeObserver.disconnect();
        controls.removeEventListener("start", onControlStart);
        controls.dispose();
        canvas.removeEventListener("pointerdown", onPointerDown);
        canvas.removeEventListener("pointermove", onPointerMove);
        canvas.removeEventListener("click", onClick);
        canvas.removeEventListener("webglcontextlost", handleContextLost);
        canvas.removeEventListener("webglcontextrestored", handleContextRestored);

        scene.traverse((obj) => {
          if (obj instanceof THREE.Mesh || obj instanceof THREE.Line || obj instanceof THREE.Points) {
            obj.geometry.dispose();
            if (Array.isArray(obj.material)) obj.material.forEach((m) => m.dispose());
            else obj.material.dispose();
          } else if (obj instanceof THREE.Sprite) {
            obj.material.dispose();
          }
        });
        envTexture.dispose();
        steamTex.dispose();
        cloudTex.dispose();
        snowTex.dispose();
        renderer.dispose();
      };
    }, [lowPerfMode, topologySignature]);

    return (
      <div ref={mountRef} className="relative w-full h-full overflow-hidden">
        <canvas
          ref={canvasRef}
          className="nx-canvas"
          data-nx-phase={enginePhase}
          aria-label="宁夏地形沙盘"
          style={{ height: "100%", maskImage: "none", WebkitMaskImage: "none" }}
        />

        {contextLost && (
          <div className="cepri-studio-scope absolute inset-0 flex items-center justify-center bg-[#E6EEF9]/95 dark:bg-[#060D1C]/95 z-20">
            <div className="text-center px-6 py-4 bg-white dark:bg-[#0C172A] border border-[#DCE5F2] dark:border-[#1D3050] rounded-lg">
              <p className="text-sm font-medium text-[#0F1D33] dark:text-[#E6EEFC]">
                WebGL 渲染上下文暂时中断，正在恢复三维沙盘…
              </p>
            </div>
          </div>
        )}

        {/* 零重排投影标签层：层级严格低于右侧 .nx-hud，确保地图文字绝不压盖模块栏 */}
        <div className="cepri-studio-scope pointer-events-none absolute inset-0 overflow-hidden select-none z-[1]">
          {STUDIO_NINGXIA_CITIES.map((city) => (
            <div
              key={city.name}
              ref={setLabelEl(`city-${city.name}`)}
              style={{
                opacity: 0,
                willChange: "transform",
                textShadow:
                  theme === "dark"
                    ? "0 2px 6px rgba(4,10,24,0.95), 0 0 2px rgba(4,10,24,0.95)"
                    : "0 2px 8px rgba(20,38,68,0.22), 1.5px 0 0 #fff, -1.5px 0 0 #fff, 0 1.5px 0 #fff, 0 -1.5px 0 #fff, 1.5px 1.5px 0 #fff, -1.5px -1.5px 0 #fff, 1.5px -1.5px 0 #fff, -1.5px 1.5px 0 #fff",
              }}
              className="absolute top-0 left-0 text-[21px] font-black tracking-[0.08em] text-[#283B54] dark:text-[#F1F6FF] whitespace-nowrap"
            >
              {city.name}
            </div>
          ))}

          {activeStations.map((st) => {
            const isSelected = selectedStationId === st.id || selectedStationId === st.rtu;
            const isHovered = hoveredStationId === st.id;
            const isPlant = st.kind === "powerplant";
            return (
              <button
                key={st.id}
                ref={setLabelEl(`st-${st.id}`)}
                type="button"
                onClick={() => onSelectStation(st)}
                style={{ opacity: 0, willChange: "transform" }}
                className={`pointer-events-auto absolute top-0 left-0 flex items-center gap-1.5 px-2.5 py-1 rounded-md bg-white/95 dark:bg-[#0B172B]/95 border text-[11px] font-semibold transition-colors cursor-pointer whitespace-nowrap shadow-sm ${
                  isSelected || isHovered
                    ? "border-[#165DFF] dark:border-[#38BDF8] text-[#165DFF] dark:text-[#38BDF8]"
                    : isPlant
                      ? "border-[#F59E0B]/75 text-[#92400E] dark:text-[#FCD34D]"
                      : "border-[#C9D8EE] dark:border-[#243B61] text-[#1D3252] dark:text-[#E2ECFA]"
                }`}
              >
                <span>{st.shortName}</span>
                <span className="text-[10px] font-mono-num text-[#677B99] dark:text-[#8CA5CA]">
                  {isPlant ? "火电厂" : `${st.voltageKv}kV`}
                </span>
              </button>
            );
          })}

          {primaryFault && (
            <button
              ref={setLabelEl("fault-primary")}
              type="button"
              onClick={() => onOpenFaultRecord?.(primaryFault.recordId)}
              style={{ opacity: 0, willChange: "transform" }}
              className="pointer-events-auto absolute top-0 left-0 flex items-center gap-2 px-2.5 py-1 rounded-md bg-white/95 dark:bg-[#1A0D14]/95 border border-[#EF4444]/75 dark:border-[#FB7185]/70 shadow-md hover:border-[#DC2626] transition-colors cursor-pointer whitespace-nowrap"
            >
              <span className="text-[11px] font-bold text-[#DC2626] dark:text-[#FB7185] font-mono-num">
                {primaryFault.lineName} · 距M端 {primaryFault.distanceAKm.toFixed(2)} km
              </span>
              <span className="text-[10px] text-[#566780] dark:text-[#CBD5E1] border-l border-[#E2E8F0] dark:border-[#3F1D2B] pl-1.5">
                {primaryFault.nearestTower}
              </span>
            </button>
          )}
        </div>
      </div>
    );
  },
);
