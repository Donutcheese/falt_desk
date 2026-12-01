//! docx 817 段 237「7×24 小时不间断稳定运行，数据处理延迟≤1 秒」的契约回归。
//!
//! 覆盖：入库请求带 `sent_at` 时平台算出上报延迟并进滑动窗口；延迟概览能给出分位数与
//! `within_slo` 判定（超 1 秒判 false）；健康检查同步暴露 `latency`、`uptime_seconds`；
//! 未登录不能读延迟概览。

use api::{platform_log::PlatformLogWriter, router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use chrono::Utc;
use http_body_util::BodyExt;
use persistence::Store;
use serde_json::{json, Value};
use tower::ServiceExt;

async fn app_with_token() -> (axum::Router, String) {
    let dir = tempfile::tempdir().unwrap();
    let path = {
        let keep = dir.into_path();
        keep.join("latency.sqlite")
    };
    let store = Store::connect(&path).await.unwrap();
    let password = uuid::Uuid::new_v4().to_string();
    store.bootstrap_admin("admin", &password).await.unwrap();
    let principal = store.authenticate("admin", &password).await.unwrap().unwrap();
    let token_file = api::gateway_token_path(&path);
    std::fs::write(&token_file, "gateway-token").unwrap();
    let state = AppState::from_env(store.clone(), &path, PlatformLogWriter::open(&path).unwrap());
    let token = state.sessions.issue_session(principal).unwrap();
    (router(state), token)
}

fn wave_body(key: &str, sent_at: Option<String>) -> Value {
    let mut body = json!({
        "device_id": "dev-latency",
        "packet_type": 1,
        "encoding": "i16_be_single",
        "samples": [1, 2, 3, 4, 5, 6, 7, 8],
        "sample_rate_hz": 1_000_000.0,
        "ratio_u32": 1,
        "gps_valid": true,
        "clock_text": "2026-10-19T11:00:01.100",
        "idempotency_key": key
    });
    if let Some(sent_at) = sent_at {
        body["sent_at"] = json!(sent_at);
    }
    body
}

async fn post_wave(app: axum::Router, body: Value) -> (StatusCode, Value) {
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/internal/waves")
                .header("x-gateway-token", "gateway-token")
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

async fn send(app: axum::Router, uri: &str, token: Option<&str>) -> (StatusCode, Value) {
    let mut builder = Request::builder().uri(uri);
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let response = app
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

#[tokio::test]
async fn ingest_latency_is_measured_and_checked_against_one_second_slo() {
    let (app, token) = app_with_token().await;

    // 1. 还没采到样本时：不虚构达标，available=false、within_slo=null。
    let (status, body) = send(
        app.clone(),
        "/api/v2/ingest/latency",
        Some(token.as_str()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["slo_ms"], json!(1000));
    assert_eq!(body["window"], json!(512));
    assert_eq!(body["upload"]["samples"], json!(0));
    assert!(body["within_slo"].is_null(), "{body}");
    assert!(body["caliber"].as_str().unwrap().contains("sent_at"));

    // 2. 采集端带 300ms 前的 sent_at：落在 1 秒约束内。
    let sent_at = (Utc::now() - chrono::Duration::milliseconds(300)).to_rfc3339();
    let (status, body) = post_wave(app.clone(), wave_body("latency-fast", Some(sent_at))).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    let (status, body) = send(
        app.clone(),
        "/api/v2/ingest/latency",
        Some(token.as_str()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["available"], json!(true));
    assert_eq!(body["upload"]["samples"], json!(1));
    let p50 = body["upload"]["p50_ms"].as_u64().unwrap();
    assert!((280..1200).contains(&p50), "上报延迟异常：{p50}");
    assert_eq!(body["within_slo"], json!(true));
    assert!(body["process"]["samples"].as_u64().unwrap() >= 1);
    assert!(body["uptime_seconds"].as_u64().unwrap() < 60);
    assert!(body["started_at"].as_str().unwrap().contains('T'));

    // 3. 再来一条 3 秒前的 sent_at：p95 超过 1 秒，判定为不达标。
    let slow = (Utc::now() - chrono::Duration::milliseconds(3000)).to_rfc3339();
    let (status, body) = post_wave(app.clone(), wave_body("latency-slow", Some(slow))).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    let (status, body) = send(
        app.clone(),
        "/api/v2/ingest/latency",
        Some(token.as_str()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["upload"]["samples"], json!(2));
    assert_eq!(body["within_slo"], json!(false));
    assert!(body["upload"]["max_ms"].as_u64().unwrap() >= 2900);

    // 4. 健康检查同步暴露延迟与连续运行时长。
    let (status, health) = send(app.clone(), "/api/v1/health", None).await;
    assert_eq!(status, StatusCode::OK, "{health}");
    assert_eq!(health["latency"]["slo_ms"], json!(1000));
    assert_eq!(health["latency"]["upload"]["samples"], json!(2));
    assert_eq!(health["latency"]["within_slo"], json!(false));
    assert!(health["uptime_seconds"].as_u64().is_some());
}

#[tokio::test]
async fn ingest_latency_requires_login() {
    let (app, _token) = app_with_token().await;
    let (status, body) = send(app, "/api/v2/ingest/latency", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(body["code"], json!("unauthorized"));
}
