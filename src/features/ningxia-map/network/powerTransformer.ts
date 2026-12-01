import { Box3, BufferGeometry, Color, Float32BufferAttribute, Group, Matrix4, Mesh, MeshToonMaterial, Vector3 } from 'three';
import { MAP_THEME } from '../terrain/theme.ts';
import { sandboxGradientMap } from '../terrain/toonGradient.ts';
import { TRANSFORMER_DATA } from './transformerData.ts';

const GRADIENT = sandboxGradientMap();
const TOON = new MeshToonMaterial({
  vertexColors: true,
  gradientMap: GRADIENT,
  emissive: new Color(MAP_THEME.steelBlue),
  emissiveIntensity: 0.08,
});

/** CC0 主变，保留设备结构，去贴图并改成统一的蓝白卡通材质。 */
export function createPowerTransformer(): Group {
  const data = TRANSFORMER_DATA as unknown as { meshes: { positions: number[]; indices: number[] }[][]; nodes: { mesh?: number; children?: number[]; matrix?: number[]; translation?: number[]; rotation?: number[]; scale?: number[] }[]; roots: number[] };
  const node = (index: number): Group => {
    const spec = data.nodes[index]!;
    const group = new Group();
    if (spec.matrix) group.applyMatrix4(new Matrix4().fromArray(spec.matrix));
    if (spec.translation) group.position.fromArray(spec.translation);
    if (spec.rotation) group.quaternion.fromArray(spec.rotation);
    if (spec.scale) group.scale.fromArray(spec.scale);
    if (spec.mesh !== undefined) for (const part of data.meshes[spec.mesh]!) {
      const geometry = new BufferGeometry();
      geometry.setAttribute('position', new Float32BufferAttribute(part.positions, 3));
      geometry.setIndex(part.indices);
      group.add(new Mesh(geometry, TOON));
    }
    for (const child of spec.children ?? []) group.add(node(child));
    return group;
  };
  const source = new Group();
  for (const index of data.roots) source.add(node(index));
  source.updateMatrixWorld(true);
  const bounds = new Box3().setFromObject(source);
  const size = bounds.getSize(new Vector3());
  const scale = 1.65 / Math.max(size.x, size.z);
  const result = new Group();
  const blue = new Color(MAP_THEME.steelBlue);
  const white = new Color(MAP_THEME.enamel);
  source.traverse(object => {
    const mesh = object as Mesh;
    if (!mesh.isMesh) return;
    const geometry = mesh.geometry;
    geometry.applyMatrix4(mesh.matrixWorld);
    const p = geometry.getAttribute('position');
    const colors = new Float32Array(p.count * 3);
    for (let i = 0; i < p.count; i++) {
      const color = p.getY(i) > bounds.min.y + size.y * .6 ? white : blue;
      colors.set([color.r, color.g, color.b], i * 3);
    }
    geometry.setAttribute('color', new Float32BufferAttribute(colors, 3));
    geometry.translate(-(bounds.min.x + bounds.max.x) / 2, -bounds.min.y, -(bounds.min.z + bounds.max.z) / 2);
    geometry.scale(scale, scale, scale);
    geometry.computeVertexNormals();
    result.add(new Mesh(geometry, TOON));
  });
  return result;
}
