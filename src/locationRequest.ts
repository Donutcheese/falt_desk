export type DoubleEndJob =
  | { ok: true; body: Record<string, number | string> }
  | { ok: false; error: string };

/**
 * 组装双端测距请求。
 * 到达时刻必须由调用方给出；空字符串不能变成 0 ms，否则故障点会被算到线路中点。
 * §12：不提供波速默认值，调用方必须传入有效波速。
 */
export function doubleEndJobBody(
  lengthKm: string,
  waveSpeedKmPerMs: string,
  tAms: string,
  tBms: string,
): DoubleEndJob {
  if (
    lengthKm.trim() === "" ||
    waveSpeedKmPerMs.trim() === "" ||
    tAms.trim() === "" ||
    tBms.trim() === ""
  ) {
    return { ok: false, error: "需要线路长度、波速和两端到达时刻，缺少时刻时不计算距离。" };
  }
  const lineLengthKm = Number(lengthKm);
  const speed = Number(waveSpeedKmPerMs);
  const tA = Number(tAms);
  const tB = Number(tBms);
  if (![lineLengthKm, speed, tA, tB].every(Number.isFinite)) {
    return { ok: false, error: "测距输入不是有限数值。" };
  }
  if (speed <= 0) {
    return { ok: false, error: "波速必须大于 0 km/ms。" };
  }
  return {
    ok: true,
    body: {
      mode: "double",
      line_length_km: lineLengthKm,
      wave_speed_km_per_ms: speed,
      t_a_ms: tA,
      t_b_ms: tB,
      endpoint_a: "A",
      endpoint_b: "B",
    },
  };
}
