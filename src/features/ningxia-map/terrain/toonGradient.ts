import { DataTexture, NearestFilter, RedFormat } from "three";

/** 明亮沙盘统一的 4 阶卡通明暗梯度，地形/厂站/图标共用。 */
const GRADIENT_BYTES = new Uint8Array([65, 135, 205, 255]);

let sharedGradientMap: DataTexture | null = null;

export function sandboxGradientMap(): DataTexture {
  if (sharedGradientMap) return sharedGradientMap;
  const gradientMap = new DataTexture(GRADIENT_BYTES, 4, 1, RedFormat);
  gradientMap.minFilter = NearestFilter;
  gradientMap.magFilter = NearestFilter;
  gradientMap.generateMipmaps = false;
  gradientMap.needsUpdate = true;
  sharedGradientMap = gradientMap;
  return gradientMap;
}
