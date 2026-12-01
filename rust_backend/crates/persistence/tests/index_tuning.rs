//! docx 段 235：数据表索引（线路ID、时间、终端ID、报文类型）。
//!
//! 两类断言：
//! 1. 新索引确实建在库里（`sqlite_master`）；
//! 2. 真实查询形态的执行计划用得上这些索引（`EXPLAIN QUERY PLAN`），
//!    避免「建了索引但查询条件写法导致全表扫描」的自欺。

use persistence::Store;
use sqlx::{AnyPool, Row};
use std::path::Path;

/// 与 `Store::connect` 一致：整条路径逐字节百分号编码，避免盘符冒号被当作端口。
fn encode(path: &Path) -> String {
    path.to_string_lossy()
        .as_bytes()
        .iter()
        .map(|byte| format!("%{byte:02X}"))
        .collect()
}

async fn raw_pool(path: &Path) -> AnyPool {
    sqlx::any::install_default_drivers();
    sqlx::any::AnyPoolOptions::new()
        .max_connections(1)
        .connect(&format!("sqlite://{}?mode=rwc", encode(path)))
        .await
        .unwrap()
}

/// 索引名清单：SQLite 侧与 MariaDB 侧同名，便于生产核对脚本按名比对。
const EXPECTED_INDEXES: &[&str] = &[
    "idx_waves_device_received",
    "idx_waves_packet_received",
    "idx_fault_line_occurred",
    "idx_fault_type_occurred",
    "idx_fault_status_occurred",
    "idx_wave_packet_line_window",
    "idx_alarm_line_occurred",
    "idx_alarm_device_occurred",
    "idx_audit_occurred",
];

/// 真实查询形态 → 期望命中的索引。
const PLANS: &[(&str, &str)] = &[
    (
        "SELECT wave_id, device_id FROM waves WHERE device_id = ? AND received_at >= ? ORDER BY received_at DESC LIMIT 20",
        "idx_waves_device_received",
    ),
    (
        "SELECT wave_id FROM waves WHERE packet_type = ? ORDER BY received_at DESC LIMIT 20",
        "idx_waves_packet_received",
    ),
    (
        "SELECT record_id FROM fault_records WHERE line_id = ? AND occurred_at >= ? AND occurred_at <= ? ORDER BY occurred_at DESC LIMIT 20",
        "idx_fault_line_occurred",
    ),
    (
        "SELECT record_id FROM fault_records WHERE status = ? ORDER BY occurred_at DESC LIMIT 20",
        "idx_fault_status_occurred",
    ),
    (
        "SELECT record_id FROM fault_records WHERE fault_type = ? ORDER BY occurred_at DESC LIMIT 20",
        "idx_fault_type_occurred",
    ),
    (
        "SELECT packet_id FROM wave_packets WHERE line_id = ? ORDER BY window_start DESC LIMIT 20",
        "idx_wave_packet_line_window",
    ),
    (
        "SELECT id FROM alarm_records WHERE device_id = ? ORDER BY occurred_at DESC LIMIT 20",
        "idx_alarm_device_occurred",
    ),
    (
        "SELECT id FROM audit_logs ORDER BY occurred_at DESC, id DESC LIMIT 20",
        "idx_audit_occurred",
    ),
];

#[tokio::test]
async fn index_tuning_covers_docx_235_dimensions() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("platform.sqlite");
    let store = Store::connect(&path).await.unwrap();
    drop(store);
    let pool = raw_pool(&path).await;

    // 1) 索引存在
    let rows = sqlx::query("SELECT name FROM sqlite_master WHERE type = 'index'")
        .fetch_all(&pool)
        .await
        .unwrap();
    let mut names = Vec::new();
    for row in rows {
        names.push(row.try_get::<String, _>("name").unwrap());
    }
    for expected in EXPECTED_INDEXES {
        assert!(
            names.iter().any(|name| name == expected),
            "缺少索引 {expected}，现有：{names:?}"
        );
    }

    // 2) 执行计划用得上索引
    for (sql, index) in PLANS {
        let rows = sqlx::query(&format!("EXPLAIN QUERY PLAN {sql}"))
            .fetch_all(&pool)
            .await
            .unwrap();
        let mut detail = String::new();
        for row in rows {
            detail.push_str(&row.try_get::<String, _>("detail").unwrap());
            detail.push('\n');
        }
        assert!(
            detail.contains(index),
            "执行计划未命中 {index}：\n{detail}"
        );
        assert!(
            !detail.contains("SCAN ") || detail.contains(index),
            "查询 {sql} 走了全表扫描：\n{detail}"
        );
    }
}
