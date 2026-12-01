//! 轮 59：1000 台心跳的批量写入回归（`Store::record_heartbeat_batch`）。
//!
//! 覆盖：一次调用同时写在线证据与实时库；同一批里同装置取最后一条；
//! 旧时间不把 `last_seen_at` 推回去（但仍要更新实时库最新值）；超过分块大小也照写。

use persistence::{Store, WorkingStatusUpsert};
use tempfile::tempdir;

async fn store() -> (tempfile::TempDir, Store) {
    let dir = tempdir().unwrap();
    let path = dir.path().join("heartbeat-batch.sqlite");
    let store = Store::connect(&path).await.unwrap();
    (dir, store)
}

fn row(device_id: &str, clock: &str, current_a: i64, record_count: i64) -> WorkingStatusUpsert {
    WorkingStatusUpsert {
        device_id: device_id.to_string(),
        clock_text: clock.to_string(),
        power_source: 1,
        battery_mv: 12_300,
        temperature_c: 275,
        current_a,
        record_count,
    }
}

#[tokio::test]
async fn writes_presence_and_latest_status_in_one_call() {
    let (_dir, store) = store().await;
    let rows = vec![row("DEV-1", "2026-10-22T10:00:00Z", 41, 3), row("DEV-2", "2026-10-22T10:00:00Z", 42, 3)];

    let summary = store
        .record_heartbeat_batch(&rows, "working_status", Some("g30"), "2026-10-22T10:00:05Z")
        .await
        .unwrap();

    assert_eq!(summary.presence, 2);
    assert_eq!(summary.working_status, 2);

    let presence = store.list_device_presence().await.unwrap();
    assert_eq!(presence.len(), 2);
    assert!(presence.iter().all(|item| item.last_seen_at == "2026-10-22T10:00:05Z"));
    assert!(presence.iter().all(|item| item.last_evidence == "working_status"));

    let status = store.list_device_working_status(10).await.unwrap();
    assert_eq!(status.len(), 2);
    let dev1 = status
        .iter()
        .find(|item| item["device_id"] == "DEV-1")
        .unwrap();
    assert_eq!(dev1["current_a"], 41);
    assert_eq!(dev1["record_count"], 3);
    assert_eq!(dev1["power_source"], 1);
}

#[tokio::test]
async fn same_device_twice_in_one_batch_keeps_last_row() {
    let (_dir, store) = store().await;
    let rows = vec![row("DEV-1", "2026-10-22T10:00:00Z", 10, 1), row("DEV-1", "2026-10-22T10:00:02Z", 20, 2)];

    let summary = store
        .record_heartbeat_batch(&rows, "working_status", Some("g30"), "2026-10-22T10:00:05Z")
        .await
        .unwrap();

    assert_eq!(summary.presence, 1, "同一台装置只写一条在线证据");
    assert_eq!(summary.working_status, 1);
    let status = store.list_device_working_status(10).await.unwrap();
    assert_eq!(status.len(), 1);
    assert_eq!(status[0]["current_a"], 20, "取上报顺序里的最后一条");
    assert_eq!(status[0]["clock"], "2026-10-22T10:00:02Z");
}

#[tokio::test]
async fn older_evidence_does_not_rewind_but_status_still_updates() {
    let (_dir, store) = store().await;
    store
        .record_heartbeat_batch(
            &[row("DEV-1", "2026-10-22T10:00:00Z", 10, 1)],
            "working_status",
            Some("g30"),
            "2026-10-22T10:00:10Z",
        )
        .await
        .unwrap();

    // 乱序重传：在线时间更旧，实时库数值却是新解析出来的。
    let summary = store
        .record_heartbeat_batch(
            &[row("DEV-1", "2026-10-22T09:59:00Z", 99, 2)],
            "working_status",
            Some("g30"),
            "2026-10-22T09:59:05Z",
        )
        .await
        .unwrap();

    assert_eq!(summary.presence, 0, "旧证据不能把 last_seen_at 推回去");
    assert_eq!(summary.working_status, 1);
    let presence = store.list_device_presence().await.unwrap();
    assert_eq!(presence[0].last_seen_at, "2026-10-22T10:00:10Z");
    let status = store.list_device_working_status(10).await.unwrap();
    assert_eq!(status[0]["current_a"], 99);
}

#[tokio::test]
async fn batches_larger_than_chunk_size_are_all_written() {
    let (_dir, store) = store().await;
    let rows: Vec<WorkingStatusUpsert> = (0..40)
        .map(|index| row(&format!("DEV-{index:03}"), "2026-10-22T10:00:00Z", index as i64, 1))
        .collect();

    let summary = store
        .record_heartbeat_batch(&rows, "working_status", Some("g30"), "2026-10-22T10:00:05Z")
        .await
        .unwrap();

    assert_eq!(summary.presence, 40);
    assert_eq!(summary.working_status, 40);
    assert_eq!(store.list_device_presence().await.unwrap().len(), 40);
}
