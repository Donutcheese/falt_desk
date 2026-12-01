import fs from "fs";
import { Group, Mesh } from "three";
import { GLTFLoader } from "three/examples/jsm/loaders/GLTFLoader.js";
import { paintTerrain } from "../src/features/ningxia-map/terrain/colorTerrain.ts";
import { normalizeTerrain } from "../src/features/ningxia-map/terrain/normalizeTerrain.ts";
import { shapeRelief } from "../src/features/ningxia-map/terrain/shapeRelief.ts";
import { prepareStationPads } from "../src/features/ningxia-map/terrain/prepareStationPads.ts";
import { MAP_THEME } from "../src/features/ningxia-map/terrain/theme.ts";

function spikeScan(geometry, filter) {
  const pos = geometry.getAttribute("position");
  const idx = geometry.getIndex();
  const out = [];
  for (let t = 0; t < idx.count; t += 3) {
    const ia = idx.getX(t), ib = idx.getX(t + 1), ic = idx.getX(t + 2);
    const pts = [ia, ib, ic].map((i) => ({ x: pos.getX(i), y: pos.getY(i), z: pos.getZ(i) }));
    const mx = (pts[0].x + pts[1].x + pts[2].x) / 3;
    const my = (pts[0].y + pts[1].y + pts[2].y) / 3;
    const mz = (pts[0].z + pts[1].z + pts[2].z) / 3;
    if (filter && !filter(mx, my, mz)) continue;
    const edges = [
      Math.hypot(pts[1].x - pts[0].x, pts[1].y - pts[0].y, pts[1].z - pts[0].z),
      Math.hypot(pts[2].x - pts[1].x, pts[2].y - pts[1].y, pts[2].z - pts[1].z),
      Math.hypot(pts[0].x - pts[2].x, pts[0].y - pts[2].y, pts[0].z - pts[2].z),
    ];
    const maxE = Math.max(...edges);
    const minE = Math.min(...edges);
    if (maxE > 1.5 && maxE / (minE || 1e-9) > 6) {
      out.push({ maxE, minE, mx, my, mz, pts, ratio: maxE / minE });
    }
  }
  out.sort((a, b) => b.maxE - a.maxE);
  return out;
}

const bytes = fs.readFileSync("public/assets/ningxia-map/ningxia_terrain_v2.glb");
const gltf = await new Promise((resolve, reject) =>
  new GLTFLoader().parse(bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength), "", resolve, reject),
);
let scene = gltf.scene;
const painted = paintTerrain(scene);
scene = normalizeTerrain(scene);
let surface = painted.surface;
scene.traverse((o) => {
  if (o.isMesh && o.userData?.role === "surface") surface = o;
});
if (!surface) throw new Error("no surface");
surface.geometry.computeBoundingBox();
const bb = surface.geometry.boundingBox;
console.log("bbox after normalize", bb.min.x, bb.max.x, bb.min.y, bb.max.y, bb.min.z, bb.max.z);

const sw = (mx, my, mz) => mx < bb.min.x + (bb.max.x - bb.min.x) * 0.35 && mz < bb.min.z + (bb.max.z - bb.min.z) * 0.55;
const rawClone = surface.geometry.clone();
console.log("RAW spikes SW", spikeScan(rawClone, sw).slice(0, 8));

const s2 = surface.geometry.clone();
const m2 = new Mesh(s2);
m2.userData.role = "surface";
const plinth = new Mesh();
plinth.userData.role = "plinth";
shapeRelief(new Group().add(m2, plinth), m2, MAP_THEME.heightExaggeration);
console.log("after shapeRelief SW", spikeScan(m2.geometry, sw).slice(0, 12));
prepareStationPads(m2);
console.log("after pads SW", spikeScan(m2.geometry, sw).slice(0, 12));
