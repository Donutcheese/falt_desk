import React, { useEffect, useImperativeHandle, useRef } from "react";
import * as THREE from "three";
import { OrbitControls } from "three/examples/jsm/controls/OrbitControls.js";
import {
  deriveD1AndEnvelope75k,
  shiftSignalByUs,
  smoothSignalZeroPhase,
  usToSamplePoint,
  type HorizontalAxisMode,
  type StudioFaultRecord,
  type ThemeMode,
} from "./dsp75k";
import { computeBSplineScalogram } from "./bsplineWavelet";
import { createStudioRenderer, detectSoftwareWebGL, scheduleAfterDraw } from "./threeStudio";

export type FaultEvent3DMode = "composite" | "raw" | "wavelet" | "spectrogram";
export type CompareAlignmentMode = "absolute" | "aligned";

export interface FaultWaveformEventHandle {
  setViewMode: (mode: FaultEvent3DMode) => void;
  captureScreenshot: () => string | null;
}

interface FaultWaveformEventSceneProps {
  fault: StudioFaultRecord;
  /** 真实 M 端 260/220 顶点保峰序列（null 表示当前故障无真实录波样点，不绘制合成假波形） */
  realSeriesM: Float32Array | null;
  /** 真实 N 端 260/220 顶点保峰序列（单端或缺失时为 null） */
  realSeriesN?: Float32Array | null;
  compareFault?: StudioFaultRecord | null;
  compareSeriesM?: Float32Array | null;
  compareSeriesN?: Float32Array | null;
  compareAlignment?: CompareAlignmentMode;
  viewMode: FaultEvent3DMode;
  replayUs: number;
  isPlaying: boolean;
  theme?: ThemeMode;
  xAxisMode?: HorizontalAxisMode;
  smoothEnabled?: boolean;
  lowPerfMode?: boolean;
  onReplayTick: (nextUs: number) => void;
  onPlaybackComplete?: () => void;
}

const TIME_STEPS = 92;
const FREQ_BANDS = 32;
const SPAN_X = 16.4;
const SPAN_Z = 7.4;
const T_MAX_US = 350;
const TUBE_SAMPLES = 220;

function usToWorldX(us: number): number {
  return (THREE.MathUtils.clamp(us, 0, T_MAX_US) / T_MAX_US - 0.5) * SPAN_X;
}

function resampleToCount(src: Float32Array, count: number): Float32Array {
  if (src.length === count) return src;
  const out = new Float32Array(count);
  if (src.length === 0) return out;
  if (src.length === 1) {
    out.fill(src[0]);
    return out;
  }
  for (let i = 0; i < count; i++) {
    const pos = (i / (count - 1)) * (src.length - 1);
    const i0 = Math.floor(pos);
    const i1 = Math.min(src.length - 1, i0 + 1);
    const f = pos - i0;
    out[i] = src[i0] * (1 - f) + src[i1] * f;
  }
  return out;
}

function getEventPalette(theme: ThemeMode) {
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
      trackColors: [0x38bdf8, 0x2dd4bf, 0xfb7185, 0x818cf8] as const,
      compareAM: 0x38bdf8,
      compareBM: 0xf59e0b,
      compareDiff: 0xfb7185,
      compareAN: 0x2dd4bf,
      compareBN: 0xa78bfa,
      emissiveIntensity: 0.54,
      curtainOpacity: 0.34,
      curtainWhiteMix: 0.22,
      lockM: 0x38bdf8,
      lockN: 0x2dd4bf,
      faultAccent: 0xf43f5e,
      scanner: 0x38bdf8,
      isDarkFloat: 1.0,
    };
  }
  return {
    bgHex: 0xeef4fc,
    bgCss: "#EEF4FC",
    fogDensity: 0.0042,
    hemiSky: 0xffffff,
    hemiGround: 0xcbd9ee,
    hemiIntensity: 1.16,
    keyIntensity: 1.25,
    rimColor: 0x2563eb,
    rimIntensity: 0.55,
    frameColor: 0xcbd9ee,
    bezelColor: 0x2563eb,
    bezelEmissive: 0x1d4ed8,
    trackColors: [0x165dff, 0x0d9488, 0xdc2626, 0x4f46e5] as const,
    compareAM: 0x165dff,
    compareBM: 0xd97706,
    compareDiff: 0xe11d48,
    compareAN: 0x0d9488,
    compareBN: 0x7c3aed,
    emissiveIntensity: 0.36,
    curtainOpacity: 0.24,
    curtainWhiteMix: 0.12,
    lockM: 0x165dff,
    lockN: 0x0d9488,
    faultAccent: 0xe11d48,
    scanner: 0x0284c7,
    isDarkFloat: 0.0,
  };
}

function createOpticalDeckTexture(
  maxAniso: number,
  theme: ThemeMode,
  xAxisMode: HorizontalAxisMode,
  isComparing: boolean,
  sampleRateMhz: number,
): THREE.CanvasTexture {
  const w = 1536;
  const h = 768;
  const canvas = document.createElement("canvas");
  canvas.width = w;
  canvas.height = h;
  const ctx = canvas.getContext("2d")!;
  const isDark = theme === "dark";
  const totalSamples = Math.max(50, usToSamplePoint(T_MAX_US, sampleRateMhz));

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
  for (let us = 0; us <= T_MAX_US; us += 10) {
    const x = (us / T_MAX_US) * w;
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

  if (isComparing) {
    const drawLaneGuide = (zWorld: number, color: string, label: string) => {
      const yPx = ((zWorld + SPAN_Z * 0.5) / SPAN_Z) * h;
      ctx.strokeStyle = color;
      ctx.lineWidth = 2;
      ctx.setLineDash([10, 8]);
      ctx.beginPath();
      ctx.moveTo(0, yPx);
      ctx.lineTo(w, yPx);
      ctx.stroke();
      ctx.setLineDash([]);
      ctx.fillStyle = color;
      ctx.font = '600 17px "JetBrains Mono", "Cascadia Mono", sans-serif';
      ctx.textAlign = "left";
      ctx.fillText(label, 18, Math.max(24, yPx - 8));
    };
    drawLaneGuide(-1.15, isDark ? "rgba(56, 189, 248, 0.72)" : "rgba(22, 93, 255, 0.80)", "M-A / M-B 叠放主波道");
    drawLaneGuide(0.0, isDark ? "rgba(251, 113, 133, 0.78)" : "rgba(225, 29, 72, 0.78)", "DIFF (A - B) 差异残差道");
    drawLaneGuide(1.55, isDark ? "rgba(167, 139, 250, 0.65)" : "rgba(124, 58, 237, 0.75)", "N-A / N-B 对端对照道");
  }

  ctx.strokeStyle = isDark ? "rgba(96, 165, 250, 0.28)" : "rgba(37, 99, 235, 0.20)";
  ctx.lineWidth = 1.6;
  ctx.fillStyle = isDark ? "rgba(224, 242, 254, 0.92)" : "rgba(15, 23, 42, 0.88)";
  ctx.font = '600 20px "JetBrains Mono", "Cascadia Mono", monospace';
  ctx.textAlign = "center";

  if (xAxisMode === "time") {
    for (let us = 0; us <= T_MAX_US; us += 50) {
      const x = (us / T_MAX_US) * w;
      ctx.beginPath();
      ctx.moveTo(x, 0);
      ctx.lineTo(x, h);
      ctx.stroke();
      ctx.fillText(`${us} μs`, Math.max(54, Math.min(w - 54, x)), h - 18);
    }
  } else {
    const stepPt = Math.max(10, Math.round(totalSamples / 7 / 10) * 10);
    for (let pt = 0; pt <= totalSamples; pt += stepPt) {
      const x = (pt / totalSamples) * w;
      ctx.beginPath();
      ctx.moveTo(x, 0);
      ctx.lineTo(x, h);
      ctx.stroke();
      ctx.fillText(`${pt} 点`, Math.max(54, Math.min(w - 54, x)), h - 18);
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

function buildCurtain(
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
        float grad = pow(vUv.y, 1.6);
        float scanEdge = exp(-pow((vWorldX - uScanX) * 5.0, 2.0)) * 0.5;
        vec3 col = mix(uColor, vec3(1.0), vUv.y * uWhiteMix + scanEdge * 0.4);
        gl_FragColor = vec4(col, (grad * uOpacity + scanEdge * 0.22) * reveal);
      }
    `,
  });

  return new THREE.Mesh(geo, mat);
}

function buildLockBeacon(colorHex: number): {
  group: THREE.Group;
  ring: THREE.Mesh;
  setColor: (hex: number) => void;
} {
  const group = new THREE.Group();
  const stemMat = new THREE.MeshBasicMaterial({ color: colorHex, transparent: true, opacity: 0.88 });
  const stem = new THREE.Mesh(new THREE.CylinderGeometry(0.022, 0.022, 4.1, 8), stemMat);
  stem.position.y = 2.05;
  group.add(stem);

  const diamondMat = new THREE.MeshStandardMaterial({
    color: colorHex,
    emissive: colorHex,
    emissiveIntensity: 0.58,
    roughness: 0.2,
    metalness: 0.45,
  });
  const diamond = new THREE.Mesh(new THREE.OctahedronGeometry(0.17, 0), diamondMat);
  diamond.position.y = 3.95;
  group.add(diamond);

  const ringMat = new THREE.MeshBasicMaterial({
    color: colorHex,
    transparent: true,
    opacity: 0.82,
    side: THREE.DoubleSide,
    depthWrite: false,
  });
  const ring = new THREE.Mesh(new THREE.RingGeometry(0.24, 0.34, 28), ringMat);
  ring.rotation.x = -Math.PI / 2;
  ring.position.y = 0.05;
  group.add(ring);

  const setColor = (hex: number) => {
    stemMat.color.setHex(hex);
    diamondMat.color.setHex(hex);
    diamondMat.emissive.setHex(hex);
    ringMat.color.setHex(hex);
  };

  return { group, ring, setColor };
}

/**
 * 真实录波驱动的故障记录页 3D 光学演进舞台。
 * 严格使用后端真实样点序列渲染；无真实样点时不伪造任何波形。
 */
export const FaultWaveformEventScene = React.forwardRef<
  FaultWaveformEventHandle,
  FaultWaveformEventSceneProps
>(function FaultWaveformEventScene(
  {
    fault,
    realSeriesM,
    realSeriesN = null,
    compareFault = null,
    compareSeriesM = null,
    compareSeriesN = null,
    compareAlignment = "absolute",
    viewMode,
    replayUs,
    isPlaying,
    theme = "light",
    xAxisMode = "time",
    smoothEnabled = false,
    lowPerfMode = false,
    onReplayTick,
    onPlaybackComplete,
  },
  ref,
) {
  const mountRef = useRef<HTMLDivElement>(null);

  const stateRef = useRef({
    fault,
    realSeriesM,
    realSeriesN,
    compareFault,
    compareSeriesM,
    compareSeriesN,
    compareAlignment,
    viewMode,
    replayUs,
    isPlaying,
    theme,
    xAxisMode,
    smoothEnabled,
    onReplayTick,
    onPlaybackComplete,
  });
  stateRef.current = {
    fault,
    realSeriesM,
    realSeriesN,
    compareFault,
    compareSeriesM,
    compareSeriesN,
    compareAlignment,
    viewMode,
    replayUs,
    isPlaying,
    theme,
    xAxisMode,
    smoothEnabled,
    onReplayTick,
    onPlaybackComplete,
  };

  const cameraTargetRef = useRef({
    active: false,
    pos: new THREE.Vector3(0, 2.45, 22.8),
    target: new THREE.Vector3(0, 1.85, 0),
  });

  const rendererRef = useRef<THREE.WebGLRenderer | null>(null);
  const sceneRef = useRef<THREE.Scene | null>(null);
  const cameraRef = useRef<THREE.PerspectiveCamera | null>(null);
  const wakeRenderRef = useRef<() => void>(() => {});

  const applyCameraForMode = (mode: FaultEvent3DMode) => {
    if (mode === "composite") {
      cameraTargetRef.current.pos.set(0, 2.45, 22.8);
      cameraTargetRef.current.target.set(0, 1.85, 0);
    } else if (mode === "raw") {
      cameraTargetRef.current.pos.set(0, 2.55, 21.0);
      cameraTargetRef.current.target.set(0, 2.05, 0);
    } else if (mode === "wavelet") {
      cameraTargetRef.current.pos.set(11.6, 7.6, 14.0);
      cameraTargetRef.current.target.set(0, 1.55, 0);
    } else {
      cameraTargetRef.current.pos.set(0.01, 22.6, 1.2);
      cameraTargetRef.current.target.set(0, 0.35, 0);
    }
    cameraTargetRef.current.active = true;
    wakeRenderRef.current();
  };

  useImperativeHandle(ref, () => ({
    setViewMode(mode) {
      applyCameraForMode(mode);
    },
    captureScreenshot() {
      if (!rendererRef.current || !sceneRef.current || !cameraRef.current) return null;
      rendererRef.current.render(sceneRef.current, cameraRef.current);
      return rendererRef.current.domElement.toDataURL("image/png");
    },
  }));

  useEffect(() => {
    applyCameraForMode(viewMode);
  }, [viewMode]);

  useEffect(() => {
    wakeRenderRef.current();
  }, [
    fault.id,
    realSeriesM,
    realSeriesN,
    compareFault?.id,
    compareSeriesM,
    compareSeriesN,
    compareAlignment,
    replayUs,
    isPlaying,
    theme,
    xAxisMode,
    smoothEnabled,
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

    const initPal = getEventPalette(stateRef.current.theme);
    const scene = new THREE.Scene();
    sceneRef.current = scene;
    scene.background = new THREE.Color(initPal.bgHex);
    scene.fog = new THREE.FogExp2(initPal.bgHex, initPal.fogDensity);
    scene.environment = envTexture;

    const camera = new THREE.PerspectiveCamera(
      22,
      (container.clientWidth || 960) / (container.clientHeight || 380),
      0.1,
      160,
    );
    cameraRef.current = camera;
    camera.position.set(0, 2.45, 22.8);

    const controls = new OrbitControls(camera, canvas);
    controls.target.set(0, 1.85, 0);
    controls.enableDamping = !(isSoftwareGl || lowPerfMode);
    controls.dampingFactor = 0.085;
    controls.maxPolarAngle = Math.PI * 0.49;
    controls.minDistance = 9.0;
    controls.maxDistance = 38;
    controls.update();

    const hemiLight = new THREE.HemisphereLight(initPal.hemiSky, initPal.hemiGround, initPal.hemiIntensity);
    scene.add(hemiLight);
    const keyLight = new THREE.DirectionalLight(0xffffff, initPal.keyIntensity);
    keyLight.position.set(10, 18, 16);
    scene.add(keyLight);
    const rimLight = new THREE.DirectionalLight(initPal.rimColor, initPal.rimIntensity);
    rimLight.position.set(-14, 10, -12);
    scene.add(rimLight);

    const outerFrameMat = new THREE.MeshStandardMaterial({
      color: initPal.frameColor,
      roughness: 0.34,
      metalness: 0.5,
    });
    const outerFrame = new THREE.Mesh(
      new THREE.BoxGeometry(SPAN_X + 0.72, 0.34, SPAN_Z + 0.72),
      outerFrameMat,
    );
    outerFrame.position.y = -0.18;
    scene.add(outerFrame);

    const bezelMat = new THREE.MeshStandardMaterial({
      color: initPal.bezelColor,
      emissive: initPal.bezelEmissive,
      emissiveIntensity: 0.3,
      roughness: 0.25,
      metalness: 0.7,
    });
    const bezelRim = new THREE.Mesh(new THREE.BoxGeometry(SPAN_X + 0.24, 0.05, SPAN_Z + 0.24), bezelMat);
    bezelRim.position.y = -0.015;
    scene.add(bezelRim);

    let deckTex = createOpticalDeckTexture(
      renderer.capabilities.getMaxAnisotropy(),
      stateRef.current.theme,
      stateRef.current.xAxisMode,
      Boolean(stateRef.current.compareFault),
      stateRef.current.fault.sampleRateMhz,
    );
    const deckMat = new THREE.MeshBasicMaterial({ map: deckTex });
    const deckPlane = new THREE.Mesh(new THREE.PlaneGeometry(SPAN_X, SPAN_Z), deckMat);
    deckPlane.rotation.x = -Math.PI / 2;
    deckPlane.position.y = 0.016;
    scene.add(deckPlane);

    const surfaceGeo = new THREE.PlaneGeometry(SPAN_X, SPAN_Z, TIME_STEPS - 1, FREQ_BANDS - 1);
    surfaceGeo.rotateX(-Math.PI / 2);

    const uScanX = { value: -SPAN_X * 0.5 };
    const uIsDark = { value: initPal.isDarkFloat };

    const surfaceMat = new THREE.MeshStandardMaterial({
      color: 0xffffff,
      roughness: 0.28,
      metalness: 0.2,
      transparent: true,
      opacity: 0.88,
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
           col = mix(col, vec3(0.96, 0.99, 1.0), isoLine * 0.26 * vRevealed);

           float scanGlow = exp(-pow((vLocalPos.x - uScanX) * 3.8, 2.0));
           col = mix(col, vec3(0.20, 0.80, 1.0), scanGlow * 0.65);

           diffuseColor.rgb *= mix(c0, col, vRevealed);
           diffuseColor.a *= mix(0.18 + 0.76 * smoothstep(0.02, 0.28, e), 0.35 + 0.60 * smoothstep(0.02, 0.28, e), uIsDark);`,
        );
    };

    const surfaceMesh = new THREE.Mesh(surfaceGeo, surfaceMat);
    surfaceMesh.position.y = 0.03;
    scene.add(surfaceMesh);

    const ribbonsGroup = new THREE.Group();
    scene.add(ribbonsGroup);

    const scannerGroup = new THREE.Group();
    const scannerPlaneMat = new THREE.MeshBasicMaterial({
      color: initPal.scanner,
      transparent: true,
      opacity: 0.15,
      side: THREE.DoubleSide,
      depthWrite: false,
    });
    const scannerPlane = new THREE.Mesh(new THREE.PlaneGeometry(SPAN_Z + 0.18, 4.3), scannerPlaneMat);
    scannerPlane.rotation.y = Math.PI / 2;
    scannerPlane.position.y = 2.15;
    scannerGroup.add(scannerPlane);

    const scannerLaserMat = new THREE.MeshBasicMaterial({ color: initPal.scanner });
    const scannerLaser = new THREE.Mesh(new THREE.BoxGeometry(0.055, 0.04, SPAN_Z + 0.22), scannerLaserMat);
    scannerLaser.position.y = 0.04;
    scannerGroup.add(scannerLaser);
    scene.add(scannerGroup);

    const lockM = buildLockBeacon(initPal.lockM);
    const lockN = buildLockBeacon(initPal.lockN);
    lockM.group.visible = false;
    lockN.group.visible = false;
    scene.add(lockM.group, lockN.group);

    const faultLockGroup = new THREE.Group();
    faultLockGroup.visible = false;
    scene.add(faultLockGroup);

    const bridgeMat = new THREE.MeshBasicMaterial({ color: initPal.faultAccent });
    const bridgeMesh = new THREE.Mesh(new THREE.BoxGeometry(1, 0.055, 0.075), bridgeMat);
    bridgeMesh.position.y = 4.05;
    faultLockGroup.add(bridgeMesh);

    const lockDiamondMat = new THREE.MeshStandardMaterial({
      color: initPal.faultAccent,
      emissive: initPal.faultAccent,
      emissiveIntensity: 0.72,
      roughness: 0.18,
      metalness: 0.4,
    });
    const lockDiamond = new THREE.Mesh(new THREE.OctahedronGeometry(0.2, 0), lockDiamondMat);
    lockDiamond.position.y = 4.05;
    faultLockGroup.add(lockDiamond);

    let builtKey = "";
    let builtDeckKey = "";
    let appliedTheme: ThemeMode | null = null;
    const animatedTubes: Array<{ mesh: THREE.Mesh; totalIndices: number }> = [];

    const applyThemeRig = (themeMode: ThemeMode) => {
      appliedTheme = themeMode;
      const pal = getEventPalette(themeMode);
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
      scannerPlaneMat.color.setHex(pal.scanner);
      scannerLaserMat.color.setHex(pal.scanner);
      lockM.setColor(pal.lockM);
      lockN.setColor(pal.lockN);
      bridgeMat.color.setHex(pal.faultAccent);
      lockDiamondMat.color.setHex(pal.faultAccent);
      lockDiamondMat.emissive.setHex(pal.faultAccent);
    };

    const rebuildEventGeometry = (st: typeof stateRef.current) => {
      const f = st.fault;
      const cmp = st.compareFault;
      const alignment = st.compareAlignment;
      const themeMode = st.theme;
      const smoothOn = st.smoothEnabled;
      const hasRealA = Boolean(st.realSeriesM && st.realSeriesM.length >= 8);
      const hasRealCmp = Boolean(cmp && st.compareSeriesM && st.compareSeriesM.length >= 8);

      builtKey = [
        f.id,
        hasRealA ? `m:${st.realSeriesM!.length}` : "empty",
        st.realSeriesN ? `n:${st.realSeriesN.length}` : "noN",
        cmp ? cmp.id : "single",
        hasRealCmp ? `cm:${st.compareSeriesM!.length}` : "noCm",
        alignment,
        themeMode,
        smoothOn,
      ].join("::");

      const pal = getEventPalette(themeMode);

      while (ribbonsGroup.children.length > 0) {
        const ch = ribbonsGroup.children[0];
        ribbonsGroup.remove(ch);
        if (ch instanceof THREE.Mesh) {
          ch.geometry.dispose();
          if (Array.isArray(ch.material)) ch.material.forEach((m) => m.dispose());
          else ch.material.dispose();
        }
      }
      animatedTubes.length = 0;

      const pos = surfaceGeo.attributes.position;
      if (!hasRealA) {
        for (let i = 0; i < pos.count; i++) pos.setY(i, 0);
        pos.needsUpdate = true;
        surfaceGeo.computeVertexNormals();
        surfaceMesh.visible = false;
        lockM.group.visible = false;
        lockN.group.visible = false;
        faultLockGroup.visible = false;
        return;
      }

      const rawAM = resampleToCount(st.realSeriesM!, TUBE_SAMPLES);
      const gridA = computeBSplineScalogram(rawAM, 0, rawAM.length - 1, TIME_STEPS, FREQ_BANDS);

      let finalGrid = gridA;
      let effectiveBUs = f.arrivalBUs;

      if (cmp && hasRealCmp) {
        const shiftBUs = alignment === "aligned" ? f.arrivalAUs - cmp.arrivalAUs : 0;
        effectiveBUs = THREE.MathUtils.clamp(cmp.arrivalAUs + shiftBUs, 2, T_MAX_US - 2);
        const rawBMBase = resampleToCount(st.compareSeriesM!, TUBE_SAMPLES);
        const rawBMShifted = shiftSignalByUs(rawBMBase, shiftBUs, T_MAX_US);
        const gridB = computeBSplineScalogram(rawBMShifted, 0, rawBMShifted.length - 1, TIME_STEPS, FREQ_BANDS);
        const diffGrid = new Float32Array(gridA.length);
        for (let i = 0; i < gridA.length; i++) {
          const d = Math.abs(gridA[i] - gridB[i]);
          diffGrid[i] = Math.min(1.42, d * 1.48 + 0.16 * Math.max(gridA[i], gridB[i]));
        }
        finalGrid = diffGrid;
      }

      for (let fb = 0; fb < FREQ_BANDS; fb++) {
        for (let i = 0; i < TIME_STEPS; i++) {
          const idx = fb * TIME_STEPS + i;
          pos.setY(idx, finalGrid[idx] * 2.05);
        }
      }
      pos.needsUpdate = true;
      surfaceGeo.computeVertexNormals();

      const tracksToBuild: Array<{
        sig: Float32Array;
        zPos: number;
        yBase: number;
        amp: number;
        color: number;
        radius: number;
        curtainOpacity: number;
      }> = [];

      if (cmp && hasRealCmp) {
        const shiftBUs = alignment === "aligned" ? f.arrivalAUs - cmp.arrivalAUs : 0;
        const rawBMBase = resampleToCount(st.compareSeriesM!, TUBE_SAMPLES);
        const rawBMShifted = shiftSignalByUs(rawBMBase, shiftBUs, T_MAX_US);

        const sigAM = smoothOn ? smoothSignalZeroPhase(rawAM, 4, 2) : rawAM;
        const sigBM = smoothOn ? smoothSignalZeroPhase(rawBMShifted, 4, 2) : rawBMShifted;
        const diffM = new Float32Array(TUBE_SAMPLES);
        for (let i = 0; i < TUBE_SAMPLES; i++) diffM[i] = sigAM[i] - sigBM[i];

        tracksToBuild.push(
          {
            sig: sigAM,
            zPos: -1.35,
            yBase: 2.65,
            amp: 0.96,
            color: pal.compareAM,
            radius: themeMode === "dark" ? 0.052 : 0.058,
            curtainOpacity: pal.curtainOpacity * 0.85,
          },
          {
            sig: sigBM,
            zPos: -0.95,
            yBase: 2.65,
            amp: 0.96,
            color: pal.compareBM,
            radius: themeMode === "dark" ? 0.052 : 0.058,
            curtainOpacity: pal.curtainOpacity * 0.85,
          },
          {
            sig: diffM,
            zPos: 0.0,
            yBase: 1.78,
            amp: 0.78,
            color: pal.compareDiff,
            radius: themeMode === "dark" ? 0.044 : 0.05,
            curtainOpacity: pal.curtainOpacity * 1.05,
          },
        );

        if (st.realSeriesN && st.realSeriesN.length >= 8) {
          const sigAN = resampleToCount(
            smoothOn ? smoothSignalZeroPhase(st.realSeriesN, 4, 2) : st.realSeriesN,
            TUBE_SAMPLES,
          );
          tracksToBuild.push({
            sig: sigAN,
            zPos: 1.35,
            yBase: 2.38,
            amp: 0.82,
            color: pal.compareAN,
            radius: themeMode === "dark" ? 0.036 : 0.042,
            curtainOpacity: pal.curtainOpacity * 0.65,
          });
        }
        if (st.compareSeriesN && st.compareSeriesN.length >= 8) {
          const rawBNBase = resampleToCount(st.compareSeriesN, TUBE_SAMPLES);
          const rawBNShifted = shiftSignalByUs(rawBNBase, shiftBUs, T_MAX_US);
          tracksToBuild.push({
            sig: smoothOn ? smoothSignalZeroPhase(rawBNShifted, 4, 2) : rawBNShifted,
            zPos: 1.75,
            yBase: 2.38,
            amp: 0.82,
            color: pal.compareBN,
            radius: themeMode === "dark" ? 0.036 : 0.042,
            curtainOpacity: pal.curtainOpacity * 0.65,
          });
        }

        lockM.setColor(pal.compareAM);
        lockN.setColor(pal.compareBM);
        const xA = usToWorldX(f.arrivalAUs);
        const xB = usToWorldX(effectiveBUs);
        lockM.group.position.set(xA, 0, -1.35);
        lockN.group.position.set(xB, 0, -0.95);
        const midX = (xA + xB) * 0.5;
        const distX = Math.max(0.25, Math.abs(xA - xB));
        bridgeMesh.position.set(midX, 4.05, -1.15);
        bridgeMesh.scale.x = distX;
        lockDiamond.position.set(midX, 4.05, -1.15);
      } else {
        const derivM = deriveD1AndEnvelope75k(rawAM);
        tracksToBuild.push({
          sig: smoothOn ? smoothSignalZeroPhase(rawAM, 4, 2) : rawAM,
          zPos: -1.85,
          yBase: 2.55,
          amp: 0.96,
          color: pal.trackColors[0],
          radius: themeMode === "dark" ? 0.048 : 0.055,
          curtainOpacity: pal.curtainOpacity,
        });

        if (st.realSeriesN && st.realSeriesN.length >= 8) {
          const rawAN = resampleToCount(st.realSeriesN, TUBE_SAMPLES);
          tracksToBuild.push({
            sig: smoothOn ? smoothSignalZeroPhase(rawAN, 4, 2) : rawAN,
            zPos: 1.85,
            yBase: 2.55,
            amp: 0.96,
            color: pal.trackColors[1],
            radius: themeMode === "dark" ? 0.048 : 0.055,
            curtainOpacity: pal.curtainOpacity,
          });
        }

        tracksToBuild.push(
          {
            sig: smoothOn ? smoothSignalZeroPhase(derivM.d1, 3, 1) : derivM.d1,
            zPos: -0.65,
            yBase: 2.05,
            amp: 0.84,
            color: pal.trackColors[2],
            radius: themeMode === "dark" ? 0.034 : 0.04,
            curtainOpacity: pal.curtainOpacity,
          },
          {
            sig: smoothOn ? smoothSignalZeroPhase(derivM.env, 3, 1) : derivM.env,
            zPos: 0.65,
            yBase: 2.05,
            amp: 0.8,
            color: pal.trackColors[3],
            radius: themeMode === "dark" ? 0.034 : 0.04,
            curtainOpacity: pal.curtainOpacity,
          },
        );

        lockM.setColor(pal.lockM);
        lockN.setColor(pal.lockN);
        const xM = usToWorldX(f.arrivalAUs);
        const xN = usToWorldX(f.arrivalBUs);
        lockM.group.position.set(xM, 0, -1.85);
        lockN.group.position.set(xN, 0, st.realSeriesN ? 1.85 : 0.65);

        const midX = (xM + xN) * 0.5;
        const distX = Math.max(0.35, Math.abs(xM - xN));
        bridgeMesh.position.set(midX, 4.05, 0);
        bridgeMesh.scale.x = distX;
        lockDiamond.position.set(midX, 4.05, 0);
      }

      tracksToBuild.forEach((tr) => {
        const pts: THREE.Vector3[] = [];
        for (let i = 0; i < TUBE_SAMPLES; i++) {
          const x = (i / (TUBE_SAMPLES - 1) - 0.5) * SPAN_X;
          const y = tr.yBase + tr.sig[i] * tr.amp;
          pts.push(new THREE.Vector3(x, y, tr.zPos));
        }
        ribbonsGroup.add(buildCurtain(pts, tr.yBase, tr.color, uScanX, tr.curtainOpacity, pal.curtainWhiteMix));

        const curve = new THREE.CatmullRomCurve3(pts, false, "centripetal", 0.5);
        const geo = new THREE.TubeGeometry(curve, TUBE_SAMPLES, tr.radius * 0.58, 10, false);
        const mat = new THREE.MeshBasicMaterial({
          color: tr.color,
        });
        const mesh = new THREE.Mesh(geo, mat);
        const totalIndices = geo.index ? geo.index.count : 0;
        ribbonsGroup.add(mesh);
        animatedTubes.push({ mesh, totalIndices });
      });
    };

    applyThemeRig(stateRef.current.theme);
    builtDeckKey = `${stateRef.current.theme}::${stateRef.current.xAxisMode}::${Boolean(stateRef.current.compareFault)}::${stateRef.current.fault.sampleRateMhz}`;
    rebuildEventGeometry(stateRef.current);

    let frameId = 0;
    let disposed = false;
    let scheduled = false;
    let lastEventIdentity = `${stateRef.current.fault.id}::${stateRef.current.compareFault?.id || "single"}`;
    let localUs = stateRef.current.replayUs;
    let lastTickEmit = 0;
    let lastFrameMs = performance.now();
    let lockPulseM = 0;
    let lockPulseN = 0;

    const scheduleNext = () => {
      if (disposed || scheduled) return;
      scheduled = true;
      frameId = requestAnimationFrame(tick);
    };

    wakeRenderRef.current = scheduleNext;

    const onControlStart = () => {
      cameraTargetRef.current.active = false;
      scheduleNext();
    };
    const onControlChange = () => {
      scheduleNext();
    };
    controls.addEventListener("start", onControlStart);
    controls.addEventListener("change", onControlChange);

    const resizeObserver = new ResizeObserver(() => {
      const w = container.clientWidth;
      const h = container.clientHeight;
      if (w <= 0 || h <= 0) return;
      camera.aspect = w / h;
      camera.updateProjectionMatrix();
      renderer.setSize(w, h);
      scheduleNext();
    });
    resizeObserver.observe(container);

    const tick = () => {
      scheduled = false;
      if (disposed || document.hidden) return;

      const now = performance.now();
      const dt = Math.min((now - lastFrameMs) * 0.001, 0.065);
      lastFrameMs = now;

      const st = stateRef.current;
      const hasRealA = Boolean(st.realSeriesM && st.realSeriesM.length >= 8);
      const hasRealCmp = Boolean(st.compareFault && st.compareSeriesM && st.compareSeriesM.length >= 8);

      if (appliedTheme !== st.theme) {
        applyThemeRig(st.theme);
      }

      const desiredDeck = `${st.theme}::${st.xAxisMode}::${Boolean(st.compareFault)}::${st.fault.sampleRateMhz}`;
      if (desiredDeck !== builtDeckKey) {
        builtDeckKey = desiredDeck;
        deckTex.dispose();
        deckTex = createOpticalDeckTexture(
          renderer.capabilities.getMaxAnisotropy(),
          st.theme,
          st.xAxisMode,
          Boolean(st.compareFault),
          st.fault.sampleRateMhz,
        );
        deckMat.map = deckTex;
        deckMat.needsUpdate = true;
      }

      const desiredKey = [
        st.fault.id,
        hasRealA ? `m:${st.realSeriesM!.length}` : "empty",
        st.realSeriesN ? `n:${st.realSeriesN.length}` : "noN",
        st.compareFault ? st.compareFault.id : "single",
        hasRealCmp ? `cm:${st.compareSeriesM!.length}` : "noCm",
        st.compareAlignment,
        st.theme,
        st.smoothEnabled,
      ].join("::");
      if (desiredKey !== builtKey) {
        rebuildEventGeometry(st);
      }

      const currentEventIdentity = `${st.fault.id}::${st.compareFault?.id || "single"}`;
      if (currentEventIdentity !== lastEventIdentity) {
        lastEventIdentity = currentEventIdentity;
        localUs = st.isPlaying ? 0 : st.replayUs;
        lockPulseM = 0;
        lockPulseN = 0;
      }

      let keepLooping = false;

      if (hasRealA && st.isPlaying) {
        localUs += dt * 155;
        if (localUs >= T_MAX_US) {
          localUs = T_MAX_US;
          st.onReplayTick(T_MAX_US);
          st.onPlaybackComplete?.();
        } else {
          keepLooping = true;
          if (now - lastTickEmit > 90) {
            lastTickEmit = now;
            st.onReplayTick(localUs);
          }
        }
      } else {
        localUs = st.replayUs;
      }

      const progress = THREE.MathUtils.clamp(localUs / T_MAX_US, 0.01, 1.0);
      const scanX = usToWorldX(localUs);
      const isComplete = localUs >= T_MAX_US - 0.5;

      scannerGroup.visible = hasRealA && !isComplete;
      scannerGroup.position.x = scanX;
      uScanX.value = isComplete ? SPAN_X * 0.5 + 1.5 : scanX;

      for (let i = 0; i < animatedTubes.length; i++) {
        const { mesh, totalIndices } = animatedTubes[i];
        const drawCount = Math.floor((totalIndices * progress) / 6) * 6;
        mesh.geometry.setDrawRange(0, Math.max(6, drawCount));
      }

      surfaceMesh.visible = hasRealA && st.viewMode !== "raw";
      ribbonsGroup.visible = hasRealA && st.viewMode !== "spectrogram";

      if (hasRealA) {
        const beacon1Us = st.fault.arrivalAUs;
        const beacon2Us = st.compareFault
          ? st.compareAlignment === "aligned"
            ? st.fault.arrivalAUs
            : st.compareFault.arrivalAUs
          : st.fault.arrivalBUs;

        const lockedM = localUs >= beacon1Us;
        const lockedN = localUs >= beacon2Us && (Boolean(st.realSeriesN) || Boolean(st.compareFault));
        const faultLocked = lockedM && lockedN && localUs >= Math.max(beacon1Us, beacon2Us) + 6;

        lockM.group.visible = lockedM;
        lockN.group.visible = lockedN;
        if (lockedM && lockPulseM < 1) {
          lockPulseM = Math.min(1, lockPulseM + dt * 1.8);
          lockM.ring.scale.setScalar(1.0 + lockPulseM * 3.0);
          (lockM.ring.material as THREE.MeshBasicMaterial).opacity = (1.0 - lockPulseM) * 0.8;
          keepLooping = true;
        }
        if (lockedN && lockPulseN < 1) {
          lockPulseN = Math.min(1, lockPulseN + dt * 1.8);
          lockN.ring.scale.setScalar(1.0 + lockPulseN * 3.0);
          (lockN.ring.material as THREE.MeshBasicMaterial).opacity = (1.0 - lockPulseN) * 0.8;
          keepLooping = true;
        }
        faultLockGroup.visible = faultLocked;
      } else {
        lockM.group.visible = false;
        lockN.group.visible = false;
        faultLockGroup.visible = false;
      }

      if (cameraTargetRef.current.active) {
        const factor = 1 - Math.exp(-6.5 * dt);
        camera.position.lerp(cameraTargetRef.current.pos, factor);
        controls.target.lerp(cameraTargetRef.current.target, factor);
        if (
          camera.position.distanceTo(cameraTargetRef.current.pos) < 0.04 &&
          controls.target.distanceTo(cameraTargetRef.current.target) < 0.04
        ) {
          cameraTargetRef.current.active = false;
        } else {
          keepLooping = true;
        }
      }
      if (controls.update()) keepLooping = true;

      renderer.render(scene, camera);

      if (keepLooping) {
        if (isSoftwareGl) {
          scheduled = true;
          scheduleAfterDraw(
            renderer,
            () => {
              scheduled = false;
              scheduleNext();
            },
            (id) => {
              frameId = id;
            },
          );
        } else {
          scheduleNext();
        }
      }
    };

    const onVisibility = () => {
      if (!document.hidden && stateRef.current.isPlaying) {
        lastFrameMs = performance.now();
        scheduleNext();
      }
    };
    document.addEventListener("visibilitychange", onVisibility);

    scheduleNext();

    return () => {
      disposed = true;
      wakeRenderRef.current = () => {};
      cancelAnimationFrame(frameId);
      clearTimeout(frameId);
      document.removeEventListener("visibilitychange", onVisibility);
      resizeObserver.disconnect();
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
      envTexture.dispose();
      renderer.dispose();
      if (canvas.parentElement === container) container.removeChild(canvas);
    };
  }, [lowPerfMode]);

  const pal = getEventPalette(theme);
  return <div ref={mountRef} className="w-full h-full" style={{ backgroundColor: pal.bgCss }} />;
});
