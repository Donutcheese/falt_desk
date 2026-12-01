import type { WaveDetail } from "../shared/types";

/**
 * 判断一条录波是不是平台自造的演示数据。
 *
 * 现场 `.all` 录波解码后 `encoding` 是 `all-packed12-a` / `all-int16` 这类；
 * 后端自检/演示用的合成波形是 `i16_be_single` + `flutter_ceju_current_v1`，
 * 装置名统一以 FIELD / DEMO / SAMPLE 开头。故障详情里的波形缩略图必须来自真实录波，
 * 演示数据一律不画图（避免看起来像真实波形）。
 */
const SYNTHETIC_DEVICE = /^(field|demo|sample)/i;

export function isSyntheticWave(
  wave: Pick<WaveDetail, "encoding" | "device_id"> & { profile?: string },
): boolean {
  const encoding = (wave.encoding ?? "").toLowerCase();
  if (encoding.startsWith("all-")) return false;
  if (encoding === "i16_be_single") return true;
  if (wave.profile && wave.profile.toLowerCase().includes("flutter")) return true;
  return SYNTHETIC_DEVICE.test((wave.device_id ?? "").trim());
}
