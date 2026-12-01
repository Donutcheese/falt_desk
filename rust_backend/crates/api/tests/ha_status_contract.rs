//! docx 817 段 238「后期支持主备切换」的就绪检查契约（单机模式）。
//!
//! 轮 59 起租约能力已实现但默认不启用；本文件断言的是「缺省不吹牛」：
//! `mode=single`、`switchover_supported=false`、`deferred=true`，切换接口如实 409。
//! 租约模式的行为见 `ha_lease_contract.rs`。

use api::{platform_log::PlatformLogWriter, router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use persistence::Store;
use serde_json::Value;
use tower::ServiceExt;

struct Harness {
    app: axum::Router,
    admin: String,
}

async fn harness() -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let path = {
        let keep = dir.into_path();
        keep.join("ha-status.sqlite")
    };
    let store = Store::connect(&path).await.unwrap();
    let password = uuid::Uuid::new_v4().to_string();
    store.bootstrap_admin("admin", &password).await.unwrap();
    let principal = store.authenticate("admin", &password).await.unwrap().unwrap();
    let token_file = api::gateway_token_path(&path);
    std::fs::write(&token_file, "gateway-token").unwrap();
    let state = AppState::from_env(store.clone(), &path, PlatformLogWriter::open(&path).unwrap());
    let admin = state.sessions.issue_session(principal).unwrap();
    Harness {
        app: router(state),
        admin,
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
async fn ha_status_reports_single_mode_and_prerequisites_honestly() {
    let harness = harness().await;

    let (status, body) = send(
        harness.app.clone(),
        "GET",
        "/api/v2/ops/ha-status",
        Some(&harness.admin),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["mode"], "single");
    assert_eq!(body["engine"], "sqlite");
    assert_eq!(body["switchover_supported"], false);
    assert_eq!(body["deferred"], true);
    assert_eq!(body["available"], true);
    let reason = body["deferred_reason"].as_str().unwrap();
    assert!(reason.contains("单机模式"), "{reason}");
    assert!(reason.contains("FAULT_PLATFORM_HA_MODE"), "{reason}");
    let caliber = body["caliber"].as_str().unwrap();
    assert!(caliber.contains("unknown"), "{caliber}");

    let prerequisites = body["prerequisites"].as_array().unwrap();
    assert_eq!(prerequisites.len(), 8, "{body}");
    let keys: Vec<&str> = prerequisites
        .iter()
        .map(|item| item["key"].as_str().unwrap())
        .collect();
    for key in [
        "database.engine",
        "ha.lease",
        "database.replication",
        "service.multi_instance",
        "client.endpoint.switch",
        "health.probe",
        "audit.chain",
        "failover.runbook",
    ] {
        assert!(keys.contains(&key), "缺少前置条件 {key}: {keys:?}");
    }
    for item in prerequisites {
        let label = item["label"].as_str().unwrap();
        let detail = item["detail"].as_str().unwrap();
        assert!(!label.trim().is_empty());
        assert!(!detail.trim().is_empty());
        let state = item["state"].as_str().unwrap();
        assert!(
            ["satisfied", "unsatisfied", "unknown"].contains(&state),
            "非法状态 {state}"
        );
    }

    // SQLite 单文件库只能是单进程访问，引擎与实际部署都必须如实报「不满足」。
    let engine = prerequisites
        .iter()
        .find(|item| item["key"] == "database.engine")
        .unwrap();
    assert_eq!(engine["state"], "unsatisfied");
    assert_eq!(
        prerequisites
            .iter()
            .find(|item| item["key"] == "database.replication")
            .unwrap()["state"],
        "unknown"
    );
    let satisfied = prerequisites
        .iter()
        .filter(|item| item["state"] == "satisfied")
        .count();
    assert_eq!(body["satisfied"].as_u64().unwrap() as usize, satisfied);
    assert_eq!(body["total"].as_u64().unwrap() as usize, 8);
    assert_eq!(satisfied, 2, "单机 SQLite 只有健康探针与审计链满足: {body}");
    // 租约表虽已建好，但单机模式没启用，必须如实报不满足。
    assert_eq!(
        prerequisites
            .iter()
            .find(|item| item["key"] == "ha.lease")
            .unwrap()["state"],
        "unsatisfied"
    );

    // 同一个路径上仍然没有 POST：切换动作走独立路径。
    let (status, _) = send(
        harness.app.clone(),
        "POST",
        "/api/v2/ops/ha-status",
        Some(&harness.admin),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);

    // 单机模式下切换接口如实 409，不是可能被误读成「切了」的 200/404。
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

    // 健康视图只暴露拓扑与能力开关，不含任何「已接管」之类的假状态。
    let (status, health) = send(harness.app.clone(), "GET", "/api/v1/health", None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(health["ha"]["mode"], "single");
    assert_eq!(health["ha"]["switchover_supported"], false);
    assert_eq!(health["ha"]["deferred"], true);
    assert!(health["ha"].get("active_node").is_none());
    assert_eq!(health["ha"]["role"], "primary", "单机模式恒为主");

    let (status, body) = send(
        harness.app.clone(),
        "GET",
        "/api/v2/ops/ha-status",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
}
