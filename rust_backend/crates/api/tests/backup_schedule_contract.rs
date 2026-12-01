//! docx 817 段 242「数据库定期自动备份」的契约回归。
//!
//! 覆盖：定时备份配置可读、手动备份后能按 digest 校验、按保留份数清理旧备份、
//! 未知备份 404、保留份数越界 422、未登录 401。

use api::{platform_log::PlatformLogWriter, router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use persistence::Store;
use serde_json::{json, Value};
use std::time::Duration;
use tower::ServiceExt;

struct Harness {
    app: axum::Router,
    store: Store,
    admin: String,
    dir: std::path::PathBuf,
}

async fn harness() -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let keep = dir.into_path();
    let path = keep.join("backup.sqlite");
    let store = Store::connect(&path).await.unwrap();
    let password = uuid::Uuid::new_v4().to_string();
    store.bootstrap_admin("admin", &password).await.unwrap();
    let principal = store.authenticate("admin", &password).await.unwrap().unwrap();
    let state = AppState::from_env(store.clone(), &path, PlatformLogWriter::open(&path).unwrap());
    let admin = state.sessions.issue_session(principal).unwrap();
    Harness {
        app: router(state),
        store,
        admin,
        dir: keep,
    }
}

async fn send(
    app: axum::Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let request = match body {
        Some(payload) => builder
            .header("content-type", "application/json")
            .body(Body::from(payload.to_string()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    let response = app.oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

/// 手动触发一次备份并等后台任务落库，返回备份 id。
async fn create_backup(harness: &Harness) -> String {
    let (status, value) = send(
        harness.app.clone(),
        "POST",
        "/api/v2/admin/backups",
        Some(&harness.admin),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{value}");
    let job_id = value["job_id"].as_str().expect("缺少 job_id").to_string();
    for _ in 0..100 {
        let jobs = harness.store.latest_backup_jobs(5).await.unwrap();
        for record in jobs["records"].as_array().unwrap() {
            if record["job_id"].as_str() == Some(job_id.as_str())
                && record["status"].as_str() == Some("succeeded")
            {
                return record["result"]["backup_id"]
                    .as_str()
                    .expect("备份任务缺少 backup_id")
                    .to_string();
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("备份任务 {job_id} 未在超时内完成");
}

#[tokio::test]
async fn backup_schedule_reports_configuration() {
    let harness = harness().await;
    let (status, value) = send(
        harness.app.clone(),
        "GET",
        "/api/v2/admin/backups/schedule",
        Some(&harness.admin),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert!(value["enabled"].as_bool().unwrap_or(false), "{value}");
    assert!(
        value["interval_seconds"].as_u64().unwrap_or(0) > 0,
        "{value}"
    );
    assert!(
        (1..=365).contains(&value["retain"].as_i64().unwrap_or(0)),
        "{value}"
    );
    let caliber = value["caliber"].as_str().unwrap_or("");
    assert!(caliber.contains("保留"), "{caliber}");
    assert!(caliber.contains("校验"), "{caliber}");
    assert_eq!(value["recent_total"].as_i64().unwrap_or(-1), 0, "{value}");
}

#[tokio::test]
async fn backup_can_be_verified_and_pruned() {
    let harness = harness().await;
    let first = create_backup(&harness).await;
    let second = create_backup(&harness).await;
    assert_ne!(first, second, "两次备份应产生不同备份 id");

    let (status, value) = send(
        harness.app.clone(),
        "GET",
        &format!("/api/v2/admin/backups/{first}/verify"),
        Some(&harness.admin),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["id"].as_str(), Some(first.as_str()));
    assert!(value["exists"].as_bool().unwrap_or(false), "{value}");
    assert!(value["ok"].as_bool().unwrap_or(false), "{value}");
    assert_eq!(value["reason"], Value::Null, "{value}");
    let digest = value["digest_expected"].as_str().unwrap_or("");
    assert_eq!(value["digest_actual"].as_str(), Some(digest));
    assert!(value["size_bytes"].as_i64().unwrap_or(0) > 0, "{value}");

    // 保留 1 份：两份备份里删掉更旧的那一份。
    let (status, pruned) = send(
        harness.app.clone(),
        "POST",
        "/api/v2/admin/backups/prune",
        Some(&harness.admin),
        Some(json!({"keep": 1})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{pruned}");
    assert_eq!(pruned["keep"].as_i64(), Some(1));
    assert_eq!(pruned["retained"].as_i64(), Some(1), "{pruned}");
    assert_eq!(pruned["removed"].as_i64(), Some(1), "{pruned}");
    assert_eq!(pruned["items"].as_array().unwrap().len(), 1, "{pruned}");

    let (status, list) = send(
        harness.app.clone(),
        "GET",
        "/api/v2/admin/backups",
        Some(&harness.admin),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(list["total"].as_i64(), Some(1), "{list}");

    let (status, value) = send(
        harness.app.clone(),
        "GET",
        "/api/v2/admin/backups/schedule",
        Some(&harness.admin),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert!(value["recent_total"].as_i64().unwrap_or(0) >= 2, "{value}");
    let first_run = &value["recent_runs"][0];
    assert_eq!(first_run["status"].as_str(), Some("succeeded"), "{value}");
    assert!(
        first_run["result"]["backup_id"].as_str().is_some(),
        "{value}"
    );
}

#[tokio::test]
async fn scheduled_round_verifies_digest_and_prunes() {
    let harness = harness().await;
    let directory = harness.dir.join("backups");
    let outcome = api::backup_schedule::run_backup_round(
        &harness.store,
        &directory,
        "system:backup-scheduler",
    )
    .await;
    assert_eq!(outcome["ok"], json!(true), "{outcome}");
    assert_eq!(outcome["trigger"].as_str(), Some("schedule"), "{outcome}");
    assert!(outcome["verified"].as_bool().unwrap_or(false), "{outcome}");
    assert!(
        outcome["backup_id"].as_str().is_some_and(|id| !id.is_empty()),
        "{outcome}"
    );
    assert!(
        outcome["removed"].as_i64().unwrap_or(-1) >= 0,
        "{outcome}"
    );

    let (status, audit) = send(
        harness.app.clone(),
        "GET",
        "/api/v2/audit-logs?action=admin.backup.schedule",
        Some(&harness.admin),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{audit}");
    assert_eq!(audit["total"].as_i64().unwrap_or(0), 1, "{audit}");
}

#[tokio::test]
async fn backup_contract_rejects_unknown_and_invalid_keep() {
    let harness = harness().await;
    let (status, value) = send(
        harness.app.clone(),
        "GET",
        "/api/v2/admin/backups/backup-ghost/verify",
        Some(&harness.admin),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{value}");
    assert_eq!(value["code"].as_str(), Some("backup_not_found"), "{value}");

    let (status, value) = send(
        harness.app.clone(),
        "POST",
        "/api/v2/admin/backups/prune",
        Some(&harness.admin),
        Some(json!({"keep": 0})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{value}");
    assert_eq!(value["code"].as_str(), Some("invalid_keep"), "{value}");

    for (method, uri) in [
        ("GET", "/api/v2/admin/backups/schedule"),
        ("POST", "/api/v2/admin/backups/prune"),
        ("GET", "/api/v2/admin/backups/backup-ghost/verify"),
    ] {
        let (status, _) = send(harness.app.clone(), method, uri, None, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {uri}");
    }
}
