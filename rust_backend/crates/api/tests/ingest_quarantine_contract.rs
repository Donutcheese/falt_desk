//! docx 817 段 228「数据入库容错」的契约回归。
//!
//! 覆盖：明显异常的报文（样点为空、采样率非法）不进正式波形表、单独留存标记并返回 202；
//! 正常报文照常入库；异常清单可查询、健康检查暴露待核查数；未登录不能查留存清单。

use api::{platform_log::PlatformLogWriter, router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use persistence::Store;
use serde_json::{json, Value};
use tower::ServiceExt;

async fn app_with_token() -> (axum::Router, String) {
    let dir = tempfile::tempdir().unwrap();
    let path = {
        let keep = dir.into_path();
        keep.join("quarantine.sqlite")
    };
    let store = Store::connect(&path).await.unwrap();
    let password = uuid::Uuid::new_v4().to_string();
    store.bootstrap_admin("admin", &password).await.unwrap();
    let principal = store.authenticate("admin", &password).await.unwrap().unwrap();
    let token_file = api::gateway_token_path(&path);
    std::fs::write(&token_file, "gateway-token").unwrap();
    let state = AppState::from_env(store.clone(), &path, PlatformLogWriter::open(&path).unwrap());
    let token = state.sessions.issue_session(principal).unwrap();
    (router(state), token)
}

fn wave_body(key: &str, samples: Value, sample_rate_hz: Value) -> Value {
    json!({
        "device_id": "dev-quarantine",
        "packet_type": 0,
        "encoding": "i16_be_single",
        "samples": samples,
        "sample_rate_hz": sample_rate_hz,
        "ratio_u32": 1,
        "gps_valid": true,
        "clock_text": "2026-10-19T11:00:01.100",
        "idempotency_key": key
    })
}

async fn post_wave(app: axum::Router, body: Value) -> (StatusCode, Value) {
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/internal/waves")
                .header("x-gateway-token", "gateway-token")
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

async fn send(app: axum::Router, uri: &str, token: Option<&str>) -> (StatusCode, Value) {
    let mut builder = Request::builder().uri(uri);
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let response = app
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

#[tokio::test]
async fn abnormal_wave_is_quarantined_and_normal_wave_still_saved() {
    let (app, token) = app_with_token().await;

    // 1. 样点为空：留存标记，返回 202，不算入库成功。
    let (status, body) = post_wave(
        app.clone(),
        wave_body("quarantine-empty", json!([]), json!(1_000_000)),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["quarantined"], json!(true));
    assert_eq!(body["accepted"], json!(false));
    assert_eq!(body["reason"], json!("empty_samples"));
    let first_id = body["quarantine_id"].as_str().unwrap().to_string();
    assert!(!first_id.is_empty());

    // 2. 采样率为 0：同样留存。
    let (status, body) = post_wave(
        app.clone(),
        wave_body("quarantine-rate", json!([1, 2, 3]), json!(0)),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["reason"], json!("invalid_sample_rate"));

    // 3. 正常报文照常入库。
    let (status, body) = post_wave(
        app.clone(),
        wave_body("quarantine-ok", json!([1, -2, 32767, -32768, 30000, -30000, 5, -5]), json!(1_000_000)),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    // 4. 正式波形表只有正常那条。
    let (status, body) = send(app.clone(), "/api/v2/waves?limit=5", Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["total"], json!(1), "{body}");

    // 5. 异常留存清单可查，字段齐全。
    let (status, body) = send(
        app.clone(),
        "/api/v2/ingest/quarantine?limit=10",
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], json!(2));
    let records = body["records"].as_array().unwrap();
    let empty = records
        .iter()
        .find(|row| row["reason"] == json!("empty_samples"))
        .expect("缺少样点为空的留存记录");
    assert_eq!(empty["quarantine_id"], json!(first_id));
    assert_eq!(empty["device_id"], json!("dev-quarantine"));
    assert_eq!(empty["sample_count"], json!(0));
    assert_eq!(empty["status"], json!("pending"));
    assert!(body["caliber"].as_str().unwrap().contains("留存"));

    // 6. 健康检查暴露待核查数。
    let (status, body) = send(app.clone(), "/api/v1/health", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["quarantine"]["pending"], json!(2), "{body}");
    assert_eq!(body["quarantine"]["available"], json!(true));

    // 7. 未登录不能查留存清单。
    let (status, _) = send(app, "/api/v2/ingest/quarantine", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}
