import * as THREE from "three";
import { RoomEnvironment } from "three/examples/jsm/environments/RoomEnvironment.js";

let _cachedSoftwareGl: boolean | null = null;
let _cachedGpuName = "";

/**
 * 检测软件光栅 WebGL（SwiftShader / llvmpipe / WARP），用于自动缩放阴影、抗锯齿与帧率，不改变几何与布局。
 */
export function detectSoftwareWebGL(): boolean {
  if (_cachedSoftwareGl !== null) return _cachedSoftwareGl;
  try {
    const canvas = document.createElement("canvas");
    const gl = canvas.getContext("webgl2") || canvas.getContext("webgl");
    if (!gl) {
      _cachedSoftwareGl = true;
      return true;
    }
    const ext = gl.getExtension("WEBGL_debug_renderer_info");
    const param = ext ? ext.UNMASKED_RENDERER_WEBGL : gl.RENDERER;
    _cachedGpuName = String(gl.getParameter(param) || "");
    gl.getExtension("WEBGL_lose_context")?.loseContext();
    _cachedSoftwareGl = /SwiftShader|llvmpipe|softpipe|Software|Basic Render/i.test(_cachedGpuName);
    return _cachedSoftwareGl;
  } catch {
    _cachedSoftwareGl = true;
    return true;
  }
}

export function detectedGpuRendererName(): string {
  if (_cachedSoftwareGl === null) detectSoftwareWebGL();
  return _cachedGpuName;
}

/**
 * 软件 WebGL 栅栏同步限帧器。
 */
export function scheduleAfterDraw(
  renderer: THREE.WebGLRenderer,
  cb: () => void,
  setTimer: (id: number) => void,
): void {
  const gl = renderer.getContext() as WebGL2RenderingContext;
  if (typeof gl.fenceSync !== "function") {
    setTimer(window.setTimeout(cb, 80));
    return;
  }
  const sync = gl.fenceSync(gl.SYNC_GPU_COMMANDS_COMPLETE, 0);
  gl.flush();
  const poll = () => {
    const state = sync && gl.getSyncParameter(sync, gl.SYNC_STATUS);
    if (state === gl.UNSIGNALED) {
      setTimer(window.setTimeout(poll, 6));
    } else {
      if (sync) gl.deleteSync(sync);
      setTimer(window.setTimeout(cb, 75));
    }
  };
  setTimer(window.setTimeout(poll, 6));
}

/**
 * 初始化制图级 WebGLRenderer 与 RoomEnvironment 环境光贴图（不引入 HDR Bloom 后处理，pixelRatio <= 1.5 封顶）。
 */
export function createStudioRenderer(
  container: HTMLElement,
  isSoftwareGl: boolean,
  lowPerfMode: boolean = false,
  enableShadows: boolean = true,
  existingCanvas?: HTMLCanvasElement | null,
): {
  renderer: THREE.WebGLRenderer;
  envTexture: THREE.Texture;
} {
  const reduced = isSoftwareGl || lowPerfMode;
  const renderer = new THREE.WebGLRenderer({
    ...(existingCanvas ? { canvas: existingCanvas } : {}),
    antialias: !reduced,
    alpha: false,
    powerPreference: "high-performance",
    preserveDrawingBuffer: false,
  });

  renderer.outputColorSpace = THREE.SRGBColorSpace;
  renderer.toneMapping = THREE.ACESFilmicToneMapping;
  renderer.toneMappingExposure = 1.05;
  renderer.setPixelRatio(reduced ? 1 : Math.min(window.devicePixelRatio || 1, 1.5));
  renderer.setSize(container.clientWidth || 800, container.clientHeight || 600, false);
  renderer.shadowMap.enabled = enableShadows && !reduced;
  renderer.shadowMap.type = THREE.PCFSoftShadowMap;

  const pmrem = new THREE.PMREMGenerator(renderer);
  const envTexture = pmrem.fromScene(new RoomEnvironment(), 0.04).texture;
  pmrem.dispose();

  return { renderer, envTexture };
}

/**
 * 宁夏回族自治区高精度行政轮廓多边形（北为 -Z 石嘴山，南为 +Z 固原/泾源，西为 -X 中卫/沙坡头，东为 +X 宁东/盐池）。
 */
export const NINGXIA_POLYGON: [number, number][] = [
  [3.55, -11.45],
  [4.35, -10.85],
  [4.95, -9.85],
  [4.65, -8.55],
  [4.55, -7.45],
  [5.35, -6.25],
  [5.95, -5.05],
  [6.35, -3.75],
  [7.05, -2.45],
  [6.85, -1.05],
  [6.25, 0.15],
  [5.15, 0.95],
  [4.55, 1.75],
  [3.65, 2.35],
  [2.95, 3.35],
  [2.25, 4.35],
  [1.65, 5.25],
  [1.95, 6.45],
  [1.45, 7.85],
  [0.85, 9.25],
  [0.25, 10.65],
  [-0.85, 11.25],
  [-2.05, 10.85],
  [-3.15, 9.75],
  [-3.55, 8.35],
  [-3.25, 6.95],
  [-4.15, 5.75],
  [-4.95, 4.45],
  [-5.85, 3.25],
  [-6.35, 1.65],
  [-6.15, -0.15],
  [-5.95, -1.45],
  [-4.75, -2.55],
  [-3.45, -2.95],
  [-2.15, -3.15],
  [-1.35, -4.45],
  [-0.65, -5.65],
  [-0.15, -6.95],
  [0.35, -8.25],
  [1.05, -9.65],
  [1.95, -10.85],
  [2.75, -11.35],
];

export function isInsideNingxia(x: number, z: number): boolean {
  let inside = false;
  const poly = NINGXIA_POLYGON;
  for (let i = 0, j = poly.length - 1; i < poly.length; j = i++) {
    const xi = poly[i][0];
    const zi = poly[i][1];
    const xj = poly[j][0];
    const zj = poly[j][1];
    const intersect = zi > z !== zj > z && x < ((xj - xi) * (z - zi)) / (zj - zi + 1e-9) + xi;
    if (intersect) inside = !inside;
  }
  return inside;
}

export function distanceToNingxiaBorder(x: number, z: number): number {
  let minDistSq = Infinity;
  const poly = NINGXIA_POLYGON;
  for (let i = 0, j = poly.length - 1; i < poly.length; j = i++) {
    const ax = poly[j][0];
    const az = poly[j][1];
    const bx = poly[i][0];
    const bz = poly[i][1];
    const abx = bx - ax;
    const abz = bz - az;
    const t = Math.max(0, Math.min(1, ((x - ax) * abx + (z - az) * abz) / (abx * abx + abz * abz + 1e-9)));
    const px = ax + t * abx;
    const pz = az + t * abz;
    const dSq = (x - px) * (x - px) + (z - pz) * (z - pz);
    if (dSq < minDistSq) minDistSq = dSq;
  }
  const d = Math.sqrt(minDistSq);
  return isInsideNingxia(x, z) ? -d : d;
}

function hash2(ix: number, iz: number): number {
  const n = Math.sin(ix * 127.1 + iz * 311.7) * 43758.5453123;
  return n - Math.floor(n);
}

function noise2D(x: number, z: number): number {
  const ix = Math.floor(x);
  const iz = Math.floor(z);
  const fx = x - ix;
  const fz = z - iz;
  const ux = fx * fx * (3 - 2 * fx);
  const uz = fz * fz * (3 - 2 * fz);
  const a = hash2(ix, iz);
  const b = hash2(ix + 1, iz);
  const c = hash2(ix, iz + 1);
  const d = hash2(ix + 1, iz + 1);
  return a + (b - a) * ux + (c - a) * uz + (a - b - c + d) * ux * uz;
}

function fbm(x: number, z: number, octaves = 5): number {
  let v = 0;
  let amp = 0.5;
  let freq = 1.0;
  for (let i = 0; i < octaves; i++) {
    v += amp * noise2D(x * freq, z * freq);
    freq *= 2.06;
    amp *= 0.49;
  }
  return v;
}

function ridgedFbm(x: number, z: number, octaves = 5): number {
  const wx = x + (noise2D(x * 0.55 + 4.1, z * 0.55 - 2.3) - 0.5) * 0.85;
  const wz = z + (noise2D(x * 0.55 - 7.4, z * 0.55 + 5.1) - 0.5) * 0.85;
  let sum = 0;
  let amp = 0.55;
  let freq = 1.0;
  let weight = 1.0;
  for (let i = 0; i < octaves; i++) {
    const n = 1.0 - Math.abs(noise2D(wx * freq, wz * freq) * 2.0 - 1.0);
    const sharp = n * n * weight;
    weight = Math.max(0.15, Math.min(1.0, sharp * 1.65));
    sum += sharp * amp;
    freq *= 2.12;
    amp *= 0.48;
  }
  return sum;
}

/** 1. 黄河干流（397km 宁夏段） */
export const YELLOW_RIVER_POINTS: [number, number][] = [
  [-5.65, 0.35],
  [-4.45, 0.1],
  [-3.35, -0.08],
  [-2.15, -0.22],
  [-1.35, -0.35],
  [-0.85, -0.45],
  [0.15, -0.82],
  [0.65, -1.25],
  [1.22, -2.05],
  [1.82, -3.35],
  [2.32, -5.35],
  [2.85, -7.25],
  [3.52, -9.25],
  [4.05, -10.85],
];

/** 2. 清水河（六盘山东麓北流至中宁汇入黄河） */
export const QINGSHUI_RIVER_POINTS: [number, number][] = [
  [-1.35, 9.25],
  [-1.18, 8.15],
  [-1.02, 6.45],
  [-0.88, 4.65],
  [-0.74, 2.75],
  [-0.78, 1.05],
  [-0.85, -0.45],
];

/** 3. 苦水河（盐池/同心东至灵武新华桥汇入黄河） */
export const KUSHUI_RIVER_POINTS: [number, number][] = [
  [3.95, 2.05],
  [3.15, 0.75],
  [2.45, -0.65],
  [1.98, -2.05],
  [1.76, -3.15],
];

/** 4. 葫芦河（西吉/隆德南流） */
export const HULU_RIVER_POINTS: [number, number][] = [
  [-2.45, 7.55],
  [-2.35, 8.85],
  [-2.18, 9.95],
  [-1.92, 10.75],
];

/** 5. 泾河源头（泾源东南流） */
export const JING_RIVER_POINTS: [number, number][] = [
  [-0.65, 9.25],
  [-0.18, 10.05],
  [0.25, 10.65],
];

function distanceToPolyline(x: number, z: number, pts: [number, number][]): number {
  let minD = Infinity;
  for (let i = 0; i < pts.length - 1; i++) {
    const [ax, az] = pts[i];
    const [bx, bz] = pts[i + 1];
    const abx = bx - ax;
    const abz = bz - az;
    const t = Math.max(0, Math.min(1, ((x - ax) * abx + (z - az) * abz) / (abx * abx + abz * abz + 1e-9)));
    const dx = x - (ax + t * abx);
    const dz = z - (az + t * abz);
    const d = Math.sqrt(dx * dx + dz * dz);
    if (d < minD) minD = d;
  }
  return minD;
}

export function distanceToYellowRiver(x: number, z: number): number {
  return distanceToPolyline(x, z, YELLOW_RIVER_POINTS);
}

export function distanceToQingshuiRiver(x: number, z: number): number {
  return distanceToPolyline(x, z, QINGSHUI_RIVER_POINTS);
}

export function distanceToKushuiRiver(x: number, z: number): number {
  return distanceToPolyline(x, z, KUSHUI_RIVER_POINTS);
}

/**
 * 宁夏五大地理单元高精度解析高程场（贺兰山、银川/卫宁平原、鄂尔多斯灵盐台地、中部干旱山丘、六盘山黄土高原）。
 */
export function getNingxiaElevation(x: number, z: number): number {
  const southProgress = Math.max(0, (z + 2.2) / 13.5);
  let h = 0.28 + Math.pow(southProgress, 1.38) * 1.15;

  const helanAxisX = -0.35 - 0.35 * (z + 6.4);
  const helanDist = x - helanAxisX;
  const helanSigma = helanDist > 0 ? 1.02 : 1.75;
  const helanMask =
    z < -1.8 && z > -11.4 && x < 2.8
      ? Math.exp(-(helanDist * helanDist) / (helanSigma * helanSigma)) *
        THREE.MathUtils.smoothstep(z, -11.4, -9.4) *
        (1 - THREE.MathUtils.smoothstep(z, -3.4, -1.8))
      : 0;
  const helanCrags = ridgedFbm(x * 0.95 + 2.1, z * 0.95 - 1.3, 5);
  const helanSpires = Math.pow(ridgedFbm(x * 1.9 - 3.4, z * 1.65 + 2.2, 4), 1.35);
  h += helanMask * (1.25 + helanCrags * 2.15 + helanSpires * 0.95);

  const guyuanMask = THREE.MathUtils.smoothstep(z, 2.2, 7.4);
  const liupanSpineX = -1.75 + 0.12 * (z - 7.8);
  const liupanDx = x - liupanSpineX;
  const liupanDz = z - 8.2;
  const liupanCore = Math.exp(-(liupanDx * liupanDx * 0.14 + liupanDz * liupanDz * 0.055));
  const liupanRidges = ridgedFbm(x * 0.88 + 6.3, z * 0.82 + 1.9, 5);
  const fineGullies = ridgedFbm(x * 1.85 - 2.1, z * 1.85 + 4.3, 4);
  h += liupanCore * (0.85 + liupanRidges * 1.65 + fineGullies * 0.42);
  h += guyuanMask * (liupanRidges * 0.68 + fineGullies * 0.28);

  const tianduDx = x + 3.65;
  const tianduDz = z - 1.95;
  const tianduMask = Math.exp(-(tianduDx * tianduDx * 0.19 + tianduDz * tianduDz * 0.14));
  const tianduRidges = ridgedFbm(x * 1.05 - 4.2, z * 1.05 + 5.1, 5);
  h += tianduMask * (0.55 + tianduRidges * 1.38);

  const luoDx = x - 0.85;
  const luoDz = z - 2.55;
  const luoMask = Math.exp(-(luoDx * luoDx * 0.42 + luoDz * luoDz * 0.34));
  h += luoMask * (0.48 + ridgedFbm(x * 1.15 + 1.5, z * 1.15 - 2.4, 4) * 1.05);

  const niushouDx = x + 0.35;
  const niushouDz = z - 0.25;
  const niushouMask = Math.exp(-(niushouDx * niushouDx * 0.82 + niushouDz * niushouDz * 0.65));
  h += niushouMask * (0.4 + ridgedFbm(x * 1.35, z * 1.35, 4) * 0.72);

  const eastMask = THREE.MathUtils.smoothstep(x, 2.45, 3.85) * Math.exp(-Math.pow((z + 1.8) / 6.2, 2));
  const centralPlateauMask =
    THREE.MathUtils.smoothstep(z, -0.6, 3.6) *
    (1 - THREE.MathUtils.smoothstep(z, 6.2, 9.2)) *
    Math.exp(-Math.pow((x - 1.2) / 4.2, 2));
  const plateauRaw = fbm(x * 0.56 + 3.2, z * 0.56 - 1.7, 4);
  const terraceSteps =
    Math.floor(plateauRaw * 5.0) / 5.0 +
    THREE.MathUtils.smoothstep(plateauRaw * 5.0 - Math.floor(plateauRaw * 5.0), 0.15, 0.85) / 5.0;
  const plateauGullies = ridgedFbm(x * 1.15 - 2.6, z * 1.15 + 4.4, 4);
  h += eastMask * (0.36 + terraceSteps * 0.5 + (plateauGullies - 0.35) * 0.28);
  h += centralPlateauMask * (0.24 + terraceSteps * 0.42 + (plateauGullies - 0.38) * 0.26);

  const rollingSwell = (fbm(x * 0.45 + 12.0, z * 0.45 - 8.0, 4) - 0.46) * 0.22;
  const fineMeadowUndulation = (fbm(x * 1.25 - 5.2, z * 1.25 + 7.4, 3) - 0.48) * 0.09;
  h += rollingSwell + fineMeadowUndulation;

  const yellowDist = distanceToYellowRiver(x, z);
  const plainWidth = z < -1.2 ? 4.1 : 1.55;
  const valleyFlatten = Math.exp(-(yellowDist * yellowDist) / plainWidth);
  const channelCarve = Math.exp(-(yellowDist * yellowDist) / 0.045);
  const plainTarget = 0.27 + (fbm(x * 0.85 + 2.1, z * 0.85 - 3.4, 3) - 0.45) * 0.075;
  h = THREE.MathUtils.lerp(h, plainTarget, valleyFlatten * 0.86);
  h -= channelCarve * 0.085;

  const qingshuiDist = distanceToQingshuiRiver(x, z);
  const qingshuiValley = Math.exp(-(qingshuiDist * qingshuiDist) / 0.82);
  const qingshuiChannel = Math.exp(-(qingshuiDist * qingshuiDist) / 0.025);
  const qingshuiFloor = 0.34 + Math.max(0, z / 11.0) * 0.56;
  h = THREE.MathUtils.lerp(h, qingshuiFloor, qingshuiValley * 0.8);
  h -= qingshuiChannel * 0.055;

  const kushuiDist = distanceToKushuiRiver(x, z);
  const kushuiValley = Math.exp(-(kushuiDist * kushuiDist) / 0.32);
  h -= kushuiValley * 0.07;

  return Math.max(0.18, h);
}

/**
 * 四通道地理生态权重（绿洲河谷、腾格里/毛乌素沙丘、黄土台塬、灌溉草地）。
 */
export function getNingxiaBiomeInfo(x: number, z: number): {
  oasisWeight: number;
  desertWeight: number;
  plateauWeight: number;
  grasslandWeight: number;
} {
  const elev = getNingxiaElevation(x, z);
  const yellowDist = distanceToYellowRiver(x, z);
  const qingshuiDist = distanceToQingshuiRiver(x, z);

  const yellowRiparian = Math.exp(-(yellowDist * yellowDist) / 0.36);
  const qingshuiRiparian = Math.exp(-(qingshuiDist * qingshuiDist) / 0.22) * 0.52;
  const oasisWeight =
    Math.max(yellowRiparian, qingshuiRiparian) * (1 - THREE.MathUtils.smoothstep(elev, 0.95, 1.45));

  const tenggerDistSq = Math.pow((x + 4.35) / 2.25, 2) + Math.pow((z + 0.85) / 2.35, 2);
  const muUsDistSq = Math.pow((x - 5.35) / 2.35, 2) + Math.pow((z + 2.65) / 3.45, 2);
  const desertWeight = THREE.MathUtils.clamp(
    Math.max(Math.exp(-tenggerDistSq) * 0.95, Math.exp(-muUsDistSq) * 0.9) *
      (1 - yellowRiparian * 1.45) *
      (1 - THREE.MathUtils.smoothstep(elev, 1.35, 2.05)),
    0,
    1,
  );

  const eastLoess =
    THREE.MathUtils.smoothstep(x, 2.25, 4.15) *
    THREE.MathUtils.smoothstep(z, -6.5, -2.5) *
    (1 - THREE.MathUtils.smoothstep(z, 4.8, 8.2));
  const centralLoess =
    THREE.MathUtils.smoothstep(z, 0.2, 3.2) *
    (1 - THREE.MathUtils.smoothstep(z, 6.2, 9.6)) *
    Math.exp(-Math.pow((x - 0.5) / 4.8, 2));
  const plateauWeight = THREE.MathUtils.clamp(
    Math.max(eastLoess * 0.96, centralLoess * 0.88) *
      (1 - yellowRiparian * 1.35) *
      (1 - desertWeight * 0.42) *
      (1 - THREE.MathUtils.smoothstep(elev, 1.85, 2.55)),
    0,
    1,
  );

  const yinchuanPlain =
    Math.exp(-(yellowDist * yellowDist) / (z < -1.0 ? 5.2 : 1.9)) *
    (1 - THREE.MathUtils.smoothstep(elev, 0.68, 1.12));
  const liupanGreenIsland =
    Math.exp(-(Math.pow((x + 0.85) / 2.6, 2) + Math.pow((z - 9.0) / 2.3, 2))) *
    (1 - THREE.MathUtils.smoothstep(elev, 1.75, 2.55));
  const grasslandWeight = THREE.MathUtils.clamp(
    Math.max(yinchuanPlain, liupanGreenIsland * 0.92) * (1 - desertWeight * 0.78),
    0,
    1,
  );

  return { oasisWeight, desertWeight, plateauWeight, grasslandWeight };
}

export function createSteamPuffTexture(): THREE.CanvasTexture {
  const size = 128;
  const canvas = document.createElement("canvas");
  canvas.width = size;
  canvas.height = size;
  const ctx = canvas.getContext("2d")!;
  const grad = ctx.createRadialGradient(size / 2, size / 2, 2, size / 2, size / 2, size / 2);
  grad.addColorStop(0, "rgba(255, 255, 255, 0.72)");
  grad.addColorStop(0.45, "rgba(232, 242, 255, 0.36)");
  grad.addColorStop(1, "rgba(220, 236, 255, 0.0)");
  ctx.fillStyle = grad;
  ctx.fillRect(0, 0, size, size);
  const tex = new THREE.CanvasTexture(canvas);
  tex.colorSpace = THREE.SRGBColorSpace;
  return tex;
}

export function createCloudPuffTexture(): THREE.CanvasTexture {
  const size = 256;
  const canvas = document.createElement("canvas");
  canvas.width = size;
  canvas.height = size;
  const ctx = canvas.getContext("2d")!;
  ctx.clearRect(0, 0, size, size);

  const puffs = [
    { x: 128, y: 132, r: 86, a: 0.55 },
    { x: 84, y: 142, r: 64, a: 0.48 },
    { x: 174, y: 142, r: 66, a: 0.48 },
    { x: 112, y: 102, r: 62, a: 0.52 },
    { x: 152, y: 108, r: 58, a: 0.46 },
  ];

  for (const p of puffs) {
    const g = ctx.createRadialGradient(p.x, p.y, p.r * 0.08, p.x, p.y, p.r);
    g.addColorStop(0, `rgba(255, 255, 255, ${p.a})`);
    g.addColorStop(0.55, `rgba(244, 248, 255, ${p.a * 0.45})`);
    g.addColorStop(1, "rgba(240, 246, 255, 0.0)");
    ctx.fillStyle = g;
    ctx.beginPath();
    ctx.arc(p.x, p.y, p.r, 0, Math.PI * 2);
    ctx.fill();
  }

  const tex = new THREE.CanvasTexture(canvas);
  tex.colorSpace = THREE.SRGBColorSpace;
  return tex;
}

export function createSnowflakeTexture(): THREE.CanvasTexture {
  const size = 64;
  const canvas = document.createElement("canvas");
  canvas.width = size;
  canvas.height = size;
  const ctx = canvas.getContext("2d")!;
  const grad = ctx.createRadialGradient(size / 2, size / 2, 1, size / 2, size / 2, size / 2);
  grad.addColorStop(0, "rgba(255, 255, 255, 1.0)");
  grad.addColorStop(0.38, "rgba(235, 246, 255, 0.82)");
  grad.addColorStop(0.75, "rgba(215, 235, 255, 0.25)");
  grad.addColorStop(1, "rgba(215, 235, 255, 0.0)");
  ctx.fillStyle = grad;
  ctx.fillRect(0, 0, size, size);
  const tex = new THREE.CanvasTexture(canvas);
  tex.colorSpace = THREE.SRGBColorSpace;
  return tex;
}
