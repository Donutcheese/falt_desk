//! WAL 下的备份必须能独立打开，不能依赖尚未复制的 `-wal`。

use domain::FaultRecord;
use persistence::{sha256_hex, Store};
use serde_json::json;

fn fault(record_id: &str) -> FaultRecord {
    FaultRecord {
        record_id: record_id.into(),
        occurred_at: "2026-10-04T00:00:00Z".into(),
        line: "固原-银川".into(),
        line_id: Some("L1".into()),
        fault_type: "单相接地".into(),
        distance_km: Some(12.5),
        distance_a_km: Some(12.5),
        distance_b_km: Some(87.5),
        confidence: None,
        status: "pending".into(),
        wave_file_ids: json!({}),
        review_note: "".into(),
        review_revision: 0,
    }
}

#[tokio::test]
async fn backup_snapshot_keeps_rows_committed_only_in_wal() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("live.sqlite");
    let backup_dir = dir.path().join("backups");
    let store = Store::connect(&db_path).await.unwrap();
    store.insert_fault(&fault("F-WAL")).await.unwrap();

    let (id, digest) = store.backup_to(&backup_dir).await.unwrap();
    let backup_path = backup_dir.join(format!("{id}.sqlite"));
    let wal_sidecar = std::path::PathBuf::from(format!("{}-wal", backup_path.display()));
    assert!(
        !wal_sidecar.exists(),
        "一致快照不应依赖 WAL 侧车才能读出已提交数据"
    );
    let bytes = std::fs::read(&backup_path).unwrap();
    assert_eq!(sha256_hex(&bytes), digest);

    // 源库保持打开，避免进程退出时的 checkpoint 掩盖“主文件里还没有这行”的问题。
    let restored = Store::connect(&backup_path).await.unwrap();
    let page = restored
        .list_faults(None, None, None, None, None, None, 0, 10)
        .await
        .unwrap();
    assert_eq!(page.total, 1);
    assert_eq!(page.records[0].record_id, "F-WAL");
    assert_eq!(page.records[0].distance_a_km, Some(12.5));
    drop(restored);
    drop(store);
}
