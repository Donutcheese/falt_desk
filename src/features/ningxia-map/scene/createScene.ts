import {
  ACESFilmicToneMapping,
  AmbientLight,
  DirectionalLight,
  HemisphereLight,
  PCFSoftShadowMap,
  PerspectiveCamera,
  Scene,
  SRGBColorSpace,
  WebGLRenderer,
} from "three";
import { CAMERA_FOV_DEG } from "../interaction/cameraTour.ts";
import { MAP_THEME, STAGE_LIGHT } from "../terrain/theme.ts";

export type RenderQuality = "beautiful" | "power";

export function createRenderer(canvas: HTMLCanvasElement, quality: RenderQuality = "beautiful"): WebGLRenderer {
  const msaa = quality === "beautiful";
  const renderer = new WebGLRenderer({
    canvas,
    antialias: msaa,
    alpha: true,
    powerPreference: quality === "power" ? "low-power" : "high-performance",
  });
  if (!renderer.getContext()) {
    renderer.dispose();
    throw new Error("no-webgl");
  }
  renderer.outputColorSpace = SRGBColorSpace;
  renderer.toneMapping = ACESFilmicToneMapping;
  renderer.toneMappingExposure = STAGE_LIGHT.exposure;
  const ratio = quality === "power"
    ? 1
    : Math.min(globalThis.devicePixelRatio || 1, 2);
  renderer.setPixelRatio(ratio);
  renderer.shadowMap.enabled = quality === "beautiful";
  renderer.shadowMap.type = PCFSoftShadowMap;
  renderer.shadowMap.autoUpdate = quality === "beautiful";
  // 与奶油天空一致，减轻透明画布 MSAA 边缘发青。
  renderer.setClearColor(0xf3ecdf, 0);
  return renderer;
}

export function createStageScene(): { scene: Scene; camera: PerspectiveCamera; sun: DirectionalLight } {
  const scene = new Scene();
  const camera = new PerspectiveCamera(CAMERA_FOV_DEG, 1, 0.1, 800);
  const hemi = new HemisphereLight(STAGE_LIGHT.hemiSky, STAGE_LIGHT.hemiGround, STAGE_LIGHT.hemiIntensity);
  const ambient = new AmbientLight(STAGE_LIGHT.ambient, STAGE_LIGHT.ambientIntensity);
  const sun = new DirectionalLight(STAGE_LIGHT.sun, STAGE_LIGHT.sunIntensity);
  sun.castShadow = true;
  sun.shadow.mapSize.set(1024, 1024);
  sun.shadow.bias = -0.0002;
  scene.add(hemi, ambient, sun, sun.target);
  return { scene, camera, sun };
}

/** 美观档 MSAA 由 WebGLRenderer.antialias 承担；不支持时维持 antialias 回退。 */
export function rendererFpsCap(quality: RenderQuality): number {
  return quality === "power" ? 30 : 60;
}
