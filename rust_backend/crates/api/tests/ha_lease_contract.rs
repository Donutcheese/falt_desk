//! docx 817 段 13「双机主从备份」与段 238「主备切换」的运行态契约。
//!
//! 覆盖：租约模式的状态字段、备机写保护（503 `standby_read_only`）、备机人工接管、
//! 主机主动交给指定节点、已在主时重复接管被拒、心跳循环把被接管的节点降为备机、
//! 以及单机模式下切换接口如实 409 而不是假成功。

use api::ha::{HaMode, HaRuntime};
use api::{platform_log::PlatformLogWriter, router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use persistence::Store;
use serde_json::Value;
use tower::ServiceExt;

struct Harness {
    app: axum::Router,
    store: Store,
    state: AppState,
    admin: String,
    dir: tempfile::TempDir,
}

async fn harness(mode: HaMode, node_id: &str) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ha-lease.sqlite");
    let store = Store::connect(&path).await.unwrap();
    let password = uuid::Uuid::new_v4().to_string();
    store.bootstrap_admin("admin", &password).await.unwrap();
    let principal = store.authenticate("admin", &password).await.unwrap().unwrap();
    let token_file = api::gateway_token_path(&path);
    std::fs::write(&token_file, "gateway-token").unwrap();
    let state = AppState::from_env(store.clone(), &path, PlatformLogWriter::open(&path).unwrap())
        .with_ha(HaRuntime::for_test(mode, node_id, 15_000));
    let admin = state.sessions.issue_session(principal).unwrap();
    Harness {
        app: router(state.clone()),
        store,
        state,
        admin,
        dir,
    }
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
        Some(body) => builder
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    let response = app.oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

#[tokio::test]
async fn 租约模式的状态字段与前置条件如实反映启用状态() {
    let harness = harness(HaMode::Lease, "node-a").await;
    let (status, body) = send(
        harness.app.clone(),
        "GET",
        "/api/v2/ops/ha-status",
        Some(&harness.admin),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["mode"], "lease");
    assert_eq!(body["switchover_supported"], true);
    assert_eq!(body["deferred"], false);
    assert!(body["deferred_reason"].is_null(), "{body}");
    assert_eq!(body["node_id"], "node-a");
    // 还没接管：启动时按备机待命，健康视图也应该是备机。
    assert_eq!(body["role"], "standby");
    assert_eq!(body["lease_ttl_ms"], 15_000);
    assert_eq!(body["epoch"], 0);

    let prerequisites = body["prerequisites"].as_array().unwrap();
    assert_eq!(prerequisites.len(), 8, "{body}");
    let keys: Vec<&str> = prerequisites
        .iter()
        .map(|item| item["key"].as_str().unwrap())
        .collect();
    assert!(keys.contains(&"ha.lease"), "{keys:?}");
    let lease_row = prerequisites
        .iter()
        .find(|item| item["key"] == "ha.lease")
        .unwrap();
    assert_eq!(lease_row["state"], "satisfied");
    // SQLite 下引擎仍如实报不满足，多实例协调与交接手册才算满足。
    assert_eq!(
        prerequisites
            .iter()
            .find(|item| item["key"] == "database.engine")
            .unwrap()["state"],
        "unsatisfied"
    );
    assert_eq!(
        prerequisites
            .iter()
            .find(|item| item["key"] == "service.multi_instance")
            .unwrap()["state"],
        "satisfied"
    );
    assert_eq!(body["total"].as_u64().unwrap(), 8);

    let (status, health) = send(harness.app.clone(), "GET", "/api/v1/health", None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(health["ha"]["mode"], "lease");
    assert_eq!(health["ha"]["node_id"], "node-a");
    assert_eq!(health["ha"]["switchover_supported"], true);
    assert_eq!(health["ha"]["deferred"], false);
    assert!(health["ha"].get("active_node").is_none());
}

#[tokio::test]
async fn 备机拒绝写请求并允许健康与状态查询() {
    let harness = harness(HaMode::Lease, "node-b").await;
    assert!(harness.state.ha.is_standby(), "租约模式启动时应为备机");

    let (status, body) = send(
        harness.app.clone(),
        "POST",
        "/api/v2/alarms",
        Some(&harness.admin),
        Some(serde_json::json!({"title": "备机写入"})),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["code"], "standby_read_only", "{body}");
    assert!(body["message"].as_str().unwrap().contains("备机"), "{body}");

    // 读请求不受影响。
    let (status, body) = send(
        harness.app.clone(),
        "GET",
        "/api/v2/ops/ha-status",
        Some(&harness.admin),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["role"], "standby");

    // 登录入口必须放行：备机也要能登录看状态，口令错了应回 401 而不是 503 写保护。
    let (status, body) = send(
        harness.app.clone(),
        "POST",
        "/api/v2/auth/login",
        None,
        Some(serde_json::json!({"username": "admin", "password": "错误口令"})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_ne!(body["code"], "standby_read_only", "{body}");
}

#[tokio::test]
async fn 备机调用切换接口接管后写请求恢复() {
    let harness = harness(HaMode::Lease, "node-b").await;

    let (status, body) = send(
        harness.app.clone(),
        "POST",
        "/api/v2/ops/ha/switchover",
        Some(&harness.admin),
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["switched"], true);
    assert_eq!(body["role"], "primary");
    assert_eq!(body["epoch"], 1);
    assert_eq!(body["holder_node"], "node-b");
    assert_eq!(harness.state.ha.role().as_str(), "primary");

    // 接管后写请求不再被拦（这里用一个只读会 400/422 的路径，关键是错误码不是 standby_read_only）。
    let (status, body) = send(
        harness.app.clone(),
        "POST",
        "/api/v2/alarms",
        Some(&harness.admin),
        Some(serde_json::json!({"title": "接管后写入"})),
    )
    .await;
    assert_ne!(body["code"], "standby_read_only", "{status} {body}");

    // 已经在主，重复接管被如实拒绝。
    let (status, body) = send(
        harness.app.clone(),
        "POST",
        "/api/v2/ops/ha/switchover",
        Some(&harness.admin),
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "ha_already_primary", "{body}");

    // 审计里必须有这次切换。
    let audits = harness.store.list_audit(50).await.unwrap();
    assert!(
        audits
            .iter()
            .any(|item| item["action"] == "ha.switchover" && item["resource_id"] == "primary"),
        "{audits:?}"
    );
}

#[tokio::test]
async fn 主机可以把租约交给指定节点_自己立刻降为备机() {
    let harness = harness(HaMode::Lease, "node-a").await;
    // 先自己接管。
    let (status, body) = send(
        harness.app.clone(),
        "POST",
        "/api/v2/ops/ha/switchover",
        Some(&harness.admin),
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["role"], "primary");

    // 交给 node-b。
    let (status, body) = send(
        harness.app.clone(),
        "POST",
        "/api/v2/ops/ha/switchover",
        Some(&harness.admin),
        Some(serde_json::json!({"target_node": "node-b"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["role"], "standby");
    assert_eq!(body["holder_node"], "node-b");
    assert_eq!(body["epoch"], 2);
    assert_eq!(body["actor_node"], "node-a");
    assert_eq!(body["target_node"], "node-b");
    assert!(harness.state.ha.is_standby(), "交接后本节点应立即降为备机");

    // 备机不能再发起交接。
    let (status, body) = send(
        harness.app.clone(),
        "POST",
        "/api/v2/ops/ha/switchover",
        Some(&harness.admin),
        Some(serde_json::json!({"target_node": "node-c"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "ha_not_primary", "{body}");
}

#[tokio::test]
async fn 心跳循环在被他人接管后把本节点降为备机() {
    let harness = harness(HaMode::Lease, "node-a").await;
    harness.state.ha.tick(&harness.store).await;
    assert_eq!(harness.state.ha.role().as_str(), "primary", "无人持有时应自动接管");

    // 模拟另一台机器接走租约（等价于本机心跳过期后被抢）。
    harness
        .store
        .ha_handover("node-a", Some("node-z"))
        .await
        .unwrap();
    harness.state.ha.tick(&harness.store).await;
    assert_eq!(harness.state.ha.role().as_str(), "standby", "被接管后应降为备机");
    assert!(harness.state.ha.is_standby());
}

#[tokio::test]
async fn 单机模式下切换接口如实拒绝且不写审计() {
    let harness = harness(HaMode::Single, "node-a").await;
    let (status, body) = send(
        harness.app.clone(),
        "POST",
        "/api/v2/ops/ha/switchover",
        Some(&harness.admin),
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "ha_single_mode", "{body}");
    assert!(
        harness
            .store
            .list_audit(10)
            .await
            .unwrap()
            .iter()
            .all(|item| item["action"] != "ha.switchover"),
        "未发生的切换不得写审计"
    );
    // 单机模式没有备机概念，写请求照旧放行。
    let (status, body) = send(
        harness.app.clone(),
        "POST",
        "/api/v2/alarms",
        Some(&harness.admin),
        Some(serde_json::json!({"title": "单机写入"})),
    )
    .await;
    assert_ne!(body["code"], "standby_read_only", "{status} {body}");

    let _ = harness.dir;
}

#[tokio::test]
async fn 未登录调用切换接口返回401() {
    let harness = harness(HaMode::Lease, "node-a").await;
    let (status, body) = send(
        harness.app.clone(),
        "POST",
        "/api/v2/ops/ha/switchover",
        None,
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
}
