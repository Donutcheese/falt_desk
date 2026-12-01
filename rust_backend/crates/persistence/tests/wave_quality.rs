//! docx 段 45：波形预处理标记（`wave_quality`）的落库与读取。
//!
//! 标记与波形是 1:1：同一 `wave_id` 重放要覆盖上一条结论，旧数据没有标记时读取要如实返回
//! `None`（API 层据此回 404 `wave_quality_not_found`，不伪造「一切正常」）。

use domain::wave_quality::{assess, WaveQualityPolicy, VERDICT_OK, VERDICT_SUSPECT};
use persistence::Store;

async fn store() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("wave-quality.sqlite");
    let store = Store::connect(&path).await.unwrap();
    (dir, store)
}

fn policy() -> WaveQualityPolicy {
    WaveQualityPolicy::default()
}

#[tokio::test]
async fn marker_roundtrip_keeps_verdict_flags_and_policy() {
    let (_dir, store) = store().await;
    let report = assess(&[1, -2, 40_000, -40_000, 5, 6, 7, 8], &policy());
    assert_eq!(report.verdict, VERDICT_SUSPECT);
    store
        .upsert_wave_quality("W-1", &report, &policy())
        .await
        .unwrap();

    let row = store.wave_quality("W-1").await.unwrap().expect("标记应存在");
    assert_eq!(row["wave_id"], "W-1");
    assert_eq!(row["verdict"], VERDICT_SUSPECT);
    assert_eq!(row["checked"], 8);
    assert_eq!(row["clamped"], 2);
    assert_eq!(row["saturated"], 2);
    let flags = row["flags"].as_array().unwrap();
    assert!(flags.iter().any(|flag| flag == "extreme_clamped"));
    assert!(flags.iter().any(|flag| flag == "saturated_samples"));
    // 阈值随标记一起落库：三个月后回看也知道当时用的是哪套口径。
    assert_eq!(row["policy"]["full_scale"], policy().full_scale);
    assert_eq!(row["policy"]["min_samples"], policy().min_samples);
}

#[tokio::test]
async fn replaying_the_same_wave_overwrites_the_previous_marker() {
    let (_dir, store) = store().await;
    let dirty = assess(&[0, 0, 0, 0, 0, 0, 0, 0], &policy());
    assert_eq!(dirty.verdict, VERDICT_SUSPECT);
    store
        .upsert_wave_quality("W-1", &dirty, &policy())
        .await
        .unwrap();

    let clean = assess(&[10, -10, 12, -12, 14, -14, 16, -16], &policy());
    assert_eq!(clean.verdict, VERDICT_OK);
    store
        .upsert_wave_quality("W-1", &clean, &policy())
        .await
        .unwrap();

    let row = store.wave_quality("W-1").await.unwrap().unwrap();
    assert_eq!(row["verdict"], VERDICT_OK);
    assert_eq!(row["flags"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn missing_marker_is_reported_as_absence() {
    let (_dir, store) = store().await;
    assert!(store.wave_quality("W-none").await.unwrap().is_none());
}
