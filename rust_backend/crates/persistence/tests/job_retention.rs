//! 轮 63：任务表保留策略的持久层回归（`Store::prune_finished_jobs` / `Store::count_jobs`）。
//!
//! 覆盖：只删「已结束」的行，运行中/排队中一律保留；水位早于一切行时零删除；
//! 返回的删除条数与实际一致；`count_jobs` 的 total 含已结束、running 只数未结束。

use persistence::Store;
use serde_json::json;
use tempfile::tempdir;

async fn store() -> (tempfile::TempDir, Store) {
    let dir = tempdir().unwrap();
    let path = dir.path().join("job-retention.sqlite");
    let store = Store::connect(&path).await.unwrap();
    (dir, store)
}

async fn insert_job(store: &Store, job_id: &str, status: &str) {
    store
        .create_job("diagnosis", &json!({ "job_id": job_id }), None, None, status)
        .await
        .unwrap();
}

#[tokio::test]
async fn prunes_only_finished_jobs() {
    let (_dir, store) = store().await;
    insert_job(&store, "job-ok", "succeeded").await;
    insert_job(&store, "job-failed", "failed").await;
    insert_job(&store, "job-cancelled", "cancelled").await;
    insert_job(&store, "job-running", "running").await;
    insert_job(&store, "job-queued", "queued").await;

    // 水位早于所有行：一条都不该删。
    let removed = store.prune_finished_jobs("2000-01-01T00:00:00Z").await.unwrap();
    assert_eq!(removed, 0, "水位早期不该删任何行");

    // 水位晚于所有行：三条已结束的删掉，运行中与排队中保留。
    let removed = store.prune_finished_jobs("2999-01-01T00:00:00Z").await.unwrap();
    assert_eq!(removed, 3);

    let (total, running) = store.count_jobs().await.unwrap();
    assert_eq!(total, 2);
    assert_eq!(running, 2, "running 与 queued 都算未结束");
}

#[tokio::test]
async fn nothing_to_prune_reports_zero() {
    let (_dir, store) = store().await;
    insert_job(&store, "job-running", "running").await;

    let removed = store.prune_finished_jobs("2999-01-01T00:00:00Z").await.unwrap();
    assert_eq!(removed, 0, "运行中的任务永远不清");
    let (total, running) = store.count_jobs().await.unwrap();
    assert_eq!((total, running), (1, 1));
}

#[tokio::test]
async fn count_jobs_splits_finished_and_running() {
    let (_dir, store) = store().await;
    insert_job(&store, "job-ok", "succeeded").await;
    insert_job(&store, "job-queued", "queued").await;

    let (total, running) = store.count_jobs().await.unwrap();
    assert_eq!(total, 2, "total 含已结束");
    assert_eq!(running, 1, "running 只数未结束");
}
