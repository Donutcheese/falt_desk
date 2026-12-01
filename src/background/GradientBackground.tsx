import { useEffect, useLayoutEffect, useRef } from "react";
// 只取真正用到的符号：整包 `import * as THREE` 会把 WebGLRenderer 的整套依赖
// （含后处理、材质、几何体工具链）都留在首包，实测占首包七成以上。
import {
  Mesh,
  OrthographicCamera,
  PlaneGeometry,
  Scene as ThreeScene,
  ShaderMaterial,
  Vector2,
  WebGLRenderer,
  type Camera,
} from "three";
import { FRAGMENT_SHADER, MOTION_MS, VERTEX_SHADER, panAt, shouldKeepDrawing } from "./motion";
import { LOW_PERF } from "../features/ningxia-map/perf";

type Props = {
  pan: [number, number];
  dark: boolean;
  motion: boolean;
  reduced: boolean;
  idleMotion?: boolean;
};

type Scene = {
  renderer: WebGLRenderer;
  material: ShaderMaterial;
  scene: ThreeScene;
  camera: Camera;
  frame: number;
  target: [number, number];
  timer: number;
};

export function GradientBackground({ pan, dark, motion, reduced, idleMotion = true }: Props) {
  const sceneRef = useRef<Scene | null>(null);
  const panRef = useRef<[number, number]>(pan);

  useLayoutEffect(() => {
    const canvas = document.getElementById("background") as HTMLCanvasElement | null;
    if (!canvas) return undefined;
    let renderer: WebGLRenderer;
    try {
      renderer = new WebGLRenderer({
        canvas,
        antialias: false,
        alpha: false,
        powerPreference: "low-power",
        preserveDrawingBuffer: true,
      });
    } catch {
      canvas.hidden = true;
      return undefined;
    }
    const weak = navigator.hardwareConcurrency > 0 && navigator.hardwareConcurrency <= 2;
    const pixelRatio = Math.min(window.devicePixelRatio || 1, weak ? .65 : 1);
    renderer.setPixelRatio(pixelRatio);
    renderer.setSize(window.innerWidth, window.innerHeight, false);
    canvas.dataset.pixelRatio = String(renderer.getPixelRatio());
    canvas.dataset.creates = String(Number(canvas.dataset.creates || "0") + 1);
    const scene = new ThreeScene();
    const camera = new OrthographicCamera(-1, 1, 1, -1, 0, 2);
    camera.position.z = 1;
    const geometry = new PlaneGeometry(2, 2);
    const material = new ShaderMaterial({
      depthTest: false,
      depthWrite: false,
      toneMapped: false,
      uniforms: {
        pan: { value: new Vector2(pan[0], pan[1]) },
        dark: { value: dark ? 1 : 0 },
        time: { value: 0 },
      },
      vertexShader: VERTEX_SHADER,
      fragmentShader: FRAGMENT_SHADER,
    });
    scene.add(new Mesh(geometry, material));
    renderer.render(scene, camera);
    const holder: Scene = { renderer, material, scene, camera, frame: 0, timer: 0, target: [pan[0], pan[1]] };
    sceneRef.current = holder;
    const onResize = () => {
      if (canvas.hidden) return;
      const nextRatio = Math.min(window.devicePixelRatio || 1, weak ? .65 : 1);
      renderer.setPixelRatio(nextRatio);
      renderer.setSize(window.innerWidth, window.innerHeight, false);
      canvas.dataset.pixelRatio = String(renderer.getPixelRatio());
      renderer.render(scene, camera);
    };
    const onLost = (event: Event) => {
      event.preventDefault();
      cancelAnimationFrame(holder.frame);
      window.clearTimeout(holder.timer);
      holder.frame = 0;
      canvas.hidden = true;
    };
    const observer = new ResizeObserver(onResize);
    observer.observe(document.documentElement);
    window.addEventListener("resize", onResize);
    canvas.addEventListener("webglcontextlost", onLost);
    const tracker = window as Window & {
      __bgCreates?: number;
      __bgDisposes?: number;
      __bgListeners?: number;
      __bgDisposedParts?: string;
    };
    tracker.__bgCreates = (tracker.__bgCreates || 0) + 1;
    tracker.__bgListeners = (tracker.__bgListeners || 0) + 3;
    return () => {
      cancelAnimationFrame(holder.frame);
      window.clearTimeout(holder.timer);
      holder.frame = 0;
      observer.disconnect();
      window.removeEventListener("resize", onResize);
      canvas.removeEventListener("webglcontextlost", onLost);
      tracker.__bgListeners = (tracker.__bgListeners || 0) - 3;
      tracker.__bgDisposes = (tracker.__bgDisposes || 0) + 1;
      geometry.dispose();
      material.dispose();
      renderer.dispose();
      tracker.__bgDisposedParts = "geometry,material,renderer";
      sceneRef.current = null;
    };
  }, []);

  useEffect(() => {
    const holder = sceneRef.current;
    const fallback = document.getElementById("gradient-fallback");
    fallback?.style.setProperty("--pan-x", String(pan[0]));
    fallback?.style.setProperty("--pan-y", String(pan[1]));
    if (fallback) fallback.dataset.motion = motion && !reduced ? "1" : "0";
    if (!holder) return undefined;
    holder.material.uniforms.dark.value = dark ? 1 : 0;
    holder.target = [pan[0], pan[1]];
    const from: [number, number] = [panRef.current[0], panRef.current[1]];
    const started = performance.now();
    cancelAnimationFrame(holder.frame);
    window.clearTimeout(holder.timer);
    const canvas = holder.renderer.domElement;
    // 低性能模式：背景渐变只在切页时画一次终态，不再做漂移动画。
    // 这张 canvas 是全屏的，软件渲染下每 80ms 重绘一次就足够吃掉半个核。
    const drift = !LOW_PERF && motion && !reduced && idleMotion && !(navigator.hardwareConcurrency > 0 && navigator.hardwareConcurrency <= 2);
    const snapToTarget = () => {
      if (canvas.hidden) return;
      panRef.current = [pan[0], pan[1]];
      (holder.material.uniforms.pan.value as Vector2).set(pan[0], pan[1]);
      holder.renderer.render(holder.scene, holder.camera);
      canvas.dataset.panX = pan[0].toFixed(4);
      canvas.dataset.panY = pan[1].toFixed(4);
      canvas.dataset.idle = "1";
      holder.frame = 0;
    };
    const onVisibility = () => {
      if (canvas.hidden) return;
      if (document.hidden) {
        cancelAnimationFrame(holder.frame);
        window.clearTimeout(holder.timer);
        holder.frame = 0;
        canvas.dataset.idle = "0";
        return;
      }
      snapToTarget();
      if (drift) holder.frame = requestAnimationFrame(draw);
    };
    document.addEventListener("visibilitychange", onVisibility);
    const tracker = window as Window & { __bgListeners?: number };
    tracker.__bgListeners = (tracker.__bgListeners || 0) + 1;
    const dropVisibility = () => {
      document.removeEventListener("visibilitychange", onVisibility);
      tracker.__bgListeners = (tracker.__bgListeners || 0) - 1;
    };
    let frames = Number(canvas.dataset.frames || "0");
    const draw = (now: number) => {
      if (canvas.hidden || document.hidden) { holder.frame = 0; return; }
      const effective = !LOW_PERF && motion && !reduced;
      const elapsed = effective ? now - started : MOTION_MS;
      const next = panAt(from, pan, elapsed, effective);
      panRef.current = next;
      (holder.material.uniforms.pan.value as Vector2).set(next[0], next[1]);
      holder.material.uniforms.time.value = motion && !reduced ? now / 1000 : 0;
      holder.renderer.render(holder.scene, holder.camera);
      frames += 1;
      canvas.dataset.frames = String(frames);
      canvas.dataset.panX = next[0].toFixed(4);
      canvas.dataset.panY = next[1].toFixed(4);
      const keep = shouldKeepDrawing(elapsed, effective, next, pan);
      canvas.dataset.idle = keep ? "0" : "1";
      if (keep) holder.frame = requestAnimationFrame(draw);
      else if (drift) holder.timer = window.setTimeout(() => { holder.frame = requestAnimationFrame(draw); }, 80);
      else holder.frame = 0;
    };
    if (!document.hidden && !canvas.hidden) holder.frame = requestAnimationFrame(draw);
    return () => {
      cancelAnimationFrame(holder.frame);
      window.clearTimeout(holder.timer);
      holder.frame = 0;
      dropVisibility();
    };
  }, [pan[0], pan[1], dark, motion, reduced, idleMotion]);

  return null;
}
