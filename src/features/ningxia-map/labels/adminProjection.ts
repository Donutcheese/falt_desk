import { NINGXIA_CITY_RINGS } from "./ningxiaCityRings.ts";
import { ADMIN_REGISTRATION } from "./registration.ts";

export type TerrainSpan = { minX: number; maxX: number; minZ: number; maxZ: number };
export type GeoBounds = { lonMin: number; lonMax: number; latMin: number; latMax: number };
export type LonLat = readonly [number, number];

/** 数据范围仅作核查，运行投影使用已记录的轮廓配准。 */
export function ningxiaGeoBounds(cities = NINGXIA_CITY_RINGS.cities): GeoBounds {
  let lonMin = Infinity;
  let lonMax = -Infinity;
  let latMin = Infinity;
  let latMax = -Infinity;
  for (const city of cities) {
    for (const ring of city.rings) {
      for (const point of ring.points) {
        const lon = point[0];
        const lat = point[1];
        if (lon < lonMin) lonMin = lon;
        if (lon > lonMax) lonMax = lon;
        if (lat < latMin) latMin = lat;
        if (lat > latMax) latMax = lat;
      }
    }
  }
  return { lonMin, lonMax, latMin, latMax };
}

export function projectAdministrative(lon: number, lat: number, _span?: TerrainSpan, _bounds?: GeoBounds): { x: number; z: number } {
  const r = ADMIN_REGISTRATION;
  const east = (lon - r.origin[0]) * r.cosLatitude;
  const north = lat - r.origin[1];
  const c = Math.cos(r.angleRadians), s = Math.sin(r.angleRadians);
  return {
    x: r.scale * (c * east - s * north) + r.translationXY[0],
    z: -(r.scale * (s * east + c * north) + r.translationXY[1]),
  };
}

function pointKey(point: LonLat): string {
  return `${point[0].toFixed(6)},${point[1].toFixed(6)}`;
}

function edgeKey(a: LonLat, b: LonLat): string {
  const left = pointKey(a);
  const right = pointKey(b);
  return left < right ? `${left}|${right}` : `${right}|${left}`;
}

export type BoundaryPaths = { internal: LonLat[][]; outer: LonLat[][] };

/** 外环与内环都参与；相邻市界只保留一条。出现一次的是省外轮廓。 */
export function classifyBoundaryRings(cities = NINGXIA_CITY_RINGS.cities): BoundaryPaths {
  const count = new Map<string, { n: number; a: LonLat; b: LonLat }>();
  for (const city of cities) {
    for (const ring of city.rings) {
      const points = ring.points;
      for (let index = 0; index < points.length - 1; index += 1) {
        const a = points[index];
        const b = points[index + 1];
        if (!a || !b) continue;
        const key = edgeKey(a, b);
        if (pointKey(a) === pointKey(b)) continue;
        const found = count.get(key);
        if (found) found.n += 1;
        else count.set(key, { n: 1, a, b });
      }
    }
  }
  const internalEdges: Array<[LonLat, LonLat]> = [];
  const outerEdges: Array<[LonLat, LonLat]> = [];
  for (const edge of count.values()) {
    if (edge.n >= 2) internalEdges.push([edge.a, edge.b]);
    else outerEdges.push([edge.a, edge.b]);
  }
  return { internal: chainEdges(internalEdges), outer: chainEdges(outerEdges) };
}

function chainEdges(edges: Array<[LonLat, LonLat]>): LonLat[][] {
  const unused = edges.map((edge) => [...edge] as [LonLat, LonLat]);
  const paths: LonLat[][] = [];
  while (unused.length) {
    const first = unused.pop();
    if (!first) break;
    const path = [first[0], first[1]];
    let grew = true;
    while (grew) {
      grew = false;
      const head = path[0];
      const tail = path[path.length - 1];
      if (!head || !tail) break;
      for (let index = unused.length - 1; index >= 0; index -= 1) {
        const edge = unused[index];
        if (!edge) continue;
        const [a, b] = edge;
        if (pointKey(a) === pointKey(tail)) {
          path.push(b);
          unused.splice(index, 1);
          grew = true;
          break;
        }
        if (pointKey(b) === pointKey(tail)) {
          path.push(a);
          unused.splice(index, 1);
          grew = true;
          break;
        }
        if (pointKey(b) === pointKey(head)) {
          path.unshift(a);
          unused.splice(index, 1);
          grew = true;
          break;
        }
        if (pointKey(a) === pointKey(head)) {
          path.unshift(b);
          unused.splice(index, 1);
          grew = true;
          break;
        }
      }
    }
    if (path.length >= 2) paths.push(path);
  }
  return paths;
}
