//! docx §4.2 参数库契约回归。
//!
//! 覆盖：参数版本留痕（create/update/rollback/delete）、参数校验（越界/阈值倒置）、
//! 只读表拒绝、批量导入（dry-run 与落库）、CSV/JSON 导出、未登录拒绝。

use api::{platform_log::PlatformLogWriter, router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use persistence::Store;
use serde_json::{json, Value};
use tower::ServiceExt;

async fn app_with_token() -> (axum::Router, Store, String) {
    let dir = tempfile::tempdir().unwrap();
    let path = {
        let keep = dir.into_path();
        keep.join("params.sqlite")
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

async fn send_csv(app: axum::Router, uri: &str, token: &str) -> (StatusCode, String, Option<String>) {
    let request = Request::builder()
        .method("GET")
        .uri(uri)
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let response = app.oneshot(request).await.unwrap();
    let status = response.status();
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8_lossy(&bytes).to_string(), content_type)
}

fn comm_record(device_id: &str, voltage: i64) -> Value {
    json!({
        "device_id": device_id,
        "device_name": "测试装置",
        "heartbeat_interval_s": 30,
        "voltage_level_kv": voltage,
        "rated_current_a": 600,
        "traveling_wave_sample_mhz": 10,
        "power_frequency_sample_khz": 20,
        "traveling_wave_length_ms": 2,
        "power_frequency_length_ms": 200,
        "discharge_signal_length_ms": 2,
    })
}

#[tokio::test]
async fn parameter_versions_rollback_and_validation() {
    let (app, _store, token) = app_with_token().await;

    // 新建：version=1，action=create
    let (status, body) = send(
        app.clone(),
        "PUT",
        "/api/v2/parameters/device_communications/dev-1",
        Some(&token),
        Some(json!({"record": comm_record("dev-1", 220)})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["version"], json!(1));
    assert_eq!(body["action"], json!("create"));

    // 修改：version=2，action=update
    let (status, body) = send(
        app.clone(),
        "PUT",
        "/api/v2/parameters/device_communications/dev-1",
        Some(&token),
        Some(json!({"record": comm_record("dev-1", 330)})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["version"], json!(2));
    assert_eq!(body["action"], json!("update"));

    // 版本列表按版本号倒序，带 snapshot
    let (status, body) = send(
        app.clone(),
        "GET",
        "/api/v2/parameters/device_communications/dev-1/versions",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let versions = body["versions"].as_array().unwrap();
    assert_eq!(versions.len(), 2);
    assert_eq!(versions[0]["version"], json!(2));
    assert_eq!(versions[1]["version"], json!(1));
    assert_eq!(versions[1]["snapshot"]["voltage_level_kv"], json!(220));
    assert_eq!(versions[1]["action"], json!("create"));

    // 回滚到版本 1：写回 220 并追加 rollback 版本
    let (status, body) = send(
        app.clone(),
        "POST",
        "/api/v2/parameters/device_communications/dev-1/rollback",
        Some(&token),
        Some(json!({"version": 1})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["version"], json!(3));
    assert_eq!(body["restored_from"], json!(1));
    assert_eq!(body["snapshot"]["voltage_level_kv"], json!(220));

    let (status, body) = send(
        app.clone(),
        "GET",
        "/api/v2/parameters/device_communications?limit=10",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], json!(1));
    assert_eq!(body["records"][0]["voltage_level_kv"], json!(220));

    // 越界：voltage_level_kv 上限 1200
    let (status, body) = send(
        app.clone(),
        "PUT",
        "/api/v2/parameters/device_communications/dev-1",
        Some(&token),
        Some(json!({"record": comm_record("dev-1", 5000)})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], json!("invalid_parameter"));
    assert_eq!(body["issues"][0]["field"], json!("voltage_level_kv"));
    assert_eq!(body["issues"][0]["code"], json!("out_of_range"));

    // 阈值倒置：calculation_wait_s*1000 > packaging_time_ms
    let (status, body) = send(
        app.clone(),
        "PUT",
        "/api/v2/parameters/trunks/trunk-1",
        Some(&token),
        Some(json!({"record": json!({
            "trunk_id": "trunk-1",
            "trunk_name": "测试干线",
            "device_count": 2,
            "calculation_wait_s": 1,
            "packaging_time_ms": 1000,
        })})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["issues"][0]["code"], json!("threshold_inversion"));

    // 只读表拒绝写入、未知表 404
    let (status, body) = send(
        app.clone(),
        "PUT",
        "/api/v2/parameters/device_statuses/x",
        Some(&token),
        Some(json!({"record": json!({"device_id": "x"})})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["code"], json!("readonly_table"));

    let (status, body) = send(
        app.clone(),
        "GET",
        "/api/v2/parameters/not_a_table",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["code"], json!("unknown_table"));

    // 删除留痕：先写一条 delete 快照再删
    let (status, _body) = send(
        app.clone(),
        "DELETE",
        "/api/v2/parameters/device_communications/dev-1",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, body) = send(
        app.clone(),
        "GET",
        "/api/v2/parameters/device_communications/dev-1/versions",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let versions = body["versions"].as_array().unwrap();
    assert_eq!(versions[0]["action"], json!("delete"));
    let (status, body) = send(
        app.clone(),
        "GET",
        "/api/v2/parameters/device_communications?limit=10",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], json!(0));

    // 回滚到不存在的版本
    let (status, body) = send(
        app.clone(),
        "POST",
        "/api/v2/parameters/device_communications/dev-1/rollback",
        Some(&token),
        Some(json!({"version": 99})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["code"], json!("version_not_found"));

    // 未登录
    let (status, _body) = send(
        app.clone(),
        "GET",
        "/api/v2/parameters/device_communications",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn parameter_import_export_roundtrip() {
    let (app, _store, token) = app_with_token().await;

    // 先落一条已存在记录
    let (status, body) = send(
        app.clone(),
        "PUT",
        "/api/v2/parameters/device_communications/dev-a",
        Some(&token),
        Some(json!({"record": comm_record("dev-a", 220)})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // dry-run：dev-a 更新 1 条、dev-b 新增 1 条，且不落库
    let (status, body) = send(
        app.clone(),
        "POST",
        "/api/v2/parameters/device_communications",
        Some(&token),
        Some(json!({
            "dry_run": true,
            "records": [
                {"record_key": "dev-a", "record": comm_record("dev-a", 330)},
                {"record_key": "dev-b", "record": comm_record("dev-b", 110)},
            ],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["dry_run"], json!(true));
    assert_eq!(body["created"], json!(1));
    assert_eq!(body["updated"], json!(1));
    assert_eq!(body["total"], json!(2));
    let (status, body) = send(
        app.clone(),
        "GET",
        "/api/v2/parameters/device_communications?limit=10",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], json!(1));

    // 正式导入
    let (status, body) = send(
        app.clone(),
        "POST",
        "/api/v2/parameters/device_communications",
        Some(&token),
        Some(json!({
            "records": [
                {"record_key": "dev-a", "record": comm_record("dev-a", 330)},
                {"record_key": "dev-b", "record": comm_record("dev-b", 110)},
            ],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["created"], json!(1));
    assert_eq!(body["updated"], json!(1));
    let (status, body) = send(
        app.clone(),
        "GET",
        "/api/v2/parameters/device_communications?limit=10",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], json!(2));

    // 导入里带非法记录：整批拒绝，不写入任何一条
    let (status, body) = send(
        app.clone(),
        "POST",
        "/api/v2/parameters/device_communications",
        Some(&token),
        Some(json!({
            "records": [
                {"record_key": "dev-c", "record": comm_record("dev-c", 220)},
                {"record_key": "dev-d", "record": comm_record("dev-d", 90000)},
            ],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], json!("invalid_parameter"));
    assert_eq!(body["issues"][0]["record_key"], json!("dev-d"));
    // 失败原因要能直接看到具体字段，而不是只有「校验未通过」。
    let message = body["message"].as_str().unwrap_or("");
    assert!(message.contains("dev-d.voltage_level_kv"), "{message}");
    let (status, body) = send(
        app.clone(),
        "GET",
        "/api/v2/parameters/device_communications?limit=10",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], json!(2));

    // CSV 导出：BOM + 中文/英文表头由记录键并集生成
    let (status, text, content_type) = send_csv(
        app.clone(),
        "/api/v2/parameters/device_communications?format=csv",
        &token,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert_eq!(content_type.as_deref(), Some("text/csv; charset=utf-8"));
    assert!(text.starts_with('\u{feff}'));
    let header = text.lines().next().unwrap();
    assert!(header.contains("device_id"), "{header}");
    assert!(header.contains("traveling_wave_sample_mhz"), "{header}");
    assert!(text.contains("\"dev-a\""), "{text}");
    assert!(text.contains("\"dev-b\""), "{text}");

    // JSON 导出
    let (status, body) = send(
        app.clone(),
        "GET",
        "/api/v2/parameters/device_communications?format=json",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["records"].as_array().unwrap().len(), 2);

    // 非法 format、空 records、未登录
    let (status, body) = send(
        app.clone(),
        "GET",
        "/api/v2/parameters/device_communications?format=xml",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], json!("unsupported_format"));

    let (status, body) = send(
        app.clone(),
        "POST",
        "/api/v2/parameters/device_communications",
        Some(&token),
        Some(json!({"records": []})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], json!("invalid_request"));

    let (status, _body) = send(
        app.clone(),
        "POST",
        "/api/v2/parameters/device_communications",
        None,
        Some(json!({"records": []})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}
