//! docx 817 段 227「通讯异常容错」的契约回归。
//!
//! 覆盖：采集端带网关令牌上报通讯事件（连接/断开/重连/报文过滤）落库成时间线；
//! 未知事件与非法时刻被拒；列表支持按链路与事件筛选并给出概览；
//! 未带令牌上报 401，未登录查询 401；单批条数有上限。

use api::{platform_log::PlatformLogWriter, router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use persistence::Store;
use serde_json::{json, Value};
use tower::ServiceExt;

async fn app_with_token() -> (axum::Router, String) {
    let dir = tempfile::tempdir().unwrap();
    let path = {
        let keep = dir.into_path();
        keep.join("link-events.sqlite")
    };
    let store = Store::connect(&path).await.unwrap();
    let password = uuid::Uuid::new_v4().to_string();
    store.bootstrap_admin("admin", &password).await.unwrap();
    let principal = store.authenticate("admin", &password).await.unwrap().unwrap();
    let token_file = api::gateway_token_path(&path);
    std::fs::write(&token_file, "gateway-token").unwrap();
    let state = AppState::from_env(store.clone(), &path, PlatformLogWriter::open(&path).unwrap());
    let token = state.sessions.issue_session(principal).unwrap();
    (router(state), token)
}

async fn post_events(app: axum::Router, body: Value) -> (StatusCode, Value) {
    post_events_with_token(app, body, Some("gateway-token")).await
}

async fn post_events_with_token(
    app: axum::Router,
    body: Value,
    token: Option<&str>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method("POST")
        .uri("/api/v2/internal/link-events")
        .header("content-type", "application/json");
    if let Some(token) = token {
        builder = builder.header("x-gateway-token", token);
    }
    let response = app
        .oneshot(builder.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

async fn send(app: axum::Router, uri: &str, token: Option<&str>) -> (StatusCode, Value) {
    let mut builder = Request::builder().uri(uri);
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let response = app
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

fn event(link_id: &str, event: &str, occurred_at: &str) -> Value {
    json!({
        "link_id": link_id,
        "device_id": format!("{link_id}-dev"),
        "transport": "tcp",
        "event": event,
        "phase": "disconnected",
        "reason": "driver_link_fault",
        "detail": "链路读任务退出",
        "occurred_at": occurred_at,
    })
}

#[tokio::test]
async fn link_events_are_recorded_and_listed_with_filters() {
    let (app, token) = app_with_token().await;

    // 1. 没带网关令牌不能上报。
    let (status, body) = post_events_with_token(
        app.clone(),
        json!({"records": [event("link-a", "connected", "2026-10-19T07:00:00+00:00")]}),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(body["code"], json!("gateway_unauthorized"));

    // 2. 未知事件被拒，避免任意文本进时间线。
    let (status, body) = post_events(
        app.clone(),
        json!({"records": [event("link-a", "made_up_event", "2026-10-19T07:00:00+00:00")]}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], json!("unknown_link_event"));

    // 3. 非法时刻被拒。
    let (status, body) = post_events(
        app.clone(),
        json!({"records": [event("link-a", "connected", "昨天下午")]}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], json!("invalid_occurred_at"));

    // 4. 正常批量上报：两条链路三条事件。
    let (status, body) = post_events(
        app.clone(),
        json!({"records": [
            event("link-a", "connected", "2026-10-19T07:00:00+00:00"),
            event("link-a", "disconnected", "2026-10-19T07:01:00+00:00"),
            event("link-b", "reconnect_scheduled", "2026-10-19T07:02:00+00:00"),
        ]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["accepted"], json!(3));
    assert_eq!(body["received"], json!(3));

    // 5. 列表按发生时刻倒序，字段齐全，概览带按事件计数。
    let (status, body) = send(app.clone(), "/api/v2/links/comm-logs?limit=10", Some(&token)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], json!(3));
    let records = body["records"].as_array().unwrap();
    assert_eq!(records.len(), 3);
    assert_eq!(records[0]["event"], json!("reconnect_scheduled"));
    assert_eq!(records[0]["link_id"], json!("link-b"));
    assert_eq!(records[0]["device_id"], json!("link-b-dev"));
    assert_eq!(records[0]["transport"], json!("tcp"));
    assert_eq!(records[0]["reason"], json!("driver_link_fault"));
    assert!(records[0]["recorded_at"].as_str().unwrap().contains('T'));
    assert_eq!(records[2]["event"], json!("connected"));
    assert!(body["caliber"].as_str().unwrap().contains("采集端"));
    assert_eq!(body["summary"]["total"], json!(3));
    assert_eq!(body["summary"]["by_event"]["connected"], json!(1));
    assert_eq!(body["summary"]["by_event"]["disconnected"], json!(1));

    // 6. 按链路筛选。
    let (status, body) = send(
        app.clone(),
        "/api/v2/links/comm-logs?link_id=link-a&limit=10",
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], json!(2), "{body}");
    assert!(body["records"]
        .as_array()
        .unwrap()
        .iter()
        .all(|row| row["link_id"] == json!("link-a")));

    // 7. 按事件筛选。
    let (status, body) = send(
        app.clone(),
        "/api/v2/links/comm-logs?event=disconnected&limit=10",
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], json!(1), "{body}");
    assert_eq!(body["records"][0]["event"], json!("disconnected"));

    // 8. 未知筛选事件 422。
    let (status, body) = send(
        app.clone(),
        "/api/v2/links/comm-logs?event=made_up_event",
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], json!("unknown_link_event"));

    // 8.1 docx 段 42：帧级计数快照必须能进时间线（否则采集端上报整批被拒）。
    let (status, body) = post_events(
        app.clone(),
        json!({"records": [{
            "link_id": "link-a",
            "transport": "serial",
            "event": "frame_stats",
            "detail": "{\"bytes_in\":81920,\"frames_ok\":200,\"checksum_failures\":5,\"resyncs\":9,\"desync_bytes\":55,\"overflows\":1}",
            "occurred_at": "2026-10-19T07:03:00+00:00",
        }]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = send(
        app.clone(),
        "/api/v2/links/comm-logs?event=frame_stats&limit=10",
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], json!(1), "{body}");
    assert_eq!(body["records"][0]["event"], json!("frame_stats"));
    assert_eq!(body["records"][0]["transport"], json!("serial"));
    assert!(body["records"][0]["detail"]
        .as_str()
        .unwrap()
        .contains("checksum_failures"));

    // 9. 未登录不能查通讯日志。
    let (status, _) = send(app, "/api/v2/links/comm-logs", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn link_event_batch_limit_is_enforced() {
    let (app, _token) = app_with_token().await;

    let (status, body) = post_events(app.clone(), json!({"records": []})).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], json!("empty_batch"));

    let records: Vec<Value> = (0..51)
        .map(|index| event("link-a", "connected", &format!("2026-10-19T07:00:{index:02}+00:00")))
        .collect();
    let (status, body) = post_events(app, json!({"records": records})).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], json!("batch_too_large"));
}
