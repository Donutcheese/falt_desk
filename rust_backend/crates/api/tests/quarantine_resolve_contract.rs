//! docx 817 段 228「数据入库容错」的处置闭环契约回归。
//!
//! 覆盖：异常留存可以补录（按留存样点生成正式波形）或丢弃（只改状态）；
//! 处置是终态动作、一条只能处置一次；空样点不能补录；清单可按状态过滤；
//! 处置后健康检查的待核查数归零；未登录不能处置。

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
        keep.join("quarantine_resolve.sqlite")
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
        "device_id": "dev-resolve",
        "packet_type": 0,
        "encoding": "i16_be_single",
        "samples": samples,
        "sample_rate_hz": sample_rate_hz,
        "ratio_u32": 1,
        "gps_valid": true,
        "clock_text": "2026-10-19T12:00:00.100",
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

async fn post_json(
    app: axum::Router,
    uri: &str,
    token: Option<&str>,
    body: Value,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method("POST")
        .uri(uri)
        .header("content-type", "application/json");
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let response = app
        .oneshot(builder.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

#[tokio::test]
async fn quarantine_can_be_replayed_or_discarded_once() {
    let (app, token) = app_with_token().await;

    // 1. 造两条异常留存：样点为空、采样率为 0。
    let (status, body) = post_wave(
        app.clone(),
        wave_body("resolve-empty", json!([]), json!(1_000_000)),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let empty_id = body["quarantine_id"].as_str().unwrap().to_string();

    let (status, body) = post_wave(
        app.clone(),
        wave_body("resolve-rate", json!([5, -6, 7, -8]), json!(0)),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["reason"], json!("invalid_sample_rate"));
    let rate_id = body["quarantine_id"].as_str().unwrap().to_string();

    let (status, body) = send(
        app.clone(),
        "/api/v2/ingest/quarantine?limit=10&status=pending",
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], json!(2));

    // 2. 空样点不可补录。
    let (status, body) = post_json(
        app.clone(),
        &format!("/api/v2/ingest/quarantine/{empty_id}/resolve"),
        Some(&token),
        json!({"action": "replay", "sample_rate_hz": 1_000_000}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], json!("empty_samples_not_replayable"));

    // 3. 采样率非法的留存可以人工给出采样率后补录。
    let (status, body) = post_json(
        app.clone(),
        &format!("/api/v2/ingest/quarantine/{rate_id}/resolve"),
        Some(&token),
        json!({"action": "replay", "sample_rate_hz": 2_000_000, "note": "人工核对采样率"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], json!("replayed"));
    let wave_id = body["wave_id"].as_str().expect("补录应返回波形 ID").to_string();
    assert!(!wave_id.is_empty());
    assert_eq!(body["action"], json!("replay"));

    // 4. 补录生成的波形按留存样点入库，采样率来源标明人工补录。
    let (status, body) = send(app.clone(), "/api/v2/waves?limit=5", Some(&token)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], json!(1), "{body}");
    let wave = &body["records"][0];
    assert_eq!(wave["wave_id"], json!(wave_id));
    assert_eq!(wave["device_id"], json!("dev-resolve"));
    assert_eq!(wave["sample_count"], json!(4));
    assert_eq!(wave["sample_rate_source"], json!("manual_replay"));

    // 5. 空样点那条确认丢弃。
    let (status, body) = post_json(
        app.clone(),
        &format!("/api/v2/ingest/quarantine/{empty_id}/resolve"),
        Some(&token),
        json!({"action": "discard", "note": "装置未重发，只能丢弃"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], json!("discarded"));

    // 6. 重复处置被拒（终态动作）。
    let (status, body) = post_json(
        app.clone(),
        &format!("/api/v2/ingest/quarantine/{empty_id}/resolve"),
        Some(&token),
        json!({"action": "discard"}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], json!("already_resolved"));

    // 7. 不支持的处置动作与不存在的留存。
    let (status, body) = post_json(
        app.clone(),
        &format!("/api/v2/ingest/quarantine/{rate_id}/resolve"),
        Some(&token),
        json!({"action": "delete"}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], json!("unsupported_action"));

    let (status, body) = post_json(
        app.clone(),
        "/api/v2/ingest/quarantine/no-such-id/resolve",
        Some(&token),
        json!({"action": "discard"}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["code"], json!("quarantine_not_found"));

    // 8. 状态过滤与非法状态。
    let (status, body) = send(
        app.clone(),
        "/api/v2/ingest/quarantine?status=replayed",
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], json!(1));
    assert_eq!(body["records"][0]["replay_wave_id"], json!(wave_id));
    assert_eq!(body["records"][0]["resolved_action"], json!("replay"));

    let (status, body) = send(
        app.clone(),
        "/api/v2/ingest/quarantine?status=discarded",
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], json!(1));
    assert_eq!(body["records"][0]["resolved_by"], json!("admin"));

    let (status, body) = send(
        app.clone(),
        "/api/v2/ingest/quarantine?status=bogus",
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], json!("unknown_status"));

    // 9. 全部处置完，待核查数归零，处置动作进审计。
    let (status, body) = send(app.clone(), "/api/v1/health", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["quarantine"]["pending"], json!(0), "{body}");

    let (status, body) = send(
        app.clone(),
        "/api/v2/audit-logs?action=quarantine.resolve&limit=10",
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], json!(2), "{body}");

    // 10. 未登录不能处置。
    let (status, _) = post_json(
        app,
        &format!("/api/v2/ingest/quarantine/{rate_id}/resolve"),
        None,
        json!({"action": "discard"}),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}
