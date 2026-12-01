//! docx §4.5 审计日志契约回归。
//!
//! 覆盖：列表筛选（账号/动作/资源/结果/时间窗/排序）、分页、统计、CSV 导出、
//! 参数校验错误码与未登录拒绝。

use api::{platform_log::PlatformLogWriter, router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use persistence::Store;
use serde_json::{json, Value};
use tower::ServiceExt;

async fn app_with_token() -> (axum::Router, Store, String) {
    let dir = tempfile::tempdir().unwrap();
    let path = {
        let keep = dir.into_path();
        keep.join("audit.sqlite")
    };
    let store = Store::connect(&path).await.unwrap();
    let password = uuid::Uuid::new_v4().to_string();
    store.bootstrap_admin("admin", &password).await.unwrap();
    let principal = store.authenticate("admin", &password).await.unwrap().unwrap();
    let state = AppState::from_env(store.clone(), &path, PlatformLogWriter::open(&path).unwrap());
    let token = state.sessions.issue_session(principal).unwrap();
    (router(state), store, token)
}

/// 直接写审计行，避免依赖具体业务 handler 的触发路径。
///
/// `append_audit` 用当前时间落 `occurred_at`，所以时间窗断言用「包含现在 / 远在过去」两段，
/// 而不是切分某一天。
async fn seed(store: &Store) {
    for (subject, action, resource_type, outcome) in [
        ("admin", "fault.review", "fault_record", "success"),
        ("admin", "alarm.transition", "alarm", "success"),
        ("operator-a", "wave.upload", "wave", "failure"),
        ("operator-a", "fault.review", "fault_record", "failure"),
        ("operator-b", "alarm.transition", "alarm", "success"),
    ] {
        store
            .append_audit(subject, subject, action, resource_type, "res-1", outcome, "详情")
            .await
            .unwrap();
    }
}

async fn send(
    app: axum::Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let response = app.oneshot(builder.body(Body::empty()).unwrap()).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

async fn send_text(
    app: axum::Router,
    uri: &str,
    token: &str,
) -> (StatusCode, String, Option<String>) {
    let request = Request::builder()
        .method("GET")
        .uri(uri)
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let response = app.oneshot(request).await.unwrap();
    let status = response.status();
    let content_type = response
        .headers()
        .get("content-type")
        .map(|value| value.to_str().unwrap_or_default().to_string());
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8_lossy(&bytes).to_string(), content_type)
}

#[tokio::test]
async fn lists_filters_and_pages_audit_logs() {
    let (app, store, token) = app_with_token().await;
    seed(&store).await;

    let (status, body) = send(app.clone(), "GET", "/api/v2/audit-logs?limit=50", Some(&token)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 5);
    assert_eq!(body["limit"], 50);
    // 默认按 occurred_at DESC、id DESC：最后插入的 operator-b 在前。
    assert_eq!(body["records"][0]["action"], "alarm.transition");
    assert_eq!(body["records"][0]["subject"], "operator-b");

    // 账号筛选
    let (status, body) = send(
        app.clone(),
        "GET",
        "/api/v2/audit-logs?subject=operator-a&limit=10",
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 2);

    // 动作 + 结果组合筛选
    let (status, body) = send(
        app.clone(),
        "GET",
        "/api/v2/audit-logs?action=fault.review&outcome=failure",
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 1);
    assert_eq!(body["records"][0]["subject"], "operator-a");

    // 资源类型筛选
    let (status, body) = send(
        app.clone(),
        "GET",
        "/api/v2/audit-logs?resource_type=alarm",
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 2);

    // 分页：limit=2 取两页不重复
    let (status, page1) = send(
        app.clone(),
        "GET",
        "/api/v2/audit-logs?limit=2&offset=0",
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page1}");
    let (_, page2) = send(
        app.clone(),
        "GET",
        "/api/v2/audit-logs?limit=2&offset=2",
        Some(&token),
    )
    .await;
    let first_ids: Vec<i64> = page1["records"]
        .as_array()
        .unwrap()
        .iter()
        .map(|record| record["id"].as_i64().unwrap())
        .collect();
    let second_ids: Vec<i64> = page2["records"]
        .as_array()
        .unwrap()
        .iter()
        .map(|record| record["id"].as_i64().unwrap())
        .collect();
    assert_eq!(first_ids.len(), 2);
    assert!(second_ids.iter().all(|id| !first_ids.contains(id)));

    // 升序排序必须真的反过来
    let (_, ascending) = send(
        app.clone(),
        "GET",
        "/api/v2/audit-logs?sort=occurred_at_asc&limit=10",
        Some(&token),
    )
    .await;
    let ascending_ids: Vec<i64> = ascending["records"]
        .as_array()
        .unwrap()
        .iter()
        .map(|record| record["id"].as_i64().unwrap())
        .collect();
    assert!(ascending_ids.first().unwrap() < ascending_ids.last().unwrap());

    // 时间窗：包含现在的窗口应有 5 条，远在过去的窗口应为 0。
    let now = chrono::Utc::now();
    let start = (now - chrono::Duration::hours(1)).format("%Y-%m-%dT%H:%M:%SZ");
    let end = (now + chrono::Duration::hours(1)).format("%Y-%m-%dT%H:%M:%SZ");
    let (status, body) = send(
        app.clone(),
        "GET",
        &format!("/api/v2/audit-logs?start_at={start}&end_at={end}"),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 5);

    let (status, body) = send(
        app.clone(),
        "GET",
        "/api/v2/audit-logs?end_at=2020-01-01T00:00:00Z",
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 0);
}

#[tokio::test]
async fn rejects_bad_audit_query_parameters() {
    let (app, _store, token) = app_with_token().await;
    let (status, body) = send(
        app.clone(),
        "GET",
        "/api/v2/audit-logs?start_at=not-a-time",
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["code"], "invalid_time_format");

    let (status, body) = send(
        app.clone(),
        "GET",
        "/api/v2/audit-logs?start_at=2026-10-20T00:00:00Z&end_at=2026-10-19T00:00:00Z",
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["code"], "invalid_time_range");

    let (status, body) = send(
        app.clone(),
        "GET",
        "/api/v2/audit-logs?sort=id_desc",
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["code"], "invalid_sort");

    // 未登录
    let (status, _) = send(app, "GET", "/api/v2/audit-logs", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn reports_audit_statistics() {
    let (app, store, token) = app_with_token().await;
    seed(&store).await;

    let (status, body) = send(
        app,
        "GET",
        "/api/v2/audit-logs/stats",
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 5);
    // docx 段 236：在线日志按保留策略留存，超期后连同固化链归档，不再宣称「永久保留」。
    assert!(body["retention"].as_str().unwrap().contains("保留策略"));
    assert!(!body["retention"].as_str().unwrap().contains("永久"));
    let actions = body["by_action"].as_array().unwrap();
    assert_eq!(actions.len(), 3);
    let fault_review = actions
        .iter()
        .find(|entry| entry["key"] == "fault.review")
        .unwrap();
    assert_eq!(fault_review["count"], 2);
    let outcomes = body["by_outcome"].as_array().unwrap();
    let success = outcomes.iter().find(|entry| entry["key"] == "success").unwrap();
    assert_eq!(success["count"], 3);
    let resources = body["by_resource_type"].as_array().unwrap();
    assert_eq!(resources.len(), 3);
    assert!(body["daily"].is_array());
}

#[tokio::test]
async fn exports_audit_logs_as_csv() {
    let (app, store, token) = app_with_token().await;
    seed(&store).await;

    let (status, text, content_type) = send_text(
        app.clone(),
        "/api/v2/audit-logs/export?subject=operator-a",
        &token,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(content_type.as_deref(), Some("text/csv; charset=utf-8"));
    assert!(text.starts_with('\u{feff}'), "CSV 带 BOM 供 Excel 识别");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 3, "表头 + operator-a 的 2 条");
    assert!(lines[0].contains("序号,发生时间,操作人,显示名,动作,资源类型,资源ID,结果,详情"));
    assert!(lines[1].contains("operator-a"));
    assert!(lines[2].contains("operator-a"));

    let (status, body) = send(
        app.clone(),
        "GET",
        "/api/v2/audit-logs/export?format=json",
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["code"], "unsupported_format");

    // export 也需要登录
    let (status, _) = send(app, "GET", "/api/v2/audit-logs/export", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn audit_rows_written_by_business_actions_are_queryable() {
    let (app, store, token) = app_with_token().await;
    // 走一次真实业务动作：创建告警会写 alarm.changed 审计。
    let request = Request::builder()
        .method("POST")
        .uri("/api/v2/alarms")
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "level": "critical",
                "category": "线路跳闸",
                "title": "线路跳闸",
                "content": "A 相跳闸",
                "line_id": "line-a",
                "device_id": "dev-a",
                "source": "rule",
                "occurred_at": "2026-10-19T01:00:00Z",
            })
            .to_string(),
        ))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);

    let (status, body) = send(
        app.clone(),
        "GET",
        "/api/v2/audit-logs?action=alarm.create",
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 1, "创建告警应写 alarm.create 审计");
    assert_eq!(body["records"][0]["resource_type"], "alarm");
    assert_eq!(body["records"][0]["subject"], "admin");

    // 处置动作写 alarm.transition，与创建区分开。
    let (status, body) = send(
        app,
        "GET",
        "/api/v2/audit-logs?action=alarm.transition",
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 0);

    let audits = store.list_audit(50).await.unwrap();
    assert!(!audits.is_empty(), "告警创建应写审计");
}
