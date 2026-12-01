//! 真实 MariaDB 回归；只允许使用显式配置的隔离测试库。
use persistence::Store;
use serde_json::json;

#[tokio::test]
async fn mariadb_auth_records_jobs_and_audit_roundtrip() {
    // 这条用例的外部前提是显式配置的隔离测试库；没配置时跳过并打印原因，
    // 既不静默当成功，也不让工作区回归因为这个外部前提变红。
    let url = match std::env::var("FAULT_TEST_MARIADB_URL") {
        Ok(url) => url,
        Err(std::env::VarError::NotPresent) => {
            eprintln!(
                "跳过 mariadb 回归：未配置 FAULT_TEST_MARIADB_URL（必须指向隔离测试库 cepri_test）"
            );
            return;
        }
        Err(error) => panic!("FAULT_TEST_MARIADB_URL 读取失败：{error}"),
    };
    assert!(url.split('?').next().unwrap().ends_with("/cepri_test"));
    let store = Store::connect_mariadb(&url, true).await.unwrap();
    let username = format!("测试用户-{}", uuid::Uuid::new_v4());
    let password = uuid::Uuid::new_v4().to_string();
    // 测试库每轮独立清理，由调用方创建；这里使用唯一业务键，不清库。
    store
        .try_auto_create_default_admin(&password)
        .await
        .unwrap();
    store.reset_admin_password(&password).await.unwrap();
    assert!(store
        .authenticate("admin", "错误口令")
        .await
        .unwrap()
        .is_none());
    let principal = store
        .authenticate("admin", &password)
        .await
        .unwrap()
        .unwrap();
    let changed = uuid::Uuid::new_v4().to_string();
    store
        .change_password(principal.user_id.unwrap(), &password, &changed)
        .await
        .unwrap();
    assert!(store
        .authenticate("admin", &changed)
        .await
        .unwrap()
        .is_some());
    let key = uuid::Uuid::new_v4().to_string();
    store
        .upsert_generic("trunks", &key, &json!({"名称":"中文线路","长度":12.5}))
        .await
        .unwrap();
    let page = store.list_generic("trunks", 0, 100).await.unwrap();
    assert!(page.records.iter().any(|row| row["名称"] == "中文线路"));
    store
        .upsert_generic("trunks", &key, &json!({"名称":"中文线路","长度":25.0}))
        .await
        .unwrap();
    store
        .append_audit(
            &username,
            &username,
            "test.mariadb",
            "trunk",
            &key,
            "success",
            "隔离验证",
        )
        .await
        .unwrap();
    assert!(store
        .list_audit(100)
        .await
        .unwrap()
        .iter()
        .any(|row| row["subject"] == username));
    let job = store
        .create_job("test", &json!({"key":key}), Some(&key), None, "queued")
        .await
        .unwrap();
    assert_eq!(
        store.get_job(&job).await.unwrap().unwrap()["status"],
        "queued"
    );
    assert!(store.insert_alarm("MariaDB 隔离测试告警").await.unwrap() > 0);
    let record:domain::FaultRecord=serde_json::from_value(json!({"record_id":key,"occurred_at":"2026-10-18T00:00:00Z","line":"测试线路","line_id":null,
        "fault_type":"单相接地","distance_km":12.5,"distance_a_km":12.5,"distance_b_km":87.5,"confidence":null,
        "status":"pending","wave_file_ids":{},"review_note":"","review_revision":0})).unwrap();
    store.insert_fault(&record).await.unwrap();
    assert_eq!(
        store.get_fault(&key).await.unwrap().unwrap().distance_km,
        Some(12.5)
    );
    let wave:domain::WaveMetadata=serde_json::from_value(json!({"wave_id":key,"device_id":"测试设备","packet_type":1,"wave_kind":"traveling_wave",
        "profile":"test","encoding":"i32","channel_count":1,"sample_count":3,"sample_rate_hz":null,"sample_rate_source":"unknown",
        "ratio_u32":null,"gps_valid":false,"clock_text":null,"integrity":"complete","pack_status":null,"raw_digest":"test","received_at":"2026-10-18T00:00:00Z"})).unwrap();
    store
        .register_wave(&wave, &[-42, 0, 123], &key)
        .await
        .unwrap();
    assert_eq!(
        store.wave_samples(&key).await.unwrap().unwrap(),
        vec![-42, 0, 123]
    );
    assert!(store
        .get_wave(&key)
        .await
        .unwrap()
        .unwrap()
        .sample_rate_hz
        .is_none());
    let dir = tempfile::tempdir().unwrap();
    let preview = store.preview_migration("admin").await.unwrap();
    let (backup_id, _) = store.backup_to(&dir.path().join("backups")).await.unwrap();
    let job=store.execute_migration("admin",&json!({"preview_id":preview["preview_id"],"snapshot_token":preview["snapshot_token"],"backup_id":backup_id,"target":"migrated.sqlite"}),&key,dir.path()).await.unwrap();
    for _ in 0..200 {
        let state = store.get_job(&job).await.unwrap().unwrap();
        if state["status"] == "succeeded" {
            break;
        }
        assert_ne!(state["status"], "failed", "{state}");
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(
        store.get_job(&job).await.unwrap().unwrap()["status"],
        "succeeded"
    );
    let restored = Store::connect(&dir.path().join("migrated.sqlite"))
        .await
        .unwrap();
    assert_eq!(
        restored.wave_samples(&key).await.unwrap().unwrap(),
        vec![-42, 0, 123]
    );
}
