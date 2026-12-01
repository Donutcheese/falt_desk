//! docx §4.7 段 110/111 推送队列与离线补发的契约回归。
//!
//! 覆盖：入队返回 201、目标不可达时保留在队列并累加尝试次数、目标恢复后补发成功、
//! 达到尝试上限转死信、死信重新入队、入参校验 422、未登录 401。

use std::io::{Read, Write};
use std::net::TcpListener;

use api::{platform_log::PlatformLogWriter, router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use persistence::Store;
use serde_json::{json, Value};
use tower::ServiceExt;

async fn app_with_token() -> (axum::Router, Store, String) {
    let dir = tempfile::tempdir().unwrap();
    let path = {
        let keep = dir.into_path();
        keep.join("push-outbox.sqlite")
    };
    let store = Store::connect(&path).await.unwrap();
    let password = uuid::Uuid::new_v4().to_string();
    store.bootstrap_admin("admin", &password).await.unwrap();
    let principal = store.authenticate("admin", &password).await.unwrap().unwrap();
    let state = AppState::from_env(store.clone(), &path, PlatformLogWriter::open(&path).unwrap());
    let token = state.sessions.issue_session(principal).unwrap();
    (router(state), store, token)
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

/// 取一个当前无人监听的端口，模拟「推送目标宕机」。
fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    port
}

/// 起一个只应答一次的最小 HTTP 接收端，返回收到的请求体。
fn spawn_receiver(port: u16) -> std::sync::mpsc::Receiver<String> {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let listener = TcpListener::bind(("127.0.0.1", port)).expect("接收端无法监听");
        if let Ok((mut stream, _)) = listener.accept() {
            let mut raw = Vec::new();
            let mut buffer = [0_u8; 4096];
            loop {
                match stream.read(&mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(size) => {
                        raw.extend_from_slice(&buffer[..size]);
                        let text = String::from_utf8_lossy(&raw);
                        if let Some(index) = text.find("\r\n\r\n") {
                            let head = &text[..index];
                            let length = head
                                .lines()
                                .find_map(|line| {
                                    let lower = line.to_lowercase();
                                    lower
                                        .strip_prefix("content-length:")
                                        .and_then(|value| value.trim().parse::<usize>().ok())
                                })
                                .unwrap_or(0);
                            if raw.len() >= index + 4 + length {
                                break;
                            }
                        }
                    }
                }
            }
            let text = String::from_utf8_lossy(&raw);
            let body = text
                .find("\r\n\r\n")
                .map(|index| text[index + 4..].to_string())
                .unwrap_or_default();
            let _ = stream.write_all(
                b"HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok",
            );
            let _ = stream.flush();
            let _ = sender.send(body);
        }
    });
    receiver
}

#[tokio::test]
async fn outbox_caches_offline_push_then_redelivers() {
    let (app, _store, token) = app_with_token().await;
    let port = free_port();
    let target = format!("http://127.0.0.1:{port}/hook");
    let payload = r#"{"kind":"fault","line":"line-a","distance_km":64.9}"#;

    // 1. 入队：目标未监听，先本地缓存。
    let (status, created) = send(
        app.clone(),
        "POST",
        "/api/v2/push/outbox",
        Some(&token),
        Some(json!({"target": target, "payload": payload})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let id = created["id"].as_i64().expect("入队应返回 id");
    assert_eq!(created["status"], "pending");

    // 2. 目标宕机：补发失败，推送仍留在队列里，只累加尝试次数。
    let (status, flushed) = send(
        app.clone(),
        "POST",
        "/api/v2/push/outbox/flush",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{flushed}");
    assert_eq!(flushed["attempted"], 1);
    assert_eq!(flushed["sent"], 0);
    assert_eq!(flushed["failed"], 1);
    assert_eq!(flushed["queue"]["pending"], 1);

    let (_, queued) = send(
        app.clone(),
        "GET",
        "/api/v2/push/outbox?status=pending",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(queued["total"], 1);
    assert_eq!(queued["records"][0]["attempt"], 1);
    assert_eq!(queued["stats"]["pending"], 1);
    assert_eq!(queued["stats"]["sent"], 0);
    assert_eq!(queued["stats"]["tries"], 1);
    assert_eq!(queued["dispatcher"]["enabled"], true);
    // 补发计数是进程级静态量，另一条用例也会累加，这里只断言至少跑过一次。
    assert!(queued["dispatcher"]["runs"].as_u64().unwrap_or(0) >= 1);
    let last_error = queued["records"][0]["last_error"]
        .as_str()
        .unwrap_or_default();
    assert!(
        last_error.contains("连接"),
        "失败原因应说明连接失败，实际 {last_error}"
    );

    // 3. 网络恢复：接收端上线后立即补发成功，请求体就是缓存的推送内容。
    let receiver = spawn_receiver(port);
    let (status, flushed) = send(
        app.clone(),
        "POST",
        "/api/v2/push/outbox/flush",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{flushed}");
    assert_eq!(flushed["sent"], 1);
    assert_eq!(flushed["failed"], 0);
    assert_eq!(flushed["queue"]["pending"], 0);
    let received = receiver
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("接收端没有收到补发请求");
    assert!(
        received.contains("line-a") && received.contains("64.9"),
        "补发请求体应包含原始推送内容，实际 {received}"
    );

    let (_, sent) = send(
        app.clone(),
        "GET",
        "/api/v2/push/outbox?status=sent",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(sent["total"], 1);
    assert_eq!(sent["stats"]["sent"], 1);
    assert_eq!(sent["stats"]["pending"], 0);
    assert_eq!(sent["records"][0]["id"], id);
    assert!(sent["records"][0]["last_error"].is_null());

    // 4. 补发与入队都留下审计。
    let (_, audits) = send(
        app.clone(),
        "GET",
        "/api/v2/audit-logs?action=push.flush",
        Some(&token),
        None,
    )
    .await;
    // 两次补发都有动作（一次失败、一次成功），各留一条审计。
    assert_eq!(audits["total"], 2, "{audits}");
    let (_, audits) = send(
        app.clone(),
        "GET",
        "/api/v2/audit-logs?action=push.enqueue",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(audits["total"], 1, "{audits}");

    // 5. 未登录拒绝。
    let (status, _) = send(app, "GET", "/api/v2/push/outbox", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn outbox_dead_letter_can_be_rearmed() {
    let (app, _store, token) = app_with_token().await;
    // 上限压到 3 次，缩短用例耗时；该变量只影响尝试上限，不影响另一条用例的断言。
    std::env::set_var("FAULT_PLATFORM_PUSH_MAX_ATTEMPTS", "3");
    let port = free_port();
    let target = format!("http://127.0.0.1:{port}/hook");
    let (status, created) = send(
        app.clone(),
        "POST",
        "/api/v2/push/outbox",
        Some(&token),
        Some(json!({"target": target, "payload": "{\"kind\":\"status\"}"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let id = created["id"].as_i64().expect("入队应返回 id");

    // 上限 3 次：反复补发直到这条推送转成死信。
    let mut flushed = Value::Null;
    for _ in 0..3 {
        let (status, body) = send(
            app.clone(),
            "POST",
            "/api/v2/push/outbox/flush",
            Some(&token),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        flushed = body;
    }
    assert_eq!(flushed["failed"], 1);
    assert_eq!(flushed["dead"], 1);
    assert_eq!(flushed["max_attempts"], 3);

    let (_, dead) = send(
        app.clone(),
        "GET",
        "/api/v2/push/outbox?status=failed",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(dead["total"], 1);
    assert_eq!(dead["records"][0]["status"], "failed");

    // 死信重新入队后回到 pending，尝试次数清零。
    let (status, rearmed) = send(
        app.clone(),
        "POST",
        &format!("/api/v2/push/outbox/{id}/rearm"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{rearmed}");
    assert_eq!(rearmed["status"], "pending");
    let (_, pending) = send(
        app.clone(),
        "GET",
        "/api/v2/push/outbox?status=pending",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(pending["total"], 1);
    assert_eq!(pending["records"][0]["attempt"], 0);

    // 不在死信状态时不能重新入队。
    let (status, body) = send(
        app.clone(),
        "POST",
        &format!("/api/v2/push/outbox/{id}/rearm"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["code"], "notification_not_pending");

    // 入参校验。
    let (status, body) = send(
        app.clone(),
        "POST",
        "/api/v2/push/outbox",
        Some(&token),
        Some(json!({"target": "https://example.com/hook", "payload": "{}"})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["code"], "invalid_target");
    let (status, body) = send(
        app.clone(),
        "POST",
        "/api/v2/push/outbox",
        Some(&token),
        Some(json!({"target": "http://127.0.0.1:9/x", "payload": "  "})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["code"], "empty_payload");
    std::env::remove_var("FAULT_PLATFORM_PUSH_MAX_ATTEMPTS");
}
