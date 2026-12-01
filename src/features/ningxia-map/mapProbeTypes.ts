/** 沙盘运行时只读探针快照（`window.__ningxiaMapProbe`）。 */
export type MapProbe = {
  phase: string;
  userPaused: boolean;
  tourRunning: boolean;
  pixelRatio: number;
  width: number;
  height: number;
  triangles: number;
  calls: number;
  geometries: number;
  textures: number;
  frameMs: number;
  gpu: string;
  shell: string;
  samples: number;
  rendererCreations: number;
  box: [number, number, number] | null;
  camera: [number, number, number] | null;
  frameP50: number;
  frameP95: number;
  frameMax: number;
  elapsed: number;
  animating: boolean;
  pan: number;
  yaw: number;
  pitchOffset: number;
  administrativeCoverage: unknown;
  rootMatrix: number[] | null;
  labelAnchors: { code: unknown; position: number[] }[];
  networkPicks: { kind: string; id: string; x: number; y: number }[];
  /** 走廊展示类型计数（overhead / cable），供视觉与回归验收确认地缆确实存在。 */
  corridorKinds: Record<string, number>;
};
