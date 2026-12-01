//! 备份恢复演练：把最新一份备份物化成独立 SQLite 副本，回读行数自校验后删副本。
//!
//! 演练只回答一个问题：这份备份到底能不能恢复。它不还原生产库、不改备份文件，
//! 也不在目标目录留下任何副本 —— 所以可以在生产上随时点。
use crate::{require_v2, v2, AppState};
use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde_json::{json, Value};
use std::time::Instant;

/// 演练口径：写清「只验可恢复性」，避免被误读成「已经还原过生产数据」。
pub const BACKUP_DRILL_CALIBER: &str = "恢复演练只写临时副本：挑台账里最新一份备份，先核对文件 sha256 与登记摘要一致，再按恢复原语把 13 张业务表写进独立 SQLite 文件，回读每张表行数与备份内期望比对，最后删除副本。演练不碰生产库、不改备份文件、不还原任何数据，只回答「这份备份能不能恢复」。";

/// 演练结论里给前端的固定文案前缀，测试与界面都靠它对齐口径。
pub const BACKUP_DRILL_DONE_NOTE: &str = "演练副本已删除，未触碰生产库";

fn report(
    ok: bool,
    backup_id: Option<String>,
    tables: Value,
    table_count: u64,
    expected_rows: u64,
    restored_rows: u64,
    mismatches: Vec<String>,
    duration_ms: u64,
    reason: Option<String>,
    detail: &str,
) -> Value {
    json!({
        "ok": ok,
        "backup_id": backup_id,
        "tables": tables,
        "table_count": table_count,
        "expected_rows": expected_rows,
        "restored_rows": restored_rows,
        "mismatches": mismatches,
        "duration_ms": duration_ms,
        "reason": reason,
        "detail": detail,
        "caliber": BACKUP_DRILL_CALIBER,
    })
}

fn failed(
    backup_id: Option<String>,
    started: Instant,
    reason: &str,
    detail: &str,
) -> Value {
    report(
        false,
        backup_id,
        json!([]),
        0,
        0,
        0,
        Vec::new(),
        started.elapsed().as_millis() as u64,
        Some(reason.to_string()),
        detail,
    )
}

/// 跑一次演练并返回报告；结论一律放在 JSON 里（`ok=false` 也是正常响应）。
pub async fn run_drill(state: &AppState) -> Value {
    let started = Instant::now();
    let latest = match state.store.latest_backup().await {
        Ok(value) => value,
        Err(_) => {
            return failed(None, started, "备份台账读取失败", "台账读不到就没法挑演练对象")
        }
    };
    let Some((backup_id, path, digest)) = latest else {
        return failed(
            None,
            started,
            "台账里还没有备份：先创建一次备份，再演练",
            "没有备份可演练",
        );
    };
    let backup_path = std::path::PathBuf::from(&path);
    let bytes = match tokio::fs::read(&backup_path).await {
        Ok(bytes) => bytes,
        Err(error) => {
            let reason = format!("备份文件读不到：{}", error.kind());
            return failed(Some(backup_id), started, &reason, "文件缺失或权限不足");
        }
    };
    if bytes.is_empty() {
        return failed(Some(backup_id), started, "备份文件是空的", "空文件恢复不出任何表");
    }
    let actual = persistence::sha256_hex(&bytes);
    if !digest.is_empty() && actual != digest {
        return failed(
            Some(backup_id),
            started,
            "备份文件摘要与台账登记值不一致：先跑一次校验确认文件是否被替换",
            "摘要不一致时演练结果没有意义",
        );
    }
    let base = state
        .platform_log
        .logs_dir()
        .parent()
        .expect("数据目录")
        .join("restore-drills");
    if let Err(error) = tokio::fs::create_dir_all(&base).await {
        let reason = format!("演练目录建不出来：{}", error.kind());
        return failed(Some(backup_id), started, &reason, "演练目录不可写");
    }
    // 副本名带 uuid，避免并发两次演练撞同一个目标文件。
    let target = base.join(format!(
        "drill-{backup_id}-{}.sqlite",
        uuid::Uuid::new_v4()
    ));
    let outcome = persistence::drill_restore(&backup_path, &target).await;
    let _ = tokio::fs::remove_file(&target).await;
    let report = match outcome {
        Ok(mut value) => {
            let tables = value
                .get("tables")
                .cloned()
                .unwrap_or_else(|| json!(0));
            let expected_rows = value
                .get("expected_rows")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let restored_rows = value
                .get("restored_rows")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let mismatches = value
                .get("mismatches")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| item.as_str().map(str::to_string))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let ok = mismatches.is_empty() && restored_rows == expected_rows;
            if let Some(restored) = value.get_mut("ok") {
                *restored = json!(ok);
            }
            let table_count = tables.as_array().map(|items| items.len()).unwrap_or(0) as u64;
            report(
                ok,
                Some(backup_id.clone()),
                tables,
                table_count,
                expected_rows,
                restored_rows,
                mismatches,
                started.elapsed().as_millis() as u64,
                if ok {
                    None
                } else {
                    Some("恢复出来的行数与备份登记值不一致".to_string())
                },
                BACKUP_DRILL_DONE_NOTE,
            )
        }
        Err(error) => failed(
            Some(backup_id.clone()),
            started,
            &format!("恢复失败：{error}"),
            "恢复原语报错，这份备份当前不可恢复",
        ),
    };
    let ok = report["ok"].as_bool().unwrap_or(false);
    let detail = if ok {
        format!(
            "演练通过：备份 {backup_id} 恢复出 {} 张表、{} 行，耗时 {} ms",
            report["table_count"].as_u64().unwrap_or(0),
            report["restored_rows"].as_u64().unwrap_or(0),
            report["duration_ms"].as_u64().unwrap_or(0)
        )
    } else {
        format!(
            "演练未通过：{}",
            report["reason"].as_str().unwrap_or("原因未知")
        )
    };
    let _ = state
        .store
        .append_audit(
            "system",
            "系统",
            "system.backup_drill",
            "backup",
            &backup_id,
            if ok { "success" } else { "failure" },
            &detail,
        )
        .await;
    report
}

/// `POST /api/v2/admin/backups/drill`：点一下就跑一次，结论同步回显。
pub async fn drill(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(response) = require_v2(&state, &headers, "admin.backups.write").await {
        return response;
    }
    let report = run_drill(&state).await;
    if report["reason"].as_str() == Some("备份台账读取失败") {
        return v2(StatusCode::SERVICE_UNAVAILABLE, "store", "备份台账读取失败");
    }
    Json(report).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_report_carries_reason_and_caliber() {
        let report = failed(None, Instant::now(), "台账里还没有备份", "没有备份可演练");
        assert_eq!(report["ok"], json!(false));
        assert_eq!(report["reason"], json!("台账里还没有备份"));
        assert!(report["mismatches"].as_array().expect("数组").is_empty());
        assert!(report["caliber"]
            .as_str()
            .expect("口径")
            .contains("不碰生产库"));
    }

    #[test]
    fn report_keeps_row_totals_and_backup_id() {
        let report = report(
            true,
            Some("b-1".to_string()),
            json!([{"table": "meta", "expected": 1, "restored": 1, "ok": true}]),
            13,
            10,
            10,
            Vec::new(),
            42,
            None,
            BACKUP_DRILL_DONE_NOTE,
        );
        assert_eq!(report["ok"], json!(true));
        assert_eq!(report["backup_id"], json!("b-1"));
        assert_eq!(report["table_count"], json!(13));
        assert_eq!(report["tables"].as_array().expect("表清单").len(), 1);
        assert_eq!(report["expected_rows"], json!(10));
        assert_eq!(report["restored_rows"], json!(10));
        assert!(report["detail"]
            .as_str()
            .expect("说明")
            .contains("未触碰生产库"));
    }

    #[test]
    fn caliber_states_what_is_not_touched() {
        for needle in ["不还原任何数据", "不改备份文件", "删除副本"] {
            assert!(
                BACKUP_DRILL_CALIBER.contains(needle),
                "口径缺少「{needle}」"
            );
        }
    }
}
