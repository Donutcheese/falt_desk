import { useEffect, useMemo, useRef, useState } from "react";
import * as THREE from "three";
import { OrbitControls } from "three/examples/jsm/controls/OrbitControls.js";
import type { WindowPlot } from "../shared/types";
import {
  computeMultiScaleWavelet,
  computeStftSpectrogram,
  extractRealSeries,
} from "./realWave3dAnalysis.ts";

export type Real3DMode = "spectrogram" | "wavelet" | "multiscale";

type Props = {
  plot: WindowPlot;
  rate: number | null;
  caliperA: number;
  caliperB: number;
  faultSampleIndex: number | null;
};

const SPAN_X = 14.4;
const SPAN_Z = 6.8;

const wavePalettes = {
  light: { background: 0xd5e1f2, base: 0xa8bfdf, grid: 0x91a8c9, center: 0x4c6f9f, low: 0x6b8fbd, wave: 0x1147bd, cyan: 0x00728a, violet: 0x4f46c5, fault: 0xb8123f },
  dark: { background: 0x060e1d, base: 0x233851, grid: 0x243d61, center: 0x46658f, low: 0x274a72, wave: 0x75abff, cyan: 0x43c8dc, violet: 0xaca6ff, fault: 0xff668e },
};

function sampleTime(sample: number, rate: number | null): string {
  return rate != null && Number.isFinite(rate) && rate > 0
    ? `${(1000 * sample / rate).toFixed(4)} ms`
    : "采样率未知";
}

function sampleToWorldX(sampleIndex: number, start: number, end: number): number {
  const ratio = (sampleIndex - start) / Math.max(1, end - start - 1);
  return (THREE.MathUtils.clamp(ratio, 0, 1) - 0.5) * SPAN_X;
}

function detectSoftwareGl(): boolean {
  try {
    const canvas = document.createElement("canvas");
    const gl = canvas.getContext("webgl2") || canvas.getContext("webgl");
    if (!gl) return true;
    const ext = gl.getExtension("WEBGL_debug_renderer_info");
    const renderer = String(gl.getParameter(ext ? ext.UNMASKED_RENDERER_WEBGL : gl.RENDERER) || "");
    gl.getExtension("WEBGL_lose_context")?.loseContext();
    return /SwiftShader|llvmpipe|softpipe|Software|Basic Render/i.test(renderer);
  } catch {
    return true;
  }
}

/**
 * 按需三维真实样点频谱 / db4 小波分析视图。
 * - 仅在用户主动切换到三维模式时加载挂载，切回二维立即释放全部 GPU 资源；
 * - 采用按需渲染（静止零 rAF 空转），消除 CPU/GPU 后台消耗；
 * - 所有曲面和立体带全部由当前真实窗口样点实时计算，不合成假波形。
 */
export function Wave3DAnalysisScene({ plot, rate, caliperA, caliperB, faultSampleIndex }: Props) {
  const [mode, setMode] = useState<Real3DMode>("spectrogram");
  const [axis, setAxis] = useState<"sample" | "time">("sample");
  const [dark, setDark] = useState(() => document.body.classList.contains("dark"));
  const [webglError, setWebglError] = useState<string | null>(null);
  const mountRef = useRef<HTMLDivElement | null>(null);
  const rulerRef = useRef<HTMLDivElement | null>(null);
  const cameraView = useRef<"front" | "orbit" | "top">("front");
  const updateCamera = useRef<(() => void) | null>(null);
  const replayScan = useRef<(() => void) | null>(null);
  useEffect(() => {
    const observer = new MutationObserver(() => setDark(document.body.classList.contains("dark")));
    observer.observe(document.body, { attributes: true, attributeFilter: ["class"] });
    return () => observer.disconnect();
  }, []);

  const realSeries = useMemo(() => extractRealSeries(plot, 8192), [plot]);
  const stft = useMemo(
    () => computeStftSpectrogram(realSeries.values, realSeries.effectiveRateHz ?? rate, 64, 32),
    [realSeries, rate],
  );
  const wavelet = useMemo(
    () => computeMultiScaleWavelet(realSeries.values, 180, 64, 24),
    [realSeries],
  );

  // 用 ref 保持按需渲染回调可读取最新场景状态，避免频繁重建 WebGLRenderer
  const renderOnceRef = useRef<(() => void) | null>(null);
  const updateSceneDataRef = useRef<(() => void) | null>(null);
  const latestPropsRef = useRef({ mode, plot, stft, wavelet, caliperA, caliperB, faultSampleIndex });
  latestPropsRef.current = { mode, plot, stft, wavelet, caliperA, caliperB, faultSampleIndex };

  useEffect(() => {
    const container = mountRef.current;
    if (!container) return;
    const colors = dark ? wavePalettes.dark : wavePalettes.light;

    const isSoftware = detectSoftwareGl();
    let renderer: THREE.WebGLRenderer;
    try {
      renderer = new THREE.WebGLRenderer({
        antialias: !isSoftware,
        alpha: false,
        powerPreference: "high-performance",
      });
    } catch {
      setWebglError("当前环境无法初始化 WebGL 三维视口，请保持二维高精度示波模式。");
      return;
    }
    setWebglError(null);

    renderer.outputColorSpace = THREE.SRGBColorSpace;
    renderer.setPixelRatio(isSoftware ? 1 : Math.min(window.devicePixelRatio || 1, 1.5));
    renderer.setSize(container.clientWidth || 720, container.clientHeight || 360);

    const canvas = renderer.domElement;
    canvas.style.display = "block";
    canvas.style.width = "100%";
    canvas.style.height = "100%";
    container.appendChild(canvas);

    const scene = new THREE.Scene();
    scene.background = new THREE.Color(colors.background);

    const camera = new THREE.OrthographicCamera(-9, 9, 4.5, -4.5, 0.1, 120);

    const controls = new OrbitControls(camera, canvas);
    controls.target.set(0, 0.95, 0);
    controls.enableDamping = false;
    controls.maxPolarAngle = Math.PI / 2;
    controls.minZoom = 0.6;
    controls.maxZoom = 8;

    scene.add(new THREE.HemisphereLight(0xf8fbff, 0x9eb8e0, 1.25));
    const keyLight = new THREE.DirectionalLight(0xffffff, 1.4);
    keyLight.position.set(10, 16, 10);
    scene.add(keyLight);
    const rimLight = new THREE.DirectionalLight(0x165dff, 0.55);
    rimLight.position.set(-12, 8, -8);
    scene.add(rimLight);

    // 标定底座与细网格
    const plinth = new THREE.Mesh(
      new THREE.BoxGeometry(SPAN_X + 0.5, 0.24, SPAN_Z + 0.5),
      new THREE.MeshStandardMaterial({ color: colors.base, roughness: 0.65, metalness: 0.08 }),
    );
    plinth.position.y = -0.14;
    scene.add(plinth);

    const gridHelper = new THREE.GridHelper(24, 24, colors.center, colors.grid);
    gridHelper.position.y = -0.27;
    scene.add(gridHelper);

    // 曲面网格容器（STFT 或小波面，按模式重建顶点色与高度）
    const surfaceGroup = new THREE.Group();
    const ribbonGroup = new THREE.Group();
    scene.add(surfaceGroup, ribbonGroup);

    // 测量切片面：卡尺 A (#0891B2)、卡尺 B (#6366F1)、真实波头 (#E11D48)
    const makeSlicePlane = (colorHex: number, opacity: number) => {
      const grp = new THREE.Group();
      const plane = new THREE.Mesh(
        new THREE.PlaneGeometry(SPAN_Z + 0.35, 3.8),
        new THREE.MeshBasicMaterial({
          color: colorHex,
          transparent: true,
          opacity,
          side: THREE.DoubleSide,
          depthWrite: false,
        }),
      );
      plane.rotation.y = Math.PI / 2;
      plane.position.y = 1.9;
      grp.add(plane);

      const topBar = new THREE.Mesh(
        new THREE.BoxGeometry(0.05, 0.05, SPAN_Z + 0.4),
        new THREE.MeshBasicMaterial({ color: colorHex }),
      );
      topBar.position.y = 3.8;
      grp.add(topBar);
      const frontEdge = new THREE.Line(
        new THREE.BufferGeometry().setFromPoints([
          new THREE.Vector3(0, 0, SPAN_Z / 2 + 0.2),
          new THREE.Vector3(0, 3.8, SPAN_Z / 2 + 0.2),
        ]),
        new THREE.LineBasicMaterial({ color: colorHex, transparent: true, opacity: 0.85 }),
      );
      grp.add(frontEdge);
      return grp;
    };

    const sliceA = makeSlicePlane(colors.cyan, 0.22);
    const sliceB = makeSlicePlane(colors.violet, 0.22);
    const sliceFault = makeSlicePlane(colors.fault, 0.3);
    const scan = makeSlicePlane(colors.wave, 0.14);
    scan.visible = false;
    scene.add(sliceA, sliceB, sliceFault, scan);

    const disposeGroupChildren = (grp: THREE.Group) => {
      while (grp.children.length > 0) {
        const ch = grp.children[0];
        grp.remove(ch);
        ch.traverse((object) => {
          if (object instanceof THREE.Mesh || object instanceof THREE.Line) {
            object.geometry.dispose();
            if (Array.isArray(object.material)) object.material.forEach((material) => material.dispose());
            else object.material.dispose();
          }
        });
      }
    };

    // 按主题色映射高度颜色：#E8F0FC -> #165DFF -> #0891B2 -> #6366F1 -> #E11D48
    const colorStops = [
      new THREE.Color(colors.low),
      new THREE.Color(colors.wave),
      new THREE.Color(colors.cyan),
      new THREE.Color(colors.violet),
      new THREE.Color(colors.fault),
    ];
    const sampleColor = (e: number, out: THREE.Color) => {
      const clamped = Math.max(0, Math.min(1, e));
      const scaled = clamped * (colorStops.length - 1);
      const idx = Math.min(colorStops.length - 2, Math.floor(scaled));
      const frac = scaled - idx;
      out.copy(colorStops[idx]).lerp(colorStops[idx + 1], frac);
    };

    const buildSurfaceMesh = (grid: Float32Array, timeSteps: number, bands: number) => {
      const geo = new THREE.PlaneGeometry(SPAN_X, SPAN_Z, timeSteps - 1, bands - 1);
      geo.rotateX(-Math.PI / 2);
      const pos = geo.attributes.position;
      const colors = new Float32Array(pos.count * 3);
      const tmp = new THREE.Color();
      for (let b = 0; b < bands; b += 1) {
        for (let t = 0; t < timeSteps; t += 1) {
          const idx = b * timeSteps + t;
          const v = grid[idx] ?? 0;
          pos.setY(idx, v * 2.75);
          sampleColor(v, tmp);
          colors[idx * 3] = tmp.r;
          colors[idx * 3 + 1] = tmp.g;
          colors[idx * 3 + 2] = tmp.b;
        }
      }
      geo.setAttribute("color", new THREE.BufferAttribute(colors, 3));
      pos.needsUpdate = true;
      geo.computeVertexNormals();
      const mat = new THREE.MeshStandardMaterial({
        vertexColors: true,
        roughness: 0.34,
        metalness: 0.1,
        side: THREE.DoubleSide,
      });
      const surface = new THREE.Mesh(geo, mat);
      const guides = new THREE.LineSegments(
        new THREE.WireframeGeometry(geo),
        new THREE.LineBasicMaterial({ color: dark ? 0xa6d1ff : 0x102b66, transparent: true, opacity: dark ? 0.19 : 0.17, depthWrite: false }),
      );
      guides.position.y = 0.012;
      surface.add(guides);
      return surface;
    };

    const buildRibbon = (
      series: Float32Array,
      zPos: number,
      yBase: number,
      amp: number,
      colorHex: number,
      radius: number,
    ) => {
      const pts: THREE.Vector3[] = [];
      const len = series.length;
      for (let i = 0; i < len; i += 1) {
        const x = (i / Math.max(1, len - 1) - 0.5) * SPAN_X;
        const y = yBase + series[i] * amp;
        pts.push(new THREE.Vector3(x, y, zPos));
      }
      if (pts.length < 2) {
        pts.push(new THREE.Vector3(-SPAN_X / 2, yBase, zPos), new THREE.Vector3(SPAN_X / 2, yBase, zPos));
      }
      const curve = new THREE.CatmullRomCurve3(pts);
      return new THREE.Mesh(
        new THREE.TubeGeometry(curve, Math.min(180, len), radius, 6, false),
        new THREE.MeshStandardMaterial({
          color: colorHex,
          roughness: 0.25,
          metalness: 0.25,
        }),
      );
    };

    let frame = 0;
    let scanStart: number | null = null;
    let inView = false;
    let pendingScan = true;
    const reducedMotion = window.matchMedia("(prefers-reduced-motion: reduce)");
    const tickPoint = new THREE.Vector3();
    const renderOnce = () => {
      if (frame) return;
      frame = window.requestAnimationFrame((now) => {
        frame = 0;
        if (scanStart != null) {
          const progress = (now - scanStart) / 1000;
          scan.visible = inView && !document.hidden && !reducedMotion.matches && progress < 1;
          scan.position.x = (Math.max(0, progress) - 0.5) * SPAN_X;
          if (!scan.visible) scanStart = null;
        }
        renderer.render(scene, camera);
        for (const tick of rulerRef.current?.children ?? []) {
          const label = tick as HTMLElement;
          tickPoint.set(Number(label.dataset.x), 0, SPAN_Z / 2).project(camera);
          label.style.left = `${(tickPoint.x + 1) * 50}%`;
          label.style.visibility = Math.abs(tickPoint.x) <= 0.93 ? "visible" : "hidden";
        }
        if (scanStart != null) renderOnce();
      });
    };
    replayScan.current = () => {
      if (!inView || document.hidden || reducedMotion.matches) return;
      pendingScan = false;
      scanStart = performance.now();
      renderOnce();
    };
    const intersection = new IntersectionObserver(([entry]) => {
      inView = entry.isIntersecting;
      if (pendingScan) replayScan.current?.();
    });
    intersection.observe(container);
    renderOnceRef.current = renderOnce;

    updateCamera.current = () => {
      const view = cameraView.current;
      controls.target.set(0, 1.4, 0);
      if (view === "top") camera.position.set(0, 25, 0.001);
      else if (view === "orbit") camera.position.set(8.8, 9.2, 17.5);
      else camera.position.set(0, 1.4, 22);
      controls.enableRotate = view === "orbit";
      controls.mouseButtons.LEFT = view === "orbit" ? THREE.MOUSE.ROTATE : THREE.MOUSE.PAN;
      camera.zoom = 1;
      camera.updateProjectionMatrix();
      controls.update();
      renderOnce();
    };
    updateCamera.current();

    let geometryMode: Real3DMode | undefined;
    let geometryStft: typeof stft | undefined;
    let geometryWavelet: typeof wavelet | undefined;
    const rebuild = () => {
      const { mode: currentMode, plot: curPlot, stft: curStft, wavelet: curWav, caliperA: a, caliperB: b, faultSampleIndex: faultIdx } =
        latestPropsRef.current;

      if (geometryMode !== currentMode || geometryStft !== curStft || geometryWavelet !== curWav) {
        geometryMode = currentMode;
        geometryStft = curStft;
        geometryWavelet = curWav;
        disposeGroupChildren(surfaceGroup);
        disposeGroupChildren(ribbonGroup);
  
        if (currentMode === "spectrogram") {
          surfaceGroup.add(buildSurfaceMesh(curStft.grid, curStft.timeSteps, curStft.freqBins));
          ribbonGroup.add(buildRibbon(curWav.raw, 0, 3.15, 0.52, colors.wave, 0.042));
        } else if (currentMode === "wavelet") {
          surfaceGroup.add(buildSurfaceMesh(curWav.surfaceGrid, curWav.timeSteps, curWav.scaleBands));
          ribbonGroup.add(buildRibbon(curWav.d1, 0, 3.15, 0.55, colors.fault, 0.04));
        } else {
          // 多尺度真实立体带：原波(#165DFF)、d1(#E11D48)、d2(#6366F1)、d3(#0891B2)
          ribbonGroup.add(buildRibbon(curWav.raw, -2.55, 1.55, 0.92, colors.wave, 0.048));
          ribbonGroup.add(buildRibbon(curWav.d1, -0.85, 1.55, 0.9, colors.fault, 0.044));
          ribbonGroup.add(buildRibbon(curWav.d2, 0.85, 1.55, 0.86, colors.violet, 0.044));
          ribbonGroup.add(buildRibbon(curWav.d3, 2.55, 1.55, 0.82, colors.cyan, 0.044));
        }
      }

      const start = curPlot.start_sample;
      const end = curPlot.end_sample_exclusive;
      sliceA.visible = a >= start && a < end;
      if (sliceA.visible) sliceA.position.x = sampleToWorldX(a, start, end);
      sliceB.visible = b >= start && b < end;
      if (sliceB.visible) sliceB.position.x = sampleToWorldX(b, start, end);
      sliceFault.visible = faultIdx != null && faultIdx >= start && faultIdx < end;
      if (sliceFault.visible && faultIdx != null) {
        sliceFault.position.x = sampleToWorldX(faultIdx, start, end);
      }

      renderOnce();
    };
    updateSceneDataRef.current = rebuild;

    const onControlChange = () => renderOnce();
    controls.addEventListener("change", onControlChange);

    const resizeObserver = new ResizeObserver(() => {
      const w = container.clientWidth;
      const h = container.clientHeight;
      if (w <= 0 || h <= 0) return;
      const halfHeight = Math.max(4.4, 9 * h / w);
      camera.top = halfHeight;
      camera.bottom = -halfHeight;
      camera.right = halfHeight * w / h;
      camera.left = -camera.right;
      camera.updateProjectionMatrix();
      renderer.setSize(w, h);
      renderOnce();
    });
    resizeObserver.observe(container);

    rebuild();

    return () => {
      renderOnceRef.current = null;
      updateCamera.current = null;
      replayScan.current = null;
      intersection.disconnect();
      if (frame) window.cancelAnimationFrame(frame);
      updateSceneDataRef.current = null;
      resizeObserver.disconnect();
      controls.removeEventListener("change", onControlChange);
      controls.dispose();
      disposeGroupChildren(surfaceGroup);
      disposeGroupChildren(ribbonGroup);
      scene.traverse((obj) => {
        if (obj instanceof THREE.Mesh || obj instanceof THREE.Line) {
          obj.geometry.dispose();
          if (Array.isArray(obj.material)) obj.material.forEach((m) => m.dispose());
          else obj.material.dispose();
        }
      });
      renderer.dispose();
      if (canvas.parentElement === container) container.removeChild(canvas);
    };
  }, [dark]);

  useEffect(() => {
    updateSceneDataRef.current?.();
  }, [mode, plot, stft, wavelet, caliperA, caliperB, faultSampleIndex, axis]);

  const timeAvailable = rate != null && Number.isFinite(rate) && rate > 0;
  const start = plot.start_sample;
  const last = plot.end_sample_exclusive - 1;
  const ticks = [...new Set(Array.from({ length: 6 }, (_, index) => start + Math.round((last - start) * index / 5)))];
  const readouts = [
    { label: "卡尺 T1", index: caliperA, tone: "t1" },
    { label: "卡尺 T2", index: caliperB, tone: "t2" },
    { label: "算法波头", index: faultSampleIndex, tone: "fault" },
  ];

  return (
    <div className="wave-3d-stage" data-region="wave.analysis.3d" data-theme={dark ? "dark" : "light"}>
      <div className="wave-3d-bar">
        <div className="wave-3d-modes" role="group" aria-label="三维真实样点分析模式">
          {(
            [
              ["spectrogram", "STFT 时频谱面"],
              ["wavelet", "db4 小波能量面"],
              ["multiscale", "多尺度立体带 (原波/d1/d2/d3)"],
            ] as const
          ).map(([id, label]) => (
            <button
              key={id}
              type="button"
              aria-pressed={mode === id}
              onClick={() => setMode(id)}
            >
              {label}
            </button>
          ))}
        </div>
        <div className="wave-3d-modes" role="group" aria-label="三维横轴单位">
          <button type="button" aria-pressed={axis !== "time" || !timeAvailable} onClick={() => setAxis("sample")}>采样点</button>
          <button type="button" disabled={!timeAvailable} aria-pressed={axis === "time" && timeAvailable} onClick={() => setAxis("time")}>时间</button>
        </div>
        <div className="wave-3d-modes" role="group" aria-label="三维视角">
          {([["front", "正视"], ["orbit", "斜视"], ["top", "俯视"]] as const).map(([id, label]) =>
            <button key={id} type="button" onClick={() => { cameraView.current = id; updateCamera.current?.(); }}>{label}</button>
          )}
          <button type="button" onClick={() => replayScan.current?.()}>重播扫描</button>
        </div>
        <div className="wave-3d-meta mono">
          <span>
            真实窗口 #{plot.start_sample.toLocaleString()}–{(plot.end_sample_exclusive - 1).toLocaleString()}（
            {realSeries.values.length.toLocaleString()} 点{realSeries.exact ? "逐点" : "保峰抽取"}）
          </span>
          <span>
            主峰频 {stft.peakFreqKhz.toFixed(1)} kHz / Nyquist {stft.maxFreqKhz.toFixed(1)} kHz
          </span>
          <span>
            d1 峰 {Math.round(wavelet.peakD1).toLocaleString()} · d2 峰 {Math.round(wavelet.peakD2).toLocaleString()}
          </span>
        </div>
      </div>

      {webglError ? (
        <div className="wave-3d-fallback">{webglError}</div>
      ) : (
        <div className="wave-3d-viewport-wrap">
          <div ref={mountRef} className="wave-3d-viewport" />
          <div ref={rulerRef} className="wave-3d-ruler mono" aria-label={axis === "time" && timeAvailable ? "录波相对时间刻度" : "采样点刻度"}>
            {ticks.map(index => <span key={index} data-x={sampleToWorldX(index, start, last + 1)}>{axis === "time" && timeAvailable ? sampleTime(index, rate) : `#${index.toLocaleString()}`}</span>)}
          </div>
          <div className="wave-3d-readouts mono">
            {readouts.map(({ label, index, tone }) => <div key={tone} data-tone={tone}>
              <strong>{label}</strong>
              <span>{index == null ? "未检测到" : `#${index.toLocaleString()} · ${sampleTime(index, rate)}${index < start || index > last ? " · 窗口外" : ""}`}</span>
            </div>)}
          </div>
          <div className="wave-3d-legend">
            <span><i style={{ background: "#165DFF" }} />原波</span>
            <span><i style={{ background: "#E11D48" }} />d1 高频 / 波头</span>
            <span><i style={{ background: "#6366F1" }} />d2 / 卡尺 B</span>
            <span><i style={{ background: "#0891B2" }} />d3 / 卡尺 A</span>
            <span className="wave-3d-tip">拖动平移 · 斜视可旋转 · 滚轮缩放</span>
          </div>
        </div>
      )}
    </div>
  );
}
