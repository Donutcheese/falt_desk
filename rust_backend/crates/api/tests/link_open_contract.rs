//! 轮 57：`POST /api/v2/links/{id}/open` 的 HTTP 契约回归。
//!
//! 覆盖：无令牌 401、没有 `links.manage` 403、控制面未配置 503 `link_unavailable`。
//! 打开传输本身由采集端控制面执行，这个测试只证明 API 侧的门槛与真实失败语义，
//! 不伪造「已打开」。

use api::platform_log::PlatformLogWriter;
use api::{router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use domain::Principal;
use http_body_util::BodyExt;
use persistence::Store;
use serde_json::Value;
use tower::ServiceExt;

async fn harness() -> (axum::Router, String, String) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.into_path().join("link-open.sqlite");
    let store = Store::connect(&path).await.unwrap();
    store.bootstrap_admin("admin", "nari").await.unwrap();
    let admin_principal = store.authenticate("admin", "nari").await.unwrap().unwrap();
    let user_id = admin_principal.user_id;
    // 控制面没配置：与生产上 ingest 没起、或用错了环境时的表现一致。
    let state = AppState::from_env(store, &path, PlatformLogWriter::open(&path).unwrap());
    let admin = state.sessions.issue_session(admin_principal).unwrap();
    let viewer = state
        .sessions
        .issue_session(Principal {
            subject: "viewer".into(),
            user_id,
            roles: vec!["viewer".into()],
            permissions: vec!["links.read".into()],
        })
        .unwrap();
    (router(state), admin, viewer)
}

async fn post_open(app: &axum::Router, link_id: &str, token: Option<&str>) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method("POST")
        .uri(format!("/api/v2/links/{link_id}/open"));
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let response = app
        .clone()
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

#[tokio::test]
async fn open_link_requires_a_token() {
    let (app, _admin, _viewer) = harness().await;
    let (status, body) = post_open(&app, "link-1", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["code"], "unauthorized");
}

#[tokio::test]
async fn open_link_requires_links_manage() {
    let (app, _admin, viewer) = harness().await;
    let (status, body) = post_open(&app, "link-1", Some(&viewer)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "forbidden");
}

#[tokio::test]
async fn open_link_reports_missing_control_plane_instead_of_faking() {
    let (app, admin, _viewer) = harness().await;
    let (status, body) = post_open(&app, "link-1", Some(&admin)).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["code"], "link_unavailable");
    assert_eq!(body["message"], "ingest 控制面未配置");
}
