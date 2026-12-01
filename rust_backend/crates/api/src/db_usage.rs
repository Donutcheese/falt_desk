//! 库容与保留概览（需求① 工业级稳定性：容量问题先要看得见）。
//!
//! 只读：把「库里一共多大、哪些表在长大、哪些表有保留策略」一次算清。
//! 行数一律 `COUNT(*)`，不用统计估算；保留策略的改写在既有
//! `PUT /api/v2/admin/retention-policies/{table}`，本接口不改任何东西。

use axum::{
    extract::State,
    http::HeaderMap,
    response::{IntoResponse, Response},
    Json,
};
use serde_json::{json, Value};

use crate::{auth, AppState};

/// 库容口径：说清「行数怎么算、字节从哪来、保留策略只读」。
pub const DB_USAGE_CALIBER: &str = "行数来自各表 COUNT(*)，不是统计估算；字节数 MariaDB 取 information_schema 的 data_length+index_length（InnoDB 估算值，含索引），SQLite 取 page_count×page_size（真实文件页数）；保留策略来自 retention_policies 表，enabled=0 或没有策略行的表会一直长下去。本接口只读，不改策略；「无界增长点」只算没登记策略的表，有策略但停用的单列在 `policies_disabled`。";

/// 按主键 upsert / 只存配置的表：即使没有保留策略也天生有界。
const BOUNDED_TABLES: &[&str] = &[
    "alarm_pending",
    "alarm_policies",
    "alarm_records",
    "alarms",
    "audit_chain",
    "backups",
    "correction_profiles",
    "device_presence",
    "device_working_status",
    "fault_spans",
    "fault_type_judgements",
    "ha_lease",
    "meta",
    "pairing_evictions",
    "param_versions",
    "parse_rules",
    "retention_policies",
    "sessions",
    "topology_versions",
    "users",
];

/// 保留策略行的 `enabled` 在 JSON 里是布尔（serde 从 i64 转出来），这里两种形态都认。
fn policy_enabled(item: &Value) -> bool {
    match item.get("enabled") {
        Some(Value::Bool(on)) => *on,
        Some(Value::Number(number)) => number.as_i64().map(|on| on != 0).unwrap_or(false),
        _ => false,
    }
}

#[cfg(test)]
/// 保留策略里「已启用」的表名与 hot_days。
fn enabled_policies(policies: &[Value]) -> Vec<(String, i64)> {
    let mut enabled = Vec::new();
    for item in policies {
        let table = item.get("table_name").and_then(|v| v.as_str()).unwrap_or("");
        let hot = item.get("hot_days").and_then(|v| v.as_i64()).unwrap_or(0);
        if !table.is_empty() && policy_enabled(item) {
            enabled.push((table.to_string(), hot));
        }
    }
    enabled
}

/// 行数前三名（同数按表名排），给界面写一句人话用。
fn largest_tables(rows: &[(String, i64)], limit: usize) -> Vec<Value> {
    let mut sorted: Vec<&(String, i64)> = rows.iter().collect();
    sorted.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    sorted
        .into_iter()
        .take(limit)
        .map(|(name, count)| json!({ "table": name, "rows": count }))
        .collect()
}

/// 没有启用保留策略、也不是天生有界的表：潜在的无界增长点。
/// 登记过保留策略的表名（不论启用与否）。
fn policy_tables(policies: &[Value]) -> Vec<String> {
    let mut tables = Vec::new();
    for item in policies {
        let table = item.get("table_name").and_then(|v| v.as_str()).unwrap_or("");
        if !table.is_empty() {
            tables.push(table.to_string());
        }
    }
    tables
}

/// 有策略但停用的表：这些表会一直长，但不需要再「登记策略」，只要把开关打开。
fn disabled_policies(policies: &[Value]) -> Vec<Value> {
    let mut disabled = Vec::new();
    for item in policies {
        let table = item.get("table_name").and_then(|v| v.as_str()).unwrap_or("");
        let hot = item.get("hot_days").and_then(|v| v.as_i64()).unwrap_or(0);
        if !table.is_empty() && !policy_enabled(item) {
            disabled.push(json!({ "table": table, "hot_days": hot }));
        }
    }
    disabled
}

/// 无界增长点：既没登记策略、也不是天生有界的表（这些才是真需要处理的）。
fn growth_risks(rows: &[(String, i64)], policies: &[Value]) -> Vec<Value> {
    let covered = policy_tables(policies);
    let mut risks = Vec::new();
    for (name, count) in rows {
        if BOUNDED_TABLES.contains(&name.as_str()) {
            continue;
        }
        if covered.iter().any(|table| table == name) {
            continue;
        }
        risks.push(json!({ "table": name, "rows": count }));
    }
    risks
}

/// `GET /api/v2/system/database`：库容与保留概览（只读）。
pub async fn database_usage(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(response) = auth::require_v2(&state, &headers, "ops.manage").await {
        return response;
    }
    let mariadb = state.store.is_mariadb();
    let rows = match state.store.table_row_counts().await {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(%error, "读取表行数失败");
            return (
                axum::http::StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({ "code": "store", "message": "读取表行数失败" })),
            )
                .into_response();
        }
    };
    let bytes = state.store.database_bytes().await.ok().flatten();
    let policies = state
        .store
        .list_retention_policies()
        .await
        .unwrap_or_default();
    let total_rows: i64 = rows.iter().map(|(_, count)| *count).sum();
    let risks = growth_risks(&rows, &policies);
    let disabled = disabled_policies(&policies);
    Json(json!({
        "dialect": if mariadb { "mariadb" } else { "sqlite" },
        "schema_revision": crate::SCHEMA_REVISION,
        "table_count": rows.len(),
        "total_rows": total_rows,
        "total_bytes": bytes,
        "bytes_note": if bytes.is_some() { "库规模已读到" } else { "这个库读不到字节数（不是 0）" },
        "tables": rows
            .iter()
            .map(|(name, count)| json!({ "table": name, "rows": count }))
            .collect::<Vec<_>>(),
        "largest": largest_tables(&rows, 3),
        "retention": policies,
        "growth_risks": risks,
        "policies_disabled": disabled,
        "generated_at": chrono::Utc::now().to_rfc3339(),
        "caliber": DB_USAGE_CALIBER,
    }))
    .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy(table: &str, hot_days: i64, enabled: i64) -> Value {
        json!({ "table_name": table, "hot_days": hot_days, "enabled": enabled != 0 })
    }

    #[test]
    fn 只把启用的保留策略算进来() {
        let policies = vec![
            policy("waves", 30, 1),
            policy("events", 7, 0),
            policy("audit_logs", 365, 1),
        ];
        let enabled = enabled_policies(&policies);
        assert_eq!(enabled.len(), 2);
        assert!(enabled.iter().any(|(table, hot)| table == "waves" && *hot == 30));
        assert!(!enabled.iter().any(|(table, _)| table == "events"));
    }

    #[test]
    fn 停用策略单列且不算无界增长() {
        let rows = vec![
            ("audit_logs".to_string(), 10i64),
            ("waves".to_string(), 5i64),
            ("link_comm_logs".to_string(), 2i64),
        ];
        let policies = vec![
            policy("audit_logs", 180, 0),
            policy("link_comm_logs", 30, 1),
        ];
        let disabled = disabled_policies(&policies);
        assert_eq!(disabled.len(), 1);
        assert_eq!(disabled[0]["table"], "audit_logs");
        assert_eq!(disabled[0]["hot_days"], 180);
        let risks = growth_risks(&rows, &policies);
        let names: Vec<&str> = risks.iter().filter_map(|risk| risk["table"].as_str()).collect();
        assert_eq!(names, vec!["waves"], "登记过策略的表不该再进无界增长点");
    }

    #[test]
    fn 全部启用时停用清单为空() {
        let policies = vec![policy("audit_logs", 180, 1), policy("waves", 30, 1)];
        assert!(disabled_policies(&policies).is_empty());
    }

    #[test]
    fn 启用标记布尔与数字都认() {
        let policies = vec![
            json!({ "table_name": "waves", "hot_days": 30, "enabled": true }),
            json!({ "table_name": "events", "hot_days": 7, "enabled": 1 }),
            json!({ "table_name": "jobs", "hot_days": 30, "enabled": false }),
            json!({ "table_name": "jobs", "hot_days": 30, "enabled": 0 }),
        ];
        let enabled = enabled_policies(&policies);
        assert_eq!(enabled.len(), 2);
        assert!(enabled.iter().any(|(table, _)| table == "waves"));
        assert!(enabled.iter().any(|(table, _)| table == "events"));
        assert!(!enabled.iter().any(|(table, _)| table == "jobs"));
    }

    #[test]
    fn 行数前三名按行数倒序且同数按表名() {
        let rows = vec![
            ("alpha".to_string(), 3),
            ("beta".to_string(), 9),
            ("gamma".to_string(), 3),
            ("delta".to_string(), 1),
        ];
        let largest = largest_tables(&rows, 3);
        assert_eq!(largest[0]["table"], json!("beta"));
        assert_eq!(largest[1]["table"], json!("alpha"));
        assert_eq!(largest[2]["table"], json!("gamma"));
        assert_eq!(largest.len(), 3);
    }

    #[test]
    fn 天生有界的表不算增长风险() {
        let rows = vec![
            ("meta".to_string(), 1),
            ("device_presence".to_string(), 3),
            ("link_comm_logs".to_string(), 12000),
        ];
        let risks = growth_risks(&rows, &[]);
        assert_eq!(risks.len(), 1);
        assert_eq!(risks[0]["table"], json!("link_comm_logs"));
        assert_eq!(risks[0]["rows"], json!(12000));
    }

    #[test]
    fn 有启用策略的表不算增长风险() {
        let rows = vec![
            ("waves".to_string(), 500),
            ("cold_archives".to_string(), 20),
        ];
        let policies = vec![policy("waves", 30, 1)];
        let risks = growth_risks(&rows, &policies);
        assert_eq!(risks.len(), 1);
        assert_eq!(risks[0]["table"], json!("cold_archives"));
    }

    #[test]
    fn 口径写清了只读与来源() {
        assert!(DB_USAGE_CALIBER.contains("只读"));
        assert!(DB_USAGE_CALIBER.contains("COUNT(*)"));
        assert!(DB_USAGE_CALIBER.contains("information_schema"));
    }
}
