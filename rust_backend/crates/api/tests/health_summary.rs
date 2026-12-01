//! health / dashboard summary 真实性回归：
//! health.backpressure 必须来自真实通知积压（不再固定 0）；summary 查询失败必须报错而非伪装 0。

use api::{platform_log::PlatformLogWriter, router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use persistence::Store;
use serde_json::Value;
use tower::ServiceExt;

async fn app_with_token() -> (axum::Router, Store, String) {
    let dir = tempfile::tempdir().unwrap();
    let path = {
        let keep = dir.into_path();
        keep.join("health.sqlite")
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

async fn get_json(app: axum::Router, path: &str, token: Option<&str>) -> (StatusCode, Value) {
    let mut builder = Request::builder().method("GET").uri(path);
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
async fn health_reports_real_notification_backpressure() {
    let (app, store, _token) = app_with_token().await;
    let (status, body) = get_json(app.clone(), "/api/v1/health", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["backpressure"]["available"], true);
    assert_eq!(body["backpressure"]["pending"], 0);
    assert_eq!(body["backpressure"]["dead_count"], 0);

    store
        .enqueue_notification("sms", r#"{"text":"一级告警"}"#, "sms")
        .await
        .unwrap();
    store
        .enqueue_notification("sms", r#"{"text":"二级告警"}"#, "sms")
        .await
        .unwrap();
    let (status, body) = get_json(app, "/api/v1/health", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["backpressure"]["pending"], 2);
    assert_eq!(body["backpressure"]["source"], "notifications");
}

#[tokio::test]
async fn dashboard_summary_requires_auth_and_reports_sources() {
    let (app, _store, token) = app_with_token().await;
    let (status, _) = get_json(app.clone(), "/api/v1/dashboard/summary", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, body) = get_json(app, "/api/v1/dashboard/summary", Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["fault_records"], 0);
    assert_eq!(body["waves"], 0);
    assert_eq!(body["sources"], serde_json::json!(["fault_records", "waves"]));
}
