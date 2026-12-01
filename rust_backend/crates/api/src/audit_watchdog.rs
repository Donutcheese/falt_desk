//! 审计日志固化链的后台巡检与异常预警（docx §4.5 段 108：日志异常自动预警）。
//!
//! 巡检只读固化链，不改动任何日志；发现链不一致时通过告警中心发一条「日志完整性」
//! 严重告警，并带 `dedup_key`，重复巡检只刷新最近发生时间，不会刷屏。

use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use chrono::Utc;
use persistence::{AlarmInput, Store};

/// 默认巡检间隔（秒），可用 `FAULT_PLATFORM_AUDIT_CHECK_SECONDS` 覆盖。
const DEFAULT_INTERVAL_SECONDS: u64 = 300;
/// 巡检间隔下限：过密只会白白扫表。
const MIN_INTERVAL_SECONDS: u64 = 10;
const ALARM_CATEGORY: &str = "日志完整性";
const ALARM_TITLE: &str = "审计日志固化链校验失败";
const ALARM_DEDUP_KEY: &str = "audit_chain_broken";

#[derive(Debug, Clone, Default)]
struct WatchStatus {
    last_checked_at: Option<String>,
    last_ok: Option<bool>,
    checks: u64,
    failures: u64,
}

static STATUS: OnceLock<Mutex<WatchStatus>> = OnceLock::new();

fn status_cell() -> &'static Mutex<WatchStatus> {
    STATUS.get_or_init(|| Mutex::new(WatchStatus::default()))
}

/// 巡检间隔（秒）。配置为 `0` 表示关闭自动巡检。
pub fn interval_seconds() -> u64 {
    std::env::var("FAULT_PLATFORM_AUDIT_CHECK_SECONDS")
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .map_or(DEFAULT_INTERVAL_SECONDS, |value| {
            if value == 0 {
                0
            } else {
                value.max(MIN_INTERVAL_SECONDS)
            }
        })
}

/// 巡检状态，供 `GET /api/v2/audit-logs/integrity` 挂进返回体。
pub fn status_json() -> serde_json::Value {
    let interval = interval_seconds();
    let status = {
        let guard = status_cell()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.clone()
    };
    serde_json::json!({
        "enabled": interval > 0,
        "interval_s": interval,
        "last_checked_at": status.last_checked_at,
        "last_ok": status.last_ok,
        "checks": status.checks,
        "failures": status.failures,
        "alarm_title": ALARM_TITLE,
    })
}

fn record(checked_at: &str, ok: bool) {
    let mut guard = status_cell()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    guard.last_checked_at = Some(checked_at.to_string());
    guard.last_ok = Some(ok);
    guard.checks += 1;
    if !ok {
        guard.failures += 1;
    }
}

/// 链异常时写入告警；已存在同键告警时只刷新最近发生时间。
async fn raise_alarm(store: &Store, report: &serde_json::Value) -> Option<(i64, bool)> {
    let checked = report["checked"].as_i64().unwrap_or(0);
    let bad = report["first_bad_entry"]
        .as_i64()
        .map_or_else(|| "未知".to_string(), |id| id.to_string());
    let head = report["head_hash"].as_str().unwrap_or("—");
    let content = format!(
        "巡检 {checked} 条固化链，首个异常条目 {bad}，链尾 {head}；请核对 audit_logs 与 audit_chain 是否被改动。"
    );
    let input = AlarmInput {
        occurred_at: Utc::now().to_rfc3339(),
        level: "critical".into(),
        category: ALARM_CATEGORY.into(),
        title: ALARM_TITLE.into(),
        content,
        line_id: None,
        line_name: None,
        device_id: None,
        source: "system".into(),
        dedup_key: Some(ALARM_DEDUP_KEY.into()),
    };
    // 走告警策略准入：运维若给「日志完整性」分类配了延时/屏蔽，看门狗也要遵守。
    match store.admit_alarm_record(&input, None).await {
        Ok(admission) => match admission.id {
            Some(id) => Some((id, admission.deduplicated)),
            None => {
                tracing::info!(
                    outcome = %admission.outcome,
                    code = admission.code.as_deref().unwrap_or("-"),
                    "日志完整性预警被告警策略收下：{}",
                    admission.message
                );
                None
            }
        },
        Err(error) => {
            tracing::warn!(error = %error, "日志完整性预警写入失败");
            None
        }
    }
}

/// 执行一次巡检：返回巡检结果，链异常时顺带生成预警告警。
pub async fn check_once(store: &Store) -> serde_json::Value {
    let checked_at = Utc::now().to_rfc3339();
    match store.verify_audit_chain().await {
        Ok(report) => {
            let verified = report["verified"].as_bool().unwrap_or(false);
            record(&checked_at, verified);
            let mut result = serde_json::json!({
                "checked_at": checked_at,
                "verified": verified,
            });
            if let Some(object) = result.as_object_mut() {
                object.insert("report".into(), report.clone());
            }
            if !verified {
                if let Some((alarm_id, deduplicated)) = raise_alarm(store, &report).await {
                    if let Some(object) = result.as_object_mut() {
                        object.insert("alarm_id".into(), serde_json::json!(alarm_id));
                        object.insert("alarm_deduplicated".into(), serde_json::json!(deduplicated));
                    }
                }
            }
            result
        }
        Err(error) => {
            record(&checked_at, false);
            serde_json::json!({
                "checked_at": checked_at,
                "verified": false,
                "error": error.to_string(),
            })
        }
    }
}

/// 启动后台巡检。间隔配成 `0` 时只记一条日志，不开任务。
pub fn spawn_audit_watchdog(store: Store) {
    let interval = interval_seconds();
    if interval == 0 {
        tracing::info!("审计固化链自动巡检已关闭（FAULT_PLATFORM_AUDIT_CHECK_SECONDS=0）");
        return;
    }
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(interval));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            ticker.tick().await;
            let result = check_once(&store).await;
            if result["verified"].as_bool().unwrap_or(false) {
                tracing::info!("审计固化链自动巡检通过");
            } else {
                tracing::warn!(%result, "审计固化链自动巡检发现异常");
            }
        }
    });
}
