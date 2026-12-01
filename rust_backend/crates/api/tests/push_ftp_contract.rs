//! docx 段 71「接口对外推送：提供 HTTP 标准接口，支持对接电力运维平台、调度平台等第三方平台
//! （FTP/61850）」里 FTP 文件投递的 HTTP 层契约回归。
//!
//! 覆盖：未配置 FTP 服务器时台账与 health 如实标注缺口、入队被 422 拒绝（不返回假成功）；
//! 配好后入队 → `/flush` 真实登录并 `STOR` 上传文件、内容与文件名都符合约定；
//! payload 与文件名校验分别给出 `invalid_payload` / `invalid_target` 机器码。
//!
//! FTP 协议细节（命令序列、PASV 解析、确认码）在 `api::push_ftp` 里单测，这里只验证 HTTP 语义，
//! 所以用「监听本地端口、按标准应答 + 写文件」的假 FTP 服务器，不引入外部依赖。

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

/// 假 FTP 服务器的返回值：端口 + 收到的命令行 + 落盘的正文。
type FakeFtp = (u16, Arc<Mutex<Vec<String>>>, Arc<Mutex<Vec<u8>>>);

/// 假 FTP 服务器：只实现登录 + PASV + STOR，够覆盖投递链路；请求按行记进日志。
fn spawn_fake_ftp() -> FakeFtp {
    let listener = TcpListener::bind("127.0.0.1:0").expect("绑定假 FTP 端口");
    let port = listener.local_addr().expect("取端口").port();
    let commands: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let stored: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
    let commands_handle = Arc::clone(&commands);
    let stored_handle = Arc::clone(&stored);
    std::thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        let _ = stream.write_all(b"220 fake ftp ready\r\n");
        let mut buffer: Vec<u8> = Vec::new();
        let mut data_listener: Option<TcpListener> = None;
        loop {
            let mut chunk = [0_u8; 512];
            let read = match stream.read(&mut chunk) {
                Ok(0) => break,
                Ok(count) => count,
                Err(_) => break,
            };
            buffer.extend_from_slice(&chunk[..read]);
            while let Some(index) = buffer.iter().position(|byte| *byte == b'\n') {
                let line: Vec<u8> = buffer.drain(..=index).collect();
                let command = String::from_utf8_lossy(&line).trim().to_string();
                if command.is_empty() {
                    continue;
                }
                commands_handle.lock().expect("命令日志互斥").push(command.clone());
                let upper = command.to_uppercase();
                if upper.starts_with("USER") {
                    let _ = stream.write_all(b"331 need password\r\n");
                } else if upper.starts_with("PASS") {
                    let _ = stream.write_all(b"230 logged in\r\n");
                } else if upper.starts_with("TYPE") {
                    let _ = stream.write_all(b"200 type set\r\n");
                } else if upper.starts_with("CWD") {
                    let _ = stream.write_all(b"250 directory changed\r\n");
                } else if upper == "PASV" {
                    let data_listener_local = TcpListener::bind("127.0.0.1:0").expect("绑定假数据端口");
                    let data_port = data_listener_local.local_addr().expect("取数据端口").port();
                    let reply = format!(
                        "227 Entering Passive Mode (127,0,0,1,{},{}).\r\n",
                        data_port / 256,
                        data_port % 256
                    );
                    let _ = stream.write_all(reply.as_bytes());
                    data_listener = Some(data_listener_local);
                } else if upper.starts_with("STOR") {
                    let _ = stream.write_all(b"150 opening data connection\r\n");
                    if let Some(listener) = data_listener.take() {
                        if let Ok((mut data, _)) = listener.accept() {
                            let mut collected: Vec<u8> = Vec::new();
                            let mut chunk = [0_u8; 1024];
                            while let Ok(count) = data.read(&mut chunk) {
                                if count == 0 {
                                    break;
                                }
                                collected.extend_from_slice(&chunk[..count]);
                            }
                            *stored_handle.lock().expect("文件互斥") = collected;
                        }
                    }
                    let _ = stream.write_all(b"226 transfer complete\r\n");
                } else if upper == "QUIT" {
                    let _ = stream.write_all(b"221 bye\r\n");
                    return;
                }
            }
        }
    });
    (port, commands, stored)
}

async fn harness(gateways: Gateways) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.into_path().join("push-ftp.sqlite");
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
    let value =
        serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({"raw": String::from_utf8_lossy(&bytes).to_string()}));
    (status, value)
}

fn configured_ftp(port: u16) -> Gateways {
    Gateways::from_lookup(|name| match name {
        "FAULT_PLATFORM_FTP_HOST" => Some("127.0.0.1".to_string()),
        "FAULT_PLATFORM_FTP_PORT" => Some(port.to_string()),
        "FAULT_PLATFORM_FTP_USER" => Some("cepri".to_string()),
        "FAULT_PLATFORM_FTP_PASSWORD" => Some("p@ss-round51".to_string()),
        "FAULT_PLATFORM_FTP_DIR" => Some("tide/wave".to_string()),
        "FAULT_PLATFORM_FTP_FILE_NAME" => Some("wave-alarm-${timestamp}.json".to_string()),
        _ => None,
    })
}

#[tokio::test]
async fn ftp_channel_catalog_and_health_report_gap() {
    let h = harness(Gateways::from_lookup(|_| None)).await;
    let (status, body) = send(h.app.clone(), "GET", "/api/v2/push/channels", &h.token, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ftp"]["configured"], false, "{body}");
    assert!(body["ftp"]["transport"].is_null(), "{body}");
    let channels = body["channels"].as_array().expect("渠道数组");
    let item = channels
        .iter()
        .find(|item| item["channel"] == "ftp")
        .expect("台账里必须有 ftp");
    assert_eq!(item["available"], false, "{item}");
    assert_eq!(item["state"], "unconfigured", "{item}");
    assert!(item["deferred_reason"]
        .as_str()
        .expect("原因")
        .starts_with("未接入FTP通道"), "{item}");
    let required = item["required_config"].as_array().expect("缺项列表");
    assert!(
        required.iter().any(|entry| entry
            .as_str()
            .is_some_and(|text| text.contains("FAULT_PLATFORM_FTP_HOST"))),
        "要写清缺哪个环境变量: {item}"
    );
    assert!(item["caliber"]
        .as_str()
        .expect("口径")
        .contains("STOR"), "{item}");

    let (status, body) = send(h.app, "GET", "/api/v1/health", &h.token, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["push_gateways"]["ftp"]["configured"], false, "{body}");
    assert_eq!(body["push_gateways"]["ftp"]["channel"], "ftp");
}

#[tokio::test]
async fn ftp_enqueue_rejected_without_server() {
    let h = harness(Gateways::from_lookup(|_| None)).await;
    let (status, body) = send(
        h.app.clone(),
        "POST",
        "/api/v2/push/outbox",
        &h.token,
        Some(json!({
            "target": "alarm-1.json",
            "payload": "线路跳闸",
            "channel": "ftp"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "channel_unavailable", "{body}");
    let message = body["message"].as_str().expect("错误说明");
    assert!(
        message.contains("FAULT_PLATFORM_FTP_HOST"),
        "要点名缺哪个变量: {message}"
    );
    let (status, body) = send(h.app, "GET", "/api/v2/push/outbox", &h.token, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 0, "{body}");
}

#[tokio::test]
async fn ftp_enqueue_then_flush_uploads_file() {
    let (port, commands, stored) = spawn_fake_ftp();
    let h = harness(configured_ftp(port)).await;
    let (status, body) = send(
        h.app.clone(),
        "POST",
        "/api/v2/push/outbox",
        &h.token,
        Some(json!({
            "target": "alarm-7.json",
            "payload": "杨马线 A 相故障，故障距离 12.4 km",
            "channel": "ftp"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["channel"], "ftp", "{body}");
    assert_eq!(body["status"], "pending", "{body}");

    let (status, body) = send(
        h.app.clone(),
        "POST",
        "/api/v2/push/outbox/flush",
        &h.token,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["sent"], 1, "{body}");

    let commands = commands.lock().expect("命令日志互斥").clone();
    assert!(commands.iter().any(|item| item == "USER cepri"), "{commands:?}");
    assert!(commands.iter().any(|item| item == "PASS p@ss-round51"), "{commands:?}");
    assert!(commands.iter().any(|item| item == "CWD tide/wave"), "{commands:?}");
    assert!(commands.iter().any(|item| item == "STOR alarm-7.json"), "{commands:?}");
    let stored = stored.lock().expect("文件互斥").clone();
    let text = String::from_utf8_lossy(&stored).to_string();
    assert!(text.starts_with("杨马线 A 相故障"), "落盘内容不对: {text}");
    assert!(text.ends_with('\n'), "落盘内容应以换行结尾: {text:?}");

    let (status, body) = send(
        h.app,
        "GET",
        "/api/v2/push/outbox?status=sent",
        &h.token,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 1, "{body}");
    assert_eq!(body["records"][0]["channel"], "ftp", "{body}");
    assert_eq!(body["records"][0]["last_error"], Value::Null, "{body}");
}

#[tokio::test]
async fn ftp_payload_and_file_name_validation_return_machine_codes() {
    let (port, _commands, _stored) = spawn_fake_ftp();
    let h = harness(configured_ftp(port)).await;
    // 不是合法 JSON 的 payload
    let (status, body) = send(
        h.app.clone(),
        "POST",
        "/api/v2/push/outbox",
        &h.token,
        Some(json!({
            "target": "alarm-1.json",
            "payload": "{broken",
            "channel": "ftp"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "invalid_payload", "{body}");

    // payload 缺正文
    let (status, body) = send(
        h.app.clone(),
        "POST",
        "/api/v2/push/outbox",
        &h.token,
        Some(json!({
            "target": "alarm-1.json",
            "payload": "{\"file_name\":\"a.json\"}",
            "channel": "ftp"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "invalid_payload", "{body}");

    // target 带路径分隔符
    let (status, body) = send(
        h.app.clone(),
        "POST",
        "/api/v2/push/outbox",
        &h.token,
        Some(json!({
            "target": "../alarm-1.json",
            "payload": "线路跳闸",
            "channel": "ftp"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "invalid_target", "{body}");

    // target 不像文件名（没有扩展名）
    let (status, body) = send(
        h.app,
        "POST",
        "/api/v2/push/outbox",
        &h.token,
        Some(json!({
            "target": "device-1",
            "payload": "线路跳闸",
            "channel": "ftp"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "invalid_target", "{body}");
}
