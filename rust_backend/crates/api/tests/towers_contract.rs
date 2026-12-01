//! 杆塔台账与故障区间定位契约回归（docx 817 §4.3 段 88）。
//!
//! 断言口径：台账按线路整线覆盖写入、严格递增校验；诊断给出「距 A 端」后换算区间并落库，
//! 故障详情可回读区间；台账缺失时明确 404 而不是返回猜测值。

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
        keep.join("towers.sqlite")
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
}

async fn send(app: axum::Router, method: &str, path: &str, token: Option<&str>, payload: Option<Value>) -> (StatusCode, Value) {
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

fn ledger(towers: Vec<Value>) -> Value {
    json!({"line_length_km": 100.0, "towers": towers})
}

fn tower(tower_no: i64, distance_km: f64) -> Value {
    json!({"tower_no": tower_no, "name": format!("{tower_no}#"), "distance_km": distance_km})
}

#[tokio::test]
async fn tower_ledger_crud_and_span_lookup() {
    let (app, store, token) = app_with_token().await;

    // 未登录一律 401。
    let (status, _) = send(app.clone(), "GET", "/api/v2/lines/line-1/towers", None, Some(json!({}))).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // 台账缺失时 404，不做插值猜测。
    let (status, body) = send(app.clone(), "GET", "/api/v2/lines/line-1/span?distance_km=20", Some(&token), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "body={body}");
    assert_eq!(body["code"], "no_tower_ledger");

    // 整线覆盖写入。
    let (status, body) = send(
        app.clone(),
        "PUT",
        "/api/v2/lines/line-1/towers",
        Some(&token),
        Some(ledger(vec![
            tower(1, 0.0),
            tower(2, 20.0),
            tower(3, 40.0),
            tower(4, 60.0),
            tower(5, 80.0),
            tower(6, 100.0),
        ])),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    assert_eq!(body["total"], 6);

    // 读取按距 A 端升序。
    let (status, body) = send(app.clone(), "GET", "/api/v2/lines/line-1/towers", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["towers"].as_array().unwrap().len(), 6);
    assert_eq!(body["towers"][1]["tower_no"], 2);
    assert_eq!(body["towers"][1]["distance_km"], 20.0);

    // 落点正好在 2# 塔：区间 2#—3#，偏移 0。
    let (status, body) = send(
        app.clone(),
        "GET",
        "/api/v2/lines/line-1/span?distance_km=20",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    assert_eq!(body["span"]["label"], "2#—3#");
    assert_eq!(body["span"]["from_tower"], 2);
    assert_eq!(body["span"]["to_tower"], 3);
    assert_eq!(body["span"]["offset_km"], 0.0);
    assert_eq!(body["span"]["span_km"], 20.0);

    // 区间内偏移：32.5 km 落在 2#—3#（2# 在 20 km、3# 在 40 km），偏移 12.5。
    let (status, body) = send(
        app.clone(),
        "GET",
        "/api/v2/lines/line-1/span?distance_km=32.5",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    assert_eq!(body["span"]["label"], "2#—3#");
    assert_eq!(body["span"]["offset_km"], 12.5);

    // 越界距离（超出末塔）明确标注「末塔之后」。
    let (status, body) = send(
        app.clone(),
        "GET",
        "/api/v2/lines/line-1/span?distance_km=120",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    assert!(body["span"]["to_tower"].is_null());
    assert_eq!(body["span"]["label"], "6#之后");

    // 非法台账：重复杆塔号 + 距离不递增 → 422 且逐条定位。
    let (status, body) = send(
        app.clone(),
        "PUT",
        "/api/v2/lines/line-1/towers",
        Some(&token),
        Some(ledger(vec![tower(1, 5.0), tower(1, 5.0), tower(3, 1.0)])),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "body={body}");
    assert_eq!(body["code"], "tower_ledger_invalid");
    let issues = body["issues"].as_array().expect("issues");
    assert!(issues.iter().any(|issue| issue["message"].as_str().unwrap().contains("重复")));
    assert!(issues.iter().any(|issue| issue["message"].as_str().unwrap().contains("严格递增")));

    // 单基塔不足以定位区间。
    let (status, body) = send(
        app.clone(),
        "PUT",
        "/api/v2/lines/line-1/towers",
        Some(&token),
        Some(ledger(vec![tower(1, 0.0)])),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "body={body}");

    // 覆盖写入会整线替换（前面失败没有写入，这里仍是 6 基）。
    let (_, body) = send(app.clone(), "GET", "/api/v2/lines/line-1/towers", Some(&token), None).await;
    assert_eq!(body["total"], 6);

    // 删除单塔 + 重复删除 404。
    let (status, _) = send(app.clone(), "DELETE", "/api/v2/lines/line-1/towers/3", Some(&token), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, body) = send(app.clone(), "DELETE", "/api/v2/lines/line-1/towers/3", Some(&token), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["code"], "tower_not_found");

    // 审计留痕。
    let audits = store.list_audit(50).await.unwrap();
    let actions: Vec<&str> = audits
        .iter()
        .filter_map(|record| record.get("action").and_then(|value| value.as_str()))
        .collect();
    assert!(actions.contains(&"tower.replace"), "actions={actions:?}");
    assert!(actions.contains(&"tower.delete"), "actions={actions:?}");
}

#[tokio::test]
async fn diagnosis_returns_span_and_persists_it_on_fault() {
    let (app, store, token) = app_with_token().await;
    seed_waves(&store).await;

    let (status, body) = send(
        app.clone(),
        "PUT",
        "/api/v2/lines/line-1/towers",
        Some(&token),
        Some(ledger(vec![
            tower(1, 0.0),
            tower(2, 20.0),
            tower(3, 40.0),
            tower(4, 60.0),
            tower(5, 80.0),
            tower(6, 100.0),
        ])),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={body}");

    // 双端诊断：L=100km、v=0.3km/ms、t_b - t_a = -200ms → 距 A 端 (100 + 0.3*(-200))/2 = 20 km。
    let (status, body) = send(
        app.clone(),
        "POST",
        "/api/v2/diagnosis/jobs",
        Some(&token),
        Some(json!({
            "line_id": "line-1",
            "line_name": "固原—银川 220kV",
            "line_length_km": 100.0,
            "wave_speed_km_per_ms": 0.3,
            "endpoint_a_wave": "wave-a",
            "endpoint_b_wave": "wave-b",
            "fault_type": "单相接地"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "body={body}");
    assert_eq!(body["status"], "succeeded");
    assert_eq!(body["distance_from_a_km"], 20.0);
    assert_eq!(body["span"]["label"], "2#—3#", "body={body}");
    assert_eq!(body["span"]["from_tower"], 2);
    assert_eq!(body["span"]["offset_km"], 0.0);
    let record_id = body["record_id"].as_str().expect("record_id").to_string();

    // 故障详情回读区间。
    let (status, detail) = send(
        app.clone(),
        "GET",
        &format!("/api/v2/faults/{record_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "detail={detail}");
    assert_eq!(detail["span"]["label"], "2#—3#");
    assert_eq!(detail["span"]["record_id"], record_id);
}

#[tokio::test]
async fn diagnosis_without_tower_ledger_returns_null_span() {
    let (app, store, token) = app_with_token().await;
    seed_waves(&store).await;

    let (status, body) = send(
        app.clone(),
        "POST",
        "/api/v2/diagnosis/jobs",
        Some(&token),
        Some(json!({
            "line_id": "line-1",
            "line_length_km": 100.0,
            "wave_speed_km_per_ms": 0.3,
            "endpoint_a_wave": "wave-a",
            "endpoint_b_wave": "wave-b"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "body={body}");
    assert_eq!(body["status"], "succeeded");
    assert!(body["span"].is_null(), "台账缺失时不应编造区间：{body}");
}
