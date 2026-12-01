//! docx §4.3 自动组包与组包复盘的契约回归。
//!
//! 覆盖：按「线路 × 时间窗」建包、幂等重建、组包列表/详情、单包复盘（含参数校验）、
//! 批量复盘、审计留痕与未登录 401。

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
        keep.join("packets.sqlite")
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

fn wave_meta(
    wave_id: &str,
    device_id: &str,
    clock_text: &str,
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

/// 两条线路、三台装置、三条波形：line-a 两条同窗、line-b 一条。
async fn seed(store: &Store) {
    for (device, line) in [("dev-a", "line-a"), ("dev-b", "line-a"), ("dev-c", "line-b")] {
        store
            .upsert_generic(
                "device_communications",
                device,
                &json!({
                    "device_id": device,
                    "line_id": line,
                    "line_name": format!("{line} 220kV"),
                    "heartbeat_interval_s": 30,
                    "voltage_level_kv": 220,
                }),
            )
            .await
            .expect("写装置参数失败");
    }
    // 同一 60 秒窗口内、GPS 时标相差 100 ms → 双端复盘可算成功（距 A 端 35 km）。
    store
        .register_wave(
            &wave_meta(
                "wave-a1",
                "dev-a",
                "2026-10-19 11:00:01.100",
                "2026-10-19T11:00:01.500+00:00",
            ),
            &pulse_samples(10),
            "idem-a1",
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
            "idem-a2",
        )
        .await
        .expect("B 端入库失败");
    store
        .register_wave(
            &wave_meta(
                "wave-b1",
                "dev-c",
                "2026-10-19 11:00:07.000",
                "2026-10-19T11:00:07.500+00:00",
            ),
            &pulse_samples(10),
            "idem-b1",
        )
        .await
        .expect("单端波形入库失败");
}

#[tokio::test]
async fn packets_build_list_and_diagnose_roundtrip() {
    let (app, store, token) = app_with_token().await;
    seed(&store).await;

    // 1) 建包：line-a 两条同窗合成一个包，line-b 一条独立成包。
    let (status, built) = send(
        app.clone(),
        "POST",
        "/api/v2/packets",
        Some(&token),
        Some(json!({ "window_ms": 60000 })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "build={built}");
    assert_eq!(built["packed_waves"], 3);
    assert_eq!(built["scanned_waves"], 3);
    let packets = built["packets"].as_array().expect("packets");
    assert_eq!(packets.len(), 2, "packets={built}");
    let line_a = packets
        .iter()
        .find(|packet| packet["line_id"] == json!("line-a"))
        .expect("line-a 组包");
    assert_eq!(line_a["wave_count"], 2);
    assert_eq!(line_a["device_count"], 2);
    assert_eq!(line_a["status"], "packed");
    assert_eq!(line_a["wave_ids"][0], "wave-a1");
    let line_b = packets
        .iter()
        .find(|packet| packet["line_id"] == json!("line-b"))
        .expect("line-b 组包");
    assert_eq!(line_b["wave_count"], 1);

    // 2) 幂等重建：已组包的波形不再重复扫描。
    let (status, rebuilt) = send(
        app.clone(),
        "POST",
        "/api/v2/packets",
        Some(&token),
        Some(json!({ "window_ms": 60000 })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(rebuilt["packed_waves"], 0);
    assert_eq!(rebuilt["scanned_waves"], 0);

    // 3) 列表与详情。
    let (status, listed) = send(app.clone(), "GET", "/api/v2/packets", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed["total"], 2);
    let detail_uri = format!("/api/v2/packets/{}", line_a["packet_id"].as_str().unwrap());
    let (status, detail) = send(app.clone(), "GET", &detail_uri, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(detail["packet_id"], line_a["packet_id"]);
    let (status, missing) = send(
        app.clone(),
        "GET",
        "/api/v2/packets/not-a-packet",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(missing["code"], "packet_not_found");

    // 4) 单波组包不可复盘。
    let line_b_uri = format!(
        "/api/v2/packets/{}/diagnose",
        line_b["packet_id"].as_str().unwrap()
    );
    let (status, rejected) = send(
        app.clone(),
        "POST",
        &line_b_uri,
        Some(&token),
        Some(json!({ "line_length_km": 100.0, "wave_speed_km_per_ms": 0.3 })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(rejected["code"], "packet_not_diagnosable");

    // 5) 参数校验：线路长度与波速。
    let line_a_uri = format!(
        "/api/v2/packets/{}/diagnose",
        line_a["packet_id"].as_str().unwrap()
    );
    let (status, bad_length) = send(
        app.clone(),
        "POST",
        &line_a_uri,
        Some(&token),
        Some(json!({ "line_length_km": 0.0, "wave_speed_km_per_ms": 0.3 })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(bad_length["code"], "invalid_request");
    let (status, bad_speed) = send(
        app.clone(),
        "POST",
        &line_a_uri,
        Some(&token),
        Some(json!({ "line_length_km": 100.0, "wave_speed_km_per_ms": 300.0 })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(bad_speed["code"], "invalid_request");

    // 6) 正常复盘：t_b - t_a = -100 ms、L=100 km、v=0.3 km/ms
    //    → distance_from_a = (100 + 0.3 × (-100)) / 2 = 35 km。
    let (status, diagnosed) = send(
        app.clone(),
        "POST",
        &line_a_uri,
        Some(&token),
        Some(json!({ "line_length_km": 100.0, "wave_speed_km_per_ms": 0.3 })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "diagnosed={diagnosed}");
    assert_eq!(diagnosed["status"], "diagnosed");
    assert_eq!(diagnosed["diagnosis_status"], "succeeded");
    let distance = diagnosed["distance_from_a_km"].as_f64().expect("distance");
    assert!((distance - 35.0).abs() < 1e-6, "distance={distance}");
    assert!(diagnosed["job_id"].as_str().is_some());

    // 7) 组包状态回写。
    let (status, detail) = send(app.clone(), "GET", &detail_uri, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(detail["status"], "diagnosed");
    assert_eq!(detail["job_id"], diagnosed["job_id"]);

    // 8) 批量复盘：显式指定一个可复盘、一个不可复盘。
    let (status, batch) = send(
        app.clone(),
        "POST",
        "/api/v2/packets/diagnose",
        Some(&token),
        Some(json!({
            "packet_ids": [line_a["packet_id"], line_b["packet_id"]],
            "line_length_km": 100.0,
            "wave_speed_km_per_ms": 0.3
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(batch["requested"], 2);
    assert_eq!(batch["diagnosed"], 1);
    assert_eq!(batch["failed"], 1);

    // 9) 审计留痕。
    let (status, audit) = send(
        app.clone(),
        "GET",
        "/api/v2/audit-logs?action=packet.build",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(audit["total"].as_i64().unwrap() >= 1, "audit={audit}");
    let (status, audit) = send(
        app.clone(),
        "GET",
        "/api/v2/audit-logs?action=packet.diagnose",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(audit["total"].as_i64().unwrap() >= 1);

    // 10) 未登录。
    for (method, uri, body) in [
        ("GET", "/api/v2/packets", None),
        ("POST", "/api/v2/packets", Some(json!({}))),
        (
            "POST",
            "/api/v2/packets/diagnose",
            Some(json!({ "line_length_km": 100.0, "wave_speed_km_per_ms": 0.3 })),
        ),
    ] {
        let (status, _) = send(app.clone(), method, uri, None, body).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {uri}");
    }
}

#[tokio::test]
async fn packets_reject_invalid_window_and_unknown_line() {
    let (app, store, token) = app_with_token().await;
    seed(&store).await;
    let (status, invalid) = send(
        app.clone(),
        "POST",
        "/api/v2/packets",
        Some(&token),
        Some(json!({ "window_ms": 10 })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(invalid["code"], "invalid_window");

    let (status, filtered) = send(
        app.clone(),
        "POST",
        "/api/v2/packets",
        Some(&token),
        Some(json!({ "window_ms": 60000, "line_id": "no-such-line" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(filtered["packed_waves"], 0);
    assert_eq!(filtered["packets"].as_array().unwrap().len(), 0);
}

/// 增量组包不能覆盖既有组包里的波形（第二台装置晚到时并入同一时间窗）。
#[tokio::test]
async fn rebuilding_packet_keeps_previous_waves() {
    let (app, store, token) = app_with_token().await;
    seed(&store).await;

    let (status, first) = send(
        app.clone(),
        "POST",
        "/api/v2/packets",
        Some(&token),
        Some(json!({ "window_ms": 60000 })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "first={first}");
    let line_a_before = first["packets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|packet| packet["line_id"] == json!("line-a"))
        .unwrap()
        .clone();
    assert_eq!(line_a_before["wave_count"], 2);

    // 同一时间窗再来一台装置的波形，重新组包后三条波形都应保留在组包里。
    store
        .upsert_generic(
            "device_communications",
            "dev-e",
            &json!({ "device_id": "dev-e", "line_id": "line-a", "line_name": "line-a 220kV" }),
        )
        .await
        .unwrap();
    store
        .register_wave(
            &wave_meta(
                "wave-a3",
                "dev-e",
                "2026-10-19 11:00:02.000",
                "2026-10-19T11:00:03.500+00:00",
            ),
            &pulse_samples(12),
            "idem-a3",
        )
        .await
        .unwrap();

    let (status, second) = send(
        app.clone(),
        "POST",
        "/api/v2/packets",
        Some(&token),
        Some(json!({ "window_ms": 60000 })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let line_a_after = second["packets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|packet| packet["line_id"] == json!("line-a"))
        .unwrap()
        .clone();
    assert_eq!(line_a_after["packet_id"], line_a_before["packet_id"]);
    assert_eq!(line_a_after["wave_count"], 3, "after={line_a_after}");
    assert_eq!(line_a_after["device_count"], 3);
    let wave_ids: Vec<String> = line_a_after["wave_ids"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| value.as_str().unwrap().to_string())
        .collect();
    for expected in ["wave-a1", "wave-a2", "wave-a3"] {
        assert!(wave_ids.contains(&expected.to_string()), "wave_ids={wave_ids:?}");
    }
}
