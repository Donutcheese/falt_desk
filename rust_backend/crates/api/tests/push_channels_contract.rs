//! docx 817 段 71「FTP/61850 第三方对接」与段 72「短信/邮件/APP 推送拓展」的渠道契约。
//!
//! 覆盖：渠道台账 6 条且只有 `web_http` 可用、未接入渠道写清缺口、未接入渠道入队被拒（422）、
//! 未知渠道 422、`web_http` 入队 201 且队列记录带渠道、未登录 401。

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
        keep.join("push-channels.sqlite")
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
async fn push_channels_report_only_http_as_available() {
    let harness = harness().await;
    let (status, body) = send(
        harness.app.clone(),
        "GET",
        "/api/v2/push/channels",
        Some(&harness.admin),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 6, "{body}");
    assert_eq!(body["available"], 1, "{body}");
    assert_eq!(body["deferred"], 5, "{body}");
    let caliber = body["caliber"].as_str().unwrap();
    assert!(caliber.contains("available=true"), "{caliber}");
    assert!(body["http_dispatcher"]["max_attempts"].as_i64().unwrap() >= 1, "{body}");

    let channels = body["channels"].as_array().unwrap();
    let names: Vec<&str> = channels
        .iter()
        .map(|item| item["channel"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        vec!["web_http", "sms", "email", "app", "ftp", "iec61850"],
        "{body}"
    );
    for item in channels {
        if item["channel"] == "web_http" {
            assert_eq!(item["available"], true, "{item}");
            assert_eq!(item["state"], "ready", "{item}");
            assert!(item["deferred_reason"].is_null(), "{item}");
            continue;
        }
        assert_eq!(item["available"], false, "{item}");
        assert_eq!(item["state"], "unconfigured", "{item}");
        let reason = item["deferred_reason"].as_str().unwrap();
        assert!(reason.contains("未接入"), "{item}");
        assert!(!item["required_config"].as_array().unwrap().is_empty(), "{item}");
    }
}

#[tokio::test]
async fn push_channels_reject_unavailable_and_unknown_channels() {
    let harness = harness().await;
    let (status, body) = send(
        harness.app.clone(),
        "POST",
        "/api/v2/push/outbox",
        Some(&harness.admin),
        Some(serde_json::json!({
            "target": "http://127.0.0.1:9/hook",
            "payload": "{\"fault\":\"line-a\"}",
            "channel": "sms"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "channel_unavailable", "{body}");
    let message = body["message"].as_str().unwrap();
    // 轮 49 起短信是「已接入但未配网关」：必须点名缺哪个环境变量，运维才知道该配什么。
    assert!(message.contains("短信"), "{message}");
    assert!(message.contains("FAULT_PLATFORM_SMS_URL"), "{message}");

    let (status, body) = send(
        harness.app.clone(),
        "POST",
        "/api/v2/push/outbox",
        Some(&harness.admin),
        Some(serde_json::json!({
            "target": "http://127.0.0.1:9/hook",
            "payload": "x",
            "channel": "fax"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "unknown_channel", "{body}");

    // 被拒绝的渠道不能落进队列，避免界面把「没发出去」当成功。
    let (status, body) = send(
        harness.app.clone(),
        "GET",
        "/api/v2/push/outbox",
        Some(&harness.admin),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 0, "{body}");
}

#[tokio::test]
async fn push_outbox_enqueue_records_channel() {
    let harness = harness().await;
    let (status, body) = send(
        harness.app.clone(),
        "POST",
        "/api/v2/push/outbox",
        Some(&harness.admin),
        Some(serde_json::json!({
            "target": "http://127.0.0.1:9/hook",
            "payload": "{\"fault\":\"line-a\"}"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["channel"], "web_http", "{body}");
    let id = body["id"].as_i64().unwrap();

    let (status, body) = send(
        harness.app.clone(),
        "GET",
        "/api/v2/push/outbox",
        Some(&harness.admin),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 1, "{body}");
    let record = &body["records"][0];
    assert_eq!(record["id"], id, "{body}");
    assert_eq!(record["channel"], "web_http", "{body}");
    assert_eq!(record["status"], "pending", "{body}");

    let (status, _) = send(
        harness.app.clone(),
        "GET",
        "/api/v2/push/channels",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}
