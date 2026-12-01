//! docx §4.3 数据修正（环境参数 / 设备误差）的契约回归。
//!
//! 覆盖：修正配置的增改查删、按 scope 的字段互斥校验、AI 建议预留通道，
//! 以及修正在双端诊断中真实生效（生效波速改变测距结果）。

use api::{platform_log::PlatformLogWriter, router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use domain::WaveMetadata;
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
        keep.join("corrections.sqlite")
    };
    let store = Store::connect(&path).await.unwrap();
    let password = uuid::Uuid::new_v4().to_string();
    store.bootstrap_admin("admin", &password).await.unwrap();
    let principal = store.authenticate("admin", &password).await.unwrap().unwrap();
    let state = AppState::from_env(store.clone(), &path, PlatformLogWriter::open(&path).unwrap());
    let token = state.sessions.issue_session(principal).unwrap();
    (router(state), store, token)
}

async fn send(
    app: axum::Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let request = match body {
        Some(payload) => builder
            .header("content-type", "application/json")
            .body(Body::from(payload.to_string()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    let response = app.oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

fn wave_meta(wave_id: &str, device_id: &str, clock_text: &str, received_at: &str) -> WaveMetadata {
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
        gps_valid: true,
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

/// 两台装置同属 line-a，两条波形 GPS 时标相差 100 ms。
async fn seed(store: &Store) {
    for device in ["dev-a", "dev-b"] {
        store
            .upsert_generic(
                "device_communications",
                device,
                &json!({
                    "device_id": device,
                    "line_id": "line-a",
                    "line_name": "line-a 220kV",
                    "heartbeat_interval_s": 30,
                    "voltage_level_kv": 220,
                }),
            )
            .await
            .expect("写装置参数失败");
    }
    store
        .register_wave(
            &wave_meta(
                "wave-a1",
                "dev-a",
                "2026-10-19 11:00:01.100",
                "2026-10-19T11:00:01.500+00:00",
            ),
            &pulse_samples(10),
            "idem-cor-a1",
        )
        .await
        .expect("A 端入库失败");
    store
        .register_wave(
            &wave_meta(
                "wave-a2",
                "dev-b",
                "2026-10-19 11:00:01.000",
                "2026-10-19T11:00:02.500+00:00",
            ),
            &pulse_samples(10),
            "idem-cor-a2",
        )
        .await
        .expect("B 端入库失败");
}

async fn build_and_diagnose(app: &axum::Router, token: &str, speed: f64) -> Value {
    let (status, built) = send(
        app.clone(),
        "POST",
        "/api/v2/packets",
        Some(token),
        Some(json!({ "window_ms": 60000 })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "build={built}");
    let packet_id = built["packets"]
        .as_array()
        .and_then(|packets| packets.iter().find(|packet| packet["wave_count"] == 2))
        .map(|packet| packet["packet_id"].as_str().unwrap().to_string())
        .expect("line-a 组包");
    let (status, diag) = send(
        app.clone(),
        "POST",
        &format!("/api/v2/packets/{packet_id}/diagnose"),
        Some(token),
        Some(json!({ "line_length_km": 100.0, "wave_speed_km_per_ms": speed })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "diagnose={diag}");
    diag
}

#[tokio::test]
async fn correction_upsert_list_delete_and_suggest() {
    let (app, _store, token) = app_with_token().await;

    // 1) 新增线路级修正（温度）。
    let (status, created) = send(
        app.clone(),
        "PUT",
        "/api/v2/corrections",
        Some(&token),
        Some(json!({ "scope": "line", "target_id": "line-a", "temperature_c": 35 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "created={created}");
    let record = &created["record"];
    let correction_id = record["correction_id"].as_str().unwrap().to_string();
    assert_eq!(record["scope"], "line");
    assert_eq!(record["target_id"], "line-a");
    assert_eq!(record["temperature_c"], 35.0);
    assert_eq!(record["source"], "manual");
    assert!(created["caliber"].as_str().unwrap().contains("波速"));

    // 2) 同一 scope + target 改填显式系数：覆盖同一条记录。
    let (status, updated) = send(
        app.clone(),
        "PUT",
        "/api/v2/corrections",
        Some(&token),
        Some(json!({
            "scope": "line",
            "target_id": "line-a",
            "wave_speed_factor": 1.1,
            "note": "冬季标定",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "updated={updated}");
    assert_eq!(updated["record"]["correction_id"], correction_id);
    assert_eq!(updated["record"]["wave_speed_factor"], 1.1);
    assert!(updated["record"]["temperature_c"].is_null());
    assert_eq!(updated["record"]["note"], "冬季标定");

    // 3) 列表与过滤。
    let (status, listed) = send(app.clone(), "GET", "/api/v2/corrections", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed["total"], 1);
    assert_eq!(listed["records"][0]["correction_id"], correction_id);
    let (status, filtered) = send(
        app.clone(),
        "GET",
        "/api/v2/corrections?scope=device&target_id=dev-a",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(filtered["total"], 0);

    // 4) AI 建议通道：预留但不可用。
    let (status, suggested) = send(
        app.clone(),
        "POST",
        "/api/v2/corrections/suggest",
        Some(&token),
        Some(json!({ "scope": "device", "target_id": "dev-a" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(suggested["provider"], "ai_placeholder");
    assert_eq!(suggested["available"], false);
    assert_eq!(suggested["applied"], false);
    assert_eq!(suggested["target_id"], "dev-a");

    // 5) 校验：scope 非法、目标为空、系数越界、跨 scope 混填。
    for (body, code) in [
        (json!({ "scope": "trunk", "target_id": "t-1" }), "invalid_scope"),
        (json!({ "scope": "line", "target_id": " " }), "missing_target"),
        (
            json!({ "scope": "line", "target_id": "line-a", "wave_speed_factor": 3.5 }),
            "out_of_range",
        ),
        (
            json!({ "scope": "device", "target_id": "dev-a", "temperature_c": 30 }),
            "invalid_for_scope",
        ),
    ] {
        let (status, rejected) = send(
            app.clone(),
            "PUT",
            "/api/v2/corrections",
            Some(&token),
            Some(body),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "rejected={rejected}");
        assert_eq!(rejected["code"], "invalid_correction");
        let codes: Vec<&str> = rejected["issues"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|issue| issue["code"].as_str())
            .collect();
        assert!(codes.contains(&code), "codes={codes:?}");
    }

    // 6) 删除与重复删除。
    let (status, _) = send(
        app.clone(),
        "DELETE",
        &format!("/api/v2/corrections/{correction_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, after) = send(app.clone(), "GET", "/api/v2/corrections", Some(&token), None).await;
    assert_eq!(after["total"], 0);
    let (status, missing) = send(
        app.clone(),
        "DELETE",
        &format!("/api/v2/corrections/{correction_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(missing["code"], "correction_not_found");

    // 7) 未登录。
    let (status, _) = send(app.clone(), "GET", "/api/v2/corrections", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn correction_changes_diagnosis_distance() {
    let (app, store, token) = app_with_token().await;
    seed(&store).await;

    // 无修正：L=100、v=0.3、Δt=-100ms → 距 A 端 35 km。
    let baseline = build_and_diagnose(&app, &token, 0.3).await;
    let baseline_km = baseline["distance_from_a_km"].as_f64().unwrap();
    assert!((baseline_km - 35.0).abs() < 0.5, "baseline={baseline}");

    // 显式波速系数 1.1 → 生效波速 0.33 → 距 A 端 (100-33)/2 = 33.5 km。
    let (status, applied) = send(
        app.clone(),
        "PUT",
        "/api/v2/corrections",
        Some(&token),
        Some(json!({
            "scope": "line",
            "target_id": "line-a",
            "wave_speed_factor": 1.1,
            "source": "manual",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "applied={applied}");

    // 重新造一份未组包的波形对，避免沿用已复盘组包。
    store
        .register_wave(
            &wave_meta(
                "wave-b1",
                "dev-a",
                "2026-10-19 12:00:01.100",
                "2026-10-19T12:00:01.500+00:00",
            ),
            &pulse_samples(10),
            "idem-cor-b1",
        )
        .await
        .expect("A 端入库失败");
    store
        .register_wave(
            &wave_meta(
                "wave-b2",
                "dev-b",
                "2026-10-19 12:00:01.000",
                "2026-10-19T12:00:02.500+00:00",
            ),
            &pulse_samples(10),
            "idem-cor-b2",
        )
        .await
        .expect("B 端入库失败");
    let corrected = build_and_diagnose(&app, &token, 0.3).await;
    let corrected_km = corrected["distance_from_a_km"].as_f64().unwrap();
    assert!(
        (corrected_km - 33.5).abs() < 0.6,
        "corrected={corrected} baseline={baseline_km}"
    );
    assert!((baseline_km - corrected_km).abs() > 1.0, "修正应改变测距结果");

    // 装置级修正：只改幅值，不该移动波头位置（距 A 端保持 33.5 km 附近）。
    let (status, device) = send(
        app.clone(),
        "PUT",
        "/api/v2/corrections",
        Some(&token),
        Some(json!({
            "scope": "device",
            "target_id": "dev-a",
            "amplitude_gain": 1.5,
            "amplitude_offset": 10.0,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "device={device}");
    store
        .register_wave(
            &wave_meta(
                "wave-c1",
                "dev-a",
                "2026-10-19 13:00:01.100",
                "2026-10-19T13:00:01.500+00:00",
            ),
            &pulse_samples(10),
            "idem-cor-c1",
        )
        .await
        .expect("A 端入库失败");
    store
        .register_wave(
            &wave_meta(
                "wave-c2",
                "dev-b",
                "2026-10-19 13:00:01.000",
                "2026-10-19T13:00:02.500+00:00",
            ),
            &pulse_samples(10),
            "idem-cor-c2",
        )
        .await
        .expect("B 端入库失败");
    let with_device = build_and_diagnose(&app, &token, 0.3).await;
    let with_device_km = with_device["distance_from_a_km"].as_f64().unwrap();
    assert!(
        (with_device_km - corrected_km).abs() < 0.2,
        "装置级幅值修正不应改变波头时差：{with_device}"
    );
}
