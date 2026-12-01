//! 事件保留清理：守住「至少 N 条」与「至少 H 小时」两条下限，并让被删游标走 resync 路径。

use persistence::Store;

async fn store() -> (Store, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("retention.sqlite");
    let store = Store::connect(&path).await.unwrap();
    (store, dir)
}

#[tokio::test]
async fn keeps_minimum_rows_and_recent_events() {
    let (store, _dir) = store().await;
    let mut cursors = Vec::new();
    for index in 0..40 {
        let cursor = store
            .append_event("wave.ready", &format!("entity-{index}"), 1, &serde_json::json!({"n": index}))
            .await
            .unwrap();
        cursors.push(cursor);
    }
    assert_eq!(store.count_events().await.unwrap(), 40);

    // 全部都是刚写入的：24 小时下限让清理一条都不删。
    assert_eq!(store.trim_events(24, 10).await.unwrap(), 0);
    assert_eq!(store.count_events().await.unwrap(), 40);

    // 条数下限 10：只删到剩 10 条。
    assert_eq!(store.trim_events(0, 10).await.unwrap(), 30);
    assert_eq!(store.count_events().await.unwrap(), 10);

    // 已经只剩 10 条，再要保留 10000 条就不该删任何东西。
    assert_eq!(store.trim_events(0, 10_000).await.unwrap(), 0);
    assert_eq!(store.count_events().await.unwrap(), 10);

    // 被清掉的游标不再存在（SSE 会据此下发 resync_required），最新游标仍在。
    assert!(!store.event_cursor_exists(&cursors[0]).await.unwrap());
    assert!(!store.event_cursor_exists(&cursors[29]).await.unwrap());
    assert!(store.event_cursor_exists(&cursors[30]).await.unwrap());
    assert!(store.event_cursor_exists(&cursors[39]).await.unwrap());
}

#[tokio::test]
async fn empty_table_is_a_noop() {
    let (store, _dir) = store().await;
    assert_eq!(store.trim_events(24, 10_000).await.unwrap(), 0);
    assert_eq!(store.trim_events(0, 0).await.unwrap(), 0);
    assert_eq!(store.count_events().await.unwrap(), 0);
}
