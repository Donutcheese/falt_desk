import { preloadToonKit } from "./toonKit.ts";

/**
 * 场景资产预载：地形之外的厂站、塔、导线、地缆、图标全部来自科技卡通资产包，
 * 一次性载入后 buildNingming 里可同步克隆，避免首帧闪烁与异步摆放错位。
 */
export async function prepareSceneAssets(): Promise<void> {
  await preloadToonKit();
}
