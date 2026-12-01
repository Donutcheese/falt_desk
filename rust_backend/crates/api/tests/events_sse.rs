//! `/api/v2/events` SSE 契约回归：openapi-v2.yaml:2288 的 events 规则。
//! 覆盖：鉴权、content-type、增量位点、坏游标 422、过期游标 resync。

use api::{platform_log::PlatformLogWriter, router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use persistence::Store;
use std::time::Duration;
use tower::ServiceExt;

async fn app_with_token() -> (axum::Router, Store, String) {
    let dir = tempfile::tempdir().unwrap();
    // tempdir 需要活到测试结束：泄漏句柄换稳定路径。
    let path = {
        let keep = dir.into_path();
        keep.join("sse.sqlite")
    };
    let store = Store::connect(&path).await.unwrap();
    let password = uuid::Uuid::new_v4().to_string();
    store.bootstrap_admin("admin", &password).await.unwrap();
    let principal = store
        .authenticate("admin", &password)
        .await
        .unwrap()
        .unwrap();
    let state = AppState::from_env(
        store.clone(),
        &path,
        PlatformLogWriter::open(&path).unwrap(),
    );
    let token = state.sessions.issue_session(principal).unwrap();
    (router(state), store, token)
}

async fn get_events(app: axum::Router, token: Option<&str>, query: &str) -> axum::response::Response {
    let mut builder = Request::builder().method("GET").uri(format!("/api/v2/events{query}"));
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    app.oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap()
}

async fn next_frame_data(body: &mut Body) -> Option<String> {
    let frame = tokio::time::timeout(Duration::from_secs(5), body.frame())
        .await
        .ok()??
        .ok()?;
    let data = frame.into_data().ok()?;
    Some(String::from_utf8_lossy(&data).to_string())
}

#[tokio::test]
async fn event_stream_requires_session() {
    let (app, _store, _token) = app_with_token().await;
    let response = get_events(app, None, "").await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn event_stream_rejects_malformed_cursor_with_422() {
    let (app, _store, token) = app_with_token().await;
    let response = get_events(app, Some(&token), "?after=c-2").await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["code"], "cursor_invalid");
}

#[tokio::test]
async fn event_stream_sends_resync_for_expired_cursor() {
    let (app, _store, token) = app_with_token().await;
    let expired = uuid::Uuid::new_v4().to_string();
    let response = get_events(app, Some(&token), &format!("?after={expired}")).await;
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body();
    let frame = next_frame_data(&mut body).await.expect("应有 resync 帧");
    let payload: serde_json::Value =
        serde_json::from_str(frame.trim_start_matches("data:").trim()).unwrap();
    assert_eq!(payload["type"], "resync_required");
    assert_eq!(payload["reason"], "cursor_expired");
}

#[tokio::test]
async fn event_stream_replays_events_after_cursor_as_sse() {
    let (app, store, token) = app_with_token().await;
    let first = store
        .append_event("wave.ready", "wave-1", 1, &serde_json::json!({"wave_id":"wave-1"}))
        .await
        .unwrap();
    let second = store
        .append_event("wave.ready", "wave-2", 1, &serde_json::json!({"wave_id":"wave-2"}))
        .await
        .unwrap();
    assert_ne!(first, second);

    let response = get_events(app, Some(&token), &format!("?after={first}")).await;
    assert_eq!(response.status(), StatusCode::OK);
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string();
    assert!(
        content_type.starts_with("text/event-stream"),
        "content-type 应为 text/event-stream，实际 {content_type}"
    );

    let mut body = response.into_body();
    let frame = next_frame_data(&mut body).await.expect("应有事件帧");
    let payload: serde_json::Value =
        serde_json::from_str(frame.trim_start_matches("data:").trim()).unwrap();
    assert_eq!(payload["type"], "wave.ready");
    assert_eq!(payload["cursor"], second);
    assert_eq!(payload["entity_id"], "wave-2");
}
