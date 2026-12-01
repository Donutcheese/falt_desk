//! 需求①（工业级稳定性）：运行时指标的时间序列采样与告警留痕。
//!
//! Prometheus 文本接口是给外部监控抓的，但现场经常没有外部监控：这里把系统指标按固定
//! 间隔落一条标量采样（`metric_samples`），并在告警状态发生跳变时写一条审计
//! （`action = system.alert`）。前者让「昨天下午三点在途多少」可回看，后者让「红过没有、
//! 什么时候红的」可追溯，两者都不依赖外部组件。

use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};

use axum::{
    extract::{Query, State},
    http::HeaderMap,
    response::{IntoResponse, Response},
    Json,
};
use persistence::MetricSample;
use serde::Deserialize;
use serde_json::{json, Value};
use tracing::warn;

use crate::system_metrics::{self, Alert};
use crate::AppState;

/// 历史接口口径：说清采样间隔、只存标量、读不到写 null、保留天数与告警留痕规则。
pub const HISTORY_CALIBER: &str = "指标历史由服务端按固定间隔采样落库（默认 60 秒一条，只存标量，不存原始快照）：运行时长、在途、连接池、延迟 p95、异常留存、护栏计数与告警条数。读不到的计数写 null 而不是 0。采样保留天数可配（默认 7 天），每次采样顺手清理过期行。告警状态发生跳变（ok → warn/critical、或恢复正常）时写一条审计 action=system.alert，供追溯；状态没变不重复写。";

/// 采样间隔默认 60 秒。
pub const DEFAULT_SAMPLE_SECONDS: i64 = 60;
/// 采样间隔下限：再密就是压测自己的数据库了。
pub const MIN_SAMPLE_SECONDS: i64 = 5;
/// 采样间隔上限 1 小时。
pub const MAX_SAMPLE_SECONDS: i64 = 3_600;
/// 采样保留默认 7 天。
pub const DEFAULT_RETENTION_DAYS: i64 = 7;
pub const MIN_RETENTION_DAYS: i64 = 1;
pub const MAX_RETENTION_DAYS: i64 = 90;
/// 历史查询默认回看 60 分钟。
pub const DEFAULT_HISTORY_MINUTES: i64 = 60;
/// 最多回看 7 天（与默认保留天数一致）。
pub const MAX_HISTORY_MINUTES: i64 = 10_080;
/// 历史查询默认返回 120 条（60 分钟 × 1 条/分钟 = 60 条，留一倍余量）。
pub const DEFAULT_HISTORY_LIMIT: i64 = 120;
pub const MAX_HISTORY_LIMIT: i64 = 1_000;

/// 解析采样配置：间隔（`None` = 关闭）、保留天数、以及要打到日志里的回落说明。
pub fn resolve_sampler(sample_seconds: Option<&str>, retention_days: Option<&str>) -> (Option<i64>, i64, Vec<String>) {
    let mut warnings = Vec::new();
    let interval = match parse_int(
        "FAULT_PLATFORM_METRICS_SAMPLE_SECONDS",
        sample_seconds,
        MIN_SAMPLE_SECONDS,
        MAX_SAMPLE_SECONDS,
        DEFAULT_SAMPLE_SECONDS,
        &mut warnings,
    ) {
        0 => None,
        value => Some(value),
    };
    let retention = parse_int(
        "FAULT_PLATFORM_METRICS_RETENTION_DAYS",
        retention_days,
        MIN_RETENTION_DAYS,
        MAX_RETENTION_DAYS,
        DEFAULT_RETENTION_DAYS,
        &mut warnings,
    );
    (interval, retention, warnings)
}

fn parse_int(name: &str, raw: Option<&str>, min: i64, max: i64, default: i64, warnings: &mut Vec<String>) -> i64 {
    let Some(text) = raw.map(str::trim).filter(|text| !text.is_empty()) else {
        return default;
    };
    match text.parse::<i64>() {
        // 0 是「关闭」的显式写法，不能当成越界回落。
        Ok(0) => 0,
        Ok(value) if (min..=max).contains(&value) => value,
        Ok(value) => {
            warnings.push(format!("{name}={value} 超出 {min}..={max}，已回落默认 {default}"));
            default
        }
        Err(_) => {
            warnings.push(format!("{name}={text} 不是整数，已回落默认 {default}"));
            default
        }
    }
}

fn number(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.parse::<f64>().ok(),
        _ => None,
    }
}

fn int(value: Option<&Value>) -> i64 {
    number(value).map(|value| value as i64).unwrap_or(0)
}

/// 从一份指标快照抽出一条采样。纯函数：同一份快照 + 同一份告警永远抽出同一条采样。
pub fn sample_from(snapshot: &Value, alerts: &[Alert]) -> MetricSample {
    let guard = &snapshot["guard"];
    let pool = &snapshot["db"]["pool"];
    let warn_count = alerts.iter().filter(|alert| alert.state == "warn").count() as i64;
    let critical_count = alerts.iter().filter(|alert| alert.state == "critical").count() as i64;
    MetricSample {
        sampled_at: snapshot["generated_at"]
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)),
        uptime_seconds: int(snapshot.get("uptime_seconds")),
        inflight: int(guard.get("inflight")),
        pool_size: int(pool.get("size")),
        pool_idle: int(pool.get("idle")),
        pool_max: int(pool.get("max")),
        faults_total: number(snapshot.get("faults_total")).map(|value| value as i64),
        quarantine_pending: number(snapshot.get("quarantine_pending")).map(|value| value as i64),
        latency_upload_p95_ms: number(snapshot["latency"]["upload"].get("p95_ms")),
        latency_process_p95_ms: number(snapshot["latency"]["process"].get("p95_ms")),
        timeout_total: int(guard.get("timeout_total")),
        rejected_total: int(guard.get("rejected_total")),
        rate_limited_total: int(guard.get("rate_limited_total")),
        connections_active: int(guard["connections"].get("active")),
        alerts_warn: warn_count,
        alerts_critical: critical_count,
    }
}

/// 一条告警状态跳变（`from` → `to`），用于写审计留痕。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transition {
    pub code: String,
    pub from: String,
    pub to: String,
}

/// 与上一次采样比较，找出状态发生变化的规则。纯函数，`previous` 里没有的规则按 `ok` 处理。
pub fn detect_transitions(previous: &BTreeMap<String, String>, alerts: &[Alert]) -> Vec<Transition> {
    let mut transitions = Vec::new();
    for alert in alerts {
        let before = previous.get(alert.code).map(String::as_str).unwrap_or("ok");
        if before != alert.state {
            transitions.push(Transition {
                code: alert.code.to_string(),
                from: before.to_string(),
                to: alert.state.to_string(),
            });
        }
    }
    transitions
}

fn last_states() -> &'static Mutex<BTreeMap<String, String>> {
    static LAST_STATES: OnceLock<Mutex<BTreeMap<String, String>>> = OnceLock::new();
    LAST_STATES.get_or_init(|| Mutex::new(BTreeMap::new()))
}

/// 采一条样：落库 → 比对告警跳变写审计 → 清理过期行。返回刚落库的采样。
pub async fn record_once(state: &AppState, retention_days: i64) -> Result<MetricSample, String> {
    let snapshot = system_metrics::snapshot(state).await;
    let alerts = system_metrics::evaluate(&snapshot);
    let sample = sample_from(&snapshot, &alerts);
    state
        .store
        .insert_metric_sample(&sample)
        .await
        .map_err(|error| format!("指标采样落库失败：{error}"))?;

    let transitions = {
        let mut states = match last_states().lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let transitions = detect_transitions(&states, &alerts);
        *states = alerts.iter().map(|alert| (alert.code.to_string(), alert.state.to_string())).collect();
        transitions
    };
    for transition in transitions {
        let detail = format!(
            "告警规则 {} 从 {} 变为 {}（采样时间 {}）",
            transition.code, transition.from, transition.to, sample.sampled_at
        );
        if let Err(error) = state
            .store
            .append_audit("system", "系统采样", "system.alert", "alert_rule", &transition.code, &transition.to, &detail)
            .await
        {
            warn!("告警状态跳变写审计失败：{error}");
        }
    }

    let cutoff = (chrono::Utc::now() - chrono::Duration::days(retention_days)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    match state.store.prune_metric_samples(&cutoff).await {
        Ok(removed) if removed > 0 => tracing::info!("清理过期指标采样 {removed} 行（保留 {retention_days} 天）"),
        Ok(_) => {}
        Err(error) => warn!("清理过期指标采样失败：{error}"),
    }
    Ok(sample)
}

/// 启动采样循环。第一拍在下发间隔之后（不在启动瞬间就写一条）。
pub fn spawn_metric_sampler(state: AppState) {
    let sample_seconds = std::env::var("FAULT_PLATFORM_METRICS_SAMPLE_SECONDS").ok();
    let retention_days = std::env::var("FAULT_PLATFORM_METRICS_RETENTION_DAYS").ok();
    let (interval, retention, warnings) = resolve_sampler(sample_seconds.as_deref(), retention_days.as_deref());
    for warning in warnings {
        warn!("{warning}");
    }
    let Some(seconds) = interval else {
        tracing::info!("指标采样已关闭（FAULT_PLATFORM_METRICS_SAMPLE_SECONDS=0）");
        return;
    };
    tracing::info!("指标采样已启动：每 {seconds} 秒一条，保留 {retention} 天");
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(std::time::Duration::from_secs(seconds.max(1) as u64));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // interval 的第一拍是立即返回的；先消费掉，保证启动后第一条约在 seconds 秒之后。
        ticker.tick().await;
        loop {
            ticker.tick().await;
            if let Err(error) = record_once(&state, retention).await {
                warn!("指标采样失败：{error}");
            }
        }
    });
}

/// `GET /api/v2/system/metrics/history` 的查询参数。
#[derive(Debug, Deserialize)]
pub struct HistoryQuery {
    pub minutes: Option<i64>,
    pub limit: Option<i64>,
}

/// `GET /api/v2/system/metrics/history`：回看最近一段时间内的采样（时间正序）。
pub async fn history(State(state): State<AppState>, headers: HeaderMap, Query(query): Query<HistoryQuery>) -> Response {
    if let Err(response) = crate::auth::require_v2(&state, &headers, "ops.manage").await {
        return response;
    }
    let minutes = query.minutes.unwrap_or(DEFAULT_HISTORY_MINUTES).clamp(1, MAX_HISTORY_MINUTES);
    let limit = query.limit.unwrap_or(DEFAULT_HISTORY_LIMIT).clamp(1, MAX_HISTORY_LIMIT);
    let cutoff = (chrono::Utc::now() - chrono::Duration::minutes(minutes)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    match state.store.list_metric_samples(limit).await {
        Ok(samples) => {
            let samples: Vec<MetricSample> = samples.into_iter().filter(|sample| sample.sampled_at >= cutoff).collect();
            let count = samples.len();
            Json(json!({
                "samples": samples,
                "count": count,
                "minutes": minutes,
                "limit": limit,
                "generated_at": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                "caliber": HISTORY_CALIBER,
            }))
            .into_response()
        }
        Err(error) => crate::store_response(error, true),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot() -> Value {
        json!({
            "generated_at": "2026-10-22T08:00:00Z",
            "uptime_seconds": 3600,
            "faults_total": 7,
            "quarantine_pending": 2,
            "db": { "pool": { "size": 3, "idle": 1, "max": 16 } },
            "latency": { "upload": { "p95_ms": 12.5 }, "process": { "p95_ms": null } },
            "guard": {
                "inflight": 2,
                "timeout_total": 1,
                "rejected_total": 3,
                "rate_limited_total": 4,
                "connections": { "active": 5 },
            },
        })
    }

    fn alerts(states: &[(&'static str, &'static str)]) -> Vec<Alert> {
        states
            .iter()
            .map(|(code, state)| Alert { code, label: "测试规则", state, detail: String::new(), metric: "fault_platform_test" })
            .collect()
    }

    #[test]
    fn sample_keeps_scalars_and_null_for_missing_latency() {
        let sample = sample_from(&snapshot(), &alerts(&[("a", "warn"), ("b", "ok"), ("c", "critical")]));
        assert_eq!(sample.sampled_at, "2026-10-22T08:00:00Z");
        assert_eq!(sample.uptime_seconds, 3600);
        assert_eq!(sample.inflight, 2);
        assert_eq!(sample.pool_size, 3);
        assert_eq!(sample.pool_idle, 1);
        assert_eq!(sample.pool_max, 16);
        assert_eq!(sample.faults_total, Some(7));
        assert_eq!(sample.quarantine_pending, Some(2));
        assert_eq!(sample.latency_upload_p95_ms, Some(12.5));
        // 样本不足的延迟必须留 null，不能写成 0 冒充「很快」。
        assert_eq!(sample.latency_process_p95_ms, None);
        assert_eq!(sample.timeout_total, 1);
        assert_eq!(sample.rejected_total, 3);
        assert_eq!(sample.rate_limited_total, 4);
        assert_eq!(sample.connections_active, 5);
        assert_eq!(sample.alerts_warn, 1);
        assert_eq!(sample.alerts_critical, 1);
    }

    #[test]
    fn missing_data_counts_stay_null() {
        let snapshot = json!({ "generated_at": "2026-10-22T08:00:00Z", "guard": {}, "db": { "pool": {} } });
        let sample = sample_from(&snapshot, &[]);
        assert_eq!(sample.faults_total, None);
        assert_eq!(sample.quarantine_pending, None);
        assert_eq!(sample.latency_upload_p95_ms, None);
        assert_eq!(sample.pool_max, 0);
    }

    #[test]
    fn transitions_only_report_changed_rules() {
        let mut previous = BTreeMap::new();
        previous.insert("a".to_string(), "ok".to_string());
        previous.insert("b".to_string(), "warn".to_string());
        let transitions = detect_transitions(&previous, &alerts(&[("a", "warn"), ("b", "warn"), ("c", "critical")]));
        assert_eq!(
            transitions,
            vec![
                Transition { code: "a".into(), from: "ok".into(), to: "warn".into() },
                Transition { code: "c".into(), from: "ok".into(), to: "critical".into() },
            ]
        );
    }

    #[test]
    fn recovery_is_a_transition_too() {
        let mut previous = BTreeMap::new();
        previous.insert("a".to_string(), "critical".to_string());
        let transitions = detect_transitions(&previous, &alerts(&[("a", "ok")]));
        assert_eq!(transitions[0].from, "critical");
        assert_eq!(transitions[0].to, "ok");
    }

    #[test]
    fn sampler_defaults_and_zero_disables() {
        let (interval, retention, warnings) = resolve_sampler(None, None);
        assert_eq!(interval, Some(DEFAULT_SAMPLE_SECONDS));
        assert_eq!(retention, DEFAULT_RETENTION_DAYS);
        assert!(warnings.is_empty());

        let (interval, _, warnings) = resolve_sampler(Some("0"), None);
        assert_eq!(interval, None);
        assert!(warnings.is_empty(), "0 是显式关闭，不该有回落告警：{warnings:?}");

        // 越界一律回落默认（不是夹到边界），并把回落原因写进告警文案。
        let (interval, retention, warnings) = resolve_sampler(Some("1"), Some("1000"));
        assert_eq!(interval, Some(DEFAULT_SAMPLE_SECONDS));
        assert_eq!(retention, DEFAULT_RETENTION_DAYS);
        assert_eq!(warnings.len(), 2);
        assert!(warnings[0].contains("FAULT_PLATFORM_METRICS_SAMPLE_SECONDS"), "{warnings:?}");

        let (interval, retention, warnings) = resolve_sampler(Some("abc"), Some(""));
        assert_eq!(interval, Some(DEFAULT_SAMPLE_SECONDS));
        assert_eq!(retention, DEFAULT_RETENTION_DAYS);
        assert_eq!(warnings.len(), 1);
    }
}
