//! 需求①「工业级稳定性」系统指标与阈值告警的契约回归。
//!
//! 覆盖：三条只读接口都要 `ops.manage`（未登录 401、只有 waves.read 403）；
//! 指标 JSON 有运行时与数据面字段；告警三档与 Prometheus 文本计数一致。

use api::{platform_log::PlatformLogWriter, router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use domain::Principal;
use http_body_util::BodyExt;
use persistence::Store;
use serde_json::Value;
use tower::ServiceExt;

struct Harness {
    app: axum::Router,
    admin: String,
    waves_only: String,
}

async fn harness() -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.into_path().join("system-metrics.sqlite");
    let store = Store::connect(&path).await.unwrap();
    store.bootstrap_admin("admin", "nari").await.unwrap();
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

async fn get(app: axum::Router, uri: &str, token: Option<&str>) -> (StatusCode, String, Value) {
    let mut builder = Request::builder().uri(uri);
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let response = app.oneshot(builder.body(Body::empty()).unwrap()).await.unwrap();
    let status = response.status();
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, content_type, body)
}

const ENDPOINTS: [&str; 3] = [
    "/api/v2/system/metrics",
    "/api/v2/system/alerts",
    "/api/v2/system/metrics/prometheus",
];

#[tokio::test]
async fn metrics_endpoints_require_login_and_ops_permission() {
    let harness = harness().await;
    for uri in ENDPOINTS {
        let (status, _, _) = get(harness.app.clone(), uri, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{uri} 未登录应 401");
        let (status, _, _) = get(harness.app.clone(), uri, Some(&harness.waves_only)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{uri} 只有 waves.read 应 403");
    }
}

#[tokio::test]
async fn metrics_snapshot_carries_runtime_and_data_fields() {
    let harness = harness().await;
    let (status, _, body) = get(harness.app.clone(), "/api/v2/system/metrics", Some(&harness.admin)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let metrics = &body["metrics"];
    assert!(metrics["uptime_seconds"].is_number(), "运行时长必须是数字");
    assert!(metrics["pid"].as_u64().unwrap_or(0) > 0, "pid 必须是真实进程号");
    assert_eq!(metrics["db"]["migration"], "current");
    assert_eq!(metrics["db"]["expected_schema_revision"], domain::SCHEMA_REVISION);
    assert_eq!(metrics["guard"]["max_inflight"], 64);
    assert_eq!(metrics["guard"]["request_timeout_ms"], 30_000);
    // 空库里故障数为 0（是数字，不是 null）。
    assert_eq!(metrics["faults_total"], 0);
    assert!(metrics["web"]["installed"].is_boolean());
    // 连接池现状：size/idle/max 都是数字，max 一定大于 0（池子有上限才能谈饱和）。
    // 轮 51：装置计数（台账 ∪ 上报），空库时 total=0、阈值有默认值。
    let devices = &metrics["devices"];
    assert!(devices["total"].is_number(), "装置总数必须是数字");
    assert_eq!(devices["total"], 0, "空库没有装置");
    assert!(devices["timeout_seconds"].as_i64().unwrap_or(0) >= 30);
    // 轮 53：采集数据质量进指标快照，空库时条数为 0 且 available=true（不是 undefined）。
    let ingest = &metrics["ingest"];
    assert_eq!(ingest["available"], true, "{ingest}");
    assert_eq!(ingest["waves_in_window"].as_i64().unwrap_or(-1), 0);
    assert_eq!(ingest["quarantine_in_window"].as_i64().unwrap_or(-1), 0);
    assert!(ingest["window_hours"].as_i64().unwrap_or(0) >= 1);
    assert!(ingest["caliber"].as_str().unwrap_or_default().contains("丢包"));
    let pool = &metrics["db"]["pool"];
    assert!(pool["size"].is_number(), "连接池 size 必须是数字");
    assert!(pool["idle"].is_number(), "连接池 idle 必须是数字");
    assert!(pool["max"].as_u64().unwrap_or(0) > 0, "连接池 max 必须大于 0");
    assert!(body["caliber"].as_str().unwrap_or_default().contains("只读"));
    // 口径要把「不触发写操作」说清楚，避免被当成写接口。
    assert!(body["caliber"].as_str().unwrap_or_default().contains("不触发任何写操作"));
}

#[tokio::test]
async fn alerts_are_three_states_and_match_prometheus_counts() {
    let harness = harness().await;
    let (status, _, body) = get(harness.app.clone(), "/api/v2/system/alerts", Some(&harness.admin)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let alerts = body["alerts"].as_array().expect("alerts 必须是数组");
    assert_eq!(alerts.len(), 14, "规则表是 14 条（含连接池、入站连接、装置在线率、采集数据质量、入库静默与进程内存）");
    // 轮 47：入站连接上限也进告警表，防 slowloris 把连接吃满后无人知晓。
    assert!(alerts.iter().any(|alert| alert["code"] == "connection_saturation"));
    // 轮 53：采集数据质量进告警表；空库时样本不足，只能「暂不判定」，不能冒充正常或异常。
    let ingest_alert = alerts
        .iter()
        .find(|alert| alert["code"] == "ingest_quality")
        .expect("必须有采集数据质量规则");
    assert!(ingest_alert["detail"].as_str().unwrap_or_default().contains("样本不足"), "{ingest_alert}");
    // 轮 54：入库静默单独一条规则；生产空库没有装置，所以是 ok（没有可对比的上报来源），不能误报。
    let silence = alerts
        .iter()
        .find(|alert| alert["code"] == "ingest_silence")
        .expect("必须有入库静默规则");
    assert_eq!(silence["state"], "ok", "{silence}");
    // 轮 51：装置侧进可观测，空库时是「台账里还没有装置」而不是瞒报。
    let devices = alerts
        .iter()
        .find(|alert| alert["code"] == "device_offline")
        .expect("必须有装置在线率规则");
    assert_eq!(devices["state"], "ok", "{devices}");
    for alert in alerts {
        let state = alert["state"].as_str().unwrap_or_default();
        assert!(["ok", "warn", "critical"].contains(&state), "未知 state：{state}");
        assert!(!alert["code"].as_str().unwrap_or_default().is_empty());
        assert!(!alert["detail"].as_str().unwrap_or_default().is_empty());
    }
    let critical = body["critical"].as_u64().unwrap_or(0);
    let warn = body["warn"].as_u64().unwrap_or(0);
    let ok = body["ok"].as_u64().unwrap_or(0);
    assert_eq!(critical + warn + ok, 14);
    let memory = alerts
        .iter()
        .find(|alert| alert["code"] == "memory_pressure")
        .expect("必须有进程内存规则");
    assert_eq!(memory["state"], "ok", "读不到进程内存时不误报：{}", memory["detail"]);

    // 临时目录里没有 web 产物，web_missing 必须是 critical（如实报缺，而不是假装就位）。
    assert!(alerts
        .iter()
        .any(|alert| alert["code"] == "web_missing" && alert["state"] == "critical"));
    assert!(body["caliber"].as_str().unwrap_or_default().contains("不发通知"));

    let (status, content_type, _) = get(
        harness.app.clone(),
        "/api/v2/system/metrics/prometheus",
        Some(&harness.admin),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(content_type.contains("text/plain"), "Prometheus 文本内容类型：{content_type}");
    let text = {
        let mut builder = Request::builder().uri("/api/v2/system/metrics/prometheus");
        builder = builder.header("authorization", format!("Bearer {}", harness.admin));
        let response = harness.app.clone().oneshot(builder.body(Body::empty()).unwrap()).await.unwrap();
        String::from_utf8(response.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap()
    };
    assert!(text.contains("# TYPE fault_platform_uptime_seconds gauge"));
    assert!(text.contains("# TYPE fault_platform_process_rss_mb gauge"));
    assert!(text.contains("# TYPE fault_platform_process_peak_rss_mb gauge"));
    assert!(text.contains("# TYPE fault_platform_process_handles gauge"));
    assert!(text.contains("fault_platform_migration_current 1"));
    assert!(text.contains(&format!("fault_platform_alerts_critical {critical}")), "文本与 JSON 的 critical 必须一致：{text}");
    assert!(text.contains(&format!("fault_platform_alerts_warn {warn}")));
    assert!(text.contains("# TYPE fault_platform_guard_timeout_total counter"));
}
