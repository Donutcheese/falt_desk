import { useEffect, useRef } from "react";
import { CatmullRomCurve3, Color, Group, Mesh, MeshPhysicalMaterial, PerspectiveCamera, PMREMGenerator, Scene, TubeGeometry, Vector3, WebGLRenderer } from "three";
import { RoomEnvironment } from "three/examples/jsm/environments/RoomEnvironment.js";

/** 本地生成玻璃波形雕塑，不是设备数据，不依赖网络贴图。仅响应尺寸与指针绘制。 */
export function GlassWaveSculpture() {
  const canvas = useRef<HTMLCanvasElement>(null);
  useEffect(() => {
    const element = canvas.current;
    if (!element) return;
    let renderer: WebGLRenderer;
    try { renderer = new WebGLRenderer({ canvas: element, alpha: true, antialias: true, powerPreference: "low-power" }); } catch { return; }
    renderer.setPixelRatio(Math.min(devicePixelRatio || 1, 2));
    const scene = new Scene();
    const camera = new PerspectiveCamera(33, 1, .1, 50); camera.position.set(0, .1, 10);
    const generator = new PMREMGenerator(renderer);
    const room = new RoomEnvironment();
    const environment = generator.fromScene(room, .035);
    scene.environment = environment.texture;
    const group = new Group(); scene.add(group); group.rotation.set(-.16, -.22, -.1);
    const geometries: TubeGeometry[] = [], materials: MeshPhysicalMaterial[] = [];
    for (let layer = 0; layer < 3; layer++) {
      const curve = new CatmullRomCurve3(Array.from({ length: 100 }, (_, index) => {
        const x = index / 99 * 7 - 3.5;
        const pulse = Math.exp(-x * x * 1.4) * Math.sin(x * 4.5 + layer * .34);
        return new Vector3(x, pulse * 1.15 + (layer - 1) * .38, (layer - 1) * .32);
      }));
      const geometry = new TubeGeometry(curve, 180, .095, 10, false);
      const material = new MeshPhysicalMaterial({ color: new Color(["#7cb8e2", "#c5b6e7", "#8accc7"][layer]), metalness: .12, roughness: .12, transmission: .72, thickness: .55, ior: 1.45, clearcoat: 1, clearcoatRoughness: .08 });
      geometries.push(geometry); materials.push(material); group.add(new Mesh(geometry, material));
    }
    const draw = () => { const rect = element.getBoundingClientRect(); if (!rect.width || !rect.height) return; renderer.setSize(rect.width, rect.height, false); camera.aspect = rect.width / rect.height; camera.updateProjectionMatrix(); renderer.render(scene, camera); };
    const reduced = window.matchMedia("(prefers-reduced-motion: reduce)");
    let frame = 0;
    const move = (event: PointerEvent) => { if (reduced.matches) return; const rect = element.getBoundingClientRect(); group.rotation.y = -.22 + ((event.clientX - rect.left) / rect.width - .5) * .25; if (!frame) frame = requestAnimationFrame(() => { frame = 0; draw(); }); };
    const observer = new ResizeObserver(draw); observer.observe(element); element.addEventListener("pointermove", move); draw();
    return () => { cancelAnimationFrame(frame); observer.disconnect(); element.removeEventListener("pointermove", move); geometries.forEach(g => g.dispose()); materials.forEach(m => m.dispose()); environment.dispose(); room.dispose(); generator.dispose(); renderer.dispose(); };
  }, []);
  return <canvas className="glass-wave-sculpture" ref={canvas} aria-hidden="true" />;
}
