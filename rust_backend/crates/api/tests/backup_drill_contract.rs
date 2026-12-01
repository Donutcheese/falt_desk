//! 备份恢复演练的契约回归：`POST /api/v2/admin/backups/drill`。
//!
//! 覆盖：台账为空时 200 + ok=false + 中文原因；演练真备份时 ok=true 且行数对得上、
//! 副本不留痕；未登录 401。演练只写临时副本，用例里断言「备份文件本身没被改」。

use api::{platform_log::PlatformLogWriter, router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use persistence::Store;
use serde_json::Value;
use tower::ServiceExt;

struct Harness {
    app: axum::Router,
    admin: String,
    store: Store,
    dir: std::path::PathBuf,
}

async fn harness() -> Harness {
    let dir = tempfile::tempdir().unwrap().into_path();
    let store = Store::connect(&dir.join("drill.sqlite")).await.unwrap();
    let password = uuid::Uuid::new_v4().to_string();
    store.bootstrap_admin("admin", &password).await.unwrap();
    let principal = store
        .authenticate("admin", &password)
        .await
        .unwrap()
        .unwrap();
    let state = AppState::from_env(
        store.clone(),
        &dir.join("drill.sqlite"),
        PlatformLogWriter::open(&dir.join("drill.sqlite")).unwrap(),
    );
    let admin = state.sessions.issue_session(principal).unwrap();
    Harness {
        app: router(state),
        admin,
        store,
        dir,
    }
}

async fn post(app: axum::Router, uri: &str, token: Option<&str>) -> (StatusCode, Value) {
    let mut builder = Request::builder().method("POST").uri(uri);
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let response = app
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, body)
}

#[tokio::test]
async fn drill_without_backup_reports_reason() {
    let harness = harness().await;
    let (status, body) = post(
        harness.app,
        "/api/v2/admin/backups/drill",
        Some(&harness.admin),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    assert_eq!(body["ok"], false);
    assert!(body["backup_id"].is_null());
    assert!(
        body["reason"].as_str().unwrap().contains("还没有备份"),
        "原因要说清没备份：{}",
        body["reason"]
    );
    assert!(body["caliber"].as_str().unwrap().contains("不碰生产库"));
    assert_eq!(body["restored_rows"], 0);
}

#[tokio::test]
async fn drill_of_real_backup_restores_every_row() {
    let harness = harness().await;
    let backups = harness.dir.join("backups");
    let (backup_id, digest) = harness.store.backup_to(&backups).await.unwrap();
    // SQLite 快照写 `<id>.sqlite`、MariaDB 逻辑快照写 `<id>.json`：路径从台账取，别猜扩展名。
    let (_, backup_path, _) = harness.store.latest_backup().await.unwrap().unwrap();
    let backup_file = std::path::PathBuf::from(backup_path);
    let before = std::fs::read(&backup_file).unwrap();

    let (status, body) = post(
        harness.app,
        "/api/v2/admin/backups/drill",
        Some(&harness.admin),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    assert_eq!(body["ok"], true, "body={body}");
    assert_eq!(body["backup_id"], backup_id.as_str());
    assert_eq!(body["table_count"], 13);
    let tables = body["tables"].as_array().expect("逐表清单");
    assert_eq!(tables.len(), 13);
    assert!(tables.iter().all(|table| table["ok"] == serde_json::json!(true)));
    assert_eq!(body["expected_rows"], body["restored_rows"]);
    assert!(body["mismatches"].as_array().unwrap().is_empty());
    assert!(body["reason"].is_null());
    assert!(body["detail"]
        .as_str()
        .unwrap()
        .contains("演练副本已删除，未触碰生产库"));
    assert!(body["duration_ms"].is_number());

    // 备份文件本身不许被演练改动；演练目录里也不许留下副本。
    let after = std::fs::read(&backup_file).unwrap();
    assert_eq!(before, after, "演练不应修改备份文件");
    assert_eq!(
        persistence::sha256_hex(&after),
        digest,
        "备份 digest 应保持不变"
    );
    let drills = harness.dir.join("logs").parent().unwrap().join("restore-drills");
    let leftovers = std::fs::read_dir(&drills)
        .map(|entries| entries.count())
        .unwrap_or(0);
    assert_eq!(leftovers, 0, "演练副本应被删除");
}

#[tokio::test]
async fn requires_login() {
    let harness = harness().await;
    let (status, body) = post(harness.app, "/api/v2/admin/backups/drill", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "body={body}");
}
