//! 单端候选复核「转正」的集成测试：真实 SQLite、真实任务、真实审计。

use std::path::Path;

use application::{
    confirm_single_end, run_single_end, ConfirmError, ConfirmSingleEndRequest, SingleEndRequest,
};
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

async fn seed(store: &Store, wave_id: &str, samples: &[i32]) {
    store
        .register_wave(
            &wave_meta(wave_id, "2026-10-19T11:00:00.900"),
            samples,
            &format!("idem-{wave_id}"),
        )
        .await
        .unwrap();
}

fn single_request(wave: &str) -> SingleEndRequest {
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

fn confirm_request(job_id: &str, candidate: &str) -> ConfirmSingleEndRequest {
    ConfirmSingleEndRequest {
        job_id: job_id.into(),
        candidate: candidate.into(),
        fault_type: None,
        occurred_at: None,
        note: Some("现场复核：首波头后 1 ms 处有明确反射".into()),
        requested_by: "reviewer".into(),
    }
}

async fn audit_actions(store: &Store) -> Vec<String> {
    let rows = store.list_audit(50).await.unwrap();
    rows.iter()
        .filter_map(|row| row["action"].as_str().map(str::to_string))
        .collect()
}

#[tokio::test]
async fn confirming_candidate_writes_confirmed_fault_and_updates_job() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(dir.path()).await;
    seed(&store, "wave-s", &two_heads()).await;

    let outcome = run_single_end(&store, single_request("wave-s")).await.unwrap();
    assert_eq!(outcome.status, "succeeded");
    assert_eq!(store.count_faults().await.unwrap(), 0, "单端执行体不应写故障记录");

    let confirmation = confirm_single_end(
        &store,
        confirm_request(&outcome.job_id, "direct_fault_reflection"),
    )
    .await
    .unwrap();
    assert!((confirmation.distance_from_a_km - 0.15).abs() < 1e-9);
    assert!((confirmation.distance_from_b_km - 99.85).abs() < 1e-9);

    // 故障记录已落库且状态为 confirmed，距离取所选候选。
    assert_eq!(store.count_faults().await.unwrap(), 1);
    let fault = store.get_fault(&confirmation.record_id).await.unwrap().unwrap();
    assert_eq!(fault.status, "confirmed");
    assert_eq!(fault.line_id.as_deref(), Some("line-1"));
    assert_eq!(fault.line, "固原—银川 220kV");
    assert!((fault.distance_a_km.unwrap() - 0.15).abs() < 1e-9);
    assert!((fault.distance_b_km.unwrap() - 99.85).abs() < 1e-9);
    assert_eq!(fault.review_revision, 1);
    assert!(fault.review_note.contains("direct_fault_reflection"));

    // 任务结果回填 confirmed_record_id，事件与审计留痕。
    let job = store.get_job(&outcome.job_id).await.unwrap().unwrap();
    assert_eq!(job["result"]["confirmed_record_id"], confirmation.record_id.as_str());
    let actions = audit_actions(&store).await;
    assert!(actions.iter().any(|action| action == "location.run.single"));
    assert!(actions.iter().any(|action| action == "diagnosis.confirm.single"));

    // 同一任务不能二次确认。
    let again = confirm_single_end(
        &store,
        confirm_request(&outcome.job_id, "remote_end_reflection"),
    )
    .await;
    assert!(matches!(again, Err(ConfirmError::Invalid(_))));
    assert_eq!(store.count_faults().await.unwrap(), 1);
}

#[tokio::test]
async fn confirming_remote_candidate_uses_complementary_distance() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(dir.path()).await;
    seed(&store, "wave-r", &two_heads()).await;
    let outcome = run_single_end(&store, single_request("wave-r")).await.unwrap();

    let confirmation = confirm_single_end(
        &store,
        confirm_request(&outcome.job_id, "remote_end_reflection"),
    )
    .await
    .unwrap();
    assert!((confirmation.distance_from_a_km - 99.85).abs() < 1e-9);
    let fault = store.get_fault(&confirmation.record_id).await.unwrap().unwrap();
    assert!((fault.distance_a_km.unwrap() - 99.85).abs() < 1e-9);
}

#[tokio::test]
async fn rejects_unknown_job_unknown_candidate_and_failed_job() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(dir.path()).await;
    seed(&store, "wave-s", &two_heads()).await;
    seed(&store, "wave-one", &one_head()).await;

    let outcome = run_single_end(&store, single_request("wave-s")).await.unwrap();
    let missing = confirm_single_end(&store, confirm_request("job-does-not-exist", "direct_fault_reflection")).await;
    assert!(matches!(missing, Err(ConfirmError::NotFound(_))));

    let bad_candidate = confirm_single_end(&store, confirm_request(&outcome.job_id, "midpoint_guess")).await;
    assert!(matches!(bad_candidate, Err(ConfirmError::Invalid(_))));

    let failed = run_single_end(&store, single_request("wave-one")).await.unwrap();
    assert_eq!(failed.status, "failed");
    let from_failed = confirm_single_end(
        &store,
        confirm_request(&failed.job_id, "direct_fault_reflection"),
    )
    .await;
    assert!(matches!(from_failed, Err(ConfirmError::Invalid(_))));

    // 以上都没有写出故障记录。
    assert_eq!(store.count_faults().await.unwrap(), 0);
}
