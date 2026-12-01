//! docx 817 段 236「历史数据自动归档、冷热分离」的回程契约：冷归档能按主键回灌回在线表。
//!
//! 覆盖：归档后在线表只剩热数据 → 回灌把冷数据搬回来 → 重复回灌幂等（全部跳过、不产生重复行）
//! → 回灌记录与归档列表的回灌摘要可查 → 审计链归档拒绝回灌 → 不存在的归档 404 → 未登录 401。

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
        keep.join("cold-restore.sqlite")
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

#[tokio::test]
async fn cold_archive_restores_rows_and_is_idempotent() {
    let harness = harness().await;
    let app = harness.app;
    let now = chrono::Utc::now().to_rfc3339();
    harness
        .store
        .append_link_comm_logs(&[
            comm_log("link-cold-a", "2025-01-01T00:00:00"),
            comm_log("link-cold-b", "2025-01-02T00:00:00"),
            comm_log("link-hot", &now),
        ])
        .await
        .unwrap();

    // 1. 先归档：两条冷数据进冷归档，在线表只剩热数据。
    let (status, body) = send(
        app.clone(),
        "POST",
        "/api/v2/retention/run",
        Some(&harness.admin),
        Some(json!({"dry_run": false})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["archived_total"], json!(2), "{body}");
    let archive_id = body["tables"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["table_name"] == "link_comm_logs")
        .unwrap()["archive_id"]
        .as_str()
        .unwrap()
        .to_string();

    let (status, body) = send(
        app.clone(),
        "GET",
        "/api/v2/links/comm-logs?limit=20",
        Some(&harness.admin),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], json!(1), "归档后在线表只剩热数据: {body}");

    let (status, body) = send(
        app.clone(),
        "GET",
        "/api/v2/retention/archives",
        Some(&harness.admin),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let record = &body["records"][0];
    assert_eq!(record["archive_id"], json!(archive_id));
    assert_eq!(record["row_count"], json!(2));
    assert!(
        record["restored_at"].is_null(),
        "还没回灌时 restored_at 应为 null: {body}"
    );

    // 2. 回灌：两条冷数据回到在线表。
    let (status, body) = send(
        app.clone(),
        "POST",
        &format!("/api/v2/retention/archives/{archive_id}/restore"),
        Some(&harness.admin),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["restored"], json!(2), "{body}");
    assert_eq!(body["skipped"], json!(0), "{body}");
    assert_eq!(body["table_name"], json!("link_comm_logs"));
    assert_eq!(body["created_by"], json!("admin"));
    assert!(body["caliber"].as_str().unwrap().contains("按主键幂等"));

    let (status, body) = send(
        app.clone(),
        "GET",
        "/api/v2/links/comm-logs?limit=20",
        Some(&harness.admin),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], json!(3), "回灌后冷数据应重新可查: {body}");
    let link_ids: Vec<&str> = body["records"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["link_id"].as_str().unwrap())
        .collect();
    assert!(link_ids.contains(&"link-cold-a"), "{body}");
    assert!(link_ids.contains(&"link-cold-b"), "{body}");

    // 3. 重复回灌幂等：全部跳过，行数不变。
    let (status, body) = send(
        app.clone(),
        "POST",
        &format!("/api/v2/retention/archives/{archive_id}/restore"),
        Some(&harness.admin),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["restored"], json!(0), "{body}");
    assert_eq!(body["skipped"], json!(2), "{body}");
    let (status, body) = send(
        app.clone(),
        "GET",
        "/api/v2/links/comm-logs?limit=20",
        Some(&harness.admin),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], json!(3), "重复回灌不应产生重复行: {body}");

    // 4. 回灌记录与归档列表的回灌摘要。
    let (status, body) = send(
        app.clone(),
        "GET",
        "/api/v2/retention/restores",
        Some(&harness.admin),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], json!(2), "{body}");
    assert_eq!(body["records"][0]["restored"], json!(0));
    assert_eq!(body["records"][0]["skipped"], json!(2));
    assert!(body["caliber"].as_str().unwrap().contains("搬回在线表"));

    let (status, body) = send(
        app.clone(),
        "GET",
        "/api/v2/retention/archives",
        Some(&harness.admin),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let record = &body["records"][0];
    assert!(record["restored_at"].as_str().is_some(), "{body}");
    assert_eq!(record["restored_by"], json!("admin"));
    assert_eq!(record["restored_rows"], json!(2), "两次回灌合计只插入 2 行");

    // 5. 回灌写审计（只在真正插入行时记一条）。
    let (status, body) = send(
        app.clone(),
        "GET",
        "/api/v2/audit-logs?action=retention.restore&limit=10",
        Some(&harness.admin),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], json!(1), "{body}");

    // 6. 审计链归档不进 `cold_archives`（走 `audit_archives`），回灌接口按归档 ID 查不到 → 404；
    //    「查出审计归档也拒绝回灌」的分支由持久层测试 `cold_archive_can_be_restored_idempotently` 覆盖。
    let audit_archive = harness
        .store
        .archive_audit_logs("2999-01-01T00:00:00", "admin")
        .await
        .unwrap();
    let audit_archive_id = audit_archive["archive_id"].as_str().unwrap().to_string();
    let (status, body) = send(
        app.clone(),
        "POST",
        &format!("/api/v2/retention/archives/{audit_archive_id}/restore"),
        Some(&harness.admin),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["code"], json!("archive_not_found"), "{body}");

    // 7. 不存在的归档 404；未登录 401。
    let (status, body) = send(
        app.clone(),
        "POST",
        "/api/v2/retention/archives/no-such-archive/restore",
        Some(&harness.admin),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["code"], json!("archive_not_found"), "{body}");

    for (method, uri) in [
        ("GET", "/api/v2/retention/restores".to_string()),
        (
            "POST",
            format!("/api/v2/retention/archives/{archive_id}/restore"),
        ),
    ] {
        let (status, body) = send(app.clone(), method, &uri, None, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{uri}: {body}");
    }
}
