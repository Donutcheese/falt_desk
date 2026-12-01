//! docx 段 243「接口校验、防篡改、防重复提交」的报文签契约回归。
//!
//! 覆盖：未配置密钥时行为与历史版本完全一致（内部接口照旧只认网关令牌）；
//! 配置密钥后，缺时间戳/缺签名/时间戳过期/签名对不上/请求体被改都返回 401 且给出机器码；
//! 正确签名可正常写入；网关令牌校验仍然优先；健康视图暴露签名开关与口径。
//!
//! 签名算法与时间戳窗口在 `domain::frame_signature` 里单测（含 RFC 4231 向量），
//! 这里只验证「HTTP 层把每一类失败映射成了什么」。

use api::{platform_log::PlatformLogWriter, router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use domain::frame_signature::{self, FrameSigner};
use http_body_util::BodyExt;
use persistence::Store;
use serde_json::{json, Value};
use tower::ServiceExt;

const TEST_KEY: &str = "0123456789abcdef0123456789abcdef";

struct Harness {
    app: axum::Router,
    admin: String,
}

async fn harness(signer: Option<FrameSigner>) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.into_path().join("frame-signature.sqlite");
    let store = Store::connect(&path).await.unwrap();
    store.bootstrap_admin("admin", "nari").await.unwrap();
    let principal = store.authenticate("admin", "nari").await.unwrap().unwrap();
    let token_file = api::gateway_token_path(&path);
    std::fs::write(&token_file, "gateway-token").unwrap();
    let state = AppState::from_env(store, &path, PlatformLogWriter::open(&path).unwrap())
        .with_frame_signing(signer);
    let admin = state.sessions.issue_session(principal).unwrap();
    let app = router(state);
    Harness { app, admin }
}

fn link_event(link_id: &str) -> Value {
    json!({
        "link_id": link_id,
        "device_id": format!("{link_id}-dev"),
        "transport": "tcp",
        "event": "connected",
        "phase": "connected",
        "reason": "driver_connected",
        "detail": "链路连接成功",
        "occurred_at": "2026-10-19T07:00:00+00:00",
    })
}

async fn post_internal(
    app: axum::Router,
    path: &str,
    body: &str,
    gateway_token: Option<&str>,
    timestamp: Option<i64>,
    signature: Option<&str>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method("POST")
        .uri(path)
        .header("content-type", "application/json");
    if let Some(token) = gateway_token {
        builder = builder.header("x-gateway-token", token);
    }
    if let Some(timestamp) = timestamp {
        builder = builder.header(frame_signature::FRAME_TIMESTAMP_HEADER, timestamp.to_string());
    }
    if let Some(signature) = signature {
        builder = builder.header(frame_signature::FRAME_SIGNATURE_HEADER, signature);
    }
    let response = app
        .oneshot(builder.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

async fn get_with_bearer(app: axum::Router, uri: &str, token: &str) -> (StatusCode, Value) {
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
async fn unsigned_writes_still_work_when_no_key_is_configured() {
    let harness = harness(None).await;
    let body = json!({"records": [link_event("link-a")]}).to_string();
    let (status, payload) = post_internal(
        harness.app.clone(),
        "/api/v2/internal/link-events",
        &body,
        Some("gateway-token"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{payload}");
    assert_eq!(payload["accepted"], json!(1));

    // 健康视图明确说「没开」。
    let (status, health) = get_with_bearer(harness.app.clone(), "/api/v1/health", &harness.admin).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(health["frame_signing"]["enabled"], json!(false));
    assert_eq!(
        health["frame_signing"]["header"],
        json!(frame_signature::FRAME_SIGNATURE_HEADER)
    );
    assert_eq!(
        health["frame_signing"]["window_seconds"],
        json!(frame_signature::FRAME_SIGNATURE_WINDOW_SECONDS)
    );
}

#[tokio::test]
async fn signed_write_succeeds_and_health_reports_enabled() {
    let signer = FrameSigner::from_key(TEST_KEY).unwrap();
    let harness = harness(Some(signer.clone())).await;
    let body = json!({"records": [link_event("link-a"), link_event("link-b")]}).to_string();
    let timestamp = frame_signature::now_epoch_seconds();
    let signature = signer.sign(timestamp, body.as_bytes());
    let (status, payload) = post_internal(
        harness.app.clone(),
        "/api/v2/internal/link-events",
        &body,
        Some("gateway-token"),
        Some(timestamp),
        Some(&signature),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{payload}");
    assert_eq!(payload["accepted"], json!(2));

    let (_, health) = get_with_bearer(harness.app.clone(), "/api/v1/health", &harness.admin).await;
    assert_eq!(health["frame_signing"]["enabled"], json!(true));
}

#[tokio::test]
async fn missing_headers_and_expired_timestamp_are_rejected_with_codes() {
    let signer = FrameSigner::from_key(TEST_KEY).unwrap();
    let harness = harness(Some(signer.clone())).await;
    let body = json!({"records": [link_event("link-a")]}).to_string();

    // 缺时间戳。
    let (status, payload) = post_internal(
        harness.app.clone(),
        "/api/v2/internal/link-events",
        &body,
        Some("gateway-token"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{payload}");
    assert_eq!(payload["code"], json!("signature_required"));

    // 有时间戳但缺签名。
    let now = frame_signature::now_epoch_seconds();
    let (status, payload) = post_internal(
        harness.app.clone(),
        "/api/v2/internal/link-events",
        &body,
        Some("gateway-token"),
        Some(now),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{payload}");
    assert_eq!(payload["code"], json!("signature_required"));

    // 时间戳超出窗口：签名本身是正确的，但时间对不上。
    let stale = now - frame_signature::FRAME_SIGNATURE_WINDOW_SECONDS - 5;
    let stale_signature = signer.sign(stale, body.as_bytes());
    let (status, payload) = post_internal(
        harness.app.clone(),
        "/api/v2/internal/link-events",
        &body,
        Some("gateway-token"),
        Some(stale),
        Some(&stale_signature),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{payload}");
    assert_eq!(payload["code"], json!("signature_expired"));

    // 时间戳不是整数。
    let (status, payload) = post_internal(
        harness.app.clone(),
        "/api/v2/internal/link-events",
        &body,
        Some("gateway-token"),
        None,
        Some("sha256=00"),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{payload}");
    assert_eq!(payload["code"], json!("signature_required"));
}

#[tokio::test]
async fn tampered_body_or_wrong_key_is_rejected() {
    let signer = FrameSigner::from_key(TEST_KEY).unwrap();
    let harness = harness(Some(signer.clone())).await;
    let signed_body = json!({"records": [link_event("link-a")]}).to_string();
    let tampered_body = json!({"records": [link_event("link-evil")]}).to_string();
    let timestamp = frame_signature::now_epoch_seconds();
    let signature = signer.sign(timestamp, signed_body.as_bytes());

    // 签名是给 A 报文算的，实际发的是 B 报文。
    let (status, payload) = post_internal(
        harness.app.clone(),
        "/api/v2/internal/link-events",
        &tampered_body,
        Some("gateway-token"),
        Some(timestamp),
        Some(&signature),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{payload}");
    assert_eq!(payload["code"], json!("signature_invalid"));

    // 换一把密钥签出来的东西同样不认。
    let other = FrameSigner::from_key("fedcba9876543210fedcba9876543210").unwrap();
    let wrong_signature = other.sign(timestamp, signed_body.as_bytes());
    let (status, payload) = post_internal(
        harness.app.clone(),
        "/api/v2/internal/link-events",
        &signed_body,
        Some("gateway-token"),
        Some(timestamp),
        Some(&wrong_signature),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{payload}");
    assert_eq!(payload["code"], json!("signature_invalid"));
}

#[tokio::test]
async fn gateway_token_is_checked_before_signature_and_v1_shape_is_kept() {
    let signer = FrameSigner::from_key(TEST_KEY).unwrap();
    let harness = harness(Some(signer.clone())).await;
    let body = json!({"records": [link_event("link-a")]}).to_string();
    let timestamp = frame_signature::now_epoch_seconds();
    let signature = signer.sign(timestamp, body.as_bytes());

    // 没带网关令牌：先按网关令牌判，不泄露签名口径。
    let (status, payload) = post_internal(
        harness.app.clone(),
        "/api/v2/internal/link-events",
        &body,
        None,
        Some(timestamp),
        Some(&signature),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{payload}");
    assert_eq!(payload["code"], json!("gateway_unauthorized"));

    // v1 内部接口用 v1 错误形状（detail 文本），同样拒绝无签名请求。
    let wave = json!({
        "device_id": "dev-a",
        "packet_type": 0,
        "encoding": "i16_be_single",
        "samples": [1, 2, 3, 4, 5, 6, 7, 8],
        "sample_rate_hz": 1_000_000.0,
        "gps_valid": true,
        "clock_text": "2026-10-19T07:00:00.000000Z",
        "raw_digest": "digest-a",
        "idempotency_key": "idem-a",
    })
    .to_string();
    let (status, payload) = post_internal(
        harness.app.clone(),
        "/api/v1/internal/waves",
        &wave,
        Some("gateway-token"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{payload}");
    assert!(
        payload.get("detail").is_some() && payload.get("code").is_none(),
        "v1 内部接口应保持 v1 错误形状: {payload}"
    );

    // 正确签名可以写入 v1 内部接口。
    let wave_timestamp = frame_signature::now_epoch_seconds();
    let wave_signature = signer.sign(wave_timestamp, wave.as_bytes());
    let (status, payload) = post_internal(
        harness.app.clone(),
        "/api/v1/internal/waves",
        &wave,
        Some("gateway-token"),
        Some(wave_timestamp),
        Some(&wave_signature),
    )
    .await;
    assert!(
        status == StatusCode::CREATED || status == StatusCode::OK,
        "带签名的 v1 内部写入应成功: {status} {payload}"
    );
}
