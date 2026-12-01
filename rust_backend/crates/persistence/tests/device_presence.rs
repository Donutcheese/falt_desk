//! 需求④「设备总览」的在线证据表（`device_presence`）回归。
//!
//! 覆盖：同一台装置只留一行；`last_seen_at` 只往前推（乱序旧报文不能把灯推成离线）；
//! 批量里重复的 device_id 只算一次；从未上报的装置不凭空出现。

use persistence::Store;
use tempfile::tempdir;

async fn store() -> (tempfile::TempDir, Store) {
    let dir = tempdir().unwrap();
    let path = dir.path().join("device-presence.sqlite");
    let store = Store::connect(&path).await.unwrap();
    (dir, store)
}

#[tokio::test]
async fn touch_writes_one_row_per_device_and_lists_by_recency() {
    let (_dir, store) = store().await;

    let written = store
        .touch_device_presence(
            &["DEV-1".to_string()],
            "working_status",
            Some("g30"),
            "2026-10-20T00:00:00Z",
        )
        .await
        .unwrap();
    assert_eq!(written, 1, "首次上报应写入一行");

    let written = store
        .touch_device_presence(&["DEV-2".to_string()], "wave", None, "2026-10-20T00:05:00Z")
        .await
        .unwrap();
    assert_eq!(written, 1);

    // 更晚的证据：同一台装置仍然只有一行，时间往前推。
    let written = store
        .touch_device_presence(
            &["DEV-1".to_string()],
            "wave",
            Some("gbt-frame"),
            "2026-10-20T00:10:00Z",
        )
        .await
        .unwrap();
    assert_eq!(written, 1);

    let rows = store.list_device_presence().await.unwrap();
    assert_eq!(rows.len(), 2, "同 device_id 不应重复建行：{rows:?}");
    assert_eq!(rows[0].device_id, "DEV-1");
    assert_eq!(rows[0].last_seen_at, "2026-10-20T00:10:00Z");
    assert_eq!(rows[0].last_evidence, "wave");
    assert_eq!(rows[0].protocol.as_deref(), Some("gbt-frame"));
    assert_eq!(rows[1].device_id, "DEV-2");
    assert_eq!(rows[1].protocol, None, "没有协议的证据不造假值");
}

#[tokio::test]
async fn older_evidence_never_moves_last_seen_backwards() {
    let (_dir, store) = store().await;

    store
        .touch_device_presence(
            &["DEV-1".to_string()],
            "working_status",
            Some("g30"),
            "2026-10-20T00:10:00Z",
        )
        .await
        .unwrap();

    // 采集端乱序重传：旧时间不能覆盖新时间，也不能改证据来源。
    let written = store
        .touch_device_presence(&["DEV-1".to_string()], "wave", None, "2026-10-20T00:01:00Z")
        .await
        .unwrap();
    assert_eq!(written, 0, "旧证据不该被写入");

    let rows = store.list_device_presence().await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].last_seen_at, "2026-10-20T00:10:00Z");
    assert_eq!(rows[0].last_evidence, "working_status");
}

#[tokio::test]
async fn batch_dedupes_device_ids_and_ignores_blank_entries() {
    let (_dir, store) = store().await;

    let written = store
        .touch_device_presence(
            &[
                "DEV-1".to_string(),
                "DEV-1".to_string(),
                String::new(),
                "DEV-2".to_string(),
            ],
            "working_status",
            Some("g30"),
            "2026-10-20T01:00:00Z",
        )
        .await
        .unwrap();
    assert_eq!(written, 2, "重复与空 device_id 只算一次有效写入");

    let rows = store.list_device_presence().await.unwrap();
    assert_eq!(rows.len(), 2);
    let ids: Vec<&str> = rows.iter().map(|row| row.device_id.as_str()).collect();
    assert_eq!(ids, vec!["DEV-1", "DEV-2"], "同一时刻按 device_id 升序");
}

#[tokio::test]
async fn empty_batch_writes_nothing() {
    let (_dir, store) = store().await;
    let written = store
        .touch_device_presence(&[], "working_status", None, "2026-10-20T00:00:00Z")
        .await
        .unwrap();
    assert_eq!(written, 0);
    assert!(store.list_device_presence().await.unwrap().is_empty());
}
