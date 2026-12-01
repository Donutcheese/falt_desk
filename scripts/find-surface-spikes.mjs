import fs from "fs";
import { Group, Mesh } from "three";
import { GLTFLoader } from "three/examples/jsm/loaders/GLTFLoader.js";
import { paintTerrain } from "../src/features/ningxia-map/terrain/colorTerrain.ts";
import { normalizeTerrain } from "../src/features/ningxia-map/terrain/normalizeTerrain.ts";
import { shapeRelief } from "../src/features/ningxia-map/terrain/shapeRelief.ts";
import { MAP_THEME } from "../src/features/ningxia-map/terrain/theme.ts";

function analyzeSurface(label, geometry) {
  const pos = geometry.getAttribute("position");
  const idx = geometry.getIndex();
  const spikes = [];
  for (let t = 0; t < idx.count; t += 3) {
    const ia = idx.getX(t), ib = idx.getX(t + 1), ic = idx.getX(t + 2);
    const ax = pos.getX(ia), ay = pos.getY(ia), az = pos.getZ(ia);
    const bx = pos.getX(ib), by = pos.getY(ib), bz = pos.getZ(ib);
    const cx = pos.getX(ic), cy = pos.getY(ic), cz = pos.getZ(ic);
    const e01 = Math.hypot(bx - ax, by - ay, bz - az);
    const e12 = Math.hypot(cx - bx, cy - by, cz - bz);
    const e20 = Math.hypot(ax - cx, ay - cy, az - cz);
    const maxE = Math.max(e01, e12, e20);
    const mx = (ax + bx + cx) / 3, my = (ay + by + cy) / 3, mz = (az + bz + cz) / 3;
    const minE = Math.min(e01, e12, e20);
    if (maxE > 2 && maxE / (minE || 1e-9) > 8) {
      spikes.push({ maxE, minE, mx, my, mz, ia, ib, ic, ratio: maxE / minE });
    }
  }
  spikes.sort((a, b) => b.maxE - a.maxE);
  console.log(`\n=== ${label} spikes>2 aspect>8: ${spikes.length}`);
  for (const s of spikes.slice(0, 12)) {
    console.log(
      `  maxE=${s.maxE.toFixed(3)} ratio=${s.ratio.toFixed(1)} cen=(${s.mx.toFixed(2)},${s.my.toFixed(2)},${s.mz.toFixed(2)})`,
    );
  }
  return spikes;
}

const bytes = fs.readFileSync("public/assets/ningxia-map/ningxia_terrain_v2.glb");
const gltf = await new Promise((resolve, reject) =>
  new GLTFLoader().parse(bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength), "", resolve, reject),
);

let surfaceMesh = null;
gltf.scene.traverse((o) => {
  if (o.isMesh && o.name.includes("-1-")) surfaceMesh = o;
});

const raw = surfaceMesh.geometry.clone();
analyzeSurface("RAW GLB", raw);

const painted = paintTerrain(gltf.scene);
const flat = normalizeTerrain(gltf.scene);
let surface = null;
flat.traverse((o) => {
  if (o.isMesh && o.userData?.role === "surface") surface = new Mesh(o.geometry.clone());
});
if (!surface) {
  flat.traverse((o) => {
    if (o.isMesh && o.name.includes("-1-")) surface = new Mesh(o.geometry.clone());
  });
}
const plinth = new Mesh();
plinth.userData.role = "plinth";
surface.userData.role = "surface";
shapeRelief(new Group().add(surface, plinth), surface, MAP_THEME.heightExaggeration);
analyzeSurface("AFTER shapeRelief", surface.geometry);
