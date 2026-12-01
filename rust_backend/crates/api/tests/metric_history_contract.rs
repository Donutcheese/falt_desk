//! 需求①「工业级稳定性」指标采样的契约回归。
//!
//! 覆盖：历史接口要 `ops.manage`（未登录 401、只有 waves.read 403）；
//! 采样按时间正序返回、字段齐全；分钟窗口与条数上限真的生效。

use api::{platform_log::PlatformLogWriter, router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use domain::Principal;
use http_body_util::BodyExt;
use persistence::{MetricSample, Store};
use serde_json::Value;
use tower::ServiceExt;

struct Harness {
    app: axum::Router,
    admin: String,
    waves_only: String,
}

fn sample(sampled_at: String, uptime_seconds: i64) -> MetricSample {
    MetricSample {
        sampled_at,
        uptime_seconds,
        inflight: 2,
        pool_size: 3,
        pool_idle: 1,
        pool_max: 16,
        faults_total: Some(7),
        quarantine_pending: Some(0),
        latency_upload_p95_ms: Some(12.5),
        latency_process_p95_ms: None,
        timeout_total: 0,
        rejected_total: 0,
        rate_limited_total: 0,
        connections_active: 4,
        alerts_warn: 0,
        alerts_critical: 0,
    }
}

fn at(minutes_ago: i64) -> String {
    (chrono::Utc::now() - chrono::Duration::minutes(minutes_ago)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

async fn harness() -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.into_path().join("metric-history.sqlite");
    let store = Store::connect(&path).await.unwrap();
    store.bootstrap_admin("admin", "nari").await.unwrap();
    // 种三条采样：30 分钟前、10 分钟前、刚刚（顺序故意倒着插，验证返回值按时间正序）。
    store.insert_metric_sample(&sample(at(0), 3_600)).await.unwrap();
    store.insert_metric_sample(&sample(at(30), 1_800)).await.unwrap();
    store.insert_metric_sample(&sample(at(10), 2_400)).await.unwrap();
    // 两天前的一条，用来验证分钟窗口真的过滤。
    store.insert_metric_sample(&sample(at(2 * 24 * 60), 60)).await.unwrap();
    let admin_principal = store.authenticate("admin", "nari").await.unwrap().unwrap();
    let state = AppState::from_env(store, &path, PlatformLogWriter::open(&path).unwrap());
    let user_id = admin_principal.user_id;
    let admin = state.sessions.issue_session(admin_principal).unwrap();
    let waves_only = state
        .sessions
        .issue_session(Principal {
            subject: "viewer".into(),
            user_id,
            roles: Vec::new(),
            permissions: vec!["waves.read".into()],
        })
        .unwrap();
    Harness { app: router(state), admin, waves_only }
}

async fn get(app: axum::Router, uri: &str, token: Option<&str>) -> (StatusCode, Value) {
    let mut builder = Request::builder().uri(uri);
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let response = app.oneshot(builder.body(Body::empty()).unwrap()).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, body)
}

#[tokio::test]
async fn history_requires_login_and_ops_permission() {
    let harness = harness().await;
    let (status, _) = get(harness.app.clone(), "/api/v2/system/metrics/history", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = get(harness.app.clone(), "/api/v2/system/metrics/history", Some(&harness.waves_only)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn history_returns_samples_in_time_order_with_full_fields() {
    let harness = harness().await;
    let (status, body) = get(harness.app.clone(), "/api/v2/system/metrics/history?minutes=60", Some(&harness.admin)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let samples = body["samples"].as_array().expect("samples 必须是数组");
    // 两天前那条被 60 分钟窗口挡掉。
    assert_eq!(samples.len(), 3, "只应返回窗口内的三条：{body}");
    assert_eq!(body["count"], 3);
    assert_eq!(body["minutes"], 60);

    let times: Vec<&str> = samples
        .iter()
        .map(|sample| sample["sampled_at"].as_str().unwrap_or_default())
        .collect();
    let mut sorted = times.clone();
    sorted.sort_unstable();
    assert_eq!(times, sorted, "采样要按时间正序返回");

    let first = &samples[0];
    assert_eq!(first["uptime_seconds"], 1_800);
    assert_eq!(first["pool_max"], 16);
    assert_eq!(first["alerts_critical"], 0);
    // 样本不足的延迟是 null，不是 0。
    assert!(first["latency_process_p95_ms"].is_null());
    assert_eq!(first["latency_upload_p95_ms"], 12.5);

    let caliber = body["caliber"].as_str().unwrap_or_default();
    assert!(caliber.contains("采样"), "{caliber}");
    assert!(caliber.contains("system.alert"), "口径要说明告警留痕：{caliber}");
}

#[tokio::test]
async fn history_honours_minutes_window_and_limit() {
    let harness = harness().await;
    // 只回看 5 分钟：只剩「刚刚」那一条。
    let (status, body) = get(harness.app.clone(), "/api/v2/system/metrics/history?minutes=5", Some(&harness.admin)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["samples"].as_array().unwrap().len(), 1, "{body}");

    // limit=1 取最近一条（内部按时间倒序取，再翻成正序返回）。
    let (status, body) = get(harness.app.clone(), "/api/v2/system/metrics/history?minutes=60&limit=1", Some(&harness.admin)).await;
    assert_eq!(status, StatusCode::OK);
    let samples = body["samples"].as_array().unwrap();
    assert_eq!(samples.len(), 1);
    assert_eq!(samples[0]["uptime_seconds"], 3_600, "应是最新那条：{body}");

    // 越界参数夹到合法范围，不报 400（只读回看接口，宽松处理更稳）。
    let (status, body) = get(
        harness.app.clone(),
        "/api/v2/system/metrics/history?minutes=999999&limit=99999",
        Some(&harness.admin),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["minutes"], 10_080);
    assert_eq!(body["limit"], 1_000);
}
