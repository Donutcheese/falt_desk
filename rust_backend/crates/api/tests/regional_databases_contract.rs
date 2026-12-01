//! RDB-01 管理接口：401/403、凭据不外泄、未完成不得 ready、移除注册不表示删库。

use api::platform_log::PlatformLogWriter;
use api::{router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use domain::Principal;
use http_body_util::BodyExt;
use persistence::{ProvisionConfig, Store};
use serde_json::{json, Value};
use tower::ServiceExt;

struct Harness {
    app: axum::Router,
    admin: String,
    operator: String,
    reader: String,
}

async fn harness() -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.into_path().join("api-regional.sqlite");
    let store = Store::connect(&path).await.unwrap();
    store.bootstrap_admin("admin", "nari-pass").await.unwrap();
    let admin_principal = store.authenticate("admin", "nari-pass").await.unwrap().unwrap();
    let user_id = admin_principal.user_id;
    let state = AppState::from_env(store, &path, PlatformLogWriter::open(&path).unwrap())
        .with_regional(ProvisionConfig::for_urls(
            Some("mysql://cepri_init:secret-token@127.0.0.1:1/mysql".into()),
            None,
        ));
    let admin = state.sessions.issue_session(admin_principal).unwrap();
    let operator = state
        .sessions
        .issue_session(Principal {
            subject: "operator".into(),
            user_id,
            roles: vec!["operator".into()],
            permissions: vec!["parameters.write".into()],
        })
        .unwrap();
    let reader = state
        .sessions
        .issue_session(Principal {
            subject: "reader".into(),
            user_id,
            roles: vec!["viewer".into()],
            permissions: vec!["databases.read".into()],
        })
        .unwrap();
    Harness {
        app: router(state),
        admin,
        operator,
        reader,
    }
}

async fn send(
    app: axum::Router,
    method: &str,
    path: &str,
    token: Option<&str>,
    idempotency: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(path);
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    if let Some(key) = idempotency {
        builder = builder.header("idempotency-key", key);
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
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    };
    (status, value)
}

#[tokio::test]
async fn databases_require_auth_and_hide_credentials() {
    let h = harness().await;
    let (status, body) = send(h.app.clone(), "GET", "/api/v2/databases", None, None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");

    let (status, body) = send(
        h.app.clone(),
        "POST",
        "/api/v2/databases",
        Some(&h.operator),
        Some("idem-op"),
        Some(json!({"code":"xj01","name":"新疆","purpose":"acceptance"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    let (status, body) = send(
        h.app.clone(),
        "POST",
        "/api/v2/databases",
        Some(&h.reader),
        Some("idem-reader"),
        Some(json!({"code":"xj01","name":"新疆","purpose":"acceptance"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    let (status, listed) = send(
        h.app.clone(),
        "GET",
        "/api/v2/databases",
        Some(&h.reader),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert_eq!(listed["total"], 0);

    let (status, created) = send(
        h.app.clone(),
        "POST",
        "/api/v2/databases",
        Some(&h.admin),
        Some("idem-admin"),
        Some(json!({"code":"xj01","name":"新疆'; DROP TABLE users; --","purpose":"acceptance"})),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    let database_id = created["database"]["database_id"].as_str().unwrap().to_string();
    let mut settled = created;
    for _ in 0..120 {
        if settled["database"]["state"] != "creating" && settled["database"]["state"] != "initializing" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        let (status, body) = send(
            h.app.clone(),
            "GET",
            &format!("/api/v2/databases/{database_id}"),
            Some(&h.admin),
            None,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        settled = body;
    }
    assert_eq!(settled["database"]["state"], "failed");
    assert_ne!(settled["database"]["state"], "ready");
    assert!(settled["database"]["database_name"].as_str().unwrap().starts_with("fl_test_"));
    let text = settled.to_string();
    assert!(!text.contains("secret-token"));
    assert!(!text.contains("mysql://"));
    assert!(settled.get("task").is_some() || settled["database"].get("task_id").is_some());

    let database_id = settled["database"]["database_id"].as_str().unwrap();
    let (status, checked) = send(
        h.app.clone(),
        "POST",
        &format!("/api/v2/databases/{database_id}/check"),
        Some(&h.admin),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{checked}");
    assert_eq!(checked["ready"], false);

    let (status, removed) = send(
        h.app.clone(),
        "DELETE",
        &format!("/api/v2/databases/{database_id}"),
        Some(&h.admin),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{removed}");
    assert_eq!(removed["physical_database_retained"], true);
}
