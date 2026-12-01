import { Group, Vector2, type Mesh } from "three";
import { Line2 } from "three/examples/jsm/lines/Line2.js";
import { LineGeometry } from "three/examples/jsm/lines/LineGeometry.js";
import { LineMaterial } from "three/examples/jsm/lines/LineMaterial.js";
import { classifyBoundaryRings, projectAdministrative, type TerrainSpan } from "./adminProjection.ts";
import { groundBoundary } from "./groundBoundary.ts";

export type AdminLineSet = { group: Group; materials: LineMaterial[] };

/** 宽线。内部市界用钢蓝高亮，省外轮廓更深一档；蓝色与沙盘的暖黄底色对比最强，运维一眼能分清辖区。 */
export function createAdminLines(span: TerrainSpan, heightAt: (x: number, z: number) => number, resolution: Vector2, surface?: Mesh | null): AdminLineSet {
  const paths = classifyBoundaryRings();
  const group = new Group();
  group.name = "admin-boundaries";
  const materials: LineMaterial[] = [];
  let misses = 0, samples = 0;
  const coverage: Record<string, { samples: number; misses: number }> = {};
  const add = (kind: string, pathsToDraw: typeof paths.internal, color: number, width: number, lift: number, display = true) => {
    const measured = { samples: 0, misses: 0 };
    const material = new LineMaterial({ color, linewidth: width, transparent: true, opacity: 0.95, depthWrite: false });
    material.resolution.copy(resolution);
    if (display) materials.push(material);
    for (const path of pathsToDraw) {
      const grounded = groundBoundary(path.map(point => projectAdministrative(point[0], point[1], span)), heightAt, lift);
      misses += grounded.misses; samples += grounded.samples;
      measured.misses += grounded.misses; measured.samples += grounded.samples;
      if (!display) continue;
      for (const positions of grounded.segments) {
        const geometry = new LineGeometry();
        geometry.setPositions(positions);
        const line = new Line2(geometry, material);
        line.computeLineDistances();
        group.add(line);
      }
    }
    coverage[kind] = measured;
    if (!display) material.dispose();
  };
  add("internal", paths.internal, 0x2e8bc7, 3.2, 0.07);
  add("outer", paths.outer, 0x1a547a, 3.6, 0.09, !surface);
  // v0.3.3：开放边不再描青色轮廓线；侧壁由 shapeRelief 奶油裙边承接。
  group.userData.coverage = { misses, samples, validFraction: samples ? (samples - misses) / samples : 0, byKind: coverage, outerDisplay: surface ? "terrain-open-mesh-boundary" : "geojson-grounded" };
  // 共享原线几何，只增加稀疏移动亮段；底层完整市界始终可见。
  const baseLines = group.children.filter(object => object instanceof Line2);
  const flow = new LineMaterial({ color: 0x9be7f5, linewidth: 1.8, dashed: true, dashSize: 0.55, gapSize: 22, transparent: true, opacity: 0.55, depthWrite: false, toneMapped: false });
  flow.resolution.copy(resolution);
  flow.userData.flowing = true;
  materials.push(flow);
  for (const object of baseLines) {
    const line = object as Line2;
    const highlight = new Line2(line.geometry, flow);
    highlight.position.y = 0.025;
    group.add(highlight);
  }
  return { group, materials };
}
