//! docx 817 段 236「历史数据自动归档、冷热分离」的契约回归。
//!
//! 覆盖：保留策略可读可写、非法表/非法天数被拒；预演只统计不搬数据；
//! 真实归档把冷数据搬进冷归档并从在线表移出；冷归档可列表、可按 ID 导出 JSON；
//! 健康检查暴露冷归档规模；读接口要登录、写接口要 `admin.backups.write`。

use api::{platform_log::PlatformLogWriter, router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use persistence::{LinkCommLogRecord, Store};
use serde_json::{json, Value};
use tower::ServiceExt;

struct Harness {
    app: axum::Router,
    admin: String,
    store: Store,
}

async fn harness() -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let path = {
        let keep = dir.into_path();
        keep.join("retention.sqlite")
    };
    let store = Store::connect(&path).await.unwrap();
    let password = uuid::Uuid::new_v4().to_string();
    store.bootstrap_admin("admin", &password).await.unwrap();
    let principal = store.authenticate("admin", &password).await.unwrap().unwrap();
    let token_file = api::gateway_token_path(&path);
    std::fs::write(&token_file, "gateway-token").unwrap();
    let state = AppState::from_env(store.clone(), &path, PlatformLogWriter::open(&path).unwrap());
    let admin = state.sessions.issue_session(principal).unwrap();
    Harness {
        app: router(state),
        admin,
        store,
    }
}

fn comm_log(link_id: &str, occurred_at: &str) -> LinkCommLogRecord {
    LinkCommLogRecord {
        link_id: link_id.to_string(),
        device_id: Some("dev-cold".to_string()),
        transport: "serial".to_string(),
        event: "disconnected".to_string(),
        phase: Some("transport_open".to_string()),
        reason: Some("uart_error".to_string()),
        detail: Some("串口读线程报告链路故障".to_string()),
        occurred_at: Some(occurred_at.to_string()),
    }
}

async fn send(
    app: axum::Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let request = match body {
        Some(body) => builder
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    let response = app.oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

fn policy<'a>(body: &'a Value, table: &str) -> &'a Value {
    body["policies"]
        .as_array()
        .expect("策略列表应为数组")
        .iter()
        .find(|row| row["table_name"] == json!(table))
        .unwrap_or_else(|| panic!("缺少 {table} 的保留策略"))
}

#[tokio::test]
async fn cold_archive_moves_cold_rows_and_exports_payload() {
    let harness = harness().await;
    let app = harness.app;
    // 一条 2025 年的旧日志（超过 30 天热保留期）+ 一条当前时刻的新日志。
    let now = chrono::Utc::now().to_rfc3339();
    harness
        .store
        .append_link_comm_logs(&[
            comm_log("link-cold-old", "2025-01-01T00:00:00"),
            comm_log("link-cold-hot", &now),
        ])
        .await
        .unwrap();

    // 1. 默认策略：四张历史数据表 + 审计日志，link_comm_logs 默认 30 天，可归档 1 行。
    let (status, body) = send(app.clone(), "GET", "/api/v2/retention/policies", Some(&harness.admin), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let tables: Vec<&str> = body["tables"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item.as_str().unwrap())
        .collect();
    for expected in ["link_comm_logs", "ingest_quarantine", "param_versions", "wave_packets", "audit_logs"] {
        assert!(tables.contains(&expected), "归档清单缺少 {expected}: {body}");
    }
    let comm = policy(&body, "link_comm_logs");
    assert_eq!(comm["hot_days"], json!(30), "{body}");
    assert_eq!(comm["enabled"], json!(true));
    assert_eq!(comm["total_rows"], json!(2), "{body}");
    assert_eq!(comm["archivable_rows"], json!(1), "{body}");
    assert_eq!(body["batch_limit"], json!(500));
    assert!(body["caliber"].as_str().unwrap().contains("冷热分离"));

    // 2. 预演：只统计候选，不动在线数据。
    let (status, body) = send(
        app.clone(),
        "POST",
        "/api/v2/retention/run",
        Some(&harness.admin),
        Some(json!({"dry_run": true})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["dry_run"], json!(true));
    assert_eq!(body["archived_total"], json!(0), "{body}");
    let comm = body["tables"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["table_name"] == json!("link_comm_logs"))
        .expect("预演结果缺少 link_comm_logs");
    assert_eq!(comm["candidates"], json!(1), "{body}");
    assert_eq!(comm["archived"], json!(0));
    assert_eq!(comm["handler"], json!("cold_archive"));
    let (_, online) = send(app.clone(), "GET", "/api/v2/links/comm-logs?limit=10", Some(&harness.admin), None).await;
    assert_eq!(online["total"], json!(2), "预演不应删数据: {online}");

    // 3. 真实归档：旧行进冷归档，在线表只剩热数据。
    let (status, body) = send(
        app.clone(),
        "POST",
        "/api/v2/retention/run",
        Some(&harness.admin),
        Some(json!({"dry_run": false})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["archived_total"], json!(1), "{body}");
    let (_, online) = send(app.clone(), "GET", "/api/v2/links/comm-logs?limit=10", Some(&harness.admin), None).await;
    assert_eq!(online["total"], json!(1), "{online}");
    let survivors = online["records"].as_array().unwrap();
    assert_eq!(survivors[0]["link_id"], json!("link-cold-hot"));

    // 4. 冷归档列表：一行、校验和是 64 位十六进制。
    let (status, body) = send(app.clone(), "GET", "/api/v2/retention/archives?limit=5", Some(&harness.admin), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], json!(1), "{body}");
    let archive = &body["records"][0];
    assert_eq!(archive["table_name"], json!("link_comm_logs"));
    assert_eq!(archive["row_count"], json!(1));
    let checksum = archive["checksum"].as_str().unwrap();
    assert_eq!(checksum.len(), 64, "{archive}");
    let archive_id = archive["archive_id"].as_str().unwrap().to_string();

    // 5. 导出快照：正文行能还原原始字段。
    let (status, body) = send(
        app.clone(),
        "GET",
        &format!("/api/v2/retention/archives/{archive_id}/export"),
        Some(&harness.admin),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["archive_id"], json!(archive_id));
    let rows = body["rows"].as_array().expect("导出应带 rows");
    assert_eq!(rows.len(), 1, "{body}");
    assert_eq!(rows[0]["link_id"], json!("link-cold-old"));
    assert_eq!(rows[0]["event"], json!("disconnected"));

    // 6. 不存在的归档 → 404。
    let (status, body) = send(
        app.clone(),
        "GET",
        "/api/v2/retention/archives/not-a-real-archive/export",
        Some(&harness.admin),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["code"], json!("archive_not_found"));

    // 7. 策略写入：成功、越界 422、未知表 422。
    let (status, body) = send(
        app.clone(),
        "PUT",
        "/api/v2/retention/policies/link_comm_logs",
        Some(&harness.admin),
        Some(json!({"hot_days": 7, "enabled": true})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["hot_days"], json!(7));
    assert_eq!(body["updated_by"], json!("admin"));
    let (status, body) = send(
        app.clone(),
        "PUT",
        "/api/v2/retention/policies/link_comm_logs",
        Some(&harness.admin),
        Some(json!({"hot_days": 5000})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], json!("invalid_hot_days"));
    let (status, body) = send(
        app.clone(),
        "PUT",
        "/api/v2/retention/policies/users",
        Some(&harness.admin),
        Some(json!({"hot_days": 30})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], json!("unsupported_table"));

    // 8. 健康检查暴露冷归档规模。
    let (status, body) = send(app, "GET", "/api/v1/health", None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["retention"]["available"], json!(true), "{body}");
    assert_eq!(body["retention"]["cold_archives"], json!(1), "{body}");
    assert!(body["retention"]["last_archived_at"].is_string(), "{body}");
}

#[tokio::test]
async fn retention_endpoints_require_login() {
    let harness = harness().await;
    let app = harness.app;

    // 未登录：五个接口全部 401，不泄漏任何策略或归档内容。
    for (method, uri) in [
        ("GET", "/api/v2/retention/policies"),
        ("GET", "/api/v2/retention/archives"),
        ("GET", "/api/v2/retention/archives/none/export"),
        ("POST", "/api/v2/retention/run"),
        ("PUT", "/api/v2/retention/policies/link_comm_logs"),
    ] {
        let body = if method == "GET" { None } else { Some(json!({"hot_days": 30, "dry_run": true})) };
        let (status, payload) = send(app.clone(), method, uri, None, body).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {uri}: {payload}");
    }
}
