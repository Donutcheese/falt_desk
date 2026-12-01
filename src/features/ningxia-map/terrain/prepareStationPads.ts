import { type Mesh } from 'three';
import { ACTIVE_STATIONS as NETWORK_STATIONS } from '../network/activeNetwork.ts';
import { projectAdministrative } from '../labels/adminProjection.ts';
import { createSurfaceSampler } from './surfaceSampler.ts';

/** 展示用整地：中心平整、外圈平滑过渡，不改原始 GLB。 */
export function prepareStationPads(surface: Mesh): void {
  surface.geometry.computeBoundingBox();
  const box = surface.geometry.boundingBox!;
  const heightAt = createSurfaceSampler(surface);
  const pads = NETWORK_STATIONS.map(s => {
    const p = projectAdministrative(s.lon,s.lat,{minX:box.min.x,maxX:box.max.x,minZ:box.min.z,maxZ:box.max.z});
    return {...p,y:heightAt(p.x,p.z)};
  }).filter(p => Number.isFinite(p.y));
  const positions = surface.geometry.getAttribute('position');
  for (let i=0;i<positions.count;i++) {
    const x=positions.getX(i), z=positions.getZ(i);
    let nearest = Infinity, target=positions.getY(i);
    for (const pad of pads) {
      const d=Math.hypot(x-pad.x,z-pad.z);
      if (d<nearest) {nearest=d;target=pad.y;}
    }
    if (nearest>4.5) continue;
    const t=Math.max(0,Math.min(1,(nearest-2.8)/1.7));
    const blend=t*t*(3-2*t);
    positions.setY(i,target*(1-blend)+positions.getY(i)*blend);
  }
  positions.needsUpdate=true;
  surface.geometry.computeVertexNormals(); surface.geometry.computeBoundingBox(); surface.geometry.computeBoundingSphere();
}
