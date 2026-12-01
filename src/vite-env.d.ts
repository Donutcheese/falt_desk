/// <reference types="vite/client" />

interface ImportMetaEnv {
  readonly VITE_API_BASE: string;
  readonly DEV: boolean;
  /** 仅显式 `true` 时启用沙盘渲染诊断 JSON 导出（正式构建默认关闭）。 */
  readonly VITE_NX_TERRAIN_DIAG_EXPORT?: string;
  /** 可选：写入诊断 JSON 的 git HEAD。 */
  readonly VITE_GIT_HEAD?: string;
}

interface ImportMeta {
  readonly env: ImportMetaEnv;
}
