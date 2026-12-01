//! docx 817 段 39「装置上送线路电流、电池状态、设备状态 → 实时库」的契约回归。
//!
//! 覆盖：采集端带网关令牌上报工况落实时库；同一台装置只保留最新一条；
//! 5.2.4 兼容视图的「装置工频电流值」能读到值而隐患电流仍为 NULL；
//! 缺字段/空批被拒；未上报装置 404；查询需要 `realtime.read` 权限。

use api::{platform_log::PlatformLogWriter, router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use domain::Principal;
use http_body_util::BodyExt;
use persistence::Store;
use serde_json::{json, Value};
use tower::ServiceExt;

struct Harness {
    app: axum::Router,
    admin: String,
    waves_only: String,
}

async fn harness() -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.into_path().join("working-status.sqlite");
    let store = Store::connect(&path).await.unwrap();
    store.bootstrap_admin("admin", "nari").await.unwrap();
    let admin_principal = store.authenticate("admin", "nari").await.unwrap().unwrap();
    // 内部上报接口只认网关令牌，测试里固定成已知值。
    let token_file = api::gateway_token_path(&path);
    std::fs::write(&token_file, "gateway-token").unwrap();
    let state = AppState::from_env(store, &path, PlatformLogWriter::open(&path).unwrap());
    let admin_user_id = admin_principal.user_id;
    let admin = state.sessions.issue_session(admin_principal).unwrap();
    // 只给波形读权限的账号：实时库要 realtime.read，所以必须 403。
    let waves_only = state
        .sessions
        .issue_session(Principal {
            subject: "viewer".into(),
            user_id: admin_user_id,
            roles: Vec::new(),
            permissions: vec!["waves.read".into()],
        })
        .unwrap();
    Harness {
        app: router(state),
        admin,
        waves_only,
    }
}

async fn post_status(app: axum::Router, body: Value, token: Option<&str>) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method("POST")
        .uri("/api/v2/internal/device-working-status")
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

fn record(clock: &str, current_a: i64, battery_mv: i64) -> Value {
    json!({
        "clock": clock,
        "power_source": 1,
        "battery_mv": battery_mv,
        "temperature_c": 275,
        "current_a": current_a,
    })
}

fn report(device_id: &str, records: Vec<Value>) -> Value {
    json!({"device_id": device_id, "records": records})
}

#[tokio::test]
async fn working_status_lands_in_the_realtime_store_and_keeps_only_the_latest() {
    let harness = harness().await;
    let app = harness.app;
    let token = harness.admin;

    // 1. 没带网关令牌不能上报。
    let (status, body) = post_status(
        app.clone(),
        json!({"reports": [report("DEV-1", vec![record("2026-10-19 11:00:00.000", 41, 12_300)])]}),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");

    // 2. 带令牌上报：一批里同一台装置两条，实时库只留最后一条。
    let (status, body) = post_status(
        app.clone(),
        json!({"reports": [report(
            "DEV-1",
            vec![
                record("2026-10-19 11:00:00.000", 41, 12_300),
                record("2026-10-19 11:05:00.000", 40, 12_200),
            ],
        )]}),
        Some("gateway-token"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["accepted"], 1);
    assert_eq!(body["devices"][0], "DEV-1");

    // 3. 再上报一次新的：覆盖成最新值，不追加第二行。
    let (status, _) = post_status(
        app.clone(),
        json!({"reports": [report("DEV-1", vec![record("2026-10-19 11:10:00.000", 39, 12_100)])]}),
        Some("gateway-token"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, body) = send(
        app.clone(),
        "/api/v2/realtime/device-statuses",
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let records = body["records"].as_array().unwrap();
    assert_eq!(records.len(), 1, "实时库每台装置只留一行：{body}");
    assert_eq!(records[0]["device_id"], "DEV-1");
    assert_eq!(records[0]["clock"], "2026-10-19 11:10:00.000");
    assert_eq!(records[0]["current_a"], 39);
    assert_eq!(records[0]["battery_mv"], 12_100);
    assert_eq!(records[0]["power_source"], 1);
    assert_eq!(records[0]["temperature_c"], 275);
    assert!(body["caliber"].as_str().unwrap().contains("最新一次工况上报"));

    // 4. 单台查询走同一份数据。
    let (status, body) = send(
        app.clone(),
        "/api/v2/realtime/device-statuses/DEV-1",
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["current_a"], 39);

    // 5. docx 5.2.4 兼容视图的「装置工频电流值」来自实时库，隐患电流仍是 NULL。
    let (status, body) = send(
        app.clone(),
        "/api/v2/compat/docx-tables/device_statuses/rows?limit=5",
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let rows = body["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{body}");
    assert_eq!(rows[0]["装置工频电流值"], "39.0");
    assert_eq!(rows[0]["装置隐患电流值"], Value::Null);
}

#[tokio::test]
async fn missing_fields_and_empty_batches_are_rejected_with_machine_codes() {
    let harness = harness().await;
    let app = harness.app;

    let (status, body) = post_status(app.clone(), json!({"reports": []}), Some("gateway-token")).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["code"], "empty_batch");

    let (status, body) = post_status(
        app.clone(),
        json!({"reports": [report("DEV-1", vec![])]}),
        Some("gateway-token"),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["code"], "invalid_working_status");

    // 缺 current_a：量测缺失和「量到 0」不是一回事，必须拒。
    let (status, body) = post_status(
        app.clone(),
        json!({"reports": [report("DEV-1", vec![json!({
            "clock": "2026-10-19 11:00:00.000",
            "power_source": 1,
            "battery_mv": 12_300,
            "temperature_c": 275,
        })])]}),
        Some("gateway-token"),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["code"], "invalid_working_status");
    assert!(body["message"].as_str().unwrap().contains("current_a"));

    // 缺 device_id：不猜归属。
    let (status, body) = post_status(
        app.clone(),
        json!({"reports": [{"records": [record("2026-10-19 11:00:00.000", 41, 12_300)]}]}),
        Some("gateway-token"),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["code"], "invalid_working_status");
}

#[tokio::test]
async fn unknown_device_is_404_and_reads_require_realtime_permission() {
    let harness = harness().await;
    let app = harness.app;

    let (status, body) = send(
        app.clone(),
        "/api/v2/realtime/device-statuses/UNKNOWN",
        Some(&harness.admin),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["code"], "device_status_not_found");

    // 未登录：401。
    let (status, _) = send(app.clone(), "/api/v2/realtime/device-statuses", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // 只有 waves.read 的账号：403（实时库是独立权限）。
    let (status, body) = send(
        app.clone(),
        "/api/v2/realtime/device-statuses",
        Some(&harness.waves_only),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
}
