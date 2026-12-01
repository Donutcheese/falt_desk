/**
 * CONTRACT-SUPPLEMENT §3 — **已签 @ b22bca2**（`backend-p0gap`）：参数 `value` 类型以参数字典为准；
 * V1 列类型在后端适配层转换；客户端**不做**隐式转换，类型不符由服务端 422，归类为校验错误（T07-0 D6）。
 *
 * 字典来源：V1 冻结 fixture `parameters.device_settings.create.json` 请求/响应字段（wire 形状）。
 */

export type ParamWireKind = "integer" | "number" | "string" | "null";

export const DEVICE_SETTING_PARAM_DEFINITIONS = {
  device_id: { kind: "string" as const, wire: "string" as const },
  device_numeric_id: { kind: "integer" as const, wire: "integer" as const },
  gps_loss_alarm_s: { kind: "integer" as const, wire: "integer" as const },
  hazard_current_consecutive_count: { kind: "integer" as const, wire: "integer" as const },
  hazard_current_start_a: { kind: "number" as const, wire: "number" as const },
  line_id: { kind: "integer" as const, wire: "integer" as const },
  line_name: { kind: "string" as const, wire: "string" as const },
  nominal_frequency_hz: { kind: "number" as const, wire: "number" as const },
  power_frequency_start_a: { kind: "number" as const, wire: "number" as const },
  rated_battery_voltage_v: { kind: "number" as const, wire: "number" as const },
  sampling_rate_hz: { kind: "number" as const, wire: "number" as const },
  traveling_wave_consecutive_count: { kind: "integer" as const, wire: "integer" as const },
  traveling_wave_start_a: { kind: "number" as const, wire: "number" as const },
} as const;

export type DeviceSettingParamKey = keyof typeof DEVICE_SETTING_PARAM_DEFINITIONS;

export type DeviceSettingParamWireValue = number | string | boolean | null;

/** 发送前校验：不匹配字典 wire 类型则抛错，避免客户端隐式转换。 */
export function assertDeviceParamWireValue(key: string, value: unknown): asserts value is DeviceSettingParamWireValue {
  const def = DEVICE_SETTING_PARAM_DEFINITIONS[key as DeviceSettingParamKey];
  if (!def) {
    throw new Error(`未知参数键 ${key}`);
  }
  if (value === null) {
    throw new Error(`参数 ${key} 不允许 null`);
  }
  if (def.wire === "integer" && typeof value === "number" && Number.isInteger(value)) return;
  if (def.wire === "number" && typeof value === "number" && Number.isFinite(value)) return;
  if (def.wire === "string" && typeof value === "string") return;
  throw new Error(`参数 ${key} 类型与字典不符（期望 ${def.wire}）`);
}
