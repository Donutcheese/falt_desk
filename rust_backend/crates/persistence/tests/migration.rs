use persistence::Store;
use serde_json::json;

#[tokio::test]
async fn migration_requires_preview_backup_and_empty_target_and_is_idempotent() {
    let dir = tempfile::tempdir().unwrap();
    let source = Store::connect(&dir.path().join("source.sqlite"))
        .await
        .unwrap();
    source
        .upsert_generic("trunks", "L1", &json!({"名称":"测试线路"}))
        .await
        .unwrap();
    let preview = source.preview_migration("admin").await.unwrap();
    let (backup_id, _) = source.backup_to(&dir.path().join("backups")).await.unwrap();
    let request = json!({"preview_id": preview["preview_id"], "snapshot_token":preview["snapshot_token"],
        "backup_id":backup_id, "target":"target.sqlite"});
    let job = source
        .execute_migration("admin", &request, "same-operation", dir.path())
        .await
        .unwrap();
    assert_eq!(
        job,
        source
            .execute_migration("admin", &request, "same-operation", dir.path())
            .await
            .unwrap()
    );
    for _ in 0..100 {
        let state = source.get_job(&job).await.unwrap().unwrap();
        if state["status"] == "succeeded" {
            break;
        }
        assert_ne!(state["status"], "failed", "{state}");
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(
        source.get_job(&job).await.unwrap().unwrap()["status"],
        "succeeded"
    );
    let target = Store::connect(&dir.path().join("target.sqlite"))
        .await
        .unwrap();
    assert_eq!(target.list_generic("trunks", 0, 10).await.unwrap().total, 1);
    let preview = source.preview_migration("admin").await.unwrap();
    let (backup_id, _) = source.backup_to(&dir.path().join("backups")).await.unwrap();
    let nonempty = json!({"preview_id": preview["preview_id"], "snapshot_token":preview["snapshot_token"],
        "backup_id":backup_id, "target":"target.sqlite"});
    assert_eq!(
        source
            .execute_migration("admin", &nonempty, "different-operation", dir.path())
            .await
            .unwrap_err()
            .code(),
        "migration_target_not_empty"
    );
    let malicious = json!({"target":"../escape.sqlite"});
    assert_eq!(
        source
            .execute_migration("admin", &malicious, "key", dir.path())
            .await
            .unwrap_err()
            .rule(),
        Some("path_traversal")
    );
    let fresh = source.preview_migration("admin").await.unwrap();
    source
        .upsert_generic("trunks", "L1", &json!({"名称":"内容已变化，行数不变"}))
        .await
        .unwrap();
    let stale = json!({"preview_id": fresh["preview_id"], "snapshot_token":fresh["snapshot_token"],
        "backup_id":backup_id, "target":"second.sqlite"});
    assert_eq!(
        source
            .execute_migration("admin", &stale, "stale-key", dir.path())
            .await
            .unwrap_err()
            .code(),
        "migration_preview_stale"
    );
}

#[tokio::test]
async fn directory_target_replay_returns_original_job_and_keeps_business_jobs() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::connect(&dir.path().join("source.sqlite"))
        .await
        .unwrap();
    let business_job = store
        .create_job(
            "location",
            &json!({"record_id":"F1"}),
            None,
            Some(&json!({"distance_km":12.5})),
            "succeeded",
        )
        .await
        .unwrap();
    std::fs::create_dir(dir.path().join("isolated")).unwrap();
    let preview = store.preview_migration("admin").await.unwrap();
    let (backup_id, _) = store.backup_to(&dir.path().join("backups")).await.unwrap();
    let body = json!({"preview_id":preview["preview_id"],"snapshot_token":preview["snapshot_token"],"backup_id":backup_id,"target":"isolated"});
    let job = store
        .execute_migration("admin", &body, "directory-replay", dir.path())
        .await
        .unwrap();
    for _ in 0..100 {
        if store.get_job(&job).await.unwrap().unwrap()["status"] == "succeeded" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(
        store
            .execute_migration("admin", &body, "directory-replay", dir.path())
            .await
            .unwrap(),
        job
    );
    let restored = Store::connect(&dir.path().join("isolated/migration.sqlite"))
        .await
        .unwrap();
    assert_eq!(
        restored.get_job(&business_job).await.unwrap().unwrap()["result"]["distance_km"],
        12.5
    );
}
