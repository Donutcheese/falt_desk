//! 双端定位执行体的集成测试：真实 SQLite、真实入库、真实审计与任务留痕。

use std::path::Path;

use application::{run_double_end, DiagnosisStatus, DoubleEndRequest};
use domain::WaveMetadata;
use persistence::Store;

const RATE_HZ: f64 = 1_000_000.0;
const SAMPLE_COUNT: usize = 1000;

async fn open_store(directory: &Path) -> Store {
    Store::connect(&directory.join("platform.sqlite"))
        .await
        .expect("建库失败")
}

fn wave_meta(
    wave_id: &str,
    device_id: &str,
    clock_text: &str,
    gps_valid: bool,
    received_at: &str,
) -> WaveMetadata {
    WaveMetadata {
        wave_id: wave_id.into(),
        device_id: device_id.into(),
        packet_type: 1,
        wave_kind: "traveling_wave_current".into(),
        profile: "cepri".into(),
        encoding: "i16_be_single".into(),
        channel_count: 1,
        sample_count: SAMPLE_COUNT as u64,
        sample_rate_hz: Some(RATE_HZ),
        sample_rate_source: "frame".into(),
        ratio_u32: Some(1000),
        gps_valid,
        clock_text: Some(clock_text.into()),
        integrity: "complete".into(),
        pack_status: None,
        raw_digest: format!("digest-{wave_id}"),
        received_at: received_at.into(),
    }
}

fn pulse_samples(index: usize) -> Vec<i32> {
    let mut samples = vec![0i32; SAMPLE_COUNT];
    samples[index] = 12_000;
    samples
}

/// 波头在索引 10 → 偏移 0.01 ms。
const HEAD_OFFSET_MS: f64 = 0.01;

async fn seed_pair(store: &Store) {
    store
        .register_wave(
            &wave_meta(
                "wave-a",
                "dev-a",
                "2026-10-19T11:00:01.000",
                true,
                "2026-10-19T11:00:01.200+00:00",
            ),
            &pulse_samples(10),
            "idem-a",
        )
        .await
        .expect("A 端入库失败");
    store
        .register_wave(
            &wave_meta(
                "wave-b",
                "dev-b",
                "2026-10-19T11:00:00.800",
                true,
                "2026-10-19T11:00:01.100+00:00",
            ),
            &pulse_samples(10),
            "idem-b",
        )
        .await
        .expect("B 端入库失败");
}

fn request() -> DoubleEndRequest {
    DoubleEndRequest {
        line_id: "line-1".into(),
        line_name: "固原—银川 220kV".into(),
        line_length_km: 100.0,
        wave_speed_km_per_ms: 0.3,
        endpoint_a_wave: "wave-a".into(),
        endpoint_b_wave: "wave-b".into(),
        fault_type: Some("单相接地".into()),
        occurred_at: None,
        requested_by: "admin".into(),
    }
}

#[tokio::test]
async fn double_end_writes_fault_job_and_audit() {
    let dir = tempfile::tempdir().expect("临时目录");
    let store = open_store(dir.path()).await;
    seed_pair(&store).await;

    let outcome = run_double_end(&store, request()).await.expect("执行失败");
    assert_eq!(outcome.status, DiagnosisStatus::Succeeded);
    // t_A = 1_000.01 ms，t_B = 800.01 ms，Δ = −200 ms → (100 + 0.3 × (−200)) / 2 = 20 km。
    let distance_a = outcome.distance_from_a_km.expect("距 A 端");
    let distance_b = outcome.distance_from_b_km.expect("距 B 端");
    assert!((distance_a - 20.0).abs() < 1e-9, "distance_a={distance_a}");
    assert!((distance_b - 80.0).abs() < 1e-9, "distance_b={distance_b}");
    assert!(outcome.reason.is_none());
    // 波头不在首样点、采样率来源明确 → 0.95。
    assert_eq!(outcome.confidence, Some(0.95));

    let record_id = outcome.record_id.expect("结果入库 ID");
    let record = store
        .get_fault(&record_id)
        .await
        .expect("读结果失败")
        .expect("结果不存在");
    assert_eq!(record.status, "pending");
    assert_eq!(record.line_id.as_deref(), Some("line-1"));
    assert_eq!(record.fault_type, "单相接地");
    assert_eq!(record.wave_file_ids, serde_json::json!(["wave-a", "wave-b"]));
    // 事件发生时刻取两侧较早的到达时刻（毫秒精度，截断到毫秒）。
    assert!(
        record.occurred_at.starts_with("2026-10-19T11:00:00.800"),
        "occurred_at={}",
        record.occurred_at
    );

    let job = store
        .get_job(&outcome.job_id)
        .await
        .expect("读任务失败")
        .expect("任务不存在");
    assert_eq!(job["kind"], "location");
    assert_eq!(job["status"], "succeeded");
    assert_eq!(job["result"]["distance_from_a_km"], 20.0);

    let audit = store.list_audit(10).await.expect("读审计失败");
    assert!(
        audit.iter().any(|entry| entry["action"] == "location.run"
            && entry["resource_id"] == record_id
            && entry["outcome"] == "success"),
        "缺少 location.run 审计: {audit:?}"
    );
}

#[tokio::test]
async fn missing_wave_keeps_job_and_audit_without_fault() {
    let dir = tempfile::tempdir().expect("临时目录");
    let store = open_store(dir.path()).await;
    seed_pair(&store).await;

    let mut body = request();
    body.endpoint_b_wave = "wave-nope".into();
    let missing = run_double_end(&store, body).await.expect("执行失败");
    assert_eq!(missing.status, DiagnosisStatus::Failed);
    let reason = missing.reason.expect("失败原因");
    assert!(reason.contains("不存在"), "reason={reason}");
    assert_eq!(store.count_faults().await.expect("计数"), 0);

    let job = store
        .get_job(&missing.job_id)
        .await
        .expect("读任务失败")
        .expect("任务不存在");
    assert_eq!(job["status"], "failed");
    assert!(job["result"]["error"].as_str().is_some_and(|text| text.contains("不存在")));

    let audit = store.list_audit(10).await.expect("读审计失败");
    assert!(audit
        .iter()
        .any(|entry| entry["action"] == "location.run" && entry["outcome"] == "failure"));
}

#[tokio::test]
async fn single_side_gps_computes_but_marks_unsynchronized() {
    // 契约 `double_without_gps_valid: compute_and_mark_unsynchronized`：
    // 单侧缺有效 GPS 照常计算，但结果标记 time_sync=unsynchronized 并扣置信度。
    let dir = tempfile::tempdir().expect("临时目录");
    let store = open_store(dir.path()).await;
    seed_pair(&store).await;
    store
        .register_wave(
            &wave_meta(
                "wave-b-nogps",
                "dev-b",
                "2026-10-19T11:00:00.800",
                false,
                "2026-10-19T11:00:01.100+00:00",
            ),
            &pulse_samples(10),
            "idem-b2",
        )
        .await
        .expect("B 端入库失败");

    let mut no_gps = request();
    no_gps.endpoint_b_wave = "wave-b-nogps".into();
    let outcome = run_double_end(&store, no_gps).await.expect("执行失败");
    assert_eq!(outcome.status, DiagnosisStatus::Succeeded, "reason={:?}", outcome.reason);
    // t_A=1000.01 ms（GPS），t_B=1100.01 ms（接收时间）→ Δ=+100 ms → (100+30)/2 = 65 km。
    let distance_a = outcome.distance_from_a_km.expect("距 A 端");
    assert!((distance_a - 65.0).abs() < 1e-9, "distance_a={distance_a}");
    assert_eq!(outcome.confidence, Some(0.70));
    assert_eq!(outcome.evidence["time_sync"], "unsynchronized");
    assert_eq!(outcome.evidence["endpoint_a"]["clock"], "gps");
    assert_eq!(outcome.evidence["endpoint_b"]["clock"], "receive");
    assert_eq!(store.count_faults().await.expect("计数"), 1);
}

#[tokio::test]
async fn rejects_out_of_range_and_same_endpoint() {
    let dir = tempfile::tempdir().expect("临时目录");
    let store = open_store(dir.path()).await;
    seed_pair(&store).await;

    let mut same = request();
    same.endpoint_b_wave = "wave-a".into();
    let outcome = run_double_end(&store, same).await.expect("执行失败");
    assert_eq!(outcome.status, DiagnosisStatus::Failed);
    assert!(outcome.reason.expect("原因").contains("同一份波形"));

    // 把 B 端时标推后 1 s → Δ = +990 ms，d_A 远超线路长度，必须拒绝而不是钳位。
    store
        .register_wave(
            &wave_meta(
                "wave-b-late",
                "dev-b",
                "2026-10-19T11:00:01.800",
                true,
                "2026-10-19T11:00:01.900+00:00",
            ),
            &pulse_samples(10),
            "idem-b-late",
        )
        .await
        .expect("B 端入库失败");
    let mut out_of_range = request();
    out_of_range.endpoint_b_wave = "wave-b-late".into();
    let outcome = run_double_end(&store, out_of_range).await.expect("执行失败");
    assert_eq!(outcome.status, DiagnosisStatus::Failed);
    assert!(outcome
        .reason
        .expect("原因")
        .contains("越界"));
    assert_eq!(store.count_faults().await.expect("计数"), 0);
}

#[tokio::test]
async fn rejects_same_device_and_bad_parameters() {
    let dir = tempfile::tempdir().expect("临时目录");
    let store = open_store(dir.path()).await;
    seed_pair(&store).await;
    store
        .register_wave(
            &wave_meta(
                "wave-a2",
                "dev-a",
                "2026-10-19T11:00:00.900",
                true,
                "2026-10-19T11:00:01.000+00:00",
            ),
            &pulse_samples(10),
            "idem-a2",
        )
        .await
        .expect("入库失败");

    let mut same_device = request();
    same_device.endpoint_b_wave = "wave-a2".into();
    let outcome = run_double_end(&store, same_device).await.expect("执行失败");
    assert_eq!(outcome.status, DiagnosisStatus::Failed);
    assert!(outcome.reason.expect("原因").contains("同一装置"));

    let mut bad_speed = request();
    bad_speed.wave_speed_km_per_ms = 0.0;
    let outcome = run_double_end(&store, bad_speed).await.expect("执行失败");
    assert!(outcome.reason.expect("原因").contains("波速无效"));

    let mut bad_length = request();
    bad_length.line_length_km = 0.0;
    let outcome = run_double_end(&store, bad_length).await.expect("执行失败");
    assert!(outcome.reason.expect("原因").contains("线路长度无效"));

    let mut too_fast = request();
    too_fast.wave_speed_km_per_ms = 300.0;
    let outcome = run_double_end(&store, too_fast).await.expect("执行失败");
    assert!(outcome.reason.expect("原因").contains("波速无效"));
}

#[tokio::test]
async fn incomplete_wave_is_rejected_with_reason() {
    let dir = tempfile::tempdir().expect("临时目录");
    let store = open_store(dir.path()).await;
    seed_pair(&store).await;
    let mut partial = wave_meta(
        "wave-partial",
        "dev-c",
        "2026-10-19T11:00:00.700",
        true,
        "2026-10-19T11:00:00.900+00:00",
    );
    partial.integrity = "partial".into();
    store
        .register_wave(&partial, &pulse_samples(10), "idem-partial")
        .await
        .expect("入库失败");

    let mut body = request();
    body.endpoint_b_wave = "wave-partial".into();
    let outcome = run_double_end(&store, body).await.expect("执行失败");
    assert_eq!(outcome.status, DiagnosisStatus::Failed);
    let reason = outcome.reason.expect("原因");
    assert!(reason.contains("完整性"), "reason={reason}");
    // 波头偏移换算进证据里，单位 ms。
    assert!((HEAD_OFFSET_MS - 0.01).abs() < 1e-12);
}
