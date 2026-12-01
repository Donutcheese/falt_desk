/**
 * 产品版本号：唯一来源是 database_gui/web/package.json。
 * 用 Vite 的 `?raw` 把 package.json 原文注入前端（构建期内联，未开启 resolveJsonModule 也能用），
 * 顶栏只读这一个常量，避免版本号在多处手写漂移。
 */
import packageSource from "../../package.json?raw";

function readVersion(): string {
  try {
    const parsed = JSON.parse(packageSource) as { version?: unknown };
    return typeof parsed.version === "string" && parsed.version.trim() ? parsed.version.trim() : "0.0.0";
  } catch {
    return "0.0.0";
  }
}

export const APP_VERSION = readVersion();
/** 顶栏展示用：统一带 v 前缀，例如 v0.1.1。 */
export const APP_VERSION_LABEL = `v${APP_VERSION.replace(/^(\d+\.\d+)\.0$/, "$1")}`;
export const APP_NAME = "行波故障测距数据管理";
export const APP_NAME_EN = "TRAVELING-WAVE FAULT LOCATION";
