//! `/api/v2/diagnosis/jobs` 契约回归：执行体接线、失败留痕、鉴权与权限。
//!
//! 断言口径：参数/数据问题返回 202 + status=failed（任务与审计留痕），只有数据库故障才是 4xx/5xx。

use api::{platform_log::PlatformLogWriter, router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use persistence::Store;
use serde_json::{json, Value};
use tower::ServiceExt;

const RATE_HZ: f64 = 1_000_000.0;
const SAMPLE_COUNT: usize = 1000;

async fn app_with_token() -> (axum::Router, Store, String) {
    let dir = tempfile::tempdir().unwrap();
    let path = {
        let keep = dir.into_path();
        keep.join("diagnosis.sqlite")
    };
    let store = Store::connect(&path).await.unwrap();
    let password = uuid::Uuid::new_v4().to_string();
    store.bootstrap_admin("admin", &password).await.unwrap();
    let principal = store.authenticate("admin", &password).await.unwrap().unwrap();
    let state = AppState::from_env(store.clone(), &path, PlatformLogWriter::open(&path).unwrap());
    let token = state.sessions.issue_session(principal).unwrap();
    (router(state), store, token)
}

fn wave_meta(wave_id: &str, device_id: &str, clock_text: &str) -> domain::WaveMetadata {
    domain::WaveMetadata {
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
        gps_valid: true,
        clock_text: Some(clock_text.into()),
        integrity: "complete".into(),
        pack_status: None,
        raw_digest: format!("digest-{wave_id}"),
        received_at: "2026-10-19T11:00:02.000+00:00".into(),
    }
}

fn pulse(index: usize) -> Vec<i32> {
    let mut samples = vec![0i32; SAMPLE_COUNT];
    samples[index] = 12_000;
    samples
}

/// 单端用的双波头：首波头 10、第二个到达波 600（相隔 590 个样点 = 0.59 ms）。
///
/// 默认最小间隔是 0.5 ms（500 个样点），第二个波头必须晚于它，否则会被当成同一波头的振铃。
fn two_heads() -> Vec<i32> {
    let mut samples = vec![0i32; SAMPLE_COUNT];
    samples[10] = 12_000;
    samples[600] = 5_000;
    samples
}

async fn seed_waves(store: &Store) {
    store
        .register_wave(
            &wave_meta("wave-a", "dev-a", "2026-10-19T11:00:01.000"),
            &pulse(10),
            "idem-a",
        )
        .await
        .unwrap();
    store
        .register_wave(
            &wave_meta("wave-b", "dev-b", "2026-10-19T11:00:00.800"),
            &pulse(10),
            "idem-b",
        )
        .await
        .unwrap();
    store
        .register_wave(
            &wave_meta("wave-s", "dev-a", "2026-10-19T11:00:03.000"),
            &two_heads(),
            "idem-s",
        )
        .await
        .unwrap();
}

fn body() -> Value {
    json!({
        "line_id": "line-1",
        "line_name": "固原—银川 220kV",
        "line_length_km": 100.0,
        "wave_speed_km_per_ms": 0.3,
        "endpoint_a_wave": "wave-a",
        "endpoint_b_wave": "wave-b",
        "fault_type": "单相接地"
    })
}

async fn post_json(app: axum::Router, path: &str, token: Option<&str>, payload: Value) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method("POST")
        .uri(path)
        .header("content-type", "application/json");
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let response = app
        .oneshot(builder.body(Body::from(payload.to_string())).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

async fn get_json(app: axum::Router, path: &str, token: &str) -> (StatusCode, Value) {
    let response = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(path)
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

#[tokio::test]
async fn diagnosis_job_returns_location_result_and_ledger() {
    let (app, store, token) = app_with_token().await;
    seed_waves(&store).await;

    let (status, body) = post_json(app.clone(), "/api/v2/diagnosis/jobs", Some(&token), body()).await;
    assert_eq!(status, StatusCode::ACCEPTED, "body={body}");
    assert_eq!(body["status"], "succeeded");
    assert_eq!(body["distance_from_a_km"], 20.0);
    assert_eq!(body["distance_from_b_km"], 80.0);
    assert_eq!(body["confidence"], 0.95);
    assert!(body["record_id"].as_str().is_some());
    let job_id = body["job_id"].as_str().expect("job_id");

    // 任务可回读，且结果含计算证据。
    let (job_status, job) = get_json(app.clone(), &format!("/api/v2/jobs/{job_id}"), &token).await;
    assert_eq!(job_status, StatusCode::OK);
    assert_eq!(job["kind"], "location");
    assert_eq!(job["status"], "succeeded");
    assert_eq!(job["result"]["endpoint_a"]["wave_id"], "wave-a");
    assert_eq!(job["result"]["endpoint_b"]["device_id"], "dev-b");

    // 故障记录进入待复核队列。
    let (fault_status, fault) = get_json(
        app,
        &format!("/api/v2/faults/{}", body["record_id"].as_str().unwrap()),
        &token,
    )
    .await;
    assert_eq!(fault_status, StatusCode::OK);
    assert_eq!(fault["record"]["status"], "pending");
    assert_eq!(fault["record"]["line_id"], "line-1");
    assert_eq!(fault["record"]["distance_a_km"], 20.0);
}

#[tokio::test]
async fn diagnosis_job_reports_failures_as_accepted_jobs() {
    let (app, store, token) = app_with_token().await;
    seed_waves(&store).await;

    let mut missing = body();
    missing["endpoint_b_wave"] = json!("wave-missing");
    let (status, payload) = post_json(app.clone(), "/api/v2/diagnosis/jobs", Some(&token), missing).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(payload["status"], "failed");
    assert!(payload["reason"].as_str().unwrap().contains("不存在"));
    assert!(payload["record_id"].is_null());
    let (_, job) = get_json(
        app.clone(),
        &format!("/api/v2/jobs/{}", payload["job_id"].as_str().unwrap()),
        &token,
    )
    .await;
    assert_eq!(job["status"], "failed");

    let mut zero_length = body();
    zero_length["line_length_km"] = json!(0.0);
    let (status, payload) = post_json(app, "/api/v2/diagnosis/jobs", Some(&token), zero_length).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(payload["status"], "failed");
    assert!(payload["reason"].as_str().unwrap().contains("线路长度无效"));
}

#[tokio::test]
async fn single_mode_returns_two_candidates_without_fault_record() {
    let (app, store, token) = app_with_token().await;
    seed_waves(&store).await;

    let payload = json!({
        "mode": "single",
        "line_id": "line-1",
        "line_length_km": 100.0,
        "wave_speed_km_per_ms": 0.3,
        "endpoint_a_wave": "wave-s",
        "fault_type": "单相接地"
    });
    let (status, body) = post_json(app.clone(), "/api/v2/diagnosis/jobs", Some(&token), payload).await;
    assert_eq!(status, StatusCode::ACCEPTED, "body={body}");
    assert_eq!(body["mode"], "single");
    assert_eq!(body["status"], "succeeded");
    assert_eq!(body["ambiguous"], true);
    assert_eq!(body["review_required"], true);
    let candidates = body["candidates"].as_array().expect("candidates");
    assert_eq!(candidates.len(), 2);
    assert_eq!(candidates[0]["model"], "direct_fault_reflection");
    // 0.3 km/ms × 0.59 ms / 2 = 0.0885 km
    let direct = candidates[0]["distance_from_a_km"].as_f64().unwrap();
    assert!((direct - 0.0885).abs() < 1e-9, "direct={direct}");
    assert_eq!(body["evidence"]["first_head"]["index"], 10);
    assert_eq!(body["evidence"]["second_head"]["index"], 600);

    // 单端二义：不写故障记录。
    assert_eq!(store.count_faults().await.unwrap(), 0);

    // 单端给了两份波形 → 422。
    let with_b = json!({
        "mode": "single",
        "line_id": "line-1",
        "line_length_km": 100.0,
        "wave_speed_km_per_ms": 0.3,
        "endpoint_a_wave": "wave-s",
        "endpoint_b_wave": "wave-a"
    });
    let (status, payload) = post_json(app.clone(), "/api/v2/diagnosis/jobs", Some(&token), with_b).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(payload["code"], "invalid_request");

    // 未知模式 → 422。
    let mut bad_mode = json!({
        "line_id": "line-1",
        "line_length_km": 100.0,
        "wave_speed_km_per_ms": 0.3,
        "endpoint_a_wave": "wave-s"
    });
    bad_mode["mode"] = json!("triple");
    let (status, payload) = post_json(app, "/api/v2/diagnosis/jobs", Some(&token), bad_mode).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(payload["code"], "invalid_request");
}


#[tokio::test]
async fn confirming_single_candidate_writes_confirmed_fault() {
    let (app, store, token) = app_with_token().await;
    seed_waves(&store).await;

    let payload = json!({
        "mode": "single",
        "line_id": "line-1",
        "line_name": "固原—银川 220kV",
        "line_length_km": 100.0,
        "wave_speed_km_per_ms": 0.3,
        "endpoint_a_wave": "wave-s",
        "fault_type": "单相接地"
    });
    let (status, body) = post_json(app.clone(), "/api/v2/diagnosis/jobs", Some(&token), payload).await;
    assert_eq!(status, StatusCode::ACCEPTED, "body={body}");
    let job_id = body["job_id"].as_str().unwrap().to_string();
    assert_eq!(store.count_faults().await.unwrap(), 0);

    // 确认「故障点反射」候选 → 201 且写入 confirmed 故障记录。
    let confirm = json!({
        "candidate": "direct_fault_reflection",
        "note": "现场确认首波头后 0.59 ms 有明确反射"
    });
    let (status, created) = post_json(
        app.clone(),
        &format!("/api/v2/diagnosis/jobs/{job_id}/confirm"),
        Some(&token),
        confirm,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "body={created}");
    assert_eq!(created["candidate"], "direct_fault_reflection");
    assert_eq!(created["status"], "confirmed");
    assert_eq!(store.count_faults().await.unwrap(), 1);

    let record_id = created["record_id"].as_str().unwrap();
    let (fault_status, fault) = get_json(app.clone(), &format!("/api/v2/faults/{record_id}"), &token).await;
    assert_eq!(fault_status, StatusCode::OK);
    assert_eq!(fault["record"]["status"], "confirmed");
    assert_eq!(fault["record"]["review_revision"], 1);
    assert!(fault["record"]["review_note"].as_str().unwrap().contains("direct_fault_reflection"));

    // 同一任务不能重复确认。
    let again = json!({"candidate": "remote_end_reflection"});
    let (status, payload) = post_json(
        app.clone(),
        &format!("/api/v2/diagnosis/jobs/{job_id}/confirm"),
        Some(&token),
        again,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(payload["code"], "invalid_request");

    // 未知任务 → 404；未知候选模型 → 422；未登录 → 401。
    let (status, payload) = post_json(
        app.clone(),
        "/api/v2/diagnosis/jobs/job-missing/confirm",
        Some(&token),
        json!({"candidate": "direct_fault_reflection"}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(payload["code"], "not_found");

    let (status, payload) = post_json(
        app.clone(),
        "/api/v2/diagnosis/jobs/job-missing/confirm",
        None,
        json!({"candidate": "direct_fault_reflection"}),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // 未确认的候选模型。
    let payload = json!({
        "mode": "single",
        "line_id": "line-1",
        "line_length_km": 100.0,
        "wave_speed_km_per_ms": 0.3,
        "endpoint_a_wave": "wave-s",
    });
    let (_, body) = post_json(app.clone(), "/api/v2/diagnosis/jobs", Some(&token), payload).await;
    let job_id = body["job_id"].as_str().unwrap();
    let (status, payload) = post_json(
        app,
        &format!("/api/v2/diagnosis/jobs/{job_id}/confirm"),
        Some(&token),
        json!({"candidate": "midpoint_guess"}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(payload["code"], "invalid_request");
}

#[tokio::test]
async fn diagnosis_job_requires_session() {
    let (app, _store, _token) = app_with_token().await;
    let (status, payload) = post_json(app.clone(), "/api/v2/diagnosis/jobs", None, body()).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(payload["code"], "unauthorized");
}
