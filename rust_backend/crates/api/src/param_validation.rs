//! docx §4.2 参数校验：字段区间与阈值倒置。
//!
//! 参数库在 Rust 侧以 `generic_records` 的 JSON 存储，没有列级约束；
//! 这里按 Python 侧 `param_device_communication` / `param_device_setting` /
//! `param_trunk` / `param_branch` 的 CheckConstraint 与文档要求补一层写入口校验，
//! 让非法参数在入库前就被拒绝（422 `invalid_parameter`），而不是写进 JSON 之后才暴露。

use serde_json::Value;

/// 一条参数校验问题。`field` 为字段名，`code` 为稳定的机器可读原因。
#[derive(Debug, Clone)]
pub struct ParamIssue {
    pub field: String,
    pub code: &'static str,
    pub message: String,
}

impl ParamIssue {
    fn range(field: &str, min: f64, max: f64, actual: &Value) -> Self {
        Self {
            field: field.to_string(),
            code: "out_of_range",
            message: format!("{field} 必须在 [{min}, {max}] 之间，实际 {actual}"),
        }
    }

    fn kind(field: &str, expected: &str, actual: &Value) -> Self {
        Self {
            field: field.to_string(),
            code: "invalid_type",
            message: format!("{field} 必须是{expected}，实际 {actual}"),
        }
    }

    fn invert(message: String) -> Self {
        Self {
            field: "threshold".to_string(),
            code: "threshold_inversion",
            message,
        }
    }

    pub fn to_json(&self) -> Value {
        serde_json::json!({
            "field": self.field,
            "code": self.code,
            "message": self.message,
        })
    }
}

/// 数值区间规则：`(字段名, 最小值, 最大值)`。
type Range = (&'static str, f64, f64);

const COMM_RANGES: &[Range] = &[
    ("heartbeat_interval_s", 1.0, 1200.0),
    ("voltage_level_kv", 1.0, 1200.0),
    ("rated_current_a", 1.0, 10000.0),
    ("traveling_wave_sample_mhz", 1.0, 100.0),
    ("power_frequency_sample_khz", 1.0, 100.0),
    ("traveling_wave_length_ms", 1.0, 10.0),
    ("power_frequency_length_ms", 1.0, 1000.0),
    ("discharge_signal_length_ms", 1.0, 10.0),
];

const SETTING_RANGES: &[Range] = &[
    ("traveling_wave_start_a", 0.01, 10000.0),
    ("traveling_wave_consecutive_count", 1.0, 100.0),
    ("power_frequency_start_a", 0.01, 10000.0),
    ("hazard_current_start_a", 0.01, 10000.0),
    ("hazard_current_consecutive_count", 1.0, 100.0),
    ("rated_battery_voltage_v", 0.01, 10000.0),
    ("gps_loss_alarm_s", 1.0, 10000.0),
];

const TRUNK_RANGES: &[Range] = &[
    ("device_count", 0.0, 1_000_000.0),
    ("calculation_wait_s", 1.0, 1000.0),
    ("packaging_time_ms", 1.0, 1000.0),
];

const BRANCH_RANGES: &[Range] = &[
    ("length_km", 0.000_001, 1000.0),
    ("wave_speed_km_per_ms", 0.000_001, 299.792_458),
    ("path_order", 0.0, 1_000_000.0),
];

fn numeric(record: &Value, field: &str) -> Result<Option<f64>, ParamIssue> {
    let Some(value) = record.get(field) else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    if let Some(number) = value.as_f64() {
        return Ok(Some(number));
    }
    // 允许用字符串承载定值，但内容必须是数字（导入 CSV 时常见）。
    if let Some(text) = value.as_str() {
        if let Ok(number) = text.trim().parse::<f64>() {
            return Ok(Some(number));
        }
    }
    Err(ParamIssue::kind(field, "数字", value))
}

fn check_ranges(record: &Value, ranges: &[Range], issues: &mut Vec<ParamIssue>) {
    for (field, min, max) in ranges {
        match numeric(record, field) {
            Ok(Some(number)) => {
                if number < *min || number > *max {
                    issues.push(ParamIssue::range(
                        field,
                        *min,
                        *max,
                        record.get(field).unwrap_or(&Value::Null),
                    ));
                }
            }
            Ok(None) => {}
            Err(issue) => issues.push(issue),
        }
    }
}

/// 校验一条参数记录；返回空 Vec 表示通过。
pub fn validate_record(table_id: &str, record: &Value) -> Vec<ParamIssue> {
    let mut issues = Vec::new();
    if !record.is_object() {
        issues.push(ParamIssue::kind(
            "record",
            " JSON 对象",
            record,
        ));
        return issues;
    }
    match table_id {
        "device_communications" => check_ranges(record, COMM_RANGES, &mut issues),
        "device_settings" => {
            check_ranges(record, SETTING_RANGES, &mut issues);
            let desired = numeric(record, "desired_version").ok().flatten();
            let applied = numeric(record, "applied_version").ok().flatten();
            if let Some(value) = desired {
                if value < 1.0 {
                    issues.push(ParamIssue::range(
                        "desired_version",
                        1.0,
                        f64::MAX,
                        record.get("desired_version").unwrap_or(&Value::Null),
                    ));
                }
            }
            if let Some(value) = applied {
                if value < 0.0 {
                    issues.push(ParamIssue::range(
                        "applied_version",
                        0.0,
                        f64::MAX,
                        record.get("applied_version").unwrap_or(&Value::Null),
                    ));
                }
            }
            if let (Some(applied), Some(desired)) = (applied, desired) {
                if applied > desired {
                    issues.push(ParamIssue::invert(format!(
                        "applied_version({applied}) 不能大于 desired_version({desired})"
                    )));
                }
            }
        }
        "trunks" => {
            check_ranges(record, TRUNK_RANGES, &mut issues);
            // 阈值倒置：等待窗口（秒）必须长于组包周期（毫秒），否则永远组不出完整包。
            let wait = numeric(record, "calculation_wait_s").ok().flatten();
            let pack = numeric(record, "packaging_time_ms").ok().flatten();
            if let (Some(wait), Some(pack)) = (wait, pack) {
                if wait * 1000.0 <= pack {
                    issues.push(ParamIssue::invert(format!(
                        "calculation_wait_s({wait} s) 必须大于组包时间 packaging_time_ms({pack} ms)，当前为阈值倒置"
                    )));
                }
            }
        }
        "branches" => check_ranges(record, BRANCH_RANGES, &mut issues),
        _ => {}
    }
    issues
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn valid_records_pass() {
        assert!(validate_record(
            "device_communications",
            &json!({"device_id": "dev-a", "heartbeat_interval_s": 30})
        )
        .is_empty());
        assert!(validate_record(
            "trunks",
            &json!({"trunk_id": "t1", "calculation_wait_s": 5, "packaging_time_ms": 100})
        )
        .is_empty());
    }

    #[test]
    fn out_of_range_is_reported() {
        let issues = validate_record(
            "device_settings",
            &json!({"device_id": "dev-a", "traveling_wave_start_a": -1}),
        );
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].field, "traveling_wave_start_a");
        assert_eq!(issues[0].code, "out_of_range");
    }

    #[test]
    fn threshold_inversion_is_reported() {
        let issues = validate_record(
            "trunks",
            // 两个字段各自在范围内，但等待窗口换算后不宽于组包窗口：只应报一条 threshold_inversion。
            &json!({"trunk_id": "t1", "calculation_wait_s": 1, "packaging_time_ms": 1000}),
        );
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].code, "threshold_inversion");

        let issues = validate_record(
            "device_settings",
            &json!({"device_id": "dev-a", "desired_version": 1, "applied_version": 3}),
        );
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].code, "threshold_inversion");
    }

    #[test]
    fn numeric_strings_are_accepted() {
        assert!(validate_record(
            "branches",
            &json!({"branch_id": "b1", "length_km": "12.5", "wave_speed_km_per_ms": "0.298"})
        )
        .is_empty());
    }

    #[test]
    fn unknown_table_is_passthrough() {
        assert!(validate_record("lines", &json!({"code": "L1", "anything": -1})).is_empty());
    }
}
