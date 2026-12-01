//! docx 817 段 234「批量入库」的契约回归。
//!
//! 覆盖：一次请求提交多条装置波形；正常波形写入正式表、明显异常波形留存标记、逐条返回结局；
//! 空批次与超上限批次 422；缺网关令牌 401；批量入库同样计入延迟观测。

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
        keep.join("waves-batch.sqlite")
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

fn wave_record(key: &str, samples: Value, sample_rate_hz: Value, sent_at: Option<&str>) -> Value {
    let mut record = json!({
        "device_id": "dev-batch",
        "packet_type": 1,
        "encoding": "i16_be_single",
        "samples": samples,
        "sample_rate_hz": sample_rate_hz,
        "ratio_u32": 1,
        "gps_valid": true,
        "clock_text": "2026-10-19T11:00:01.100",
        "idempotency_key": key
    });
    if let Some(sent_at) = sent_at {
        record["sent_at"] = json!(sent_at);
    }
    record
}

async fn post_batch(app: axum::Router, body: Value, token: Option<&str>) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method("POST")
        .uri("/api/v1/internal/waves/batch")
        .header("content-type", "application/json");
    if let Some(token) = token {
        builder = builder.header("x-gateway-token", token);
    }
    let response = app
        .oneshot(builder.body(Body::from(body.to_string())).unwrap())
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
async fn batch_registers_waves_and_reports_each_outcome() {
    let (app, token) = app_with_token().await;

    let sent_at = chrono::Utc::now().to_rfc3339();
    let batch = json!({
        "records": [
            wave_record("batch-good-1", json!([12, -7, 33, 4, -11, 20, -3, 9]), json!(1_000_000.0), Some(sent_at.as_str())),
            wave_record("batch-empty", json!([]), json!(1_000_000.0), None),
            wave_record("batch-bad-rate", json!([1, 2, 3]), json!(0.0), None),
        ]
    });
    let (status, body) = post_batch(app.clone(), batch.clone(), Some("gateway-token")).await;
    assert_eq!(status, StatusCode::OK, "批量入库应 200：{body}");
    assert_eq!(body["accepted"], 1, "一条正常波形应写入：{body}");
    assert_eq!(body["quarantined"], 2, "两条异常波形应留存：{body}");
    assert_eq!(body["rejected"], 0, "没有其它错误：{body}");
    assert_eq!(body["total"], 3);
    assert!(
        body["caliber"]
            .as_str()
            .unwrap()
            .contains("批量入库逐条处理"),
        "口径应说明逐条处理：{body}"
    );

    let results = body["results"].as_array().expect("results 应是数组");
    assert_eq!(results.len(), 3);
    assert_eq!(results[0]["index"], 0);
    assert_eq!(results[0]["outcome"], "created");
    assert!(results[0]["wave_id"].as_str().is_some(), "{body}");
    assert_eq!(results[1]["outcome"], "quarantined");
    assert_eq!(results[1]["reason"], "empty_samples");
    assert!(results[1]["quarantine_id"].as_str().is_some(), "{body}");
    assert_eq!(results[2]["outcome"], "quarantined");
    assert_eq!(results[2]["reason"], "invalid_sample_rate");

    // 正式波形表只多一条；异常留存清单两条；健康检查同步。
    let (status, waves) = send(app.clone(), "/api/v2/waves?limit=10", Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(waves["total"], 1, "异常报文不应进正式波形表：{waves}");

    let (status, quarantine) = send(app.clone(), "/api/v2/ingest/quarantine?limit=10", Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(quarantine["total"], 2, "两条异常应可查：{quarantine}");

    let (status, health) = send(app.clone(), "/api/v1/health", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(health["quarantine"]["pending"], 2);
    assert!(
        health["latency"]["process"]["samples"].as_u64().unwrap_or(0) >= 3,
        "批量入库逐条都要记处理耗时：{health}"
    );
    assert!(
        health["latency"]["upload"]["samples"].as_u64().unwrap_or(0) >= 1,
        "带去 sent_at 的记录要记上报延迟：{health}"
    );

    // 同一批重传：波形靠 idempotency_key 不重复，异常留存也不能重复（docx 段 234）。
    let (status, replay) = post_batch(app.clone(), batch, Some("gateway-token")).await;
    assert_eq!(status, StatusCode::OK, "重传应 200：{replay}");
    assert_eq!(replay["created"], 1, "重传不应新建波形：{replay}");
    assert_eq!(replay["quarantined"], 2, "重传仍是两条留存结局：{replay}");
    let (status, waves_again) = send(app.clone(), "/api/v2/waves?limit=10", Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(waves_again["total"], 1, "重传不应多出波形：{waves_again}");
    let (status, quarantine_again) =
        send(app, "/api/v2/ingest/quarantine?limit=10", Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        quarantine_again["total"], 2,
        "重传不应多出异常留存：{quarantine_again}"
    );
}

#[tokio::test]
async fn batch_rejects_empty_and_oversized_payloads() {
    let (app, _token) = app_with_token().await;

    let (status, body) = post_batch(app.clone(), json!({"records": []}), Some("gateway-token")).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(body.to_string().contains("至少一条"), "{body}");

    let records: Vec<Value> = (0..21)
        .map(|index| wave_record(&format!("batch-over-{index}"), json!([1, 2, 3, 4, 5, 6, 7, 8]), json!(1_000_000.0), None))
        .collect();
    let (status, body) = post_batch(app, json!({"records": records}), Some("gateway-token")).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(body.to_string().contains("最多 20 条"), "{body}");
}

#[tokio::test]
async fn batch_requires_gateway_token() {
    let (app, _token) = app_with_token().await;
    let body = json!({"records": [wave_record("batch-no-token", json!([1, 2, 3, 4, 5, 6, 7, 8]), json!(1_000_000.0), None)]});
    let (status, payload) = post_batch(app, body, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{payload}");
}
