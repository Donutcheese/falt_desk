//! docx 817 段 101「审计日志记录操作 IP」的契约。
//!
//! 覆盖：代理头 `X-Forwarded-For` 取第一跳、`X-Real-IP` 回退、无代理头时为 `null`、
//! 非法头（含控制字符）不落库、固化链校验不受 IP 影响、归档行同样带回 IP。

use api::{platform_log::PlatformLogWriter, router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use persistence::Store;
use serde_json::Value;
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
        keep.join("audit-client-ip.sqlite")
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

/// 带自定义请求头的请求；`headers` 通常放 `x-forwarded-for` / `x-real-ip`。
async fn send_with_headers(
    app: axum::Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
    headers: &[(&str, &str)],
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    for (name, value) in headers {
        builder = builder.header(*name, *value);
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

async fn send(
    app: axum::Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    send_with_headers(app, method, uri, token, &[], body).await
}

/// 触发一次被审计的写操作（配对超时清退），返回响应体。
async fn sweep(
    harness: &Harness,
    headers: &[(&str, &str)],
) -> (StatusCode, Value) {
    send_with_headers(
        harness.app.clone(),
        "POST",
        "/api/v2/packets/pairing-evictions",
        Some(&harness.admin),
        headers,
        Some(serde_json::json!({"ttl_seconds": 86_400, "limit": 10})),
    )
    .await
}

async fn evict_audits(harness: &Harness) -> Vec<Value> {
    let (status, body) = send(
        harness.app.clone(),
        "GET",
        "/api/v2/audit-logs?action=packet.pairing.evict&limit=10",
        Some(&harness.admin),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["records"].as_array().cloned().unwrap_or_default()
}

#[tokio::test]
async fn client_ip_comes_from_proxy_headers_and_lands_in_audit_log() {
    let harness = harness().await;

    // 典型反代头：第一跳才是真实客户端，后面的 10.x 是平台内网代理。
    let (status, body) = sweep(&harness, &[("x-forwarded-for", "203.0.113.7, 10.0.0.1, 10.0.0.2")]).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    let records = evict_audits(&harness).await;
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0]["client_ip"], "203.0.113.7");

    // 只有 X-Real-IP 时同样生效。
    let (status, body) = sweep(&harness, &[("x-real-ip", "2001:db8::9")]).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let records = evict_audits(&harness).await;
    assert_eq!(records.len(), 2, "{records:?}");
    // 列表按时间倒序，最新一条走 X-Real-IP。
    assert_eq!(records[0]["client_ip"], "2001:db8::9");
    assert_eq!(records[1]["client_ip"], "203.0.113.7");
}

#[tokio::test]
async fn client_ip_is_null_without_proxy_headers_and_never_breaks_chain() {
    let harness = harness().await;

    let (status, body) = sweep(&harness, &[]).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let records = evict_audits(&harness).await;
    assert_eq!(records.len(), 1, "{records:?}");
    assert!(records[0]["client_ip"].is_null(), "{records:?}");

    // 含控制字符的头不落库（不信任客户端拼的串，避免污染取证字段）。
    let (status, body) = sweep(&harness, &[("x-forwarded-for", "  ")]).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let records = evict_audits(&harness).await;
    assert_eq!(records[0]["client_ip"], Value::Null, "{records:?}");

    // 来源 IP 不进固化链：带 IP 与不带 IP 的条目都能通过链校验。
    let (status, integrity) = send(
        harness.app.clone(),
        "GET",
        "/api/v2/audit-logs/integrity",
        Some(&harness.admin),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{integrity}");
    assert_eq!(integrity["verified"], true, "{integrity}");
    assert_eq!(integrity["missing_chain"], 0, "{integrity}");

    // 未登录读不到审计日志。
    let (status, _) = send(
        harness.app.clone(),
        "GET",
        "/api/v2/audit-logs",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn archive_rows_keep_client_ip() {
    let harness = harness().await;

    let (status, body) = sweep(&harness, &[("x-forwarded-for", "198.51.100.24")]).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    // 归档全部历史日志（截止时间放到很远的未来，测试库里只有本次请求产生的日志）。
    let (status, archived) = send(
        harness.app.clone(),
        "POST",
        "/api/v2/audit-logs/archive",
        Some(&harness.admin),
        Some(serde_json::json!({"before_at": "2999-01-01T00:00:00"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{archived}");
    let archive_id = archived["archive_id"].as_str().unwrap().to_string();
    assert!(archived["archived"].as_i64().unwrap() >= 1, "{archived}");

    let rows = harness.store.archive_audit_rows(&archive_id).await.unwrap();
    let evict = rows
        .iter()
        .find(|row| row["action"] == "packet.pairing.evict")
        .unwrap_or_else(|| panic!("归档里缺少清退审计: {rows:?}"));
    assert_eq!(evict["client_ip"], "198.51.100.24");
    // 归档后在线日志为空，但归档条目仍可读。
    let (status, body) = send(
        harness.app.clone(),
        "GET",
        "/api/v2/audit-logs?action=packet.pairing.evict&limit=10",
        Some(&harness.admin),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 0, "{body}");
}
