use persistence::Store;

/// 老库（meta 里残留旧版本号）重新打开时，版本号必须被覆盖成当前版本。
/// 这条回归对应生产事故：只写 `INSERT OR IGNORE` 会让 health 永远报
/// `migration_status=mismatch`，即使表其实已经补齐。
#[tokio::test]
async fn schema_revision_is_overwritten_on_reconnect() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("revision.sqlite");
    let store = Store::connect(&path).await.unwrap();
    assert_eq!(
        store.schema_revision().await.unwrap(),
        domain::SCHEMA_REVISION
    );
    drop(store);

    // 模拟生产老库：把 meta 里的版本号改回旧值。
    sqlx::any::install_default_drivers();
    // 与 Store::connect 一致：整条路径逐字节百分号编码，避免盘符冒号被当作端口。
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
    sqlx::query("UPDATE meta SET value = 'rust-platform-2026-09-30' WHERE key = 'schema_revision'")
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;

    let reopened = Store::connect(&path).await.unwrap();
    assert_eq!(
        reopened.schema_revision().await.unwrap(),
        domain::SCHEMA_REVISION,
        "重新打开时版本号应被覆盖为当前版本"
    );
}
