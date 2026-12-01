//! 告警分级参数（docx 段 62：阈值 / 延时 / 屏蔽）的接口契约回归。
//!
//! 覆盖：策略台账读写、参数校验错误码、阈值丢告警、延时进待确认队列（202）、
//! 屏蔽窗口合并、删除复位、权限与审计留痕。

use api::{platform_log::PlatformLogWriter, router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use persistence::Store;
use serde_json::{json, Value};
use tower::ServiceExt;

struct Harness {
    app: axum::Router,
    store: Store,
    token: String,
    _dir: tempfile::TempDir,
}

async fn harness() -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("alarm-policy.sqlite");
    let store = Store::connect(&path).await.unwrap();
    let password = uuid::Uuid::new_v4().to_string();
    store.bootstrap_admin("admin", &password).await.unwrap();
    let principal = store.authenticate("admin", &password).await.unwrap().unwrap();
    let state = AppState::from_env(
        store.clone(),
        &path,
        PlatformLogWriter::open(&path).unwrap(),
    );
    let token = state.sessions.issue_session(principal).unwrap();
    Harness {
        app: router(state),
        store,
        token,
        _dir: dir,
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

fn alarm_body(category: &str, level: &str, title: &str) -> Value {
    json!({
        "level": level,
        "category": category,
        "title": title,
        "content": "现场上报",
        "line_id": "line-1",
        "line_name": "220kV 甲线",
        "device_id": "dev-a",
        "source": "rule",
        "occurred_at": "2026-10-19T01:00:00.000+00:00",
    })
}

#[tokio::test]
async fn policies_can_be_written_listed_and_deleted() {
    let h = harness().await;
    // 空台账也要带口径，前端据此显示「未配置即按上报入库」。
    let (status, body) = send(
        h.app.clone(),
        "GET",
        "/api/v2/alarms/policies",
        Some(&h.token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["total"], 0);
    assert!(body["caliber"].as_str().unwrap().contains("阈值"));
    assert_eq!(body["limits"]["delay_seconds_max"], 3600);
    assert_eq!(body["limits"]["silence_seconds_max"], 86400);
    assert!(body["category_presets"].as_array().unwrap().len() >= 5);

    let payload = json!({
        "level": "critical",
        "threshold_value": 1200.5,
        "delay_seconds": 30,
        "silence_seconds": 600,
        "enabled": true,
        "note": "现场定值",
    });
    let (status, body) = send(
        h.app.clone(),
        "PUT",
        "/api/v2/alarms/policies/%E7%BA%BF%E8%B7%AF%E7%9F%AD%E8%B7%AF",
        Some(&h.token),
        Some(payload),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["policy"]["category"], "线路短路");
    assert_eq!(body["policy"]["revision"], 1);
    assert_eq!(body["policy"]["threshold_value"], 1200.5);
    assert_eq!(body["policy"]["updated_by"], "admin");

    let (status, body) = send(
        h.app.clone(),
        "GET",
        "/api/v2/alarms/policies",
        Some(&h.token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["total"], 1);
    assert_eq!(body["records"][0]["delay_seconds"], 30);

    // 审计要留痕：策略变更属于参数类操作。
    let audits = h
        .store
        .list_audit_filtered(
            &persistence::AuditQuery {
                action: Some("alarm.policy.update".to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(audits.total, 1);

    let (status, body) = send(
        h.app.clone(),
        "DELETE",
        "/api/v2/alarms/policies/%E7%BA%BF%E8%B7%AF%E7%9F%AD%E8%B7%AF",
        Some(&h.token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["deleted"], true);

    let (status, body) = send(
        h.app.clone(),
        "DELETE",
        "/api/v2/alarms/policies/%E7%BA%BF%E8%B7%AF%E7%9F%AD%E8%B7%AF",
        Some(&h.token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["code"], "not_found");
}

#[tokio::test]
async fn invalid_parameters_are_rejected_with_machine_codes() {
    let h = harness().await;
    let cases = [
        (json!({"delay_seconds": 7200}), "invalid_delay"),
        (json!({"silence_seconds": 90000}), "invalid_silence"),
        (json!({"threshold_value": -1}), "invalid_threshold"),
        (json!({"level": "urgent"}), "invalid_level"),
    ];
    for (payload, expected) in cases {
        let (status, body) = send(
            h.app.clone(),
            "PUT",
            "/api/v2/alarms/policies/%E7%BA%BF%E8%B7%AF%E7%9F%AD%E8%B7%AF",
            Some(&h.token),
            Some(payload),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert_eq!(body["code"], expected, "{body}");
    }

    // 空分类直接拒绝（防止有人把策略挂到空白分类上）。
    let (status, body) = send(
        h.app.clone(),
        "PUT",
        "/api/v2/alarms/policies/%20%20",
        Some(&h.token),
        Some(json!({"delay_seconds": 10})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["code"], "invalid_category");

    // 未登录不可读写。
    let (status, _) = send(
        h.app.clone(),
        "GET",
        "/api/v2/alarms/policies",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn threshold_policy_blocks_below_threshold_alarm() {
    let h = harness().await;
    let (status, _) = send(
        h.app.clone(),
        "PUT",
        "/api/v2/alarms/policies/%E7%94%B5%E6%B5%81%E6%B3%A2%E5%8A%A8",
        Some(&h.token),
        Some(json!({"threshold_value": 100.0})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let mut body = alarm_body("电流波动", "warning", "电流波动超限");
    body["metric_value"] = json!(48.0);
    let (status, body) = send(
        h.app.clone(),
        "POST",
        "/api/v2/alarms",
        Some(&h.token),
        Some(body),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["status"], "skipped");
    assert_eq!(body["policy"]["code"], "below_threshold");
    assert!(body["id"].is_null());

    // 没到阈值不收，统计里也不该出现这条分类。
    let (status, body) = send(
        h.app.clone(),
        "GET",
        "/api/v2/alarms?category=%E7%94%B5%E6%B5%81%E6%B3%A2%E5%8A%A8",
        Some(&h.token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["total"], 0);

    let mut body = alarm_body("电流波动", "warning", "电流波动超限");
    body["metric_value"] = json!(180.0);
    let (status, body) = send(
        h.app.clone(),
        "POST",
        "/api/v2/alarms",
        Some(&h.token),
        Some(body),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["status"], "active");
    assert!(body["policy"]["applied"].as_bool().unwrap());
}

#[tokio::test]
async fn delay_policy_returns_pending_until_window_elapses() {
    let h = harness().await;
    let (status, _) = send(
        h.app.clone(),
        "PUT",
        "/api/v2/alarms/policies/%E6%95%B0%E6%8D%AE%E5%BC%82%E5%B8%B8",
        Some(&h.token),
        Some(json!({"delay_seconds": 2})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let body = alarm_body("数据异常", "warning", "数据校验异常");
    let (status, first) = send(
        h.app.clone(),
        "POST",
        "/api/v2/alarms",
        Some(&h.token),
        Some(body.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{first}");
    assert_eq!(first["status"], "pending");
    assert_eq!(first["policy"]["code"], "delay_pending");
    assert!(first["id"].is_null());

    let (status, second) = send(
        h.app.clone(),
        "POST",
        "/api/v2/alarms",
        Some(&h.token),
        Some(body.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(second["status"], "pending");
    assert!(second["policy"]["fires_in_seconds"].as_i64().unwrap() <= 2);

    // 待确认期间台账里没有记录。
    let (_, listed) = send(
        h.app.clone(),
        "GET",
        "/api/v2/alarms?category=%E6%95%B0%E6%8D%AE%E5%BC%82%E5%B8%B8",
        Some(&h.token),
        None,
    )
    .await;
    assert_eq!(listed["total"], 0);

    tokio::time::sleep(std::time::Duration::from_millis(2100)).await;
    let (status, confirmed) = send(
        h.app.clone(),
        "POST",
        "/api/v2/alarms",
        Some(&h.token),
        Some(body),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{confirmed}");
    assert_eq!(confirmed["status"], "active");
    assert!(confirmed["policy"]["confirmed_after_seconds"]
        .as_i64()
        .unwrap()
        >= 2);
}

#[tokio::test]
async fn silence_policy_merges_repeated_alarm_in_window() {
    let h = harness().await;
    let (status, _) = send(
        h.app.clone(),
        "PUT",
        "/api/v2/alarms/policies/%E7%BA%BF%E8%B7%AF%E6%8E%A5%E5%9C%B0",
        Some(&h.token),
        Some(json!({"silence_seconds": 600})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let body = alarm_body("线路接地", "critical", "线路接地");
    // 屏蔽窗口按「最近上报时间」判定，所以这里用当前时间戳（补传历史数据不进窗口）。
    let mut body = body;
    body["occurred_at"] = json!(chrono::Utc::now().to_rfc3339());
    let (status, first) = send(
        h.app.clone(),
        "POST",
        "/api/v2/alarms",
        Some(&h.token),
        Some(body.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{first}");
    let first_id = first["id"].as_i64().unwrap();

    let (status, merged) = send(
        h.app.clone(),
        "POST",
        "/api/v2/alarms",
        Some(&h.token),
        Some(body),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{merged}");
    assert_eq!(merged["id"], first_id);
    assert_eq!(merged["deduplicated"], true);
    assert!(merged["revision"].as_i64().unwrap() > first["revision"].as_i64().unwrap());

    let (_, listed) = send(
        h.app.clone(),
        "GET",
        "/api/v2/alarms?category=%E7%BA%BF%E8%B7%AF%E6%8E%A5%E5%9C%B0",
        Some(&h.token),
        None,
    )
    .await;
    assert_eq!(listed["total"], 1);

    // 补传一条历史数据：只要窗口内已有未结案告警，同样只刷新不新增。
    let mut old = alarm_body("线路接地", "critical", "线路接地");
    old["occurred_at"] = json!("2026-10-19T01:00:00.000+00:00");
    let (status, extra) = send(
        h.app.clone(),
        "POST",
        "/api/v2/alarms",
        Some(&h.token),
        Some(old),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{extra}");
    assert_eq!(extra["id"].as_i64().unwrap(), first_id);
    assert_eq!(extra["deduplicated"], true);
    let (_, listed) = send(
        h.app.clone(),
        "GET",
        "/api/v2/alarms?category=%E7%BA%BF%E8%B7%AF%E6%8E%A5%E5%9C%B0",
        Some(&h.token),
        None,
    )
    .await;
    assert_eq!(listed["total"], 1);
}
