//! `GET /api/v2/waves` 服务端筛选契约回归。
//!
//! 覆盖：装置筛选、完整性筛选、入库时间窗、区间非法时的 422、组合筛选后的 total。

use api::{platform_log::PlatformLogWriter, router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use persistence::Store;
use serde_json::Value;
use tower::ServiceExt;

async fn app_with_token() -> (axum::Router, Store, String) {
    let dir = tempfile::tempdir().unwrap();
    let path = {
        let keep = dir.into_path();
        keep.join("waves_filter.sqlite")
    };
    let store = Store::connect(&path).await.unwrap();
    let password = uuid::Uuid::new_v4().to_string();
    store.bootstrap_admin("admin", &password).await.unwrap();
    let principal = store.authenticate("admin", &password).await.unwrap().unwrap();
    let state = AppState::from_env(store.clone(), &path, PlatformLogWriter::open(&path).unwrap());
    let token = state.sessions.issue_session(principal).unwrap();
    (router(state), store, token)
}

fn wave(id: &str, device: &str, integrity: &str, received_at: &str) -> domain::WaveMetadata {
    domain::WaveMetadata {
        wave_id: id.into(),
        device_id: device.into(),
        packet_type: 1,
        wave_kind: "traveling_wave_current".into(),
        profile: "cepri".into(),
        encoding: "i16_be_single".into(),
        channel_count: 1,
        sample_count: 8,
        sample_rate_hz: Some(1_000_000.0),
        sample_rate_source: "frame".into(),
        ratio_u32: Some(1000),
        gps_valid: true,
        clock_text: Some(received_at.into()),
        integrity: integrity.into(),
        pack_status: None,
        raw_digest: format!("digest-{id}"),
        received_at: received_at.into(),
    }
}

async fn seed(store: &Store) {
    for (id, device, integrity, received_at) in [
        ("w-a", "dev-a", "complete", "2026-10-19T01:00:00.000+00:00"),
        ("w-b", "dev-b", "complete", "2026-10-19T02:00:00.000+00:00"),
        ("w-c", "dev-a", "partial", "2026-10-19T03:00:00.000+00:00"),
    ] {
        store
            .register_wave(&wave(id, device, integrity, received_at), &[0i32; 8], &format!("idem-{id}"))
            .await
            .unwrap();
    }
    // 第四份波形换类型与剖面，用来验证 wave_kind/profile 筛选。
    let mut other = wave("w-d", "dev-c", "complete", "2026-10-19T04:00:00.000+00:00");
    other.wave_kind = "power_frequency_current".into();
    other.profile = "generic".into();
    store
        .register_wave(&other, &[0i32; 8], "idem-w-d")
        .await
        .unwrap();
}

async fn get(app: axum::Router, uri: &str, token: &str) -> (StatusCode, Value) {
    let response = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(uri)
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

fn ids(body: &Value) -> Vec<String> {
    body["records"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .map(|row| row["wave_id"].as_str().unwrap_or_default().to_string())
                .collect()
        })
        .unwrap_or_default()
}

#[tokio::test]
async fn filters_apply_server_side() {
    let (app, store, token) = app_with_token().await;
    seed(&store).await;

    let (status, all) = get(app.clone(), "/api/v2/waves", &token).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(all["total"], 4);
    // 默认按入库时间倒序：最新在前。
    assert_eq!(ids(&all), vec!["w-d", "w-c", "w-b", "w-a"]);

    let (status, by_device) = get(app.clone(), "/api/v2/waves?device_id=dev-a", &token).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(by_device["total"], 2);
    assert_eq!(ids(&by_device), vec!["w-c", "w-a"]);

    let (_, by_integrity) = get(app.clone(), "/api/v2/waves?integrity=partial", &token).await;
    assert_eq!(by_integrity["total"], 1);
    assert_eq!(ids(&by_integrity), vec!["w-c"]);

    let (_, by_window) = get(
        app.clone(),
        "/api/v2/waves?start_at=2026-10-19T01:30:00.000%2B00:00&end_at=2026-10-19T02:30:00.000%2B00:00",
        &token,
    )
    .await;
    assert_eq!(by_window["total"], 1);
    assert_eq!(ids(&by_window), vec!["w-b"]);

    let (_, combined) = get(
        app.clone(),
        "/api/v2/waves?device_id=dev-a&integrity=complete",
        &token,
    )
    .await;
    assert_eq!(combined["total"], 1);
    assert_eq!(ids(&combined), vec!["w-a"]);

    let (_, paged) = get(app.clone(), "/api/v2/waves?device_id=dev-a&limit=1&offset=1", &token).await;
    assert_eq!(paged["total"], 2);
    assert_eq!(paged["limit"], 1);
    assert_eq!(ids(&paged), vec!["w-a"]);

    let (_, by_kind) = get(app.clone(), "/api/v2/waves?wave_kind=power_frequency_current", &token).await;
    assert_eq!(by_kind["total"], 1);
    assert_eq!(ids(&by_kind), vec!["w-d"]);

    let (_, by_profile) = get(app.clone(), "/api/v2/waves?profile=generic", &token).await;
    assert_eq!(by_profile["total"], 1);

    let (_, ascending) = get(app.clone(), "/api/v2/waves?sort=received_at_asc", &token).await;
    assert_eq!(ids(&ascending), vec!["w-a", "w-b", "w-c", "w-d"]);

    let (_, empty) = get(app, "/api/v2/waves?device_id=dev-z", &token).await;
    assert_eq!(empty["total"], 0);
    assert!(ids(&empty).is_empty());
}

#[tokio::test]
async fn rejects_unimplemented_and_invalid_filters() {
    let (app, store, token) = app_with_token().await;
    seed(&store).await;

    let (status, body) = get(app.clone(), "/api/v2/waves?trunk_id=trunk-1", &token).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["code"], "unsupported_filter");

    let (status, body) = get(app.clone(), "/api/v2/waves?file_integrity=complete", &token).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["code"], "unsupported_filter");

    let (status, body) = get(app.clone(), "/api/v2/waves?sort=wave_id_asc", &token).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["code"], "invalid_sort");

    let (status, body) = get(app, "/api/v2/waves?start_at=not-a-time", &token).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["code"], "invalid_time_format");
}

#[tokio::test]
async fn rejects_inverted_time_window() {
    let (app, store, token) = app_with_token().await;
    seed(&store).await;
    let (status, body) = get(
        app,
        "/api/v2/waves?start_at=2026-10-19T03:00:00.000%2B00:00&end_at=2026-10-19T01:00:00.000%2B00:00",
        &token,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["code"], "invalid_time_range");
}

#[tokio::test]
async fn requires_session() {
    let (app, store, _token) = app_with_token().await;
    seed(&store).await;
    let response = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/v2/waves?device_id=dev-a")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}
