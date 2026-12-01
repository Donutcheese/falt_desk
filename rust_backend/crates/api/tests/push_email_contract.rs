//! docx 段 72「告警推送拓展：短信/邮件/APP」的邮件渠道契约回归。
//!
//! 覆盖：未配置 SMTP 时渠道台账如实标注缺口、入队被 422 拒绝（不返回假成功）；
//! 配好 SMTP 后 `POST /api/v2/push/outbox` 入队 → `POST /flush` 真实走完 SMTP 会话并标记已发送；
//! 收件人缺失/正文为空分别给出 `invalid_target` / `empty_payload` 机器码。
//!
//! SMTP 报文格式（编码、折行、点填充）在 `api::push_email` 里单测，这里只验证 HTTP 层语义。

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use api::platform_log::PlatformLogWriter;
use api::push_email::{EmailStatus, SmtpConfig};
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

/// 极简 SMTP 服务器：来一个连接服务一个，按标准应答，把 DATA 内容记下来。
fn spawn_fake_smtp() -> (u16, Arc<Mutex<Vec<String>>>, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("绑定假 SMTP 端口");
    let port = listener.local_addr().expect("取端口").port();
    let log: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let log_handle = Arc::clone(&log);
    let handle = std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { break };
            let log = Arc::clone(&log_handle);
            std::thread::spawn(move || {
                let mut writer = match stream.try_clone() {
                    Ok(writer) => writer,
                    Err(_) => return,
                };
                let mut reader = BufReader::new(stream);
                let _ = writer.write_all(b"220 fake-smtp ready\r\n");
                let _ = writer.flush();
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        break;
                    }
                    let trimmed = line.trim_end_matches(['\r', '\n']).to_string();
                    log.lock().unwrap().push(trimmed.clone());
                    if trimmed == "QUIT" {
                        let _ = writer.write_all(b"221 bye\r\n");
                        let _ = writer.flush();
                        break;
                    }
                    if trimmed == "DATA" {
                        let _ = writer.write_all(b"354 end with .\r\n");
                        let _ = writer.flush();
                        let mut data = String::new();
                        loop {
                            let mut data_line = String::new();
                            if reader.read_line(&mut data_line).unwrap_or(0) == 0 {
                                break;
                            }
                            if data_line == ".\r\n" {
                                break;
                            }
                            data.push_str(&data_line);
                        }
                        log.lock().unwrap().push(format!("DATA:{data}"));
                        let _ = writer.write_all(b"250 queued\r\n");
                        let _ = writer.flush();
                        continue;
                    }
                    let _ = writer.write_all(b"250 ok\r\n");
                    let _ = writer.flush();
                }
            });
        }
    });
    (port, log, handle)
}

async fn harness(email: EmailStatus) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.into_path().join("push-email.sqlite");
    let store = Store::connect(&path).await.unwrap();
    store.bootstrap_admin("admin", "nari").await.unwrap();
    let principal = store.authenticate("admin", "nari").await.unwrap().unwrap();
    let state = AppState::from_env(store, &path, PlatformLogWriter::open(&path).unwrap())
        .with_email_delivery(email);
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
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header("authorization", format!("Bearer {token}"));
    let request = match body {
        Some(body) => builder
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap(),
        None => {
            builder = builder.header("content-type", "application/json");
            builder.body(Body::empty()).unwrap()
        }
    };
    let response = app.oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let value = serde_json::from_slice(&bytes).unwrap_or_else(|_| {
        json!({"raw": String::from_utf8_lossy(&bytes).to_string()})
    });
    (status, value)
}

fn configured_email(port: u16, default_recipients: Vec<&str>) -> EmailStatus {
    EmailStatus::Configured(
        SmtpConfig::plain("127.0.0.1", port, "fault@cepri.local")
            .with_default_recipients(default_recipients.into_iter().map(str::to_string).collect()),
    )
}

#[tokio::test]
async fn channels_ledger_lists_email_gap_without_smtp_config() {
    let h = harness(EmailStatus::from_lookup(|_| None)).await;
    let (status, body) = send(h.app, "GET", "/api/v2/push/channels", &h.token, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 6, "六类渠道都要登记: {body}");
    assert_eq!(body["available"], 1, "未配置 SMTP 时只有 HTTP 可投递: {body}");
    assert_eq!(body["email"]["configured"], false);
    let email = body["channels"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["channel"] == "email")
        .expect("台账里必须有邮件渠道");
    assert_eq!(email["state"], "unconfigured");
    let required = email["required_config"].to_string();
    assert!(required.contains("FAULT_PLATFORM_SMTP_HOST"), "{required}");
}

#[tokio::test]
async fn enqueue_email_without_config_is_rejected_not_faked() {
    let h = harness(EmailStatus::from_lookup(|_| None)).await;
    let (status, body) = send(
        h.app.clone(),
        "POST",
        "/api/v2/push/outbox",
        &h.token,
        Some(json!({
            "channel": "email",
            "target": "ops@cepri.local",
            "payload": "{\"subject\":\"线路跳闸\",\"body\":\"A 相接地\"}"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "channel_unavailable", "{body}");
    // 现场排障需要直接看到该配哪个环境变量，不能只说「未接入」。
    let message = body["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("FAULT_PLATFORM_SMTP_HOST"),
        "422 消息要列出缺失的环境变量: {message}"
    );
    let (status, list) = send(h.app, "GET", "/api/v2/push/outbox", &h.token, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list["total"], 0, "被拒的推送不能留在队列里: {list}");
}

#[tokio::test]
async fn configured_email_delivers_through_smtp_on_flush() {
    let (port, log, server) = spawn_fake_smtp();
    let h = harness(configured_email(port, vec!["ops@cepri.local"])).await;
    let (status, body) = send(
        h.app.clone(),
        "POST",
        "/api/v2/push/outbox",
        &h.token,
        Some(json!({
            "channel": "email",
            "target": "",
            "payload": "{\"subject\":\"线路跳闸\",\"body\":\"A 相接地，距 A 端 12.5 km\"}"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["channel"], "email");
    let id = body["id"].as_i64().expect("应有入队 id");

    let (status, flushed) = send(
        h.app.clone(),
        "POST",
        "/api/v2/push/outbox/flush",
        &h.token,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{flushed}");
    assert_eq!(flushed["sent"], 1, "应真实投递一封: {flushed}");

    let commands = log.lock().unwrap().clone();
    assert!(
        commands
            .iter()
            .any(|line| line == "RCPT TO:<ops@cepri.local>"),
        "收件人取默认组: {commands:?}"
    );
    let data = commands
        .iter()
        .find(|line| line.starts_with("DATA:"))
        .expect("应发 DATA");
    assert!(data.contains("Content-Transfer-Encoding: base64"), "正文走 base64: {data}");
    assert!(data.contains("Subject: =?UTF-8?B?"), "主题走 RFC 2047: {data}");
    let _ = server;
    drop(server);

    let (status, list) = send(
        h.app,
        "GET",
        "/api/v2/push/outbox?limit=10",
        &h.token,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let record = list["records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == json!(id))
        .expect("队列里应有该记录");
    assert_eq!(record["status"], "sent", "{record}");
    assert_eq!(record["channel"], "email");
}

#[tokio::test]
async fn email_enqueue_validates_recipients_and_body() {
    // 不配默认收件人：target 非法时拿不到兜底，必须报 invalid_target。
    let (port, _log, server) = spawn_fake_smtp();
    let h = harness(configured_email(port, Vec::new())).await;
    let (status, body) = send(
        h.app.clone(),
        "POST",
        "/api/v2/push/outbox",
        &h.token,
        Some(json!({
            "channel": "email",
            "target": "not-an-address",
            "payload": "{\"subject\":\"x\",\"body\":\"y\"}"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "invalid_target", "{body}");

    let (status, body) = send(
        h.app.clone(),
        "POST",
        "/api/v2/push/outbox",
        &h.token,
        Some(json!({
            "channel": "email",
            "target": "ops@cepri.local",
            "payload": "{\"subject\":\"x\",\"body\":\"  \"}"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "empty_payload", "{body}");

    // 未知渠道与未接入渠道各有机器码，界面据此给出不同提示。
    let (status, body) = send(
        h.app,
        "POST",
        "/api/v2/push/outbox",
        &h.token,
        Some(json!({"channel": "sms", "target": "13800000000", "payload": "x"})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "channel_unavailable", "{body}");
    drop(server);
}
