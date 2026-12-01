//! 单端测距执行体集成测试：真实 SQLite、真实入库、真实审计，且确认「不写故障记录」。

use std::path::Path;

use application::{run_single_end, SingleEndRequest};
use domain::WaveMetadata;
use persistence::Store;

const RATE_HZ: f64 = 1_000_000.0;
const SAMPLE_COUNT: usize = 4000;

async fn open_store(directory: &Path) -> Store {
    Store::connect(&directory.join("platform.sqlite"))
        .await
        .expect("建库失败")
}

fn wave_meta(wave_id: &str, clock_text: &str) -> WaveMetadata {
    WaveMetadata {
        wave_id: wave_id.into(),
        device_id: "dev-a".into(),
        packet_type: 1,
        wave_kind: "traveling_wave_current".into(),
        profile: "cepri".into(),
        encoding: "i16_be_single".into(),
        channel_count: 1,
        sample_count: SAMPLE_COUNT as u64,
        sample_rate_hz: Some(RATE_HZ),
        sample_rate_source: "frame".into(),
        ratio_u32: Some(1000),
        gps_valid: true,
        clock_text: Some(clock_text.into()),
        integrity: "complete".into(),
        pack_status: None,
        raw_digest: format!("digest-{wave_id}"),
        received_at: "2026-10-19T11:00:01.200+00:00".into(),
    }
}

fn two_heads() -> Vec<i32> {
    let mut samples = vec![0i32; SAMPLE_COUNT];
    samples[100] = 12_000;
    samples[1_100] = 4_000;
    samples
}

fn one_head() -> Vec<i32> {
    let mut samples = vec![0i32; SAMPLE_COUNT];
    samples[100] = 12_000;
    samples
}

fn request(wave: &str) -> SingleEndRequest {
    SingleEndRequest {
        line_id: "line-1".into(),
        line_name: Some("固原—银川 220kV".into()),
        line_length_km: 100.0,
        wave_speed_km_per_ms: 0.3,
        wave: wave.into(),
        fault_type: Some("单相接地".into()),
        occurred_at: None,
        requested_by: "admin".into(),
        second_head_ratio: None,
        min_separation_ms: None,
    }
}

#[tokio::test]
async fn single_end_keeps_two_candidates_and_writes_no_fault() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(dir.path()).await;
    store
        .register_wave(
            &wave_meta("wave-s", "2026-10-19T11:00:00.900"),
            &two_heads(),
            "idem-s",
        )
        .await
        .unwrap();

    let outcome = run_single_end(&store, request("wave-s")).await.unwrap();
    assert_eq!(outcome.status, "succeeded");
    assert_eq!(outcome.candidates.len(), 2);
    // 两个波头相隔 1000 个样点 = 1 ms → 0.3 km/ms × 1 ms / 2 = 0.15 km。
    let direct = &outcome.candidates[0];
    assert_eq!(direct.model, "direct_fault_reflection");
    assert!((direct.distance_from_a_km - 0.15).abs() < 1e-9);
    assert!((direct.distance_from_b_km - 99.85).abs() < 1e-9);
    let remote = &outcome.candidates[1];
    assert_eq!(remote.model, "remote_end_reflection");
    assert!((remote.distance_from_a_km - 99.85).abs() < 1e-9);

    // 证据要能复核：两个波头索引与 Δ 到达时间。
    assert_eq!(outcome.evidence["first_head"]["index"], 100);
    assert_eq!(outcome.evidence["second_head"]["index"], 1_100);
    assert!((outcome.evidence["delta_ms"].as_f64().unwrap() - 1.0).abs() < 1e-6);
    assert_eq!(outcome.evidence["detector"], "teager_energy_first_local_max_above_ratio");

    // 单端天然二义：只留任务与审计，不写故障记录。
    assert_eq!(store.count_faults().await.unwrap(), 0);
    let job_id = outcome.job_id.clone();
    assert!(!job_id.is_empty());
}

#[tokio::test]
async fn missing_second_head_marks_job_failed_without_fault() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(dir.path()).await;
    store
        .register_wave(&wave_meta("wave-one", "2026-10-19T11:00:00.900"), &one_head(), "idem-one")
        .await
        .unwrap();

    let outcome = run_single_end(&store, request("wave-one")).await.unwrap();
    assert_eq!(outcome.status, "failed");
    assert!(outcome.candidates.is_empty());
    assert!(outcome.reason.as_deref().unwrap_or("").contains("第二个到达波头"));
    assert_eq!(store.count_faults().await.unwrap(), 0);
}

#[tokio::test]
async fn rejects_bad_parameters_and_missing_wave() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(dir.path()).await;
    store
        .register_wave(&wave_meta("wave-p", "2026-10-19T11:00:00.900"), &two_heads(), "idem-p")
        .await
        .unwrap();

    let mut zero_length = request("wave-p");
    zero_length.line_length_km = 0.0;
    let outcome = run_single_end(&store, zero_length).await.unwrap();
    assert_eq!(outcome.status, "failed");
    assert_eq!(outcome.reason.as_deref(), Some("线路长度无效"));

    let mut fast = request("wave-p");
    fast.wave_speed_km_per_ms = 300.0; // 超过光速上限 299.792458
    let outcome = run_single_end(&store, fast).await.unwrap();
    assert_eq!(outcome.status, "failed");
    assert_eq!(outcome.reason.as_deref(), Some("波速无效"));

    let outcome = run_single_end(&store, request("wave-missing")).await.unwrap();
    assert_eq!(outcome.status, "failed");
    assert!(outcome.reason.as_deref().unwrap_or("").contains("波形不存在"));

    // 三次失败都应留下 failed 任务，且没有故障记录。
    assert_eq!(store.count_faults().await.unwrap(), 0);
}
