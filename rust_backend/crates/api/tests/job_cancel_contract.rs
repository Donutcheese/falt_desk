//! 契约 `POST /api/v2/jobs/{id}/cancel`（`x-slice: job-cancel`）的 HTTP 回归。
//!
//! 覆盖：401 / 缺 `jobs.cancel` 403 / 未知任务 404 / 取消排队任务 200 且 `X-Job-Cancel: accepted`
//! 且快照 `status=cancelled` / 重复取消 200 `already_cancelled` / 成功之后取消 409
//! `job_cancel_rejected`。`cancelled` 是逻辑终态，接口不假装执行器已经停下。

use api::{platform_log::PlatformLogWriter, router, AppState};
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
    jobs_read_only: String,
    store: Store,
}

async fn harness() -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.into_path().join("job-cancel.sqlite");
    let store = Store::connect(&path).await.unwrap();
    store.bootstrap_admin("admin", "nari").await.unwrap();
    let principal = store.authenticate("admin", "nari").await.unwrap().unwrap();
    let user_id = principal.user_id;
    let state = AppState::from_env(store.clone(), &path, PlatformLogWriter::open(&path).unwrap());
    let admin = state.sessions.issue_session(principal).unwrap();
    let jobs_read_only = state
        .sessions
        .issue_session(Principal {
            subject: "viewer".into(),
            user_id,
            roles: Vec::new(),
            permissions: vec!["jobs.read".into()],
        })
        .unwrap();
    let app = router(state);
    Harness {
        app,
        admin,
        jobs_read_only,
        store,
    }
}

async fn call(
    app: &axum::Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
) -> (StatusCode, Option<String>, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let response = app
        .clone()
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let header = response
        .headers()
        .get("x-job-cancel")
        .and_then(|value| value.to_str().ok())
        .map(|value| value.to_string());
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, header, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

async fn queued_job(store: &Store, key: &str) -> String {
    store
        .create_job(
            "import",
            &json!({"format": "all", "filename": "a.all"}),
            Some(key),
            None,
            "queued",
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn cancel_queued_job_returns_accepted_header_and_cancelled_snapshot() {
    let harness = harness().await;
    let job_id = queued_job(&harness.store, "api-idem-1").await;
    let uri = format!("/api/v2/jobs/{job_id}/cancel");
    let (status, header, body) = call(&harness.app, "POST", &uri, Some(&harness.admin)).await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    assert_eq!(header.as_deref(), Some("accepted"));
    assert_eq!(body["job_id"], job_id);
    assert_eq!(body["status"], "cancelled");

    let (status, header, body) = call(&harness.app, "POST", &uri, Some(&harness.admin)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(header.as_deref(), Some("already_cancelled"));
    assert_eq!(body["status"], "cancelled");
}

#[tokio::test]
async fn cancel_finished_job_is_conflict_with_machine_code() {
    let harness = harness().await;
    let job_id = queued_job(&harness.store, "api-idem-2").await;
    harness
        .store
        .finish_job(&job_id, "succeeded", Some(&json!({"ok": true})), None)
        .await
        .unwrap();
    let uri = format!("/api/v2/jobs/{job_id}/cancel");
    let (status, header, body) = call(&harness.app, "POST", &uri, Some(&harness.admin)).await;
    assert_eq!(status, StatusCode::CONFLICT, "body={body}");
    assert!(header.is_none());
    assert_eq!(body["code"], "job_cancel_rejected");
    assert_eq!(body["message"], "任务已经成功或失败，不能取消");
}

#[tokio::test]
async fn cancel_unknown_job_is_not_found() {
    let harness = harness().await;
    let (status, _, body) = call(
        &harness.app,
        "POST",
        "/api/v2/jobs/job-not-exist/cancel",
        Some(&harness.admin),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "body={body}");
    assert_eq!(body["code"], "not_found");
}

#[tokio::test]
async fn cancel_requires_auth_and_jobs_cancel_permission() {
    let harness = harness().await;
    let job_id = queued_job(&harness.store, "api-idem-3").await;
    let uri = format!("/api/v2/jobs/{job_id}/cancel");

    let (status, _, body) = call(&harness.app, "POST", &uri, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["code"], "unauthorized");

    let (status, _, body) = call(&harness.app, "POST", &uri, Some(&harness.jobs_read_only)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "body={body}");
    assert_eq!(body["code"], "forbidden");

    // 被拒之后任务仍是排队状态，可以继续被真正有权限的人取消。
    let (status, header, _) = call(&harness.app, "POST", &uri, Some(&harness.admin)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(header.as_deref(), Some("accepted"));
}

#[tokio::test]
async fn cancel_writes_audit_entry() {
    let harness = harness().await;
    let job_id = queued_job(&harness.store, "api-idem-4").await;
    let uri = format!("/api/v2/jobs/{job_id}/cancel");
    let (status, _, _) = call(&harness.app, "POST", &uri, Some(&harness.admin)).await;
    assert_eq!(status, StatusCode::OK);
    let audits = harness.store.list_audit(20).await.unwrap();
    assert!(
        audits
            .iter()
            .any(|row| row["action"] == "job.cancel" && row["resource_id"] == job_id),
        "取消动作要留审计：{audits:?}"
    );
}
