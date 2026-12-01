import * as THREE from "three";
import { RoomEnvironment } from "three/examples/jsm/environments/RoomEnvironment.js";

let cachedSoftwareGl: boolean | null = null;

/**
 * 检测软件 WebGL（SwiftShader / llvmpipe / WARP / Basic Render），
 * 仅用于降低像素比与阴影开销，不改变几何体与布局。
 */
export function detectSoftwareWebGL(): boolean {
  if (cachedSoftwareGl !== null) return cachedSoftwareGl;
  try {
    const canvas = document.createElement("canvas");
    const gl = canvas.getContext("webgl2") || canvas.getContext("webgl");
    if (!gl) {
      cachedSoftwareGl = true;
      return true;
    }
    const ext = gl.getExtension("WEBGL_debug_renderer_info");
    const param = ext ? ext.UNMASKED_RENDERER_WEBGL : gl.RENDERER;
    const gpu = String(gl.getParameter(param) || "");
    gl.getExtension("WEBGL_lose_context")?.loseContext();
    cachedSoftwareGl = /SwiftShader|llvmpipe|softpipe|Software|Basic Render/i.test(gpu);
    return cachedSoftwareGl;
  } catch {
    cachedSoftwareGl = true;
    return true;
  }
}

/**
 * 软件 WebGL fence-sync 帧步调控制，防止在无独显工控机上排队阻塞主线程。
 */
export function scheduleAfterDraw(
  renderer: THREE.WebGLRenderer,
  cb: () => void,
  setTimer: (id: number) => void,
): void {
  const gl = renderer.getContext() as WebGL2RenderingContext;
  if (typeof gl.fenceSync !== "function") {
    setTimer(window.setTimeout(cb, 80));
    return;
  }
  const sync = gl.fenceSync(gl.SYNC_GPU_COMMANDS_COMPLETE, 0);
  gl.flush();
  const poll = () => {
    const state = sync && gl.getSyncParameter(sync, gl.SYNC_STATUS);
    if (state === gl.UNSIGNALED) {
      setTimer(window.setTimeout(poll, 6));
    } else {
      if (sync) gl.deleteSync(sync);
      setTimer(window.setTimeout(cb, 75));
    }
  };
  setTimer(window.setTimeout(poll, 6));
}

/**
 * 创建面向 Tauri WebView2 / WKWebView 的校准 WebGLRenderer 与 PMREM 环境光：
 * - DPR 封顶 1.5（低性能/软件渲染封顶 1.0），避免 4K 200% 缩放显存膨胀；
 * - 调用方卸载时负责释放返回的 renderer 与 envTexture。
 */
export function createStudioRenderer(
  container: HTMLElement,
  isSoftwareGl: boolean,
  lowPerfMode = false,
  enableShadows = true,
): {
  renderer: THREE.WebGLRenderer;
  envTexture: THREE.Texture;
} {
  const reduced = isSoftwareGl || lowPerfMode;
  const renderer = new THREE.WebGLRenderer({
    antialias: !reduced,
    alpha: false,
    powerPreference: "high-performance",
    preserveDrawingBuffer: false,
  });

  renderer.outputColorSpace = THREE.SRGBColorSpace;
  renderer.toneMapping = THREE.ACESFilmicToneMapping;
  renderer.toneMappingExposure = 1.06;
  renderer.setPixelRatio(reduced ? 1 : Math.min(window.devicePixelRatio || 1, 1.5));
  renderer.setSize(container.clientWidth || 800, container.clientHeight || 600);
  renderer.shadowMap.enabled = enableShadows && !reduced;
  renderer.shadowMap.type = THREE.PCFSoftShadowMap;

  const pmrem = new THREE.PMREMGenerator(renderer);
  const envTexture = pmrem.fromScene(new RoomEnvironment(), 0.04).texture;
  pmrem.dispose();

  return { renderer, envTexture };
}
