//! 轮 55：事件历史回放（`GET /api/v2/events/history`）的 HTTP 契约回归。
//!
//! 覆盖：权限门槛（无令牌 401 / 无 `events.read` 403 / 有权限 200）、倒序分页与游标翻页、
//! 类型过滤与总数、类型分布、坏游标与坏类型的机器码、limit 夹取。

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
    /// 最后一条事件的游标：翻页用例拿它当 `before`。
    last_cursor: String,
}

async fn harness() -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.into_path().join("events-history.sqlite");
    let store = Store::connect(&path).await.unwrap();
    store.bootstrap_admin("admin", "nari").await.unwrap();
    // 5 条事件、2 种类型：先 wave.ready ×3，再 job.changed ×2（后写的 id 更大 = 更新）。
    let mut last_cursor = String::new();
    for index in 0..3 {
        last_cursor = store
            .append_event(
                "wave.ready",
                &format!("wave-{index}"),
                index + 1,
                &json!({"wave_id": format!("wave-{index}"), "sample_count": 8}),
            )
            .await
            .unwrap();
    }
    for index in 0..2 {
        last_cursor = store
            .append_event(
                "job.changed",
                &format!("job-{index}"),
                index + 1,
                &json!({"job_id": format!("job-{index}"), "status": "done"}),
            )
            .await
            .unwrap();
    }
    let admin_principal = store.authenticate("admin", "nari").await.unwrap().unwrap();
    let user_id = admin_principal.user_id;
    let state = AppState::from_env(store, &path, PlatformLogWriter::open(&path).unwrap());
    let admin = state.sessions.issue_session(admin_principal).unwrap();
    // 只读员只有故障读取权限：能登录、看不到事件。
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
        last_cursor,
    }
}

async fn get(app: axum::Router, path: &str, token: Option<&str>) -> (StatusCode, Value) {
    let mut builder = Request::builder().method("GET").uri(path);
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let response = app
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap();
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
async fn history_requires_events_read_permission() {
    let h = harness().await;

    let (status, body) = get(h.app.clone(), "/api/v2/events/history", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "无令牌应 401：{body}");
    assert_eq!(body["code"], "unauthorized");

    let (status, body) = get(
        h.app.clone(),
        "/api/v2/events/history",
        Some(&h.viewer),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "只读员应 403：{body}");
    assert_eq!(body["code"], "forbidden");

    let (status, body) = get(h.app.clone(), "/api/v2/events/history", Some(&h.admin)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 5);
    assert_eq!(body["items"].as_array().unwrap().len(), 5);
    assert!(body["caliber"].as_str().unwrap().contains("events"));
}

#[tokio::test]
async fn history_is_newest_first_and_pages_with_cursor() {
    let h = harness().await;

    let (status, body) = get(
        h.app.clone(),
        "/api/v2/events/history?limit=2",
        Some(&h.admin),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["limit"], 2);
    assert_eq!(body["total"], 5, "总数不受分页影响");
    let items = body["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    // 最新的是 job.changed（后写），且 id 倒序。
    assert_eq!(items[0]["type"], "job.changed");
    assert_eq!(items[1]["type"], "job.changed");
    assert_eq!(items[0]["cursor"].as_str().unwrap(), h.last_cursor);
    assert!(items[0]["payload"].is_object(), "payload 应是对象");
    let next_cursor = body["next_cursor"].as_str().unwrap().to_string();
    assert_eq!(next_cursor, items[1]["cursor"].as_str().unwrap());

    // 用 next_cursor 翻到更旧的一页：应拿到 3 条 wave.ready。
    let (status, body) = get(
        h.app.clone(),
        &format!("/api/v2/events/history?limit=2&before={next_cursor}"),
        Some(&h.admin),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["type"], "wave.ready");
    assert_eq!(items[1]["type"], "wave.ready");
    assert_eq!(body["total"], 5, "before 只影响翻页，不改总数");
}

#[tokio::test]
async fn history_filters_by_type_and_reports_distribution() {
    let h = harness().await;

    let (status, body) = get(
        h.app.clone(),
        "/api/v2/events/history?type=wave.ready",
        Some(&h.admin),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 3, "过滤后总数只算该类");
    let items = body["items"].as_array().unwrap();
    assert_eq!(items.len(), 3);
    assert!(items.iter().all(|item| item["type"] == "wave.ready"));

    // 类型分布用全表统计（不受 type 过滤影响），供筛选项渲染。
    let types = body["types"].as_array().unwrap();
    let mut pairs: Vec<(String, i64)> = types
        .iter()
        .map(|item| {
            (
                item["type"].as_str().unwrap().to_string(),
                item["count"].as_i64().unwrap(),
            )
        })
        .collect();
    pairs.sort();
    assert_eq!(
        pairs,
        vec![
            ("job.changed".to_string(), 2),
            ("wave.ready".to_string(), 3)
        ]
    );

    let (status, body) = get(
        h.app.clone(),
        "/api/v2/events/history?type=bad%20type",
        Some(&h.admin),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "invalid_type");
}

#[tokio::test]
async fn history_reports_bad_and_expired_cursors_and_clamps_limit() {
    let h = harness().await;

    let (status, body) = get(
        h.app.clone(),
        "/api/v2/events/history?before=not-a-uuid",
        Some(&h.admin),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "cursor_invalid");

    let (status, body) = get(
        h.app.clone(),
        "/api/v2/events/history?before=00000000-0000-4000-8000-000000000000",
        Some(&h.admin),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "cursor_expired");
    assert!(body["message"].as_str().unwrap().contains("从最新一页"));

    let (status, body) = get(
        h.app.clone(),
        "/api/v2/events/history?limit=9999",
        Some(&h.admin),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["limit"], 200);
    assert!(body["next_cursor"].is_null(), "不足一页时不给下一页游标");
}
