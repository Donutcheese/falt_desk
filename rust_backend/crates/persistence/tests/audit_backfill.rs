use persistence::Store;

/// 老库（历史日志没有链记录）补齐后，校验应全部通过且缺链数为 0。
#[tokio::test]
async fn backfill_fills_missing_chain_for_legacy_rows() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("backfill.sqlite");
    let store = Store::connect(&path).await.unwrap();
    store
        .append_audit("admin", "admin", "test.one", "test", "1", "success", "第一条")
        .await
        .unwrap();
    store
        .append_audit("admin", "admin", "test.two", "test", "2", "success", "第二条")
        .await
        .unwrap();

    // 模拟 Python 版本留下的历史日志：有日志、没有链记录。
    sqlx::any::install_default_drivers();
    let encoded: String = path
        .to_string_lossy()
        .as_bytes()
        .iter()
        .map(|byte| format!("%{byte:02X}"))
        .collect();
    let pool = sqlx::any::AnyPoolOptions::new()
        .max_connections(1)
        .connect(&format!("sqlite://{encoded}?mode=rwc"))
        .await
        .unwrap();
    sqlx::query("DELETE FROM audit_chain")
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;

    let before = store.verify_audit_chain().await.unwrap();
    assert_eq!(before["missing_chain"], 2);
    assert_eq!(before["checked"], 0);

    let filled = store.backfill_audit_chain().await.unwrap();
    assert_eq!(filled, 2);

    let after = store.verify_audit_chain().await.unwrap();
    assert_eq!(after["missing_chain"], 0);
    assert_eq!(after["checked"], 2);
    assert_eq!(after["verified"], true);
    assert_eq!(after["first_bad_entry"], serde_json::Value::Null);
}
