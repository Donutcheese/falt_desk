import {
  Matrix4,
  PerspectiveCamera,
  Raycaster,
  Vector2,
  Vector3,
  type BufferGeometry,
  type Material,
  type Mesh,
  type Object3D,
  type WebGLRenderer,
} from "three";
import type { MapProbe } from "../mapProbeTypes.ts";

/** 正式构建默认关闭；仅 `VITE_NX_TERRAIN_DIAG_EXPORT=true` 时启用导出入口。 */
export function isTerrainDiagExportEnabled(): boolean {
  return import.meta.env?.VITE_NX_TERRAIN_DIAG_EXPORT === "true";
}

export const TERRAIN_DIAG_SCHEMA_VERSION = 1 as const;

/** 官方 1920×1080 window-frame 采样点（与人工截图坐标系一致）。 */
export const DEFAULT_FRAME_PROBE_POINTS = [
  { id: "sw_residual_343_808", frameX: 343, frameY: 808, note: "官方残余灰缝近邻" },
  { id: "sw_residual_342_807", frameX: 342, frameY: 807 },
  { id: "sw_residual_344_805", frameX: 344, frameY: 805 },
  { id: "sw_roi_origin_225_760", frameX: 225, frameY: 760, note: "官方 crop 左上" },
] as const;

export type WindowFramePoint = { id: string; frameX: number; frameY: number; note?: string };

export type CanvasMapping = {
  windowFrame: [number, number];
  boundingClientRect: { left: number; top: number; width: number; height: number };
  canvasCss: [number, number];
  ndc: [number, number];
  insideCanvas: boolean;
};

/** 将 window client 坐标映射到 canvas CSS 与 NDC（不修改相机/场景）。 */
export function mapWindowFrameToCanvas(
  frameX: number,
  frameY: number,
  canvas: HTMLCanvasElement,
): CanvasMapping {
  const rect = canvas.getBoundingClientRect();
  const canvasCss: [number, number] = [frameX - rect.left, frameY - rect.top];
  const insideCanvas =
    canvasCss[0] >= 0 && canvasCss[1] >= 0 && canvasCss[0] <= rect.width && canvasCss[1] <= rect.height;
  const ndc: [number, number] = [
    (canvasCss[0] / Math.max(rect.width, 1)) * 2 - 1,
    -(canvasCss[1] / Math.max(rect.height, 1)) * 2 + 1,
  ];
  return {
    windowFrame: [frameX, frameY],
    boundingClientRect: {
      left: Number(rect.left.toFixed(3)),
      top: Number(rect.top.toFixed(3)),
      width: Number(rect.width.toFixed(3)),
      height: Number(rect.height.toFixed(3)),
    },
    canvasCss: [Number(canvasCss[0].toFixed(3)), Number(canvasCss[1].toFixed(3))],
    ndc: [Number(ndc[0].toFixed(6)), Number(ndc[1].toFixed(6))],
    insideCanvas,
  };
}

function matrixToArray(matrix: Matrix4): number[] {
  return Array.from(matrix.elements).map((n) => Number(n.toFixed(6)));
}

function materialFlags(material: Material): {
  side: number;
  depthTest: boolean;
  depthWrite: boolean;
  polygonOffset: boolean;
  polygonOffsetFactor: number;
  polygonOffsetUnits: number;
  transparent: boolean;
} {
  return {
    side: material.side,
    depthTest: material.depthTest,
    depthWrite: material.depthWrite,
    polygonOffset: material.polygonOffset,
    polygonOffsetFactor: material.polygonOffsetFactor,
    polygonOffsetUnits: material.polygonOffsetUnits,
    transparent: material.transparent,
  };
}

function summarizeMesh(mesh: Mesh): {
  name: string;
  role: string;
  matrixWorld: number[];
  geometry: {
    positionCount: number;
    indexCount: number | null;
    boundingBox: [number, number, number, number, number, number] | null;
  };
  material: ReturnType<typeof materialFlags> | null;
} {
  mesh.updateMatrixWorld(true);
  const geom = mesh.geometry as BufferGeometry;
  geom.computeBoundingBox();
  const bb = geom.boundingBox;
  const mat = Array.isArray(mesh.material) ? mesh.material[0] : mesh.material;
  return {
    name: mesh.name || mesh.uuid.slice(0, 8),
    role: String(mesh.userData?.role ?? "unknown"),
    matrixWorld: matrixToArray(mesh.matrixWorld),
    geometry: {
      positionCount: geom.getAttribute("position")?.count ?? 0,
      indexCount: geom.getIndex()?.count ?? null,
      boundingBox: bb
        ? [
            Number(bb.min.x.toFixed(4)),
            Number(bb.min.y.toFixed(4)),
            Number(bb.min.z.toFixed(4)),
            Number(bb.max.x.toFixed(4)),
            Number(bb.max.y.toFixed(4)),
            Number(bb.max.z.toFixed(4)),
          ]
        : null,
    },
    material: mat ? materialFlags(mat) : null,
  };
}

export type TerrainRenderDiagnostic = {
  schemaVersion: typeof TERRAIN_DIAG_SCHEMA_VERSION;
  disclaimer: string;
  build: {
    head: string;
    viteMode: string;
    diagExportFlag: boolean;
    terrainAsset: string;
    capturedAtIso: string;
    capturedAtMs: number;
  };
  ready: {
    phase: string;
    datasetPhase: string | undefined;
    stableReady: boolean;
    tourPaused: boolean;
  };
  canvas: {
    clientWidth: number;
    clientHeight: number;
    devicePixelRatio: number;
    drawingBufferWidth: number;
    drawingBufferHeight: number;
    boundingClientRect: CanvasMapping["boundingClientRect"];
    windowInner: [number, number];
  };
  camera: {
    fov: number;
    aspect: number;
    near: number;
    far: number;
    position: [number, number, number];
    viewOffset: {
      enabled: boolean;
      fullWidth: number;
      fullHeight: number;
      offsetX: number;
      offsetY: number;
      width: number;
      height: number;
    } | null;
    matrixWorld: number[];
    matrixWorldInverse: number[];
    projectionMatrix: number[];
  } | null;
  meshes: ReturnType<typeof summarizeMesh>[];
  probePoints: {
    id: string;
    note?: string;
    mapping: CanvasMapping;
    raycast: {
      performed: boolean;
      hitCount: number;
      first: {
        role: string;
        faceIndex: number | null;
        distance: number;
        point: [number, number, number];
      } | null;
      hits: {
        role: string;
        faceIndex: number | null;
        distance: number;
        point: [number, number, number];
      }[];
    };
    pixelSample: {
      attempted: boolean;
      reason: string;
    };
  }[];
  mapProbe: MapProbe | null;
};

export type CollectTerrainRenderDiagnosticInput = {
  canvas: HTMLCanvasElement;
  renderer: WebGLRenderer;
  camera: PerspectiveCamera;
  terrainRoot: Object3D;
  phase: string;
  probe: () => MapProbe;
  head?: string;
  framePoints?: WindowFramePoint[];
  terrainAsset?: string;
};

export function collectTerrainRenderDiagnostic(input: CollectTerrainRenderDiagnosticInput): TerrainRenderDiagnostic {
  const { canvas, renderer, camera, terrainRoot, phase, probe } = input;
  const framePoints = input.framePoints ?? [...DEFAULT_FRAME_PROBE_POINTS];
  const head = input.head ?? import.meta.env?.VITE_GIT_HEAD ?? "unknown";
  const terrainAsset = input.terrainAsset ?? "ningxia_terrain_v2.glb";

  camera.updateMatrixWorld(true);
  camera.updateProjectionMatrix();

  const drawingBuffer = new Vector2();
  renderer.getDrawingBufferSize(drawingBuffer);
  const rect = canvas.getBoundingClientRect();
  const mapProbe = phase === "ready" ? probe() : null;

  const meshes: ReturnType<typeof summarizeMesh>[] = [];
  terrainRoot.traverse((object) => {
    const mesh = object as Mesh;
    if (!mesh.isMesh) return;
    const role = mesh.userData?.role;
    if (role !== "surface" && role !== "plinth") return;
    meshes.push(summarizeMesh(mesh));
  });

  const raycaster = new Raycaster();
  const probePoints = framePoints.map((point) => {
    const mapping = mapWindowFrameToCanvas(point.frameX, point.frameY, canvas);
    let raycast: TerrainRenderDiagnostic["probePoints"][number]["raycast"] = {
      performed: false,
      hitCount: 0,
      first: null,
      hits: [],
    };
    if (mapping.insideCanvas && phase === "ready") {
      raycaster.setFromCamera(new Vector2(mapping.ndc[0], mapping.ndc[1]), camera);
      const hits = raycaster.intersectObject(terrainRoot, true).slice(0, 8).map((hit) => ({
        role: String((hit.object as Mesh).userData?.role ?? "unknown"),
        faceIndex: hit.faceIndex ?? null,
        distance: Number(hit.distance.toFixed(4)),
        point: hit.point.toArray().map((n) => Number(n.toFixed(4))) as [number, number, number],
      }));
      raycast = {
        performed: true,
        hitCount: hits.length,
        first: hits[0] ?? null,
        hits,
      };
    }
    return {
      id: point.id,
      note: "note" in point && point.note ? point.note : undefined,
      mapping,
      raycast,
      pixelSample: {
        attempted: false,
        reason: "未调用 readPixels，避免影响正式画面；勿将 raycast 与真实像素/深度混作因果",
      },
    };
  });

  const view = camera.view;
  return {
    schemaVersion: TERRAIN_DIAG_SCHEMA_VERSION,
    disclaimer: "只读渲染诊断；非 Tauri 官方验收；不发送网络",
    build: {
      head,
      viteMode: import.meta.env?.MODE ?? "unknown",
      diagExportFlag: true,
      terrainAsset,
      capturedAtIso: new Date().toISOString(),
      capturedAtMs: Number(performance.now().toFixed(2)),
    },
    ready: {
      phase,
      datasetPhase: canvas.dataset.nxPhase,
      stableReady: phase === "ready" && canvas.dataset.nxPhase === "ready",
      tourPaused: mapProbe?.userPaused ?? false,
    },
    canvas: {
      clientWidth: canvas.clientWidth,
      clientHeight: canvas.clientHeight,
      devicePixelRatio: renderer.getPixelRatio(),
      drawingBufferWidth: drawingBuffer.x,
      drawingBufferHeight: drawingBuffer.y,
      boundingClientRect: {
        left: Number(rect.left.toFixed(3)),
        top: Number(rect.top.toFixed(3)),
        width: Number(rect.width.toFixed(3)),
        height: Number(rect.height.toFixed(3)),
      },
      windowInner: [window.innerWidth, window.innerHeight],
    },
    camera: {
      fov: camera.fov,
      aspect: Number(camera.aspect.toFixed(6)),
      near: camera.near,
      far: camera.far,
      position: camera.position.toArray().map((n) => Number(n.toFixed(4))) as [number, number, number],
      viewOffset: view
        ? {
            enabled: view.enabled,
            fullWidth: view.fullWidth,
            fullHeight: view.fullHeight,
            offsetX: view.offsetX,
            offsetY: view.offsetY,
            width: view.width,
            height: view.height,
          }
        : null,
      matrixWorld: matrixToArray(camera.matrixWorld),
      matrixWorldInverse: matrixToArray(camera.matrixWorldInverse),
      projectionMatrix: matrixToArray(camera.projectionMatrix),
    },
    meshes,
    probePoints,
    mapProbe,
  };
}

export function serializeTerrainRenderDiagnostic(diagnostic: TerrainRenderDiagnostic): string {
  return `${JSON.stringify(diagnostic, null, 2)}\n`;
}
