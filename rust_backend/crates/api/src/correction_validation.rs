//! docx 817 §4.3 数据修正：修正配置的合法性校验。
//!
//! 线路级修正只接受温度或显式波速系数（环境参数），装置级修正只接受幅值增益与零漂
//! （设备误差），两类参数不允许混填，避免口径不清导致诊断结果无法追溯。

use serde_json::Value;

/// 温度基准区间（摄氏度），超出视为非法输入。
const TEMPERATURE_RANGE: (f64, f64) = (-50.0, 80.0);
/// 波速修正系数区间，允许 ±100% 的极端标定，再大说明填错了。
pub const WAVE_SPEED_FACTOR_RANGE: (f64, f64) = (0.5, 2.0);
/// 幅值增益区间。
pub const AMPLITUDE_GAIN_RANGE: (f64, f64) = (0.5, 2.0);
/// 幅值零漂区间（采样码值）。
pub const AMPLITUDE_OFFSET_RANGE: (f64, f64) = (-1000.0, 1000.0);

/// 一处校验不通过。
pub struct CorrectionIssue {
    pub field: &'static str,
    pub code: &'static str,
    pub message: String,
}

impl CorrectionIssue {
    pub fn to_json(&self) -> Value {
        serde_json::json!({
            "field": self.field,
            "code": self.code,
            "message": self.message,
        })
    }
}

fn range(field: &'static str, value: f64, bounds: (f64, f64)) -> Option<CorrectionIssue> {
    if !value.is_finite() || value < bounds.0 || value > bounds.1 {
        return Some(CorrectionIssue {
            field,
            code: "out_of_range",
            message: format!(
                "{field} 必须在 [{}, {}] 之间，实际 {value}",
                bounds.0, bounds.1
            ),
        });
    }
    None
}

fn number(body: &Value, field: &'static str) -> Result<Option<f64>, CorrectionIssue> {
    match body.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(raw)) => raw.as_f64().map(Some).ok_or_else(|| CorrectionIssue {
            field,
            code: "invalid_type",
            message: format!("{field} 必须是数字"),
        }),
        Some(Value::String(raw)) => raw.trim().parse::<f64>().map(Some).map_err(|_| CorrectionIssue {
            field,
            code: "invalid_type",
            message: format!("{field} 必须是数字，实际 {raw}"),
        }),
        Some(_) => Err(CorrectionIssue {
            field,
            code: "invalid_type",
            message: format!("{field} 必须是数字"),
        }),
    }
}

/// 校验一份修正配置（`scope` / `target_id` 必填，其余四类参数按 scope 限定）。
pub fn validate_correction(body: &Value) -> Vec<Value> {
    let mut issues = Vec::new();
    if !body.is_object() {
        return vec![CorrectionIssue {
            field: "body",
            code: "invalid_type",
            message: "修正配置必须是 JSON 对象".to_string(),
        }
        .to_json()];
    }
    let scope = body.get("scope").and_then(Value::as_str).unwrap_or_default();
    if !matches!(scope, "line" | "device") {
        issues.push(
            CorrectionIssue {
                field: "scope",
                code: "invalid_scope",
                message: format!("scope 只支持 line / device，实际 {scope}"),
            }
            .to_json(),
        );
    }
    let target = body
        .get("target_id")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if target.trim().is_empty() {
        issues.push(
            CorrectionIssue {
                field: "target_id",
                code: "missing_target",
                message: "target_id 不能为空：线路级填 line_id，装置级填 device_id".to_string(),
            }
            .to_json(),
        );
    }

    let mut collect = |field: &'static str, bounds: (f64, f64)| match number(body, field) {
        Ok(Some(value)) => {
            if let Some(issue) = range(field, value, bounds) {
                issues.push(issue.to_json());
            }
        }
        Ok(None) => {}
        Err(issue) => issues.push(issue.to_json()),
    };
    collect("temperature_c", TEMPERATURE_RANGE);
    collect("wave_speed_factor", WAVE_SPEED_FACTOR_RANGE);
    collect("amplitude_gain", AMPLITUDE_GAIN_RANGE);
    collect("amplitude_offset", AMPLITUDE_OFFSET_RANGE);

    let present = |field: &str| body.get(field).map(|value| !value.is_null()).unwrap_or(false);
    if scope == "line" && (present("amplitude_gain") || present("amplitude_offset")) {
        issues.push(
            CorrectionIssue {
                field: "scope",
                code: "invalid_for_scope",
                message: "线路级修正只能填 temperature_c / wave_speed_factor，幅值类参数请按装置配置"
                    .to_string(),
            }
            .to_json(),
        );
    }
    if scope == "device" && (present("temperature_c") || present("wave_speed_factor")) {
        issues.push(
            CorrectionIssue {
                field: "scope",
                code: "invalid_for_scope",
                message: "装置级修正只能填 amplitude_gain / amplitude_offset，环境类参数请按线路配置"
                    .to_string(),
            }
            .to_json(),
        );
    }
    issues
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn valid_line_correction_passes() {
        assert!(validate_correction(&json!({
            "scope": "line",
            "target_id": "line-a",
            "temperature_c": 35,
        }))
        .is_empty());
    }

    #[test]
    fn invalid_scope_and_empty_target_are_reported() {
        let issues = validate_correction(&json!({ "scope": "trunk", "target_id": " " }));
        let codes: Vec<&str> = issues.iter().filter_map(|i| i["code"].as_str()).collect();
        assert!(codes.contains(&"invalid_scope"));
        assert!(codes.contains(&"missing_target"));
    }

    #[test]
    fn out_of_range_factor_is_reported() {
        let issues = validate_correction(&json!({
            "scope": "line",
            "target_id": "line-a",
            "wave_speed_factor": 3.5,
        }));
        assert_eq!(issues[0]["code"], "out_of_range");
        assert_eq!(issues[0]["field"], "wave_speed_factor");
    }

    #[test]
    fn scope_mixing_is_rejected() {
        let line = validate_correction(&json!({
            "scope": "line",
            "target_id": "line-a",
            "amplitude_gain": 1.1,
        }));
        assert_eq!(line[0]["code"], "invalid_for_scope");
        let device = validate_correction(&json!({
            "scope": "device",
            "target_id": "dev-a",
            "temperature_c": 30,
        }));
        assert_eq!(device[0]["code"], "invalid_for_scope");
    }

    #[test]
    fn numeric_strings_are_accepted() {
        let issues = validate_correction(&json!({
            "scope": "device",
            "target_id": "dev-a",
            "amplitude_gain": "1.2",
            "amplitude_offset": "-3.5",
        }));
        assert!(issues.is_empty(), "issues={issues:?}");
    }
}
