//! 需求⑥「进程管理」的契约回归：`GET /api/v2/ops/processes` 与
//! `POST /api/v2/ops/processes/{name}/restart`。
//!
//! 覆盖：服务清单与状态映射（运行中/已停止/未安装）、`ops.manage` 权限（未登录 401、
//! 只有 waves.read 403）、重启必须二次确认（400 `confirm_required`）、未知服务 404、
//! 普通重启走 stop→start 并把前后状态写回、强制重启先 taskkill 再 start、
//! API 重启自己返回 202 且不真的执行（演练模式）。
//!
//! 这里用可注入的探测实现替换真实的 `sc.exe`：契约测试绝不能把本机服务停掉。

use std::sync::{Arc, Mutex};

use api::ops_processes::{
    reset_service_probe, set_service_probe, ProbeError, ServiceProbe, ServiceSnapshot, ServiceState,
};
use api::{platform_log::PlatformLogWriter, router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use domain::Principal;
use http_body_util::BodyExt;
use persistence::Store;
use serde_json::{json, Value};
use tower::ServiceExt;

/// 记录一次动作，便于断言「到底调了什么」。
#[derive(Debug, Clone, PartialEq, Eq)]
enum Call {
    Stop(String),
    Start(String),
    Kill(u32),
}

struct FakeProbe {
    states: Mutex<Vec<(&'static str, ServiceState, Option<u32>)>>,
    calls: Mutex<Vec<Call>>,
    missing: Vec<&'static str>,
}

impl FakeProbe {
    fn new(states: Vec<(&'static str, ServiceState, Option<u32>)>, missing: Vec<&'static str>) -> Self {
        FakeProbe {
            states: Mutex::new(states),
            calls: Mutex::new(Vec::new()),
            missing,
        }
    }

    fn set(&self, service: &'static str, state: ServiceState, pid: Option<u32>) {
        let mut states = self.states.lock().unwrap();
        if let Some(row) = states.iter_mut().find(|row| row.0 == service) {
            row.1 = state;
            row.2 = pid;
        } else {
            states.push((service, state, pid));
        }
    }

    fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }
}

impl ServiceProbe for FakeProbe {
    fn query(&self, service: &str) -> Result<ServiceSnapshot, ProbeError> {
        if self.missing.iter().any(|name| name.eq_ignore_ascii_case(service)) {
            return Err(ProbeError::NotInstalled);
        }
        let states = self.states.lock().unwrap();
        match states.iter().find(|row| row.0.eq_ignore_ascii_case(service)) {
            Some((name, state, pid)) => Ok(ServiceSnapshot {
                state: *state,
                pid: *pid,
                raw: format!("STATE : {}  PID : {:?}（{name}）", state.as_str(), pid),
            }),
            None => Err(ProbeError::NotInstalled),
        }
    }

    fn stop(&self, service: &str) -> Result<(), String> {
        self.calls.lock().unwrap().push(Call::Stop(service.to_string()));
        // 先在独立作用域里拿到名字、放掉锁，再调 set——同一把非重入 Mutex 二次加锁会死锁。
        let target = {
            let states = self.states.lock().unwrap();
            states.iter().map(|row| row.0).find(|name| name.eq_ignore_ascii_case(service))
        };
        if let Some(name) = target {
            self.set(name, ServiceState::Stopped, None);
        }
        Ok(())
    }

    fn start(&self, service: &str) -> Result<(), String> {
        self.calls.lock().unwrap().push(Call::Start(service.to_string()));
        let target = {
            let states = self.states.lock().unwrap();
            states.iter().map(|row| row.0).find(|name| name.eq_ignore_ascii_case(service))
        };
        if let Some(name) = target {
            self.set(name, ServiceState::Running, Some(9000));
        }
        Ok(())
    }

    fn kill_tree(&self, pid: u32) -> Result<(), String> {
        self.calls.lock().unwrap().push(Call::Kill(pid));
        // 真实 taskkill 之后服务会进入 STOPPED，这里同步模拟，否则等待逻辑会超时。
        let target = {
            let states = self.states.lock().unwrap();
            states.iter().find(|row| row.2 == Some(pid)).map(|row| row.0)
        };
        if let Some(name) = target {
            self.set(name, ServiceState::Stopped, None);
        }
        Ok(())
    }
}

struct Harness {
    app: axum::Router,
    admin: String,
    waves_only: String,
    probe: Arc<FakeProbe>,
    /// 全局探测实现是进程级单例，用例必须串行，否则互相覆盖。
    _guard: std::sync::MutexGuard<'static, ()>,
}

fn probe_lock() -> &'static std::sync::Mutex<()> {
    static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| std::sync::Mutex::new(()))
}

async fn harness(states: Vec<(&'static str, ServiceState, Option<u32>)>, missing: Vec<&'static str>) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.into_path().join("ops-processes.sqlite");
    let store = Store::connect(&path).await.unwrap();
    store.bootstrap_admin("admin", "nari").await.unwrap();
    let admin_principal = store.authenticate("admin", "nari").await.unwrap().unwrap();
    let state = AppState::from_env(store.clone(), &path, PlatformLogWriter::open(&path).unwrap());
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
    // 全局探测实现是进程级单例：先做完所有 await，再拿串行锁并写入，避免把锁跨 await 持有。
    let guard = probe_lock().lock().unwrap_or_else(|error| error.into_inner());
    let probe = Arc::new(FakeProbe::new(states, missing));
    set_service_probe(probe.clone());
    std::env::set_var("FAULT_PLATFORM_OPS_PROCESS_DRY_RUN", "1");
    Harness {
        app: router(state),
        admin,
        waves_only,
        probe,
        _guard: guard,
    }
}

async fn get_json(app: axum::Router, uri: &str, token: Option<&str>) -> (StatusCode, Value) {
    let mut builder = Request::builder().uri(uri);
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let response = app.oneshot(builder.body(Body::empty()).unwrap()).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

async fn post_json(app: axum::Router, uri: &str, token: Option<&str>, body: Value) -> (StatusCode, Value) {
    let mut builder = Request::builder().method("POST").uri(uri);
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let request = builder
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = app.oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

fn three_states() -> Vec<(&'static str, ServiceState, Option<u32>)> {
    vec![
        ("FaultLocation-API", ServiceState::Running, Some(1111)),
        ("FaultLocation-Ingest", ServiceState::Stopped, None),
        ("FaultLocation-MariaDB", ServiceState::Running, Some(3333)),
    ]
}

#[tokio::test]
async fn lists_services_with_states_and_missing_one() {
    let harness = harness(three_states(), vec!["FaultLocation-FRPC"]).await;
    let (status, body) = get_json(harness.app.clone(), "/api/v2/ops/processes", Some(&harness.admin)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 4);
    assert_eq!(body["running"], 2);
    assert_eq!(body["supported"], true);
    assert_eq!(body["platform"], std::env::consts::OS);
    assert_eq!(body["caliber"], api::ops_processes::PROCESS_CALIBER);
    assert_eq!(body["stop_order"][0], "FaultLocation-API");

    let records = body["records"].as_array().expect("records 必须是数组");
    assert_eq!(records.len(), 4);
    assert_eq!(records[0]["name"], "FaultLocation-API");
    assert_eq!(records[0]["state"], "running");
    assert_eq!(records[0]["pid"], 1111);
    assert_eq!(records[1]["state"], "stopped");
    assert_eq!(records[2]["state"], "running");
    // FRPC：未安装要如实说明，不能伪造 running。
    assert_eq!(records[3]["state"], "not_installed");
    assert_eq!(records[3]["installed"], false);
    assert_eq!(records[3]["required"], false);
    reset_service_probe();
}

#[tokio::test]
async fn restart_requires_permission_confirm_and_known_service() {
    let harness = harness(three_states(), vec![]).await;
    let uri = "/api/v2/ops/processes/FaultLocation-Ingest/restart";

    let (status, body) = post_json(harness.app.clone(), uri, None, json!({ "confirm": true })).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");

    let (status, body) = post_json(harness.app.clone(), uri, Some(&harness.waves_only), json!({ "confirm": true })).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    let (status, body) = post_json(harness.app.clone(), uri, Some(&harness.admin), json!({})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["code"], "confirm_required");

    let (status, body) = post_json(
        harness.app.clone(),
        "/api/v2/ops/processes/FaultLocation-Nope/restart",
        Some(&harness.admin),
        json!({ "confirm": true }),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["code"], "unknown_service");
    assert!(harness.probe.calls().is_empty(), "校验失败时不能真的去停服务");
    reset_service_probe();
}

#[tokio::test]
async fn restart_stops_then_starts_and_reports_state() {
    let harness = harness(three_states(), vec![]).await;
    let (status, body) = post_json(
        harness.app.clone(),
        "/api/v2/ops/processes/FaultLocation-API/restart",
        Some(&harness.admin),
        json!({ "confirm": true }),
    )
    .await;
    // API 重启自己：202 受理，交给独立进程；演练模式不会真的执行。
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["accepted"], true);
    assert_eq!(body["deferred"], true);
    assert_eq!(body["dry_run"], true);
    assert_eq!(body["before"]["state"], "running");

    // Ingest 当前是 stopped：重启等价于 start，不应再调 stop。
    let (status, body) = post_json(
        harness.app.clone(),
        "/api/v2/ops/processes/FaultLocation-Ingest/restart",
        Some(&harness.admin),
        json!({ "confirm": true }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["after"]["state"], "running");
    assert_eq!(body["before"]["state"], "stopped");
    assert_eq!(
        harness.probe.calls(),
        vec![Call::Start("FaultLocation-Ingest".to_string())],
        "已停止的服务只该被 start"
    );

    // MariaDB 在跑：普通重启必须 stop → start，且返回新的 pid。
    let (status, body) = post_json(
        harness.app.clone(),
        "/api/v2/ops/processes/FaultLocation-MariaDB/restart",
        Some(&harness.admin),
        json!({ "confirm": true }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["after"]["state"], "running");
    assert_eq!(body["after"]["pid"], 9000);
    assert_eq!(
        harness.probe.calls(),
        vec![
            Call::Start("FaultLocation-Ingest".to_string()),
            Call::Stop("FaultLocation-MariaDB".to_string()),
            Call::Start("FaultLocation-MariaDB".to_string()),
        ]
    );
    reset_service_probe();
}

#[tokio::test]
async fn force_restart_kills_process_tree_first() {
    let harness = harness(three_states(), vec![]).await;
    let (status, body) = post_json(
        harness.app.clone(),
        "/api/v2/ops/processes/FaultLocation-MariaDB/restart",
        Some(&harness.admin),
        json!({ "confirm": true, "force": true }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["force"], true);
    assert_eq!(
        harness.probe.calls(),
        vec![
            Call::Kill(3333),
            Call::Start("FaultLocation-MariaDB".to_string()),
        ],
        "强制重启必须先按 pid 结束进程树，再 sc start"
    );
    reset_service_probe();
}

#[tokio::test]
async fn uninstalled_service_cannot_be_restarted() {
    let harness = harness(three_states(), vec!["FaultLocation-FRPC"]).await;
    let (status, body) = post_json(
        harness.app.clone(),
        "/api/v2/ops/processes/FaultLocation-FRPC/restart",
        Some(&harness.admin),
        json!({ "confirm": true }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "service_not_installed");
    reset_service_probe();
}
