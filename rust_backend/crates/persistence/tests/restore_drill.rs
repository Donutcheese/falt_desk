//! 轮 64：备份恢复演练的持久层回归（`persistence::drill_restore`）。
//!
//! 覆盖：SQLite 备份（`backup_to` 的 `.sqlite` 快照）与逻辑 JSON 备份（`logical_backup`）
//! 都能物化成独立副本且各表行数与备份内期望一致；目标已存在时拒绝覆盖；
//! 副本能被重新打开并对上业务数据。

use persistence::{drill_restore, Store};
use serde_json::json;
use tempfile::tempdir;

async fn store() -> (tempfile::TempDir, Store) {
    let dir = tempdir().unwrap();
    let path = dir.path().join("drill-source.sqlite");
    let store = Store::connect(&path).await.unwrap();
    (dir, store)
}

async fn seed(store: &Store) {
    store
        .create_job("diagnosis", &json!({ "job_id": "job-ok" }), None, None, "succeeded")
        .await
        .unwrap();
    store
        .create_job("diagnosis", &json!({ "job_id": "job-running" }), None, None, "running")
        .await
        .unwrap();
    store
        .append_audit(
            "tester",
            "tester",
            "drill.seed",
            "job",
            "job-ok",
            "ok",
            "恢复演练种子",
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn drill_restores_sqlite_snapshot_with_matching_counts() {
    let (dir, store) = store().await;
    seed(&store).await;

    let backups = dir.path().join("backups");
    let (backup_id, backup_digest) = store.backup_to(&backups).await.unwrap();
    assert_eq!(backup_digest.len(), 64, "备份摘要应是 sha256 十六进制");
    let backup_path = backups.join(format!("{backup_id}.sqlite"));
    assert!(backup_path.exists(), "备份文件应已写出：{backup_path:?}");

    let target = dir.path().join("drill-copy.sqlite");
    let report = drill_restore(&backup_path, &target).await.unwrap();
    assert_eq!(report["ok"], json!(true), "行数应逐表对上：{report}");
    assert_eq!(
        report["expected_rows"],
        report["restored_rows"],
        "期望总行数应等于恢复总行数"
    );
    assert_eq!(report["mismatches"], json!([]));
    let revision = report["schema_revision"].as_str().unwrap_or_default();
    assert!(!revision.is_empty(), "报告应带上备份里的 schema 版本：{report}");

    // 副本应能被当成正常库打开，业务数据（任务表两行）也在。
    let restored = Store::connect(&target).await.unwrap();
    let (total, running) = restored.count_jobs().await.unwrap();
    assert_eq!((total, running), (2, 1), "演练副本里的任务行数应与源库一致");
}

#[tokio::test]
async fn drill_restores_logical_json_backup() {
    let (dir, store) = store().await;
    seed(&store).await;

    let backups = dir.path().join("logical");
    let (backup_id, _digest) = store.logical_backup(&backups).await.unwrap();
    let backup_path = backups.join(format!("{backup_id}.json"));
    assert!(backup_path.exists(), "逻辑备份应写出 JSON：{backup_path:?}");

    let target = dir.path().join("drill-from-json.sqlite");
    let report = drill_restore(&backup_path, &target).await.unwrap();
    assert_eq!(report["ok"], json!(true), "行数应逐表对上：{report}");
    assert!(report["restored_rows"].as_u64().unwrap_or(0) > 0);
    assert!(
        target.exists(),
        "演练副本应生成在目标路径上：{target:?}"
    );
}

#[tokio::test]
async fn drill_refuses_to_overwrite_existing_target() {
    let (dir, store) = store().await;
    seed(&store).await;
    let backups = dir.path().join("backups");
    let (backup_id, _digest) = store.backup_to(&backups).await.unwrap();
    let backup_path = backups.join(format!("{backup_id}.sqlite"));

    let target = dir.path().join("already-there.sqlite");
    std::fs::write(&target, b"occupied").unwrap();
    let error = drill_restore(&backup_path, &target).await.unwrap_err();
    assert!(
        error.to_string().contains("目标已存在"),
        "应明确拒绝覆盖已有文件，实际错误：{error}"
    );
}
