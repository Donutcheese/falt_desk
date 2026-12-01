//! docx 段 73「告警推送拓展：短信 / APP 推送」的 HTTP 层契约回归。
//!
//! 覆盖：未配置网关时渠道台账与 health 如实标注缺口、入队被 422 拒绝（不返回假成功）；
//! 配好网关后入队 → `/flush` 真实发出 POST 并标记已发送（短信走表单、APP 走 JSON+Bearer）；
//! 报文内容与手机号校验分别给出 `invalid_payload` / `invalid_target` 机器码。
//!
//! 网关报文的字段拼装、URL 编码、错误透出在 `api::push_gateway` 里单测，这里只验证 HTTP 语义，
//! 所以用「监听本地端口、收一个请求并回固定状态」的假网关，不引入外部依赖。

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use api::platform_log::PlatformLogWriter;
use api::push_email::EmailStatus;
use api::push_gateway::Gateways;
use api::{router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use persistence::Store;
use serde_json::{json, Value};
use tower::ServiceExt;

struct Harness {
    app: axum::Router,
    token: String,
}

/// 假网关：每个连接读完整请求（按 content-length 补正文），记下来并按固定状态行回包。
fn spawn_fake_gateway(status_line: &'static str) -> (u16, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("绑定假网关端口");
    let port = listener.local_addr().expect("取端口").port();
    let log: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&log);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let sink = Arc::clone(&sink);
            std::thread::spawn(move || {
                let mut buffer = Vec::new();
                let mut chunk = [0_u8; 2048];
                let mut want: Option<usize> = None;
                loop {
                    match stream.read(&mut chunk) {
                        Ok(0) => break,
                        Ok(read) => {
                            buffer.extend_from_slice(&chunk[..read]);
                            if want.is_none() {
                                if let Some(head_end) =
                                    buffer.windows(4).position(|window| window == b"\r\n\r\n")
                                {
                                    let head =
                                        String::from_utf8_lossy(&buffer[..head_end]).to_string();
                                    let length = head
                                        .lines()
                                        .find_map(|line| {
                                            line.to_ascii_lowercase()
                                                .strip_prefix("content-length:")
                                                .and_then(|value| value.trim().parse::<usize>().ok())
                                        })
                                        .unwrap_or(0);
                                    want = Some(head_end + 4 + length);
                                }
                            }
                            if want.is_some_and(|total| buffer.len() >= total) {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
                sink.lock()
                    .expect("请求日志互斥")
                    .push(String::from_utf8_lossy(&buffer).to_string());
                let _ = stream.write_all(status_line.as_bytes());
            });
        }
    });
    (port, log)
}

async fn harness(gateways: Gateways) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.into_path().join("push-gateway.sqlite");
    let store = Store::connect(&path).await.unwrap();
    store.bootstrap_admin("admin", "nari").await.unwrap();
    let principal = store.authenticate("admin", "nari").await.unwrap().unwrap();
    let state = AppState::from_env(store, &path, PlatformLogWriter::open(&path).unwrap())
        .with_email_delivery(EmailStatus::from_lookup(|_| None))
        .with_push_gateways(gateways);
    let token = state.sessions.issue_session(principal).unwrap();
    let app = router(state);
    Harness { app, token }
}

async fn send(
    app: axum::Router,
    method: &str,
    path: &str,
    token: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let builder = Request::builder()
        .method(method)
        .uri(path)
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json");
    let request = match body {
        Some(body) => builder.body(Body::from(body.to_string())).unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    let response = app.oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let value = serde_json::from_slice(&bytes).unwrap_or_else(|_| {
        json!({"raw": String::from_utf8_lossy(&bytes).to_string()})
    });
    (status, value)
}

fn configured_sms_gateway(port: u16) -> Gateways {
    Gateways::from_lookup(|name| match name {
        "FAULT_PLATFORM_SMS_URL" => Some(format!("http://127.0.0.1:{port}/sms")),
        "FAULT_PLATFORM_SMS_TO" => Some("13800138000".to_string()),
        "FAULT_PLATFORM_SMS_USER" => Some("cepri".to_string()),
        "FAULT_PLATFORM_SMS_PASSWORD" => Some("p@ss".to_string()),
        "FAULT_PLATFORM_SMS_SIGN" => Some("行波测距".to_string()),
        _ => None,
    })
}

fn configured_app_gateway(port: u16) -> Gateways {
    Gateways::from_lookup(|name| match name {
        "FAULT_PLATFORM_APP_PUSH_URL" => Some(format!("http://127.0.0.1:{port}/app")),
        "FAULT_PLATFORM_APP_PUSH_TOKEN" => Some("token-9".to_string()),
        _ => None,
    })
}

#[tokio::test]
async fn channels_and_health_report_gateway_gaps() {
    let h = harness(Gateways::from_lookup(|_| None)).await;
    let (status, body) = send(h.app.clone(), "GET", "/api/v2/push/channels", &h.token, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["sms"]["configured"], false, "{body}");
    assert_eq!(body["app"]["configured"], false, "{body}");
    let channels = body["channels"].as_array().expect("渠道数组");
    for channel in ["sms", "app"] {
        let item = channels
            .iter()
            .find(|item| item["channel"] == channel)
            .expect("台账里必须有该渠道");
        assert_eq!(item["available"], false, "{item}");
        assert_eq!(item["state"], "unconfigured", "{item}");
        let reason = item["deferred_reason"].as_str().expect("原因");
        assert!(reason.starts_with("未接入"), "{reason}");
        assert!(
            !item["required_config"].as_array().unwrap().is_empty(),
            "要写清缺什么配置: {item}"
        );
    }

    let (status, body) = send(h.app, "GET", "/api/v1/health", &h.token, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["push_gateways"]["sms"]["configured"], false, "{body}");
    assert_eq!(body["push_gateways"]["app"]["configured"], false, "{body}");
    assert_eq!(body["push_gateways"]["sms"]["channel"], "sms");
}

#[tokio::test]
async fn sms_and_app_enqueue_rejected_without_gateway() {
    let h = harness(Gateways::from_lookup(|_| None)).await;
    for (channel, env_name) in [
        ("sms", "FAULT_PLATFORM_SMS_URL"),
        ("app", "FAULT_PLATFORM_APP_PUSH_URL"),
    ] {
        let (status, body) = send(
            h.app.clone(),
            "POST",
            "/api/v2/push/outbox",
            &h.token,
            Some(json!({
                "target": "13800138000",
                "payload": "线路跳闸",
                "channel": channel
            })),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert_eq!(body["code"], "channel_unavailable", "{body}");
        let message = body["message"].as_str().expect("错误说明");
        assert!(message.contains(env_name), "要点名缺哪个变量: {message}");
    }
    // 被拒绝的渠道不能落进队列
    let (status, body) = send(h.app, "GET", "/api/v2/push/outbox", &h.token, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 0, "{body}");
}

#[tokio::test]
async fn sms_enqueue_then_flush_posts_form_to_gateway() {
    let (port, seen) =
        spawn_fake_gateway("HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
    let h = harness(configured_sms_gateway(port)).await;
    let (status, body) = send(
        h.app.clone(),
        "POST",
        "/api/v2/push/outbox",
        &h.token,
        Some(json!({
            "target": "13900139000",
            "payload": "线路跳闸，请立即处置",
            "channel": "sms"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["channel"], "sms", "{body}");

    let (status, body) = send(
        h.app.clone(),
        "POST",
        "/api/v2/push/outbox/flush",
        &h.token,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["sent"], 1, "短信应真的投递成功: {body}");
    assert_eq!(body["failed"], 0, "{body}");

    let request = seen
        .lock()
        .expect("请求日志互斥")
        .first()
        .cloned()
        .unwrap_or_default();
    assert!(request.starts_with("POST /sms "), "{request}");
    assert!(
        request.to_ascii_lowercase().contains("content-type: application/x-www-form-urlencoded"),
        "短信网关要收表单: {request}"
    );
    // 入队时 target 优先于默认接收人；正文要 URL 编码，不能把中文原样塞进表单
    assert!(request.contains("mobile=13900139000"), "{request}");
    assert!(request.contains("content=%E7%BA%BF%E8%B7%AF"), "{request}");
    assert!(request.contains("user=cepri"), "{request}");
    assert!(!request.contains("p@ss"), "口令不能进日志: {request}");

    let (status, body) = send(h.app, "GET", "/api/v2/push/outbox?status=sent", &h.token, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 1, "{body}");
    assert_eq!(body["records"][0]["channel"], "sms", "{body}");
    assert_eq!(body["records"][0]["status"], "sent", "{body}");
}

#[tokio::test]
async fn app_enqueue_then_flush_posts_json_with_bearer() {
    let (port, seen) =
        spawn_fake_gateway("HTTP/1.1 201 Created\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
    let h = harness(configured_app_gateway(port)).await;
    let (status, body) = send(
        h.app.clone(),
        "POST",
        "/api/v2/push/outbox",
        &h.token,
        Some(json!({
            "target": "device-1",
            "payload": "{\"title\":\"告警\",\"body\":\"线路跳闸\",\"targets\":[\"device-1\",\"device-2\"]}",
            "channel": "app"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    let (status, body) = send(
        h.app.clone(),
        "POST",
        "/api/v2/push/outbox/flush",
        &h.token,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["sent"], 1, "APP 推送应真的投递成功: {body}");

    let request = seen
        .lock()
        .expect("请求日志互斥")
        .first()
        .cloned()
        .unwrap_or_default();
    assert!(request.starts_with("POST /app "), "{request}");
    assert!(
        request.to_ascii_lowercase().contains("authorization: bearer token-9"),
        "{request}"
    );
    assert!(request.contains("\"title\":\"告警\""), "{request}");
    assert!(request.contains("\"targets\":[\"device-1\",\"device-2\"]"), "{request}");

    let (status, body) = send(h.app, "GET", "/api/v2/push/outbox?status=sent", &h.token, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["records"][0]["channel"], "app", "{body}");
}

#[tokio::test]
async fn gateway_payload_and_target_validation_return_machine_codes() {
    let h = harness(configured_sms_gateway(9)).await;
    let (status, body) = send(
        h.app.clone(),
        "POST",
        "/api/v2/push/outbox",
        &h.token,
        Some(json!({"target": "13800138000", "payload": "{\"to\":\"13800138000\"}", "channel": "sms"})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "invalid_payload", "{body}");

    let (status, body) = send(
        h.app.clone(),
        "POST",
        "/api/v2/push/outbox",
        &h.token,
        Some(json!({"target": "不是手机号", "payload": "线路跳闸", "channel": "sms"})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "invalid_target", "{body}");

    let h = harness(configured_app_gateway(9)).await;
    let (status, body) = send(
        h.app,
        "POST",
        "/api/v2/push/outbox",
        &h.token,
        Some(json!({"target": "device-1", "payload": "{\"title\":\"告警\"}", "channel": "app"})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "invalid_payload", "{body}");
}
