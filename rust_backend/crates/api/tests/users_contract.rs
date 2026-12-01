//! 轮 54：用户与角色维护（V2 账号管理）的 HTTP 契约回归。
//!
//! 覆盖：权限门槛（无令牌 401 / 权限不足 403 / 管理员 200）、账号台账不含口令、
//! 新建账号能登录且写审计、重复用户名与弱口令给机器码、停用立刻吊销会话、
//! 重置口令后旧口令无效、最后一个管理员不能被降级。

use api::platform_log::PlatformLogWriter;
use api::{router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use domain::Principal;
use http_body_util::BodyExt;
use persistence::Store;
use serde_json::{json, Value};
use tower::ServiceExt;

struct Harness {
    app: axum::Router,
    admin: String,
    operator: String,
}

async fn harness() -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.into_path().join("users.sqlite");
    let store = Store::connect(&path).await.unwrap();
    store.bootstrap_admin("admin", "nari").await.unwrap();
    let admin_principal = store.authenticate("admin", "nari").await.unwrap().unwrap();
    let user_id = admin_principal.user_id;
    let state = AppState::from_env(store, &path, PlatformLogWriter::open(&path).unwrap());
    let admin = state.sessions.issue_session(admin_principal).unwrap();
    // 现场运维员：能看波形与故障，但没有账号管理权限。
    let operator = state
        .sessions
        .issue_session(Principal {
            subject: "operator".into(),
            user_id,
            roles: vec!["operator".into()],
            permissions: vec!["faults.read".into(), "waves.read".into()],
        })
        .unwrap();
    Harness {
        app: router(state),
        admin,
        operator,
    }
}

async fn send(
    app: axum::Router,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(path);
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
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
async fn user_ledger_requires_admin_permission_and_never_leaks_hashes() {
    let h = harness().await;

    let (status, body) = send(h.app.clone(), "GET", "/api/v2/users", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "无令牌应 401：{body}");

    let (status, body) = send(
        h.app.clone(),
        "GET",
        "/api/v2/users",
        Some(&h.operator),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "运维员应 403：{body}");

    let (status, body) = send(h.app.clone(), "GET", "/api/v2/users", Some(&h.admin), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 1);
    assert_eq!(body["items"][0]["username"], "admin");
    assert_eq!(body["items"][0]["disabled"], false);
    assert!(body["caliber"].as_str().unwrap().contains("Argon2"));
    let roles = body["roles"].as_array().unwrap();
    assert_eq!(roles.len(), 3);
    assert_eq!(roles[0]["id"], "admin");
    assert!(roles[0]["permissions"].as_u64().unwrap() > roles[2]["permissions"].as_u64().unwrap());
    let text = body.to_string();
    assert!(!text.contains("$argon2"), "口令哈希泄漏：{text}");
    assert!(!text.contains("password_hash"));
}

#[tokio::test]
async fn created_account_can_login_and_audit_row_is_written() {
    let h = harness().await;

    let (status, body) = send(
        h.app.clone(),
        "POST",
        "/api/v2/users",
        Some(&h.admin),
        Some(json!({"username": "zhangsan", "password": "changeme1", "role": "operator"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["user"]["username"], "zhangsan");
    assert_eq!(body["user"]["role"], "operator");
    let user_id = body["user"]["id"].as_i64().unwrap();

    let (status, login) = send(
        h.app.clone(),
        "POST",
        "/api/v2/auth/login",
        None,
        Some(json!({"username": "zhangsan", "password": "changeme1"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{login}");
    let token = login["token"].as_str().unwrap().to_string();
    assert!(login["principal"]["permissions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item == "faults.read"));

    let (status, me) = send(h.app.clone(), "GET", "/api/v2/auth/me", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{me}");

    let (status, body) = send(h.app.clone(), "GET", "/api/v2/users", Some(&h.admin), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["total"], 2);

    let (status, logs) = send(
        h.app.clone(),
        "GET",
        "/api/v2/audit-logs?limit=20",
        Some(&h.admin),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{logs}");
    let text = logs.to_string();
    assert!(text.contains("user.create"), "审计缺少 user.create：{text}");
    assert!(text.contains("zhangsan"), "审计缺少用户名：{text}");
    assert!(!text.contains("changeme1"), "审计不该记口令：{text}");
    assert_eq!(logs["records"][0]["resource_type"], "user", "{logs}");
    let _ = user_id;
}

#[tokio::test]
async fn invalid_input_returns_machine_codes() {
    let h = harness().await;
    let create = |body: Value| {
        let app = h.app.clone();
        let token = h.admin.clone();
        async move { send(app, "POST", "/api/v2/users", Some(&token), Some(body)).await }
    };

    let (status, body) = create(json!({"username": "ab", "password": "changeme1", "role": "operator"})).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "invalid_username");
    assert_eq!(body["details"]["reason"], "invalid_username");

    let (status, body) = create(json!({"username": "lisi", "password": "short", "role": "operator"})).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "weak_password");

    let (status, body) = create(json!({"username": "lisi", "password": "changeme1", "role": "root"})).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "invalid_role");

    let (status, body) = create(json!({"username": "lisi", "password": "changeme1", "role": "viewer"})).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let (status, body) = create(json!({"username": "lisi", "password": "changeme1", "role": "viewer"})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "username_taken");

    let (status, body) = send(
        h.app.clone(),
        "PATCH",
        "/api/v2/users/9999",
        Some(&h.admin),
        Some(json!({"disabled": true})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["code"], "user_not_found");

    let (status, body) = send(
        h.app.clone(),
        "PATCH",
        "/api/v2/users/1",
        Some(&h.admin),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "empty_update");
}

#[tokio::test]
async fn disabling_revokes_session_and_blocks_login() {
    let h = harness().await;

    let (status, body) = send(
        h.app.clone(),
        "POST",
        "/api/v2/users",
        Some(&h.admin),
        Some(json!({"username": "wangwu", "password": "changeme1", "role": "operator"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let user_id = body["user"]["id"].as_i64().unwrap();

    let (_, login) = send(
        h.app.clone(),
        "POST",
        "/api/v2/auth/login",
        None,
        Some(json!({"username": "wangwu", "password": "changeme1"})),
    )
    .await;
    let token = login["token"].as_str().unwrap().to_string();
    let (status, _) = send(h.app.clone(), "GET", "/api/v2/auth/me", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);

    let (status, body) = send(
        h.app.clone(),
        "PATCH",
        &format!("/api/v2/users/{user_id}"),
        Some(&h.admin),
        Some(json!({"disabled": true})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["user"]["disabled"], true);
    assert!(!body["changes"].as_array().unwrap().is_empty());

    let (status, _) = send(h.app.clone(), "GET", "/api/v2/auth/me", Some(&token), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "停用后旧会话应立即失效");

    let (status, body) = send(
        h.app.clone(),
        "POST",
        "/api/v2/auth/login",
        None,
        Some(json!({"username": "wangwu", "password": "changeme1"})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(body["code"], "invalid_credentials");

    // 重新启用后口令仍然可用。
    let (status, body) = send(
        h.app.clone(),
        "PATCH",
        &format!("/api/v2/users/{user_id}"),
        Some(&h.admin),
        Some(json!({"disabled": false})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, _) = send(
        h.app.clone(),
        "POST",
        "/api/v2/auth/login",
        None,
        Some(json!({"username": "wangwu", "password": "changeme1"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn reset_password_and_last_admin_guard() {
    let h = harness().await;

    let (status, body) = send(
        h.app.clone(),
        "POST",
        "/api/v2/users",
        Some(&h.admin),
        Some(json!({"username": "zhaoliu", "password": "changeme1", "role": "viewer"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let user_id = body["user"]["id"].as_i64().unwrap();
    let (_, login) = send(
        h.app.clone(),
        "POST",
        "/api/v2/auth/login",
        None,
        Some(json!({"username": "zhaoliu", "password": "changeme1"})),
    )
    .await;
    let old_token = login["token"].as_str().unwrap().to_string();

    let (status, body) = send(
        h.app.clone(),
        "POST",
        &format!("/api/v2/users/{user_id}/password"),
        Some(&h.admin),
        Some(json!({"password": "newpass123"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["reset"], true);
    assert_eq!(body["sessions_revoked"], true);

    let (status, _) = send(h.app.clone(), "GET", "/api/v2/auth/me", Some(&old_token), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "重置口令后旧会话应吊销");

    let (status, _) = send(
        h.app.clone(),
        "POST",
        "/api/v2/auth/login",
        None,
        Some(json!({"username": "zhaoliu", "password": "changeme1"})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = send(
        h.app.clone(),
        "POST",
        "/api/v2/auth/login",
        None,
        Some(json!({"username": "zhaoliu", "password": "newpass123"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // 弱口令重置要给机器码。
    let (status, body) = send(
        h.app.clone(),
        "POST",
        &format!("/api/v2/users/{user_id}/password"),
        Some(&h.admin),
        Some(json!({"password": "short"})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "weak_password");

    // 当前登录账号不能停用自己。
    let admin_id = 1;
    let (status, body) = send(
        h.app.clone(),
        "PATCH",
        &format!("/api/v2/users/{admin_id}"),
        Some(&h.admin),
        Some(json!({"disabled": true})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "self_update");

    // 唯一启用管理员把自己降级：被「最后一个管理员」挡住。
    let (status, body) = send(
        h.app.clone(),
        "PATCH",
        &format!("/api/v2/users/{admin_id}"),
        Some(&h.admin),
        Some(json!({"role": "viewer"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "last_admin");
}

#[tokio::test]
async fn unauthenticated_write_is_401_before_body_validation() {
    // 鉴权必须先于请求体解析：否则未登录请求会拿到 422，把字段结构泄露出去。
    let h = harness().await;
    for (method, path, body) in [
        ("POST", "/api/v2/users", Some(json!({ "username": "probe" }))),
        ("PATCH", "/api/v2/users/1", Some(json!({ "whatever": 1 }))),
        ("POST", "/api/v2/users/1/password", Some(json!({}))),
    ] {
        let (status, payload) = send(h.app.clone(), method, path, None, body).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {path}");
        assert_eq!(payload["code"], "unauthorized", "{method} {path}");
    }
}
