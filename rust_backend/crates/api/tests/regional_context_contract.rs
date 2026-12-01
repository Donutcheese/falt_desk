//! RDB-02：同一 admin 会话访问两个地区，管理身份不跟随，冲突和不可用地区不回落。

use std::path::PathBuf;

use api::platform_log::PlatformLogWriter;
use api::{router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use domain::WaveMetadata;
use http_body_util::BodyExt;
use persistence::{ProvisionConfig, RegionalDatabaseService, Store};
use serde_json::Value;
use tower::ServiceExt;

struct Harness {
    app: axum::Router,
    token: String,
    region_a: String,
    region_b: String,
    disabled: String,
    path_a: PathBuf,
    path_b: PathBuf,
    state: api::AppState,
}

async fn harness() -> Harness {
    let dir = tempfile::tempdir().unwrap().into_path();
    let path = dir.join("management.sqlite");
    let store = Store::connect(&path).await.unwrap();
    store.bootstrap_admin("admin", "nari-pass").await.unwrap();
    let principal = store.authenticate("admin", "nari-pass").await.unwrap().unwrap();
    std::fs::write(api::gateway_token_path(&path), "gateway-token").unwrap();
    RegionalDatabaseService::new(store.clone(), ProvisionConfig::unavailable())
        .ensure_compat_default()
        .await
        .unwrap();
    let region_a = insert_region(&store, &dir, "region-a", "ready").await;
    let region_b = insert_region(&store, &dir, "region-b", "ready").await;
    let disabled = insert_region(&store, &dir, "region-off", "disabled").await;
    let path_a = dir.join("region-a.sqlite");
    let path_b = dir.join("region-b.sqlite");
    write_wave(&path_a, "wave-a", "device-a").await;
    write_wave(&path_b, "wave-b", "device-b").await;
    let state = AppState::from_env(store, &path, PlatformLogWriter::open(&path).unwrap());
    let token = state.sessions.issue_session(principal).unwrap();
    Harness {
        app: router(state.clone()),
        token,
        region_a,
        region_b,
        disabled,
        path_a,
        path_b,
        state,
    }
}

async fn insert_region(store: &Store, dir: &std::path::Path, name: &str, state: &str) -> String {
    let database_id = uuid::Uuid::new_v4().to_string();
    let file = dir.join(format!("{name}.sqlite"));
    Store::connect(&file).await.unwrap();
    let now = chrono::Utc::now().to_rfc3339();
    let database_name = file.to_string_lossy().replace('\'', "");
    store
        .execute_raw(&format!(
            "INSERT INTO regional_databases(database_id, code, name, server_profile_id, database_name, state, config_revision, is_default, origin, failure_code, failure_message, schema_revision, request_hash, idempotency_key, active_task_id, created_at, updated_at) VALUES ('{database_id}', '{name}', '{name}', 'configured-server', '{database_name}', '{state}', 1, 0, 'provisioned', NULL, NULL, NULL, NULL, NULL, NULL, '{now}', '{now}')"
        ))
        .await
        .unwrap();
    database_id
}

async fn write_wave_samples(path: &PathBuf, wave_id: &str, device_id: &str, samples: &[i32]) {
    let store = Store::connect(path).await.unwrap();
    let mut wave = WaveMetadata {
        wave_id: wave_id.into(),
        device_id: device_id.into(),
        packet_type: 1,
        wave_kind: "current".into(),
        profile: "import".into(),
        encoding: "i16".into(),
        channel_count: 1,
        sample_count: 1,
        sample_rate_hz: Some(1_000_000.0),
        sample_rate_source: "frame".into(),
        ratio_u32: None,
        gps_valid: true,
        clock_text: None,
        integrity: "complete".into(),
        pack_status: None,
        raw_digest: wave_id.into(),
        received_at: "2026-11-02T00:00:00Z".into(),
    };
    wave.device_id = device_id.into();
    store.register_wave(&wave, samples, wave_id).await.unwrap();
}

async fn write_wave(path: &PathBuf, wave_id: &str, device_id: &str) {
    write_wave_samples(path, wave_id, device_id, &[1, 2, 3, 4]).await;
}

async fn send(
    app: axum::Router,
    method: &str,
    path: &str,
    token: &str,
    database_id: Option<&str>,
) -> (StatusCode, String) {
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header("authorization", format!("Bearer {token}"));
    if let Some(database_id) = database_id {
        builder = builder.header("x-database-id", database_id);
    }
    let response = app.oneshot(builder.body(Body::empty()).unwrap()).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

#[tokio::test]
async fn same_admin_reads_two_regions_without_fallback() {
    let fx = harness().await;
    let (status_a, body_a) = send(
        fx.app.clone(),
        "GET",
        "/api/v2/waves",
        &fx.token,
        Some(&fx.region_a),
    )
    .await;
    let (status_b, body_b) = send(
        fx.app.clone(),
        "GET",
        "/api/v2/waves",
        &fx.token,
        Some(&fx.region_b),
    )
    .await;
    assert_eq!(status_a, StatusCode::OK, "{body_a}");
    assert_eq!(status_b, StatusCode::OK, "{body_b}");
    assert!(body_a.contains("device-a"), "{body_a}");
    assert!(!body_a.contains("device-b"), "{body_a}");
    assert!(body_b.contains("device-b"), "{body_b}");
    assert!(!body_b.contains("device-a"), "{body_b}");

    let (me_a, text_a) = send(fx.app.clone(), "GET", "/api/v2/auth/me", &fx.token, Some(&fx.region_a)).await;
    let (me_b, text_b) = send(fx.app.clone(), "GET", "/api/v2/auth/me", &fx.token, Some(&fx.region_b)).await;
    assert_eq!(me_a, StatusCode::OK, "{text_a}");
    assert_eq!(me_b, StatusCode::OK, "{text_b}");
    assert_eq!(text_a, text_b);

    let (missing, missing_body) = send(
        fx.app.clone(),
        "GET",
        "/api/v2/waves",
        &fx.token,
        Some("00000000-0000-0000-0000-000000000099"),
    )
    .await;
    assert_eq!(missing, StatusCode::NOT_FOUND, "{missing_body}");
    assert!(missing_body.contains("unknown_database"), "{missing_body}");

    let (blocked, blocked_body) = send(
        fx.app.clone(),
        "GET",
        "/api/v2/waves",
        &fx.token,
        Some(&fx.disabled),
    )
    .await;
    assert_eq!(blocked, StatusCode::CONFLICT, "{blocked_body}");
    assert!(blocked_body.contains("database_unavailable"), "{blocked_body}");

    let (conflict, conflict_body) = send(
        fx.app.clone(),
        "GET",
        &format!("/api/v2/waves?database_id={}", fx.region_b),
        &fx.token,
        Some(&fx.region_a),
    )
    .await;
    assert_eq!(conflict, StatusCode::CONFLICT, "{conflict_body}");
    assert!(conflict_body.contains("context_conflict"), "{conflict_body}");

    let (default_status, default_body) = send(fx.app.clone(), "GET", "/api/v2/waves", &fx.token, None).await;
    assert_eq!(default_status, StatusCode::OK, "{default_body}");
    assert!(!default_body.contains("device-a"), "{default_body}");
    let _: Value = serde_json::from_str(&default_body).unwrap();
}

#[tokio::test]
async fn runtime_switch_verifies_target_then_updates_default_queries() {
    let fx = harness().await;
    for (target,generation,expected) in [(&fx.region_a,0,StatusCode::OK),(&fx.region_b,1,StatusCode::OK),(&fx.region_a,0,StatusCode::CONFLICT),(&fx.disabled,2,StatusCode::CONFLICT)] {
        let response = fx.app.clone().oneshot(Request::builder().method("POST").uri("/api/v2/databases/runtime")
            .header("authorization",format!("Bearer {}",fx.token)).header("content-type","application/json")
            .body(Body::from(serde_json::json!({"database_id":target,"expected_generation":generation}).to_string())).unwrap()).await.unwrap();
        assert_eq!(response.status(),expected);
    }
    let (status,text) = send(fx.app.clone(),"GET","/api/v2/waves",&fx.token,None).await;
    assert_eq!(status,StatusCode::OK,"{text}");
    assert!(text.contains("wave-b") && !text.contains("wave-a"),"{text}");
    let (status,text) = send(fx.app.clone(),"GET","/api/v2/waves",&fx.token,Some(&fx.region_a)).await;
    assert_eq!(status,StatusCode::OK);
    assert!(text.contains("wave-a"));
    let (_,text) = send(fx.app.clone(),"GET","/api/v2/databases/runtime",&fx.token,None).await;
    let active: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(active["database_id"],fx.region_b);
    assert_eq!(active["generation"],2);
}

async fn send_json(
    app: axum::Router,
    method: &str,
    path: &str,
    token: &str,
    database_id: Option<&str>,
    body: Value,
) -> (StatusCode, String) {
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json");
    if let Some(database_id) = database_id {
        builder = builder.header("x-database-id", database_id);
    }
    let response = app
        .oneshot(builder.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

#[tokio::test]
async fn alarms_and_parameters_stay_inside_the_requested_region() {
    let fx = harness().await;
    let (created, created_body) = send_json(
        fx.app.clone(),
        "POST",
        "/api/v2/alarms",
        &fx.token,
        Some(&fx.region_a),
        serde_json::json!({
            "level": "warning",
            "title": "甲地区告警",
            "category": "manual"
        }),
    )
    .await;
    assert_eq!(created, StatusCode::CREATED, "{created_body}");
    let (read_b, body_b) = send(
        fx.app.clone(),
        "GET",
        "/api/v2/alarms",
        &fx.token,
        Some(&fx.region_b),
    )
    .await;
    assert_eq!(read_b, StatusCode::OK, "{body_b}");
    assert!(!body_b.contains("甲地区告警"), "{body_b}");
    let (read_a, body_a) = send(
        fx.app.clone(),
        "GET",
        "/api/v2/alarms",
        &fx.token,
        Some(&fx.region_a),
    )
    .await;
    assert_eq!(read_a, StatusCode::OK, "{body_a}");
    assert!(body_a.contains("甲地区告警"), "{body_a}");
    let (missing, missing_body) = send(
        fx.app.clone(),
        "GET",
        "/api/v2/alarms",
        &fx.token,
        Some("00000000-0000-0000-0000-000000000099"),
    )
    .await;
    assert_eq!(missing, StatusCode::NOT_FOUND, "{missing_body}");
    assert!(missing_body.contains("unknown_database"), "{missing_body}");

    let (conflict, conflict_body) = send(
        fx.app.clone(),
        "GET",
        &format!("/api/v2/parameters/device_communications?database_id={}", fx.region_b),
        &fx.token,
        Some(&fx.region_a),
    )
    .await;
    assert_eq!(conflict, StatusCode::CONFLICT, "{conflict_body}");
    assert!(conflict_body.contains("context_conflict"), "{conflict_body}");

    let record = serde_json::json!({
        "record": {
            "device_id": "dev-a",
            "device_name": "甲装置",
            "heartbeat_interval_s": 30,
            "voltage_level_kv": 220,
            "rated_current_a": 600,
            "traveling_wave_sample_mhz": 10,
            "power_frequency_sample_khz": 20,
            "traveling_wave_length_ms": 2,
            "power_frequency_length_ms": 200,
            "discharge_signal_length_ms": 2
        }
    });
    let (written, written_body) = send_json(
        fx.app.clone(),
        "PUT",
        "/api/v2/parameters/device_communications/dev-a",
        &fx.token,
        Some(&fx.region_a),
        record,
    )
    .await;
    assert_eq!(written, StatusCode::OK, "{written_body}");
    let (params_b, params_b_body) = send(
        fx.app.clone(),
        "GET",
        "/api/v2/parameters/device_communications",
        &fx.token,
        Some(&fx.region_b),
    )
    .await;
    assert_eq!(params_b, StatusCode::OK, "{params_b_body}");
    assert!(!params_b_body.contains("dev-a"), "{params_b_body}");
    let (params_a, params_a_body) = send(
        fx.app.clone(),
        "GET",
        "/api/v2/parameters/device_communications",
        &fx.token,
        Some(&fx.region_a),
    )
    .await;
    assert_eq!(params_a, StatusCode::OK, "{params_a_body}");
    assert!(params_a_body.contains("dev-a"), "{params_a_body}");
}

#[tokio::test]
async fn tower_write_stays_in_the_selected_region_and_unknown_packets_fail() {
    let fx = harness().await;
    let (written, written_body) = send_json(
        fx.app.clone(),
        "PUT",
        "/api/v2/lines/reviewer-line/towers",
        &fx.token,
        Some(&fx.region_a),
        serde_json::json!({
            "towers": [
                {"tower_no": 1, "name": "甲1", "distance_km": 0.0},
                {"tower_no": 2, "name": "甲2", "distance_km": 1.2}
            ]
        }),
    )
    .await;
    assert_eq!(written, StatusCode::OK, "{written_body}");
    let (read_a, body_a) = send(
        fx.app.clone(),
        "GET",
        "/api/v2/lines/reviewer-line/towers",
        &fx.token,
        Some(&fx.region_a),
    )
    .await;
    assert_eq!(read_a, StatusCode::OK, "{body_a}");
    assert!(body_a.contains("\"total\":2") || body_a.contains("\"total\": 2"), "{body_a}");
    let (read_b, body_b) = send(
        fx.app.clone(),
        "GET",
        "/api/v2/lines/reviewer-line/towers",
        &fx.token,
        Some(&fx.region_b),
    )
    .await;
    assert_eq!(read_b, StatusCode::OK, "{body_b}");
    assert!(body_b.contains("\"total\":0") || body_b.contains("\"total\": 0"), "{body_b}");
    let (missing, missing_body) = send(
        fx.app.clone(),
        "GET",
        "/api/v2/packets",
        &fx.token,
        Some("nonexistent-region"),
    )
    .await;
    assert_eq!(missing, StatusCode::NOT_FOUND, "{missing_body}");
    assert!(missing_body.contains("unknown_database"), "{missing_body}");
}

#[tokio::test]
async fn filter_job_uses_the_selected_region_and_flush_does_not_scan_others() {
    let fx = harness().await;
    write_wave_samples(&fx.path_a, "wave-same", "device-a", &[8, 8, 8, 8]).await;
    write_wave_samples(&fx.path_b, "wave-same", "device-b", &[0, 0, 0, 16]).await;
    let (status_a, body_a) = send_json(
        fx.app.clone(),
        "POST",
        "/api/v2/filters/jobs",
        &fx.token,
        Some(&fx.region_a),
        serde_json::json!({
            "wave_id": "wave-same",
            "algorithm_id": "mean_detrend_legacy",
            "request_generation": 1
        }),
    )
    .await;
    assert_eq!(status_a, StatusCode::ACCEPTED, "{body_a}");
    let samples_a = serde_json::from_str::<Value>(&body_a).unwrap()["result"]["samples"].clone();
    assert_eq!(samples_a, serde_json::json!([0.0, 0.0, 0.0, 0.0]), "{body_a}");
    let (status_b, body_b) = send_json(
        fx.app.clone(),
        "POST",
        "/api/v2/filters/jobs",
        &fx.token,
        Some(&fx.region_b),
        serde_json::json!({
            "wave_id": "wave-same",
            "algorithm_id": "mean_detrend_legacy",
            "request_generation": 1
        }),
    )
    .await;
    assert_eq!(status_b, StatusCode::ACCEPTED, "{body_b}");
    let samples_b = serde_json::from_str::<Value>(&body_b).unwrap()["result"]["samples"].clone();
    assert_ne!(samples_b, samples_a, "{body_b}");
    let job_a = serde_json::from_str::<Value>(&body_a).unwrap()["job_id"].as_str().unwrap().to_string();
    let (job_from_b, job_b_body) = send(
        fx.app.clone(),
        "GET",
        &format!("/api/v2/jobs/{job_a}"),
        &fx.token,
        Some(&fx.region_b),
    )
    .await;
    assert_eq!(job_from_b, StatusCode::NOT_FOUND, "{job_b_body}");
    let (unknown, unknown_body) = send_json(
        fx.app.clone(),
        "POST",
        "/api/v2/filters/jobs",
        &fx.token,
        Some("nonexistent-region"),
        serde_json::json!({
            "wave_id": "wave-same",
            "algorithm_id": "mean_detrend_legacy",
            "request_generation": 1
        }),
    )
    .await;
    assert_eq!(unknown, StatusCode::NOT_FOUND, "{unknown_body}");
    let (conflict, conflict_body) = send_json(
        fx.app.clone(),
        "POST",
        &format!("/api/v2/filters/jobs?database_id={}", fx.region_b),
        &fx.token,
        Some(&fx.region_a),
        serde_json::json!({
            "wave_id": "wave-same",
            "algorithm_id": "mean_detrend_legacy",
            "request_generation": 1
        }),
    )
    .await;
    assert_eq!(conflict, StatusCode::CONFLICT, "{conflict_body}");

    let (queued, queued_body) = send_json(
        fx.app.clone(),
        "POST",
        "/api/v2/push/outbox",
        &fx.token,
        Some(&fx.region_a),
        serde_json::json!({
            "target": "http://127.0.0.1:9/hook",
            "payload": "only-region-a",
            "channel": "web_http"
        }),
    )
    .await;
    assert_eq!(queued, StatusCode::CREATED, "{queued_body}");
    let (list_a, list_a_body) = send(fx.app.clone(), "GET", "/api/v2/push/outbox", &fx.token, Some(&fx.region_a)).await;
    let (list_b, list_b_body) = send(fx.app.clone(), "GET", "/api/v2/push/outbox", &fx.token, Some(&fx.region_b)).await;
    assert_eq!(list_b, StatusCode::OK, "{list_b_body}");
    assert_eq!(list_a, StatusCode::OK, "{list_a_body}");
    assert!(list_a_body.contains("only-region-a"), "{list_a_body}");
    assert!(!list_b_body.contains("only-region-a"), "{list_b_body}");
    let (flush_b, flush_b_body) = send_json(
        fx.app.clone(),
        "POST",
        "/api/v2/push/outbox/flush",
        &fx.token,
        Some(&fx.region_b),
        serde_json::json!({}),
    )
    .await;
    assert_eq!(flush_b, StatusCode::OK, "{flush_b_body}");
    let (still_a, still_a_body) = send(fx.app.clone(), "GET", "/api/v2/push/outbox", &fx.token, Some(&fx.region_a)).await;
    assert!(still_a_body.contains("only-region-a"), "{still_a_body}");
    assert_eq!(still_a, StatusCode::OK);
    let (flush_unknown, flush_unknown_body) = send_json(
        fx.app.clone(),
        "POST",
        "/api/v2/push/outbox/flush",
        &fx.token,
        Some("nonexistent-region"),
        serde_json::json!({}),
    )
    .await;
    assert_eq!(flush_unknown, StatusCode::NOT_FOUND, "{flush_unknown_body}");
    let (flush_conflict, flush_conflict_body) = send_json(
        fx.app.clone(),
        "POST",
        &format!("/api/v2/push/outbox/flush?database_id={}", fx.region_b),
        &fx.token,
        Some(&fx.region_a),
        serde_json::json!({}),
    )
    .await;
    assert_eq!(flush_conflict, StatusCode::CONFLICT, "{flush_conflict_body}");
    let (flush_off, flush_off_body) = send_json(
        fx.app.clone(),
        "POST",
        "/api/v2/push/outbox/flush",
        &fx.token,
        Some(&fx.disabled),
        serde_json::json!({}),
    )
    .await;
    assert_eq!(flush_off, StatusCode::CONFLICT, "{flush_off_body}");
}

#[tokio::test]
async fn background_scan_releases_each_region_before_the_next() {
    let fx = harness().await;
    let mut state = fx.state.clone();
    state.pools = persistence::RegionalPoolRegistry::with_limits(
        state.store.clone(),
        ProvisionConfig::unavailable(),
        1,
        1,
    );
    let broken = uuid::Uuid::new_v4().to_string();
    let now = chrono::Utc::now().to_rfc3339();
    state
        .store
        .execute_raw(&format!(
            "INSERT INTO regional_databases(database_id, code, name, server_profile_id, database_name, state, config_revision, is_default, origin, failure_code, failure_message, schema_revision, request_hash, idempotency_key, active_task_id, created_at, updated_at) VALUES ('{broken}', 'broken', 'broken', 'configured-server', 'broken-name', 'ready', 1, 0, 'provisioned', NULL, NULL, NULL, NULL, NULL, NULL, '{now}', '{now}')"
        ))
        .await
        .unwrap();
    let region_a = persistence::regional_pools::read_region(&state.store, &fx.region_a)
        .await
        .unwrap()
        .unwrap();
    let held = state.pools.checkout(region_a.target).await.unwrap();
    let targets = api::list_ready_business(&state).await.unwrap();
    let mut opened = Vec::new();
    let mut blocked = Vec::new();
    for target in &targets {
        match api::checkout_business(&state, target).await {
            Ok(lease) => {
                opened.push(target.database_id.clone());
                drop(lease);
            }
            Err(_) => blocked.push(target.database_id.clone()),
        }
    }
    assert!(opened.iter().any(|id| id == &fx.region_a), "{opened:?}");
    assert!(blocked.iter().any(|id| id == &fx.region_b), "{blocked:?}");
    drop(held);
    let mut still_blocked = Vec::new();
    for target in &targets {
        if target.database_id == broken {
            assert!(api::checkout_business(&state, target).await.is_err());
            continue;
        }
        if api::checkout_business(&state, target).await.is_err() {
            still_blocked.push(target.database_id.clone());
        }
    }
    assert!(still_blocked.is_empty(), "{still_blocked:?}");
}
