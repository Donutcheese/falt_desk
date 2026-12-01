import { useEffect, useRef, useState } from "react";
import { BufferGeometry, Float32BufferAttribute, Line, LineBasicMaterial, OrthographicCamera, Scene, WebGLRenderer } from "three";

/** 波形走正交投影，坐标与上层 SVG 网格逐点一致。 */
export function WaveTrace({ points }: { points: string }) {
  const host = useRef<HTMLDivElement>(null);
  const [ready, setReady] = useState(false);
  const paint = useRef<((points: string) => void) | null>(null);
  useEffect(() => {
    const element = host.current;
    if (!element) return;
    let renderer: WebGLRenderer;
    try { renderer = new WebGLRenderer({ alpha: true, antialias: true }); } catch { return; }
    const scene = new Scene();
    const camera = new OrthographicCamera(0, 1000, 0, 164, .1, 10);
    camera.position.z = 1;
    const material = new LineBasicMaterial({ color: getComputedStyle(element).color });
    const line = new Line(new BufferGeometry(), material);
    scene.add(line);
    renderer.setPixelRatio(Math.min(window.devicePixelRatio, 2));
    element.appendChild(renderer.domElement);
    function render() {
      if (!element) return;
      renderer.setSize(element.clientWidth, element.clientHeight, false);
      material.color.setStyle(getComputedStyle(element).color);
      renderer.render(scene, camera);
    }
    paint.current = data => {
      const positions = data.split(" ").filter(Boolean).flatMap(point => [...point.split(",").map(Number), 0]);
      line.geometry.dispose();
      line.geometry = new BufferGeometry();
      line.geometry.setAttribute("position", new Float32BufferAttribute(positions, 3));
      render();
    };
    const observer = new ResizeObserver(render);
    observer.observe(element);
    const theme = new MutationObserver(render);
    theme.observe(document.body, { attributes: true, attributeFilter: ["class"] });
    const lost = () => setReady(false);
    renderer.domElement.addEventListener("webglcontextlost", lost);
    setReady(true);
    return () => {
      paint.current = null;
      observer.disconnect(); theme.disconnect();
      renderer.domElement.removeEventListener("webglcontextlost", lost);
      line.geometry.dispose(); material.dispose(); renderer.dispose();
      renderer.domElement.remove();
    };
  }, []);
  useEffect(() => { paint.current?.(points); }, [points, ready]);
  return <>
    <foreignObject x="0" y="0" width="1000" height="164" pointerEvents="none"><div className="manual-wave-gl" ref={host} /></foreignObject>
    {!ready && <polyline points={points} fill="none" stroke="currentColor" strokeWidth="1.3" />}
  </>;
}
