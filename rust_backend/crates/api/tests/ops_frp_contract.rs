//! 远程接入（frp）诊断的契约回归：`GET /api/v2/ops/frp`。
//!
//! 覆盖：配置摘要能解析出来（serverAddr / serverPort / TLS / token 只报「已配置」）、
//! 代理清单带上远端端口、日志尾部能把 `port not allowed` 认成「远端端口未放行」并给出 ECS 侧提示、
//! 响应里不出现 token 明文、目录缺失时如实报缺失、未登录 401。
//!
//! frp 目录走进程级环境变量：两个用例并行会互相覆盖，这里统一串行（异步互斥，避免锁跨 await）。

use api::{platform_log::PlatformLogWriter, router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use persistence::Store;
use serde_json::Value;
use tower::ServiceExt;

static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const ADMIN_CONFIG: &str = "serverAddr = \"47.97.60.48\"\n\
serverPort = 7000\n\
auth.method = \"token\"\n\
auth.token = \"deadbeefdeadbeef\"\n\
transport.tls.enable = true\n\
\n\
[[proxies]]\n\
name = \"fault18443\"\n\
type = \"tcp\"\n\
localIP = \"127.0.0.1\"\n\
localPort = 18443\n\
remotePort = 19443\n";

const ADMIN_LOG: &str = "2026-10-22 13:09:51.033 [I] [client/service.go:287] login to server success, get run id [abc]\n\
2026-10-22 13:09:51.034 [I] [proxy/proxy_manager.go:173] proxy added: [fault18443]\n\
2026-10-22 13:09:51.087 [W] [client/control.go:166] [abc] [fault18443] start error: port not allowed\n";

struct Harness {
    app: axum::Router,
    admin: String,
    store: Store,
    _dir: std::path::PathBuf,
}

async fn harness() -> Harness {
    let dir = tempfile::tempdir().unwrap().into_path();
    let store = Store::connect(&dir.join("frp.sqlite")).await.unwrap();
    let password = uuid::Uuid::new_v4().to_string();
    store.bootstrap_admin("admin", &password).await.unwrap();
    let principal = store
        .authenticate("admin", &password)
        .await
        .unwrap()
        .unwrap();
    let state = AppState::from_env(
        store.clone(),
        &dir.join("frp.sqlite"),
        PlatformLogWriter::open(&dir.join("frp.sqlite")).unwrap(),
    );
    let admin = state.sessions.issue_session(principal).unwrap();
    Harness {
        app: router(state),
        admin,
        store,
        _dir: dir,
    }
}

async fn get(app: axum::Router, uri: &str, token: Option<&str>) -> (StatusCode, Value) {
    let mut builder = Request::builder().method("GET").uri(uri);
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let response = app
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, body)
}

#[tokio::test]
async fn reports_config_proxies_and_port_rejection() {
    let _guard = ENV_LOCK.lock().await;
    let frp_dir = tempfile::tempdir().unwrap().into_path();
    std::fs::write(frp_dir.join("frpc-admin.toml"), ADMIN_CONFIG).unwrap();
    std::fs::write(frp_dir.join("frpc-admin.log"), ADMIN_LOG).unwrap();
    // 9002 出口探测要确定：指到必然没人监听的端口，断言「没在听 + 给原因」。
    std::env::set_var("FAULT_PLATFORM_LEGACY_TCP_BIND", "127.0.0.1:1");
    std::fs::write(frp_dir.join("frpc.exe"), b"fake-exe").unwrap();
    std::env::set_var("FAULT_PLATFORM_FRPC_DIR", &frp_dir);
    let harness = harness().await;

    let (status, body) = get(harness.app, "/api/v2/ops/frp", Some(&harness.admin)).await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    assert_eq!(body["dir_exists"], true);
    assert_eq!(body["executable"]["present"], true);
    assert_eq!(body["executable"]["bytes"], 8);
    assert_eq!(body["config"]["present"], true);
    assert_eq!(body["config"]["server_addr"], "47.97.60.48");
    assert_eq!(body["config"]["server_port"], 7000);
    assert_eq!(body["config"]["tls"], true);
    assert_eq!(body["config"]["auth_method"], "token");
    assert_eq!(body["config"]["token_configured"], true);
    assert_eq!(body["config"]["proxies"][0]["name"], "fault18443");
    assert_eq!(body["config"]["proxies"][0]["type"], "tcp");
    assert_eq!(body["config"]["proxies"][0]["remote_port"], 19443);
    assert_eq!(body["service"]["name"], "FaultLocation-FRPC");
    assert_eq!(body["log"]["status"], "port_rejected");
    assert_eq!(body["log"]["status_label"], "远端端口未放行");
    assert!(
        body["log"]["hint"].as_str().unwrap().contains("ECS"),
        "提示要指向 ECS 侧：{}",
        body["log"]["hint"]
    );
    assert_eq!(body["log"]["lines"].as_array().unwrap().len(), 3);
    let caliber = body["caliber"].as_str().unwrap();
    assert!(caliber.contains("port not allowed"), "口径要写明真实失败原因：{caliber}");
    // 9002 出口：服务名与绑定地址如实给出，探测结果不假装「在听」。
    assert_eq!(body["legacy_exit"]["service"]["name"], "FaultLocation-Ingest-Legacy");
    assert_eq!(body["legacy_exit"]["listen"], "127.0.0.1:1");
    assert_eq!(body["legacy_exit"]["listening"], false);
    let reason = body["legacy_exit"]["reason"].as_str().unwrap_or("");
    assert!(!reason.is_empty(), "没在听时要给原因（连不上或超时都算）");
    let note = body["legacy_exit"]["note"].as_str().unwrap();
    assert!(note.contains("不落盘、不入库"), "口径要写明边界：{note}");
    // 响应全文不许出现 token 明文。
    let text = serde_json::to_string(&body).unwrap();
    assert!(!text.contains("deadbeefdeadbeef"), "接口不许回传 token：{text}");
    std::env::remove_var("FAULT_PLATFORM_FRPC_DIR");
    std::env::remove_var("FAULT_PLATFORM_LEGACY_TCP_BIND");
}

#[tokio::test]
async fn missing_directory_is_reported_as_missing() {
    let _guard = ENV_LOCK.lock().await;
    let frp_dir = tempfile::tempdir().unwrap().into_path().join("no-such-frp-dir");
    std::env::set_var("FAULT_PLATFORM_FRPC_DIR", &frp_dir);
    let harness = harness().await;

    let (status, body) = get(harness.app, "/api/v2/ops/frp", Some(&harness.admin)).await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    assert_eq!(body["dir_exists"], false);
    assert_eq!(body["executable"]["present"], false);
    assert_eq!(body["config"]["present"], false);
    assert!(body["config"]["server_addr"].is_null());
    assert_eq!(body["log"]["present"], false);
    assert_eq!(body["log"]["status"], "no_log");
    assert!(body["log"]["lines"].as_array().unwrap().is_empty());
    std::env::remove_var("FAULT_PLATFORM_FRPC_DIR");
}

#[tokio::test]
async fn requires_login() {
    let _guard = ENV_LOCK.lock().await;
    let harness = harness().await;
    let (status, body) = get(harness.app, "/api/v2/ops/frp", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "body={body}");
}

#[tokio::test]
async fn field_status_reports_managed_config_and_live_proxy_listener() {
    let _guard = ENV_LOCK.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    std::fs::write(dir.path().join("frpc-admin.toml"), ADMIN_CONFIG.replace("localPort = 18443", &format!("localPort = {port}"))).unwrap();
    std::env::set_var("FAULT_PLATFORM_FRPC_DIR", dir.path());
    let harness = harness().await;
    let (status, body) = get(harness.app, "/api/v2/field/link", Some(&harness.admin)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["managed"]["config"]["server_port"], 7000);
    assert_eq!(body["managed"]["proxy_listeners"][0]["listening"], true);
    assert_eq!(body["managed"]["proxy_listeners"][0]["address"], format!("127.0.0.1:{port}"));
    assert!(!body.to_string().contains("deadbeefdeadbeef"));
    std::env::remove_var("FAULT_PLATFORM_FRPC_DIR");
}

#[tokio::test]
async fn field_policy_reads_saved_export_and_line_parameters() {
    let _guard = ENV_LOCK.lock().await;
    let harness = harness().await;
    harness.store.upsert_generic("field_comtrade_policy", "current", &serde_json::json!({"enabled":true,"destination":"D:/recordings","kinds":["hazard_current"]})).await.unwrap();
    harness.store.upsert_generic("field_line_calc", "line1000", &serde_json::json!({"line_id":"line1000","line_name":"验收线","line_length_km":1000.0,"wave_speed_km_per_ms":299.0,"window_ms":5000.0})).await.unwrap();
    let (status, body) = get(harness.app, "/api/v2/field/comtrade-policy", Some(&harness.admin)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["enabled"], true);
    assert_eq!(body["kinds"][0], "hazard_current");
    assert_eq!(body["lines"][0]["line_length_km"], 1000.0);
    assert_eq!(body["lines_total"], 1);
}

#[tokio::test]
async fn running_or_unknown_managed_service_blocks_duplicate_start() {
    use api::ops_processes::{self, ProbeError, ServiceProbe, ServiceSnapshot, ServiceState};
    struct ReadOnlyProbe(ServiceState);
    impl ServiceProbe for ReadOnlyProbe {
        fn query(&self, _: &str) -> Result<ServiceSnapshot, ProbeError> {
            Ok(ServiceSnapshot { state: self.0, pid: Some(123), raw: String::new() })
        }
        fn start(&self, _: &str) -> Result<(), String> { panic!("诊断不得启动系统服务") }
        fn stop(&self, _: &str) -> Result<(), String> { panic!("诊断不得停止系统服务") }
        fn kill_tree(&self, _: u32) -> Result<(), String> { panic!("诊断不得杀进程") }
    }
    struct Reset;
    impl Drop for Reset { fn drop(&mut self) { ops_processes::reset_service_probe(); } }
    let _guard = ENV_LOCK.lock().await;
    let _reset = Reset;
    for state in [ServiceState::Running, ServiceState::Unknown] {
        ops_processes::set_service_probe(std::sync::Arc::new(ReadOnlyProbe(state)));
        let harness = harness().await;
        let response = harness.app.oneshot(Request::builder().method("POST").uri("/api/v2/field/link/start")
            .header("authorization", format!("Bearer {}", harness.admin))
            .header("content-type", "application/json")
            .body(Body::from(r#"{"directory":"missing","ecs_host":"127.0.0.1","ecs_port":7000}"#)).unwrap()).await.unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let body: Value = serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(body["code"], "frp_managed");
    }
}
