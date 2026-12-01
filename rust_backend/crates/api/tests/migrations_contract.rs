use api::{platform_log::PlatformLogWriter, router, AppState};
use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use http_body_util::BodyExt;
use persistence::Store;
use serde_json::{json, Value};
use tower::ServiceExt;

async fn call(
    app: axum::Router,
    path: &str,
    token: Option<&str>,
    body: Value,
    key: Option<&str>,
) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method("POST")
        .uri(path)
        .header("content-type", "application/json");
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    if let Some(key) = key {
        request = request.header("idempotency-key", key);
    }
    let response = app
        .oneshot(request.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn migrations_v2_auth_validation_and_async_response() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("source.sqlite");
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
    let app = router(state);
    let preview_path = "/api/v2/admin/migrations/preview";
    assert_eq!(
        call(
            app.clone(),
            preview_path,
            None,
            json!({"dry_run":true}),
            None
        )
        .await
        .0,
        StatusCode::UNAUTHORIZED
    );
    let (status, preview) = call(
        app.clone(),
        preview_path,
        Some(&token),
        json!({"dry_run":true}),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let execute = "/api/v2/admin/migrations/execute";
    let (status, error) = call(
        app.clone(),
        execute,
        Some(&token),
        json!({}),
        Some("target-check"),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(error["code"], "migration_invalid");
    assert_eq!(
        error["details"],
        json!({"field":"target","rule":"required"})
    );
    let (id, _) = store.backup_to(&dir.path().join("backups")).await.unwrap();
    let body = json!({"preview_id":preview["preview_id"],"snapshot_token":preview["snapshot_token"],"backup_id":id,"target":"isolated.sqlite"});
    let (status, result) = call(
        app.clone(),
        execute,
        Some(&token),
        body.clone(),
        Some("execute-key"),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(result.as_object().unwrap().len(), 1);
    assert!(result["job_id"].as_str().is_some());
    assert_eq!(
        call(
            app.clone(),
            execute,
            Some(&token),
            body,
            Some("execute-key")
        )
        .await
        .1,
        result
    );
    assert_eq!(
        call(
            app,
            "/api/v1/admin/legacy-migrations/execute",
            Some(&token),
            json!({}),
            None
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
}
