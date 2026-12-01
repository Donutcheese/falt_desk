//! 故障类型识别契约回归（docx 817 §4.3 段 65「故障类型识别」与段 88「AI 预留接口」）。
//!
//! 断言口径：给定波形按规则给出类型、置信度与判定依据；AI 通道明确返回「未接入」；
//! 诊断未显式给类型时自动判定并落库判定依据，显式给类型时以调用方为准。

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
        keep.join("fault_type.sqlite")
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

async fn send(
    app: axum::Router,
    method: &str,
    path: &str,
    token: Option<&str>,
    payload: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(path);
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let request = match payload {
        Some(value) => {
            builder = builder.header("content-type", "application/json");
            builder.body(Body::from(value.to_string())).unwrap()
        }
        None => builder.body(Body::empty()).unwrap(),
    };
    let response = app.oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    };
    (status, body)
}

#[tokio::test]
async fn classify_wave_returns_rules_and_ai_placeholder() {
    let (app, store, token) = app_with_token().await;
    store
        .register_wave(
            &wave_meta("wave-flash", "dev-a", "2026-10-19T11:00:01.000"),
            &pulse(10),
            "idem-flash",
        )
        .await
        .unwrap();

    // 未登录 401。
    let (status, _) = send(
        app.clone(),
        "POST",
        "/api/v2/diagnosis/classify",
        None,
        Some(json!({"wave_id": "wave-flash"})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // 单脉冲窄波 → 闪络；置信度与依据随结果返回，AI 明确未接入。
    let (status, body) = send(
        app.clone(),
        "POST",
        "/api/v2/diagnosis/classify",
        Some(&token),
        Some(json!({"wave_id": "wave-flash"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    assert_eq!(body["label"], "闪络");
    assert_eq!(body["code"], "flashover");
    assert_eq!(body["source"], "rules");
    assert_eq!(body["confidence"], 0.6);
    assert_eq!(body["ai"]["available"], false);
    assert!(body["ai"]["message"].as_str().unwrap().contains("预留"));
    assert_eq!(body["features"]["peak"], 12_000.0);
    assert!(body["evidence"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item.as_str().unwrap().contains("波头数 = 1")));
    assert!(body["caliber"].as_str().unwrap().contains("人工复核"));

    // 给额定电流：稳态超额定 → 过载。
    store
        .register_wave(
            &wave_meta("wave-load", "dev-b", "2026-10-19T11:00:01.500"),
            &vec![1200i32; SAMPLE_COUNT],
            "idem-load",
        )
        .await
        .unwrap();
    let (status, body) = send(
        app.clone(),
        "POST",
        "/api/v2/diagnosis/classify",
        Some(&token),
        Some(json!({"wave_id": "wave-load", "rated_current_a": 1000.0})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    assert_eq!(body["label"], "过载");
    assert_eq!(body["features"]["mean_to_rated"], 1.2);

    // 波形不存在 404；空 wave_id 422。
    let (status, body) = send(
        app.clone(),
        "POST",
        "/api/v2/diagnosis/classify",
        Some(&token),
        Some(json!({"wave_id": "wave-missing"})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "body={body}");
    assert_eq!(body["code"], "wave_not_found");

    let (status, _) = send(
        app.clone(),
        "POST",
        "/api/v2/diagnosis/classify",
        Some(&token),
        Some(json!({"wave_id": "   "})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn diagnosis_infers_type_and_persists_judgement() {
    let (app, store, token) = app_with_token().await;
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

    // 未给 fault_type：按 A 端波形判定为闪络，并随故障记录落库判定依据。
    let (status, body) = send(
        app.clone(),
        "POST",
        "/api/v2/diagnosis/jobs",
        Some(&token),
        Some(json!({
            "line_id": "line-a",
            "line_length_km": 100.0,
            "wave_speed_km_per_ms": 0.3,
            "endpoint_a_wave": "wave-a",
            "endpoint_b_wave": "wave-b",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "body={body}");
    assert_eq!(body["fault_type"], "闪络");
    assert_eq!(body["type_judgement"]["source"], "rules");
    assert_eq!(body["type_judgement"]["confidence"], 0.6);
    let record_id = body["record_id"].as_str().unwrap().to_string();

    // 故障详情回读判定依据。
    let (status, detail) = send(
        app.clone(),
        "GET",
        &format!("/api/v2/faults/{record_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={detail}");
    assert_eq!(detail["type_judgement"]["label"], "闪络");
    assert_eq!(detail["type_judgement"]["source"], "rules");
    assert!(detail["type_judgement"]["evidence"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item.as_str().unwrap().contains("脉宽占比")));

    // 显式给类型：以调用方为准，不写规则判定。
    let (status, body) = send(
        app.clone(),
        "POST",
        "/api/v2/diagnosis/jobs",
        Some(&token),
        Some(json!({
            "line_id": "line-a",
            "line_length_km": 100.0,
            "wave_speed_km_per_ms": 0.3,
            "endpoint_a_wave": "wave-a",
            "endpoint_b_wave": "wave-b",
            "fault_type": "单相接地",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "body={body}");
    assert_eq!(body["fault_type"], "单相接地");
    assert!(body["type_judgement"].is_null());
    let caller_record = body["record_id"].as_str().unwrap().to_string();
    let (status, detail) = send(
        app.clone(),
        "GET",
        &format!("/api/v2/faults/{caller_record}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(detail["type_judgement"].is_null());
}
