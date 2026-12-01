//! 契约 `x-slice: job-cancel`：通用任务取消的单点裁决与导入收尾的原子性。
//!
//! 本轮验证三件事：① 取消只能从 `queued/running` 抢到（重复取消与已收尾是不同结论）；
//! ② 取消后 `finish_job` 不能再把任务写成成功；③ 导入收尾（写任务结果 + 入库波形）与取消
//! 抢同一把锁，取消先赢时波形一行都不能落库。

use domain::WaveMetadata;
use persistence::{ImportCommitOutcome, JobCancelOutcome, Store};
use serde_json::json;

async fn store() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("job-cancel.sqlite");
    let store = Store::connect(&path).await.unwrap();
    (dir, store)
}

async fn queued_job(store: &Store, idempotency_key: &str) -> String {
    store
        .create_job(
            "import",
            &json!({"format": "all", "filename": "a.all"}),
            Some(idempotency_key),
            None,
            "queued",
        )
        .await
        .unwrap()
}

fn wave(wave_id: &str) -> WaveMetadata {
    WaveMetadata {
        wave_id: wave_id.to_string(),
        device_id: "dev-a".to_string(),
        packet_type: 1,
        wave_kind: "current".to_string(),
        profile: "import".to_string(),
        encoding: "all-packed12-abc".to_string(),
        channel_count: 3,
        sample_count: 4,
        sample_rate_hz: Some(624_987.0),
        sample_rate_source: "all-header-gps-frequency".to_string(),
        ratio_u32: None,
        gps_valid: true,
        clock_text: Some("2014-01-27 02:03:18".to_string()),
        integrity: "imported".to_string(),
        pack_status: None,
        raw_digest: "digest-1".to_string(),
        received_at: "2026-10-20T04:30:00+08:00".to_string(),
    }
}

#[tokio::test]
async fn cancel_queued_job_is_accepted_and_repeat_is_idempotent() {
    let (_dir, store) = store().await;
    let job_id = queued_job(&store, "idem-1").await;

    let outcome = store.cancel_job(&job_id, "用户取消").await.unwrap();
    assert!(matches!(outcome, JobCancelOutcome::Accepted));
    let snapshot = store.get_job(&job_id).await.unwrap().expect("任务应存在");
    assert_eq!(snapshot["status"], "cancelled");
    assert_eq!(snapshot["reason"], "用户取消");
    assert!(snapshot["finished_at"].is_string());

    let again = store.cancel_job(&job_id, "用户取消").await.unwrap();
    assert!(matches!(again, JobCancelOutcome::AlreadyCancelled));
}

#[tokio::test]
async fn cancel_after_success_is_rejected_and_missing_job_is_not_found() {
    let (_dir, store) = store().await;
    let job_id = queued_job(&store, "idem-2").await;
    assert!(store
        .finish_job(&job_id, "succeeded", Some(&json!({"ok": true})), None)
        .await
        .unwrap());
    let outcome = store.cancel_job(&job_id, "用户取消").await.unwrap();
    assert!(matches!(outcome, JobCancelOutcome::Rejected));

    let missing = store.cancel_job("job-not-exist", "用户取消").await.unwrap();
    assert!(matches!(missing, JobCancelOutcome::NotFound));
}

#[tokio::test]
async fn cancel_wins_over_later_success_write() {
    let (_dir, store) = store().await;
    let job_id = queued_job(&store, "idem-3").await;
    let outcome = store.cancel_job(&job_id, "用户取消").await.unwrap();
    assert!(matches!(outcome, JobCancelOutcome::Accepted));

    let finished = store
        .finish_job(&job_id, "succeeded", Some(&json!({"late": true})), None)
        .await
        .unwrap();
    assert!(!finished);
    let snapshot = store.get_job(&job_id).await.unwrap().expect("任务应存在");
    assert_eq!(snapshot["status"], "cancelled");
    assert_eq!(snapshot["result"], json!(null));
}

#[tokio::test]
async fn cancelled_import_never_writes_wave_row() {
    let (_dir, store) = store().await;
    let job_id = queued_job(&store, "idem-4").await;
    let outcome = store.cancel_job(&job_id, "用户取消").await.unwrap();
    assert!(matches!(outcome, JobCancelOutcome::Accepted));

    let commit = store
        .commit_import_job(
            &job_id,
            &wave("W-cancelled"),
            &[1, 2, 3],
            "import-digest-1",
            &json!({"wave_id": "W-cancelled"}),
        )
        .await
        .unwrap();
    assert!(matches!(commit, ImportCommitOutcome::Cancelled));

    let page = store.list_waves(0, 10).await.unwrap();
    assert!(page.records.is_empty(), "取消之后不允许再落库波形");
    let snapshot = store.get_job(&job_id).await.unwrap().expect("任务应存在");
    assert_eq!(snapshot["status"], "cancelled");
}

#[tokio::test]
async fn import_commit_succeeds_once_and_replays_by_idempotency_key() {
    let (_dir, store) = store().await;
    let job_id = queued_job(&store, "idem-5").await;
    let commit = store
        .commit_import_job(
            &job_id,
            &wave("W-commit"),
            &[1, 2, 3],
            "import-digest-1",
            &json!({"wave_id": "W-commit"}),
        )
        .await
        .unwrap();
    let ImportCommitOutcome::Committed { wave_id, created } = commit else {
        panic!("首次收尾应当入库");
    };
    assert_eq!(wave_id, "W-commit");
    assert!(created);
    let snapshot = store.get_job(&job_id).await.unwrap().expect("任务应存在");
    assert_eq!(snapshot["status"], "succeeded");
    assert_eq!(snapshot["progress"], 100);

    let other_job = queued_job(&store, "idem-6").await;
    let replay = store
        .commit_import_job(
            &other_job,
            &wave("W-replay"),
            &[4, 5, 6],
            "import-digest-1",
            &json!({"wave_id": "W-replay"}),
        )
        .await
        .unwrap();
    let ImportCommitOutcome::Committed { wave_id, created } = replay else {
        panic!("重放也要给出既有的 wave_id");
    };
    assert_eq!(wave_id, "W-commit");
    assert!(!created);
    let page = store.list_waves(0, 10).await.unwrap();
    assert_eq!(page.records.len(), 1, "幂等重放不重复入库");
}
