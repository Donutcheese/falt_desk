//! 需求④「设备总览」的契约回归：`GET /api/v2/devices/overview`。
//!
//! 覆盖：三态（在线 / 离线 / 未知）按 `device_presence` 与阈值算出，从未上报单列未知不并进离线；
//! 遥测取工况上报的最新值、没上报的量测不补 0；筛选与分页只影响返回行、不改全局统计；
//! 未登录 401、只有 waves.read 的账号 403。

use api::{platform_log::PlatformLogWriter, router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use domain::Principal;
use http_body_util::BodyExt;
use persistence::Store;
use serde_json::{json, Value};
use tower::ServiceExt;

const GATEWAY_TOKEN: &str = "gateway-token";

struct Harness {
    app: axum::Router,
    admin: String,
    waves_only: String,
    store: Store,
}

async fn harness() -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.into_path().join("devices-overview.sqlite");
    let store = Store::connect(&path).await.unwrap();
    store.bootstrap_admin("admin", "nari").await.unwrap();
    let admin_principal = store.authenticate("admin", "nari").await.unwrap().unwrap();
    let token_file = api::gateway_token_path(&path);
    std::fs::write(&token_file, GATEWAY_TOKEN).unwrap();
    let state = AppState::from_env(store.clone(), &path, PlatformLogWriter::open(&path).unwrap());
    let admin_user_id = admin_principal.user_id;
    let admin = state.sessions.issue_session(admin_principal).unwrap();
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
        store,
    }
}

async fn get(app: axum::Router, uri: &str, token: Option<&str>) -> (StatusCode, Value) {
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

async fn post_working_status(app: axum::Router, body: Value) -> StatusCode {
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v2/internal/device-working-status")
                .header("content-type", "application/json")
                .header("x-gateway-token", GATEWAY_TOKEN)
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    response.status()
}

/// 造三台装置：DEV-ONLINE（刚上报工况）、DEV-OFFLINE（上报过但很久以前）、DEV-UNKNOWN（只在台账里）。
async fn seed(harness: &Harness) {
    for (device_id, line_id, line_name) in [
        ("DEV-ONLINE", "LINE-A", "铁调甲线"),
        ("DEV-OFFLINE", "LINE-B", "铁调乙线"),
        ("DEV-UNKNOWN", "LINE-C", "铁调丙线"),
    ] {
        harness
            .store
            .upsert_generic(
                "device_communications",
                device_id,
                &json!({"device_id": device_id, "line_id": line_id, "line_name": line_name}),
            )
            .await
            .unwrap();
    }

    // 在线：真实走一遍内部上报接口（顺带覆盖「收到工况即刷新在线证据」这条接线）。
    let status = post_working_status(
        harness.app.clone(),
        json!({"reports": [{
            "device_id": "DEV-ONLINE",
            "records": [{
                "clock": "2026-10-22 10:00:00.000",
                "power_source": 1,
                "battery_mv": 12_300,
                "temperature_c": 275,
                "current_a": 41,
            }],
        }]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "工况上报应被接受");

    // 离线：把证据时间放到很久以前（阈值默认 180 秒）。
    harness
        .store
        .touch_device_presence(
            &["DEV-OFFLINE".to_string()],
            "working_status",
            Some("g30"),
            "2020-01-01T00:00:00Z",
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn overview_reports_three_states_and_latest_telemetry() {
    let harness = harness().await;
    seed(&harness).await;

    let (status, body) = get(
        harness.app.clone(),
        "/api/v2/devices/overview",
        Some(&harness.admin),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    assert_eq!(body["counts"]["online"], 1, "{body}");
    assert_eq!(body["counts"]["offline"], 1, "{body}");
    assert_eq!(body["counts"]["unknown"], 1, "{body}");
    assert_eq!(body["counts"]["total"], 3, "{body}");
    assert_eq!(body["timeout_seconds"], 180, "默认阈值应为 180 秒");
    assert_eq!(body["filtered_total"], 3);

    let records = body["records"].as_array().unwrap();
    assert_eq!(records.len(), 3);
    let ids: Vec<&str> = records
        .iter()
        .map(|row| row["device_id"].as_str().unwrap())
        .collect();
    // 列表按 device_id 升序稳定排序（计数在 counts 里，不靠行序表达）。
    assert_eq!(ids, vec!["DEV-OFFLINE", "DEV-ONLINE", "DEV-UNKNOWN"]);

    // 离线：有证据但超时。
    assert_eq!(records[0]["state"], "offline");
    assert_eq!(records[0]["line_name"], "铁调乙线");
    assert_eq!(records[0]["last_seen_at"], "2020-01-01T00:00:00Z");
    assert!(records[0]["age_seconds"].as_i64().unwrap() > 180);

    // 在线：台账线路名 + 遥测最新值 + 有年龄。
    assert_eq!(records[1]["state"], "online");
    assert_eq!(records[1]["line_name"], "铁调甲线");
    assert_eq!(records[1]["last_evidence"], "working_status");
    assert_eq!(records[1]["telemetry"]["current_a"], 41);
    assert_eq!(records[1]["telemetry"]["battery_mv"], 12_300);
    assert!(
        records[1]["age_seconds"].as_i64().unwrap() < 180,
        "刚上报的装置年龄应很小：{}",
        records[1]["age_seconds"]
    );

    // 未知：从未上报，last_seen_at 为 null，且不被并进离线。
    assert_eq!(records[2]["state"], "unknown");
    assert!(records[2]["last_seen_at"].is_null());
    assert!(records[2]["telemetry"].is_null());

    // 口径里必须写明「没有工频电压字段」与「未知不合并」。
    let caliber = body["caliber"].as_str().unwrap();
    assert!(caliber.contains("从未上报"), "{caliber}");
    assert!(caliber.contains("不合并"), "{caliber}");
    assert!(caliber.contains("工频电压"), "{caliber}");
}

#[tokio::test]
async fn overview_filters_and_pages_without_hiding_global_counts() {
    let harness = harness().await;
    seed(&harness).await;
    let token = harness.admin.clone();

    // 按状态筛：只回 1 行，但全局统计仍是三态各 1。
    let (status, body) = get(
        harness.app.clone(),
        "/api/v2/devices/overview?state=offline",
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["filtered_total"], 1, "{body}");
    assert_eq!(body["records"].as_array().unwrap().len(), 1);
    assert_eq!(body["records"][0]["device_id"], "DEV-OFFLINE");
    assert_eq!(body["counts"]["online"], 1);
    assert_eq!(body["counts"]["total"], 3);

    // 按关键字筛：命中的是线路编号（大小写不敏感）。
    let (status, body) = get(
        harness.app.clone(),
        "/api/v2/devices/overview?keyword=line-b",
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["records"].as_array().unwrap().len(), 1, "{body}");
    assert_eq!(body["records"][0]["device_id"], "DEV-OFFLINE");

    // 分页：offset=1&limit=1 取第二条，filtered_total 仍是 3。
    let (status, body) = get(
        harness.app.clone(),
        "/api/v2/devices/overview?offset=1&limit=1",
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["offset"], 1);
    assert_eq!(body["limit"], 1);
    assert_eq!(body["filtered_total"], 3);
    let records = body["records"].as_array().unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["device_id"], "DEV-ONLINE");

    // 非法 state 值不参与过滤（不因为写错参数就返回空页）。
    let (status, body) = get(
        harness.app.clone(),
        "/api/v2/devices/overview?state=bogus",
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["filtered_total"], 3, "{body}");
}

#[tokio::test]
async fn overview_requires_login_and_devices_permission() {
    let harness = harness().await;
    seed(&harness).await;

    let (status, _) = get(harness.app.clone(), "/api/v2/devices/overview", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, body) = get(
        harness.app.clone(),
        "/api/v2/devices/overview",
        Some(&harness.waves_only),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
}
