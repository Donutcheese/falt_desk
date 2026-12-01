export function waveKindLabel(value: string): string {
  return ({ traveling_wave_current: "行波电流", hazard_current: "隐患电流", power_frequency_current: "工频电流" } as Record<string, string>)[value] ?? "其他录波";
}
export function integrityLabel(value: string): string {
  return ({ complete: "完整", incomplete: "不完整", partial: "部分接收", invalid: "无效", corrupt: "损坏" } as Record<string, string>)[value] ?? "待核查";
}
