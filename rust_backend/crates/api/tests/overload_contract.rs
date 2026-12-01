//! docx 817 段 231「系统过载保护」的契约回归。
//!
//! 覆盖：并发槽位打满后采集端入库被 429 拒绝、`Retry-After` 与机器码可读、健康检查暴露水位、
//! 拒绝事件写审计、槽位释放后同一请求恢复正常入库。

use api::{platform_log::PlatformLogWriter, router, AppState};
use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use http_body_util::BodyExt;
use persistence::Store;
use serde_json::{json, Value};
use tower::ServiceExt;

async fn app_with_token() -> (axum::Router, String) {
    let dir = tempfile::tempdir().unwrap();
    let path = {
        let keep = dir.into_path();
        keep.join("overload.sqlite")
    };
    let store = Store::connect(&path).await.unwrap();
    let password = uuid::Uuid::new_v4().to_string();
    store.bootstrap_admin("admin", &password).await.unwrap();
    let principal = store.authenticate("admin", &password).await.unwrap().unwrap();
    // 采集端令牌与生产一致地从文件读：测试把令牌写到库同目录的 gateway.token。
    let token_file = api::gateway_token_path(&path);
    std::fs::write(&token_file, "gateway-token").unwrap();
    let state = AppState::from_env(store.clone(), &path, PlatformLogWriter::open(&path).unwrap());
    let token = state.sessions.issue_session(principal).unwrap();
    (router(state), token)
}

fn wave_body(key: &str) -> Value {
    json!({
        "device_id": "dev-overload",
        "packet_type": 0,
        "encoding": "i16_be_single",
        "samples": [1, -2, 32767, -32768, 30000, -30000, 5, -5],
        "sample_rate_hz": 1_000_000,
        "ratio_u32": 1,
        "gps_valid": true,
        "clock_text": "2026-10-19T11:00:01.100",
        "idempotency_key": key
    })
}

async fn post_wave(app: axum::Router, key: &str) -> (StatusCode, Value, Option<String>) {
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/internal/waves")
                .header("x-gateway-token", "gateway-token")
                .header("content-type", "application/json")
                .body(Body::from(wave_body(key).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let retry_after = response
        .headers()
        .get(header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .map(|value| value.to_string());
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, body, retry_after)
}

async fn send(app: axum::Router, uri: &str, token: &str) -> (StatusCode, Value) {
    let response = app
        .oneshot(
            Request::builder()
                .uri(uri)
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

#[tokio::test]
async fn saturated_ingest_is_rejected_then_recovers_after_slot_release() {
    std::env::set_var("FAULT_PLATFORM_MAX_CONCURRENT_INGEST", "1");
    std::env::set_var("FAULT_PLATFORM_MAX_QUEUED_INGEST", "0");
    std::env::set_var("FAULT_PLATFORM_OVERLOAD_WAIT_MS", "50");

    let (app, token) = app_with_token().await;

    // 测试自己先占住唯一的并发槽位，模拟「突发流量已打满」。
    let held = api::overload::acquire().await.expect("应能占住槽位");

    let (status, body, retry_after) = post_wave(app.clone(), "overload-1").await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(body["code"], "overload_rejected");
    assert_eq!(body["reason"], "queue_full");
    assert!(body["detail"].as_str().unwrap().contains("过载保护"));
    assert!(body["retry_after_ms"].as_u64().unwrap() >= 200);
    assert_eq!(retry_after.as_deref(), Some("1"));

    // 健康检查能读出饱和水位与拒绝计数。
    let (status, health) = send(app.clone(), "/api/v1/health", &token).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(health["overload"]["state"], "saturated");
    assert_eq!(health["overload"]["limit"], 1);
    assert_eq!(health["overload"]["queue_limit"], 0);
    assert!(health["overload"]["rejected"].as_u64().unwrap() >= 1);
    assert!(health["overload"]["last_rejected_at"].is_string());

    // 拒绝要留审计，便于事后追因。
    let (status, audit) = send(
        app.clone(),
        "/api/v2/audit-logs?action=overload.reject&limit=5",
        &token,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(audit["total"], 1);
    assert!(audit["records"][0]["detail"]
        .as_str()
        .unwrap()
        .contains("排队上限 0"));

    // 槽位释放后同一条入库恢复为 201。
    drop(held);
    let (status, body, _) = post_wave(app.clone(), "overload-2").await;
    assert_eq!(status, StatusCode::CREATED);
    assert!(body["wave_id"].is_string());
    let (_, health) = send(app, "/api/v1/health", &token).await;
    assert_ne!(health["overload"]["state"], "saturated");

    std::env::remove_var("FAULT_PLATFORM_MAX_CONCURRENT_INGEST");
    std::env::remove_var("FAULT_PLATFORM_MAX_QUEUED_INGEST");
    std::env::remove_var("FAULT_PLATFORM_OVERLOAD_WAIT_MS");
}
