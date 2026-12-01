//! docx 段 62「告警分级参数（阈值 / 延时 / 屏蔽）」。
//!
//! 平台里的告警来自三类上报：采集端/第三方推送、平台自身的完整性看门狗、运维手工录入。
//! 这三类都只带「等级 + 分类 + 标题 + 来源」，真正要不要弹窗、按哪一级弹、抖动的重复上报
//! 要不要合并，必须由平台侧的**告警策略**统一约束，否则现场只能改代码。
//!
//! 一条策略约束一个 `category`：
//! - `level`：分级参数，覆盖上报等级（例如把第三方上报的 `warning` 统一提成 `critical`）；
//! - `threshold_value`：阈值参数，上报带 `metric_value` 且低于门限时直接丢弃；
//! - `delay_seconds`：延时确认，首次上报只进待确认队列，持续到窗口结束才真正生成告警；
//! - `silence_seconds`：屏蔽窗口，同来源在窗口内的重复上报只刷新最近发生时间。
//!
//! 没有策略的分类按原样入库——策略是「加约束」，不是「必须先配」。
//!
//! 判定逻辑在 `persistence::Store::admit_alarm_record`，本模块只负责 HTTP 参数校验、
//! 口径文案与待确认队列的清理。

use std::time::Duration;

use serde::Deserialize;

use crate::v2;
use axum::http::StatusCode;
use axum::response::Response;

/// 待确认队列清理的默认间隔（秒）。
const DEFAULT_SWEEP_SECONDS: u64 = 600;

/// 待确认行的默认存活时间（秒）：超过就认为是失效上报，直接清掉。
const DEFAULT_PENDING_TTL_SECONDS: i64 = 86_400;

/// 环境变量：待确认队列清理间隔（秒），0 表示关闭定时任务。
const SWEEP_ENV: &str = "FAULT_PLATFORM_ALARM_PENDING_SWEEP_SECONDS";

/// 环境变量：待确认行存活时间（秒）。
const TTL_ENV: &str = "FAULT_PLATFORM_ALARM_PENDING_TTL_SECONDS";

/// 随接口下发的口径说明，避免前端另编一套说法。
pub const ALARM_POLICY_CALIBER: &str = "策略按「分类」生效，没有策略的分类按上报内容原样入库。\
     等级：策略里指定等级时覆盖上报等级（分级参数）；阈值：只有上报带 metric_value 时才按阈值判定，\
     低于阈值直接丢弃并返回 below_threshold；延时：首次上报只进待确认队列，持续到 delay_seconds \
     结束才生成告警，队列里超期未确认的行会被定时清理；屏蔽：同分类同来源在 silence_seconds 窗口内\
     已有未结案告警时，本次只刷新最近发生时间（事件类型 alarm.changed、action=dedup），不再新增行；\
     窗口按已有告警的「最近上报时间」（last_seen_at）计算，补传的历史数据只要落在窗口内也只刷新不新增。\
     来源键优先级：上报的 dedup_key → 线路+装置 → 线路 → 装置 → 标题。";

/// docx 段 93–96 提到的告警分类，作为前端选择项下发的参考值。
pub const ALARM_CATEGORY_PRESETS: [&str; 9] = [
    "线路短路",
    "线路接地",
    "线路断线",
    "设备过载",
    "电流波动",
    "设备温度异常",
    "数据异常",
    "终端离线",
    "日志完整性",
];

/// 策略写入请求体；字段全可选，缺省按「不约束」处理。
#[derive(Debug, Clone, Default, Deserialize)]
pub struct AlarmPolicyBody {
    pub level: Option<String>,
    pub threshold_value: Option<f64>,
    pub delay_seconds: Option<i64>,
    pub silence_seconds: Option<i64>,
    pub enabled: Option<bool>,
    pub note: Option<String>,
}

/// 校验并归一化策略请求体。返回 `Err((机器码, 中文说明))` 时接口按 422 返回。
pub fn normalize_policy_body(
    category: &str,
    body: &AlarmPolicyBody,
    updated_by: &str,
) -> Result<persistence::AlarmPolicyInput, (String, String)> {
    let category = category.trim();
    if category.is_empty() {
        return Err(("invalid_category".into(), "category 不能为空".into()));
    }
    if category.chars().count() > 64 {
        return Err((
            "invalid_category".into(),
            "category 最长 64 个字符".into(),
        ));
    }
    let level = match body.level.as_deref().map(str::trim).filter(|text| !text.is_empty()) {
        None => None,
        Some(text) => {
            let normalized = text.to_lowercase();
            if !domain::ALARM_LEVELS.contains(&normalized.as_str()) {
                return Err((
                    "invalid_level".into(),
                    "level 只支持 critical（一级紧急）、warning（二级预警）、info（三级提示），留空表示沿用上报等级"
                        .into(),
                ));
            }
            Some(normalized)
        }
    };
    let threshold_value = match body.threshold_value {
        None => None,
        Some(value) => {
            if !value.is_finite() {
                return Err((
                    "invalid_threshold".into(),
                    "threshold_value 必须是有限数值".into(),
                ));
            }
            if value < 0.0 {
                return Err((
                    "invalid_threshold".into(),
                    "threshold_value 不能为负".into(),
                ));
            }
            Some(value)
        }
    };
    let delay_seconds = body.delay_seconds.unwrap_or(0);
    if !(0..=domain::ALARM_DELAY_MAX_SECONDS).contains(&delay_seconds) {
        return Err((
            "invalid_delay".into(),
            format!(
                "delay_seconds 取值范围 0~{}",
                domain::ALARM_DELAY_MAX_SECONDS
            ),
        ));
    }
    let silence_seconds = body.silence_seconds.unwrap_or(0);
    if !(0..=domain::ALARM_SILENCE_MAX_SECONDS).contains(&silence_seconds) {
        return Err((
            "invalid_silence".into(),
            format!(
                "silence_seconds 取值范围 0~{}",
                domain::ALARM_SILENCE_MAX_SECONDS
            ),
        ));
    }
    let note = body.note.as_deref().unwrap_or("").trim().to_string();
    if note.chars().count() > 200 {
        return Err(("invalid_note".into(), "note 最长 200 个字符".into()));
    }
    Ok(persistence::AlarmPolicyInput {
        category: category.to_string(),
        level,
        threshold_value,
        delay_seconds,
        silence_seconds,
        enabled: body.enabled.unwrap_or(true),
        note,
        updated_by: updated_by.to_string(),
    })
}

/// 422 响应：策略参数不合法时统一走这里，保持机器码 + 中文说明。
pub fn invalid_policy_response((code, message): (String, String)) -> Response {
    v2(StatusCode::UNPROCESSABLE_ENTITY, &code, &message)
}

/// 策略写入接口成功后的响应体（含口径与取值范围）。
pub fn policy_json(policy: &persistence::AlarmPolicy) -> serde_json::Value {
    serde_json::json!({
        "category": policy.category,
        "level": policy.level,
        "threshold_value": policy.threshold_value,
        "delay_seconds": policy.delay_seconds,
        "silence_seconds": policy.silence_seconds,
        "enabled": policy.enabled,
        "note": policy.note,
        "revision": policy.revision,
        "updated_at": policy.updated_at,
        "updated_by": policy.updated_by,
    })
}

/// 策略列表接口的完整响应：台账 + 口径 + 取值范围 + 分类参考值。
pub fn policy_list_json(policies: &[persistence::AlarmPolicy]) -> serde_json::Value {
    serde_json::json!({
        "records": policies.iter().map(policy_json).collect::<Vec<_>>(),
        "total": policies.len(),
        "caliber": ALARM_POLICY_CALIBER,
        "category_presets": ALARM_CATEGORY_PRESETS,
        "limits": {
            "delay_seconds_max": domain::ALARM_DELAY_MAX_SECONDS,
            "silence_seconds_max": domain::ALARM_SILENCE_MAX_SECONDS,
        },
    })
}

/// 待确认队列清理间隔（秒），0 表示关闭定时任务。
pub fn configured_sweep_interval_seconds() -> u64 {
    let seconds = std::env::var(SWEEP_ENV)
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_SWEEP_SECONDS);
    seconds
}

/// 待确认行的存活时间（秒），下限 300 秒，避免配置失误把正在确认的告警清掉。
pub fn configured_pending_ttl_seconds() -> i64 {
    std::env::var(TTL_ENV)
        .ok()
        .and_then(|value| value.trim().parse::<i64>().ok())
        .filter(|value| *value >= 300)
        .unwrap_or(DEFAULT_PENDING_TTL_SECONDS)
}

/// 启动待确认队列清理循环。失败只记日志，不影响接口可用性。
pub fn spawn_alarm_pending_sweep(state: crate::AppState) {
    let seconds = configured_sweep_interval_seconds();
    if seconds == 0 {
        tracing::info!("告警待确认队列清理已关闭（{SWEEP_ENV}=0）");
        return;
    }
    let ttl = configured_pending_ttl_seconds();
    tokio::spawn(async move {
        let interval = Duration::from_secs(seconds);
        loop {
            tokio::time::sleep(interval).await;
            let threshold = (chrono::Utc::now() - chrono::Duration::seconds(ttl)).to_rfc3339();
            let Ok(targets) = crate::database_context::list_ready_business(&state).await else {
                tracing::warn!("告警待确认清理无法读取就绪地区");
                continue;
            };
            for target in targets {
            let Ok(lease) = crate::database_context::checkout_business(&state, &target).await else {
                tracing::warn!(database_id = %target.database_id, "告警待确认清理借出地区失败，继续其他地区");
                continue;
            };
            match lease.prune_alarm_pending(&threshold).await {
                Ok(pruned) if pruned > 0 => {
                    tracing::info!(pruned, ttl, "告警待确认队列清理完成");
                }
                Ok(_) => {}
                Err(error) => tracing::warn!(error = %error, "告警待确认队列清理失败"),
            }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(
        level: Option<&str>,
        threshold: Option<f64>,
        delay: Option<i64>,
        silence: Option<i64>,
    ) -> AlarmPolicyBody {
        AlarmPolicyBody {
            level: level.map(str::to_string),
            threshold_value: threshold,
            delay_seconds: delay,
            silence_seconds: silence,
            enabled: None,
            note: None,
        }
    }

    #[test]
    fn normalize_accepts_full_policy() {
        let input = normalize_policy_body(
            " 线路短路 ",
            &body(Some("CRITICAL"), Some(12.5), Some(30), Some(600)),
            "admin",
        )
        .expect("应通过校验");
        assert_eq!(input.category, "线路短路");
        assert_eq!(input.level.as_deref(), Some("critical"));
        assert_eq!(input.threshold_value, Some(12.5));
        assert_eq!(input.delay_seconds, 30);
        assert_eq!(input.silence_seconds, 600);
        assert!(input.enabled);
        assert_eq!(input.updated_by, "admin");
    }

    #[test]
    fn normalize_treats_blank_level_as_inherit() {
        let input = normalize_policy_body("设备过载", &body(Some("  "), None, None, None), "admin")
            .expect("空等级表示沿用上报等级");
        assert!(input.level.is_none());
        assert_eq!(input.delay_seconds, 0);
        assert_eq!(input.silence_seconds, 0);
    }

    #[test]
    fn normalize_rejects_out_of_range_values() {
        let level_err = normalize_policy_body("x", &body(Some("fatal"), None, None, None), "a")
            .expect_err("非法等级应被拒");
        assert_eq!(level_err.0, "invalid_level");
        let delay_err = normalize_policy_body("x", &body(None, None, Some(3_601), None), "a")
            .expect_err("超上限延时应被拒");
        assert_eq!(delay_err.0, "invalid_delay");
        let silence_err = normalize_policy_body("x", &body(None, None, None, Some(86_401)), "a")
            .expect_err("超上限屏蔽应被拒");
        assert_eq!(silence_err.0, "invalid_silence");
        let threshold_err = normalize_policy_body("x", &body(None, Some(-1.0), None, None), "a")
            .expect_err("负阈值应被拒");
        assert_eq!(threshold_err.0, "invalid_threshold");
        let category_err = normalize_policy_body("   ", &body(None, None, None, None), "a")
            .expect_err("空分类应被拒");
        assert_eq!(category_err.0, "invalid_category");
    }

    #[test]
    fn policy_list_json_carries_caliber_and_limits() {
        let policy = persistence::AlarmPolicy {
            category: "线路短路".into(),
            level: Some("critical".into()),
            threshold_value: Some(1.0),
            delay_seconds: 10,
            silence_seconds: 60,
            enabled: true,
            note: "示例".into(),
            revision: 2,
            updated_at: "2026-10-19T12:00:00+00:00".into(),
            updated_by: "admin".into(),
        };
        let value = policy_list_json(&[policy]);
        assert_eq!(value["total"], 1);
        assert_eq!(value["records"][0]["category"], "线路短路");
        assert_eq!(value["records"][0]["enabled"], true);
        assert_eq!(value["limits"]["delay_seconds_max"], 3_600);
        assert_eq!(value["limits"]["silence_seconds_max"], 86_400);
        assert!(value["caliber"].as_str().unwrap().contains("屏蔽"));
    }
}
