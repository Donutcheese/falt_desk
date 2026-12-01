//! 轮 56：拓扑整版校验与替换导入（`POST /api/v2/topology/validations` / `POST /api/v2/topology/replacements`）的 HTTP 契约回归。
//!
//! 覆盖：权限门槛与「先鉴权再解析」、校验结果不落库、dry_run 只给差异、导入写新版本并记审计、
//! 校验失败给机器码与问题清单、版本冲突 409。

use api::platform_log::PlatformLogWriter;
use api::{router, AppState};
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
    viewer: String,
}

async fn harness() -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.into_path().join("topology-import.sqlite");
    let store = Store::connect(&path).await.unwrap();
    store.bootstrap_admin("admin", "nari").await.unwrap();
    let admin_principal = store.authenticate("admin", "nari").await.unwrap().unwrap();
    let user_id = admin_principal.user_id;
    let state = AppState::from_env(store, &path, PlatformLogWriter::open(&path).unwrap());
    let admin = state.sessions.issue_session(admin_principal).unwrap();
    // 只读员只有故障读取权限：能登录，不能校验也不能导入拓扑。
    let viewer = state
        .sessions
        .issue_session(Principal {
            subject: "viewer".into(),
            user_id,
            roles: vec!["viewer".into()],
            permissions: vec!["faults.read".into()],
        })
        .unwrap();
    Harness {
        app: router(state),
        admin,
        viewer,
    }
}

fn document(nodes: &[&str], edges: &[(&str, &str, f64)]) -> Value {
    json!({
        "nodes": nodes
            .iter()
            .map(|id| json!({"id": id, "name": format!("节点 {id}")}))
            .collect::<Vec<_>>(),
        "edges": edges
            .iter()
            .map(|(from, to, length)| json!({"from": from, "to": to, "length_km": length}))
            .collect::<Vec<_>>(),
    })
}

async fn send(
    app: axum::Router,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(path);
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
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    };
    (status, value)
}

#[tokio::test]
async fn validate_is_read_only_and_reports_issues() {
    let h = harness().await;

    let bad = json!({
        "nodes": [{"id": "A"}, {"id": "A"}, {"id": ""}],
        "edges": [{"from": "A", "to": "Z", "length_km": -2.0}, {"from": "A", "to": "A", "length_km": 1.0}],
    });
    let (status, body) = send(
        h.app.clone(),
        "POST",
        "/api/v2/topology/validations",
        Some(&h.admin),
        Some(json!({"body": bad})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["valid"], false);
    let codes: Vec<String> = body["issues"]
        .as_array()
        .unwrap()
        .iter()
        .map(|issue| issue["code"].as_str().unwrap().to_string())
        .collect();
    for expected in ["duplicate_node_id", "empty_node_id", "unknown_node", "negative_length", "self_loop"] {
        assert!(codes.contains(&expected.to_string()), "缺少 {expected}：{codes:?}");
    }
    assert_eq!(body["stats"]["nodes"], 1);

    // 校验不落库：版本仍是 0。
    let (status, body) = send(h.app.clone(), "GET", "/api/v2/topology", Some(&h.admin), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["version"], 0);

    // 合法文档：valid=true 且允许空提醒。
    let (status, body) = send(
        h.app.clone(),
        "POST",
        "/api/v2/topology/validations",
        Some(&h.admin),
        Some(json!({"body": document(&["A", "B"], &[("A", "B", 9.5)])})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["valid"], true);
    assert_eq!(body["stats"]["edges"], 1);
    assert!((body["stats"]["total_length_km"].as_f64().unwrap() - 9.5).abs() < 1e-9);
}

#[tokio::test]
async fn dry_run_reports_diff_without_writing() {
    let h = harness().await;
    let first = document(&["A", "B"], &[("A", "B", 10.0)]);
    let (status, body) = send(
        h.app.clone(),
        "PUT",
        "/api/v2/topology",
        Some(&h.admin),
        Some(json!({"expected_version": 0, "body": first})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["version"], 1);

    let next = document(&["A", "B", "C"], &[("A", "B", 11.0), ("B", "C", 3.0)]);
    let (status, body) = send(
        h.app.clone(),
        "POST",
        "/api/v2/topology/replacements",
        Some(&h.admin),
        Some(json!({"body": next, "expected_version": 1, "dry_run": true})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["imported"], false);
    assert_eq!(body["dry_run"], true);
    assert_eq!(body["version"], 1);
    assert_eq!(body["changes"]["added_nodes"], json!(["C"]));
    assert_eq!(body["changes"]["has_changes"], json!(true));

    let (status, body) = send(h.app.clone(), "GET", "/api/v2/topology", Some(&h.admin), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["version"], 1, "dry_run 不应改版本");
}

#[tokio::test]
async fn import_writes_version_and_audit() {
    let h = harness().await;
    let (status, body) = send(
        h.app.clone(),
        "POST",
        "/api/v2/topology/replacements",
        Some(&h.admin),
        Some(json!({"body": document(&["A", "B"], &[("A", "B", 12.5)]), "expected_version": 0})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["imported"], true);
    assert_eq!(body["version"], 1);
    assert_eq!(body["previous_version"], Value::Null);
    assert_eq!(body["stats"]["nodes"], 2);

    let (status, body) = send(h.app.clone(), "GET", "/api/v2/topology", Some(&h.admin), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["version"], 1);
    assert_eq!(body["body"]["nodes"].as_array().unwrap().len(), 2);

    let (status, body) = send(
        h.app.clone(),
        "GET",
        "/api/v2/audit-logs?limit=20",
        Some(&h.admin),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let records = body["records"].as_array().unwrap();
    let record = records
        .iter()
        .find(|record| record["action"] == "topology.import")
        .unwrap_or_else(|| panic!("没有 topology.import 审计：{records:?}"));
    assert_eq!(record["resource_type"], "topology");
    assert!(record["detail"].as_str().unwrap().contains("12.5"));
}

#[tokio::test]
async fn invalid_import_and_conflict_use_machine_codes() {
    let h = harness().await;
    let (status, body) = send(
        h.app.clone(),
        "POST",
        "/api/v2/topology/replacements",
        Some(&h.admin),
        Some(json!({"body": json!({"nodes": [{"id": ""}], "edges": []})})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "topology_invalid");
    assert!(!body["details"]["issues"].as_array().unwrap().is_empty());

    let first = document(&["A", "B"], &[("A", "B", 10.0)]);
    let (status, _) = send(
        h.app.clone(),
        "PUT",
        "/api/v2/topology",
        Some(&h.admin),
        Some(json!({"expected_version": 0, "body": first})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // 版本已经变成 1，却仍按 0 导入：服务端 409。
    let (status, body) = send(
        h.app.clone(),
        "POST",
        "/api/v2/topology/replacements",
        Some(&h.admin),
        Some(json!({"body": document(&["A", "B", "C"], &[("A", "B", 10.0), ("B", "C", 1.0)]), "expected_version": 0})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
}

#[tokio::test]
async fn permissions_and_auth_precede_body_parsing() {
    let h = harness().await;

    // 无令牌：校验与导入都 401，而且坏 JSON 也不能先报 400/422（先鉴权）。
    let (status, body) = send(
        h.app.clone(),
        "POST",
        "/api/v2/topology/validations",
        None,
        Some(json!({"nodes": "not-an-array"})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(body["code"], "unauthorized");

    let raw = Request::builder()
        .method("POST")
        .uri("/api/v2/topology/replacements")
        .header("content-type", "application/json")
        .body(Body::from("{not json"))
        .unwrap();
    let response = h.app.clone().oneshot(raw).await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    // 只读员：403。
    let (status, body) = send(
        h.app.clone(),
        "POST",
        "/api/v2/topology/validations",
        Some(&h.viewer),
        Some(json!({"body": document(&["A"], &[])})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["code"], "forbidden");
    let (status, body) = send(
        h.app.clone(),
        "POST",
        "/api/v2/topology/replacements",
        Some(&h.viewer),
        Some(json!({"body": document(&["A"], &[])})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
}
