import { BufferGeometry, Group, type Mesh, type Object3D } from "three";

/** 烘焙现有世界矩阵，保持实际几何位置不变，并给后续叠加层提供单位矩阵根。 */
export function normalizeTerrain(root: Object3D): Group {
  root.updateMatrixWorld(true);
  const flat = new Group();
  const meshes: Mesh[] = [];
  const originals = new Set<BufferGeometry>();
  root.traverse(object => {
    const mesh = object as Mesh;
    if (!mesh.isMesh) return;
    originals.add(mesh.geometry);
    mesh.geometry = mesh.geometry.clone().applyMatrix4(mesh.matrixWorld);
    mesh.geometry.computeBoundingBox();
    mesh.geometry.computeBoundingSphere();
    meshes.push(mesh);
  });
  for (const mesh of meshes) {
    mesh.position.set(0, 0, 0); mesh.quaternion.identity(); mesh.scale.set(1, 1, 1);
    mesh.matrix.identity(); mesh.matrixAutoUpdate = true;
    flat.add(mesh);
  }
  originals.forEach(geometry => geometry.dispose());
  flat.updateMatrixWorld(true);
  return flat;
}
