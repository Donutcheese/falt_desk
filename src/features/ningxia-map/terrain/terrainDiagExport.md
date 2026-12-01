# 沙盘渲染诊断 JSON 导出（只读）

**用途**：在官方嵌入页面采集真实 `WebGLRenderer` 相机矩阵、canvas 布局与帧坐标射线命中，供残余灰缝分析。**不修改**地形几何、相机逻辑、配色、`registration` 或后台。

**默认关闭**。仅当构建时设置 `VITE_NX_TERRAIN_DIAG_EXPORT=true` 时：

1. 首页沙盘控件区出现 **「导出渲染诊断」** 按钮（地形 `ready` 后可点）。
2. `window.__ningxiaMapTerrainDiagExport()` 返回与按钮相同的 JSON 对象（不落盘）。

## 启用（Tauri / 本地开发）

在 `database_gui/web` 下创建或编辑 `.env.development.local`（勿提交密钥）：

```env
VITE_NX_TERRAIN_DIAG_EXPORT=true
VITE_GIT_HEAD=<当前 git 完整 SHA，可选但建议>
```

然后按项目惯例重新构建前端并重启桌面壳（与你们现有 Tauri 打包流程一致）。**未设置上述变量时，正式 UI 无按钮、无全局钩子。**

## 获取文件

1. 打开首页「运行总览」，等待地形就绪。
2. 将窗口调至与官方截图一致的尺寸（建议 **1920×1080**），默认总览相机、勿运镜。
3. 点击 **「导出渲染诊断」**。
4. 浏览器/WebView 通过既有 `downloadBlob` 触发本地下载：`ningxia-terrain-render-diag-<时间戳>.json`（**不发送网络**）。

Tauri 未扩展 `desktop_write_*` 权限；若 WebView 拦截下载，请反馈壳层行为，后续可在同开关下增加剪贴板回退（当前版本仅用既有 `downloadBlob`）。

## JSON 要点

- `build.head`：`VITE_GIT_HEAD` 或 `unknown`
- `ready.stableReady`：`phase` 与 `data-nx-phase` 均为 `ready`
- `camera.*`：`matrixWorld` / `matrixWorldInverse` / `projectionMatrix`、`viewOffset`
- `canvas.*`：`clientRect`、`drawingBuffer`、`devicePixelRatio`
- `meshes[]`：仅 `surface` / `plinth` 的材质与几何摘要
- `probePoints[]`：含官方帧 **(343,808)** 等；`raycast` 与 `pixelSample` **分开**（默认 **不** `readPixels`）

## 与旧 `__ningxiaMapProbe` 的关系

`MapProbe` 仍为轻量运行时探针；本导出为 **一次性全量快照**，专用于正式渲染态对齐，不替代几何补丁验收。
