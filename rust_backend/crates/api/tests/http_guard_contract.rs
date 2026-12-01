//! 需求①「工业级稳定性」入站护栏的契约回归。
//!
//! 覆盖：健康视图暴露护栏阈值、在途数与豁免清单；豁免路径（SSE）不设超时但仍要鉴权；
//! 普通接口在护栏之下照常工作（不会因为装了护栏就 503/504）。

use api::{platform_log::PlatformLogWriter, router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use persistence::Store;
use serde_json::Value;
use tower::ServiceExt;

async fn app() -> axum::Router {
    let dir = tempfile::tempdir().unwrap();
    let path = {
        let keep = dir.into_path();
        keep.join("guard.sqlite")
    };
    let store = Store::connect(&path).await.unwrap();
    store.bootstrap_admin("admin", "admin-password").await.unwrap();
    let writer = PlatformLogWriter::open(&path).unwrap();
    let state = AppState::from_env(store, &path, writer);
    router(state)
}

async fn json_of(response: axum::response::Response) -> Value {
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

#[tokio::test]
async fn health_exposes_guard_thresholds_and_bypass_list() {
    let response = app()
        .await
        .oneshot(
            Request::builder()
                .uri("/api/v1/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = json_of(response).await;
    let guard = &body["guard"];
    assert_eq!(guard["request_timeout_ms"], 30_000);
    assert_eq!(guard["max_inflight"], 64);
    // 这条 health 请求自己也在在途计数里，所以这里不断言 0，只断言不超上限。
    let inflight = guard["inflight"].as_u64().expect("inflight 必须是数字");
    assert!(inflight <= 64, "在途数不能超过上限，实际 {inflight}");
    assert!(guard["rejected_total"].is_number());
    assert!(guard["timeout_total"].is_number());
    let bypass = guard["bypass_prefixes"].as_array().expect("豁免清单必须是数组");
    assert!(bypass.iter().any(|item| item == "/api/v2/events"));
    assert!(guard["caliber"]
        .as_str()
        .unwrap_or_default()
        .contains("豁免清单"));
}

#[tokio::test]
async fn bypassed_sse_still_requires_login() {
    let response = app()
        .await
        .oneshot(
            Request::builder()
                .uri("/api/v2/events")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn ordinary_route_passes_through_the_guard() {
    let response = app()
        .await
        .oneshot(
            Request::builder()
                .uri("/api/v2/ops/frp")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    // 未登录是 401，而不是护栏的 503/504：说明普通请求没有被误伤。
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    // 完全没注册的路径仍应是 JSON 404，证明护栏不吞路由。
    let response = app()
        .await
        .oneshot(
            Request::builder()
                .uri("/api/v2/not-registered")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}
