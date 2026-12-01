use persistence::{LinkCommLogRecord, Store};

/// 与 `Store::connect` 一致：整条路径逐字节百分号编码，避免盘符冒号被当作端口。
fn encode(path: &std::path::Path) -> String {
    path.to_string_lossy()
        .as_bytes()
        .iter()
        .map(|byte| format!("%{byte:02X}"))
        .collect()
}

async fn raw_pool(path: &std::path::Path) -> sqlx::AnyPool {
    sqlx::any::install_default_drivers();
    sqlx::any::AnyPoolOptions::new()
        .max_connections(1)
        .connect(&format!("sqlite://{}?mode=rwc", encode(path)))
        .await
        .expect("打开原始连接")
}

fn comm_log(link_id: &str, occurred_at: &str) -> LinkCommLogRecord {
    LinkCommLogRecord {
        link_id: link_id.into(),
        device_id: Some(format!("dev-{link_id}")),
        transport: "serial".into(),
        event: "disconnected".into(),
        phase: Some("disconnected".into()),
        reason: Some("uart_error".into()),
        detail: Some("串口读线程报告链路故障".into()),
        occurred_at: Some(occurred_at.into()),
    }
}

/// docx 段 236：冷热分离的完整链路——策略默认值、预演不动数据、真实归档同时写快照与删行、
/// 归档快照可回读、关闭策略后该表不再被搬走。
#[tokio::test]
async fn cold_retention_archives_old_rows_and_keeps_hot_rows() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cold-retention.sqlite");
    let store = Store::connect(&path).await.unwrap();

    store
        .append_link_comm_logs(&[
            comm_log("link-old-a", "2020-01-01T00:00:00+08:00"),
            comm_log("link-old-b", "2020-01-02T00:00:00+08:00"),
            comm_log("link-hot", chrono::Utc::now().to_rfc3339().as_str()),
        ])
        .await
        .unwrap();

    let policies = store.list_retention_policies().await.unwrap();
    let comm_policy = policies
        .iter()
        .find(|item| item["table_name"] == "link_comm_logs")
        .expect("默认策略应包含 link_comm_logs")
        .clone();
    assert_eq!(comm_policy["hot_days"], 30);
    assert_eq!(comm_policy["enabled"], true);
    assert_eq!(comm_policy["total_rows"], 3);
    assert_eq!(comm_policy["archivable_rows"], 2);

    // 预演：只统计，不删数据。
    let preview = store.run_cold_retention(true, "tester").await.unwrap();
    assert_eq!(preview["dry_run"], true);
    assert_eq!(preview["archived_total"], 0);
    assert_eq!(
        store.list_link_comm_logs(&persistence::LinkCommLogQuery {
            link_id: None,
            event: None,
            limit: 20,
            offset: 0,
        })
        .await
        .unwrap()
        .total,
        3
    );

    // 真实归档：快照写入与删行同一事务。
    let outcome = store.run_cold_retention(false, "tester").await.unwrap();
    assert_eq!(outcome["archived_total"], 2);
    let comm_result = outcome["tables"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["table_name"] == "link_comm_logs")
        .unwrap();
    assert_eq!(comm_result["archived"], 2);
    assert_eq!(comm_result["handler"], "cold_archive");
    let archive_id = comm_result["archive_id"].as_str().unwrap().to_string();
    assert_eq!(
        store
            .list_link_comm_logs(&persistence::LinkCommLogQuery {
                link_id: None,
                event: None,
                limit: 20,
                offset: 0,
            })
            .await
            .unwrap()
            .total,
        1,
        "归档后在线表只剩热数据"
    );

    let archives = store.list_cold_archives(10, 0).await.unwrap();
    assert_eq!(archives.total, 1);
    assert_eq!(archives.records[0]["row_count"], 2);
    assert_eq!(archives.records[0]["table_name"], "link_comm_logs");
    assert_eq!(
        archives.records[0]["checksum"].as_str().unwrap().len(),
        64,
        "快照应有 SHA-256 校验和"
    );

    let snapshot = store.cold_archive_payload(&archive_id).await.unwrap().unwrap();
    assert_eq!(snapshot["row_count"], 2);
    let rows = snapshot["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["link_id"], "link-old-a");
    assert_eq!(rows[1]["link_id"], "link-old-b");

    // 整数主键表（param_versions）也要能归档：直接用原始连接造两条历史行。
    let pool = raw_pool(&path).await;
    for (key, created_at) in [
        ("line-a", "2020-01-03T00:00:00+08:00"),
        ("line-b", chrono::Utc::now().to_rfc3339().as_str()),
    ] {
        sqlx::query(
            "INSERT INTO param_versions(table_id, record_key, version, action, snapshot, actor, created_at) \
             VALUES ('lines', ?, 1, 'update', '{}', 'tester', ?)",
        )
        .bind(key)
        .bind(created_at)
        .execute(&pool)
        .await
        .unwrap();
    }
    pool.close().await;
    let outcome = store.run_cold_retention(false, "tester").await.unwrap();
    assert_eq!(
        outcome["tables"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["table_name"] == "param_versions")
            .unwrap()["archived"],
        1
    );
    assert_eq!(store.list_cold_archives(10, 0).await.unwrap().total, 2);

    // 关闭策略后该表不再被搬走。
    store
        .update_retention_policy("link_comm_logs", 30, false, "tester")
        .await
        .unwrap();
    let outcome = store.run_cold_retention(false, "tester").await.unwrap();
    let comm_result = outcome["tables"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["table_name"] == "link_comm_logs");
    assert!(
        comm_result.is_none(),
        "关闭的策略不应出现在本次归档结果里"
    );

    // 未知表拒绝写策略。
    assert!(store
        .update_retention_policy("users", 30, true, "tester")
        .await
        .is_err());
}

/// docx 段 236 的回程：冷归档能按主键回灌回在线表，重复回灌幂等，
/// 快照被篡改、审计链归档、不在清单里的表都要明确拒绝。
#[tokio::test]
async fn cold_archive_can_be_restored_idempotently() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cold-restore.sqlite");
    let store = Store::connect(&path).await.unwrap();

    store
        .append_link_comm_logs(&[
            comm_log("link-cold-a", "2020-01-01T00:00:00+08:00"),
            comm_log("link-cold-b", "2020-01-02T00:00:00+08:00"),
            comm_log("link-hot", chrono::Utc::now().to_rfc3339().as_str()),
        ])
        .await
        .unwrap();
    let outcome = store.run_cold_retention(false, "tester").await.unwrap();
    assert_eq!(outcome["archived_total"], 2);
    let archive_id = outcome["tables"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["table_name"] == "link_comm_logs")
        .unwrap()["archive_id"]
        .as_str()
        .unwrap()
        .to_string();
    let query = || persistence::LinkCommLogQuery {
        link_id: None,
        event: None,
        limit: 20,
        offset: 0,
    };
    assert_eq!(
        store.list_link_comm_logs(&query()).await.unwrap().total,
        1,
        "归档后在线表只剩热数据"
    );

    let restored = store
        .restore_cold_archive(&archive_id, "operator")
        .await
        .unwrap();
    assert_eq!(restored["restored"], 2);
    assert_eq!(restored["skipped"], 0);
    assert_eq!(restored["snapshot_rows"], 2);
    assert_eq!(restored["table_name"], "link_comm_logs");
    assert_eq!(restored["created_by"], "operator");
    assert!(restored["caliber"]
        .as_str()
        .unwrap()
        .contains("按主键幂等"));

    let page = store.list_link_comm_logs(&query()).await.unwrap();
    assert_eq!(page.total, 3, "回灌后冷数据重新出现在在线表");
    let link_ids: Vec<&str> = page
        .records
        .iter()
        .map(|item| item["link_id"].as_str().unwrap())
        .collect();
    assert!(link_ids.contains(&"link-cold-a"));
    assert!(link_ids.contains(&"link-cold-b"));

    // 重复回灌：主键已存在，全部跳过，不产生重复行。
    let again = store
        .restore_cold_archive(&archive_id, "operator")
        .await
        .unwrap();
    assert_eq!(again["restored"], 0);
    assert_eq!(again["skipped"], 2);
    assert_eq!(store.list_link_comm_logs(&query()).await.unwrap().total, 3);

    let restores = store.list_cold_archive_restores(10, 0).await.unwrap();
    assert_eq!(restores.total, 2);
    assert_eq!(restores.records[0]["restored"], 0);
    assert_eq!(restores.records[0]["skipped"], 2);
    assert_eq!(restores.records[1]["restored"], 2);

    let archives = store.list_cold_archives(10, 0).await.unwrap();
    let record = archives
        .records
        .iter()
        .find(|item| item["archive_id"] == archive_id.as_str())
        .unwrap();
    assert!(record["restored_at"].as_str().is_some(), "列表应带最近回灌时刻");
    assert_eq!(record["restored_by"], "operator");
    assert_eq!(record["restored_rows"], 2, "两次回灌合计只插入 2 行");

    // 快照被篡改：校验和不匹配，拒绝回灌。
    let pool = raw_pool(&path).await;
    sqlx::query(
        "INSERT INTO cold_archives(archive_id, table_name, cutoff_at, row_count, checksum, payload, \
         created_at, created_by) VALUES ('tampered', 'link_comm_logs', '2020-01-01T00:00:00', 1, \
         'deadbeef', '[{\"log_id\":\"x\",\"link_id\":\"link-x\"}]', '2026-10-19T00:00:00+00:00', 'tester')",
    )
    .execute(&pool)
    .await
    .unwrap();
    // 审计链归档不回灌。
    sqlx::query(
        "INSERT INTO cold_archives(archive_id, table_name, cutoff_at, row_count, checksum, payload, \
         created_at, created_by) VALUES ('audit-1', 'audit_logs', '2020-01-01T00:00:00', 0, 'x', '[]', \
         '2026-10-19T00:00:00+00:00', 'tester')",
    )
    .execute(&pool)
    .await
    .unwrap();
    // 不在归档清单里的表不回灌。
    sqlx::query(
        "INSERT INTO cold_archives(archive_id, table_name, cutoff_at, row_count, checksum, payload, \
         created_at, created_by) VALUES ('users-1', 'users', '2020-01-01T00:00:00', 0, 'x', '[]', \
         '2026-10-19T00:00:00+00:00', 'tester')",
    )
    .execute(&pool)
    .await
    .unwrap();
    pool.close().await;

    let tampered = store.restore_cold_archive("tampered", "tester").await;
    assert!(
        matches!(&tampered, Err(persistence::StoreError::Message(message)) if message.contains("校验和")),
        "校验和不匹配必须拒绝回灌: {tampered:?}"
    );
    let audit = store.restore_cold_archive("audit-1", "tester").await;
    assert!(
        matches!(&audit, Err(persistence::StoreError::Message(message)) if message.contains("固化链")),
        "审计归档必须拒绝回灌: {audit:?}"
    );
    let unsupported = store.restore_cold_archive("users-1", "tester").await;
    assert!(
        matches!(&unsupported, Err(persistence::StoreError::Message(message)) if message.contains("不支持回灌")),
        "清单外的表必须拒绝回灌: {unsupported:?}"
    );
    assert!(
        store.restore_cold_archive("no-such-archive", "tester").await.is_err(),
        "不存在的归档要报错"
    );
}
