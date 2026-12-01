//! docx §4.4 三级分级告警契约回归。
//!
//! 覆盖：等级校验、创建/筛选/统计、状态机（确认/处置/屏蔽/恢复/重开）、重复上报合并、
//! 审计与事件留痕、权限与错误码。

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
        keep.join("alarms.sqlite")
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

fn alarm_body(level: &str, title: &str, line_id: &str, occurred_at: &str) -> Value {
    json!({
        "level": level,
        "category": "断路器变位",
        "title": title,
        "content": "线路跳闸，两侧装置均触发",
        "line_id": line_id,
        "line_name": "固原—银川 220kV",
        "device_id": "dev-a",
        "source": "rule",
        "occurred_at": occurred_at,
    })
}

#[tokio::test]
async fn creates_filters_and_reports_three_levels() {
    let (app, store, token) = app_with_token().await;
    for (level, title, line, at) in [
        ("critical", "线路跳闸", "line-a", "2026-10-19T01:00:00.000+00:00"),
        ("warning", "装置通信中断", "line-a", "2026-10-19T02:00:00.000+00:00"),
        ("info", "波形缺失", "line-b", "2026-10-19T03:00:00.000+00:00"),
    ] {
        let (status, body) = send(
            app.clone(),
            "POST",
            "/api/v2/alarms",
            Some(&token),
            Some(alarm_body(level, title, line, at)),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        assert_eq!(body["level"], level);
        assert_eq!(body["status"], "active");
    }

    // 非法等级与空标题必须拒绝，不能落成「默认等级」。
    let (status, body) = send(
        app.clone(),
        "POST",
        "/api/v2/alarms",
        Some(&token),
        Some(alarm_body("fatal", "非法等级", "line-a", "2026-10-19T04:00:00.000+00:00")),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["code"], "invalid_level");

    let mut empty_title = alarm_body("info", "  ", "line-a", "2026-10-19T04:00:00.000+00:00");
    empty_title["title"] = json!("  ");
    let (status, _) = send(app.clone(), "POST", "/api/v2/alarms", Some(&token), Some(empty_title)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    let (status, body) = send(app.clone(), "GET", "/api/v2/alarms?limit=10", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["total"], 3);
    // 默认按发生时间倒序。
    assert_eq!(body["records"][0]["level"], "info");
    assert_eq!(body["records"][2]["level"], "critical");

    let (status, body) = send(
        app.clone(),
        "GET",
        "/api/v2/alarms?level=critical&line_id=line-a",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["total"], 1);
    assert_eq!(body["records"][0]["title"], "线路跳闸");

    let (status, body) = send(
        app.clone(),
        "GET",
        "/api/v2/alarms?start_at=2026-10-19T02:30:00Z",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["total"], 1);

    let (status, body) = send(app.clone(), "GET", "/api/v2/alarms?sort=oops", Some(&token), None).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["code"], "invalid_sort");

    let (status, body) = send(
        app.clone(),
        "GET",
        "/api/v2/alarms?start_at=2026-10-20T00:00:00Z&end_at=2026-10-19T00:00:00Z",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["code"], "invalid_time_range");

    let (status, body) = send(app.clone(), "GET", "/api/v2/alarms/stats", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["by_level"]["critical"], 1);
    assert_eq!(body["by_level"]["warning"], 1);
    assert_eq!(body["by_level"]["info"], 1);
    assert_eq!(body["by_status"]["active"], 3);
    assert_eq!(body["total"], 3);
    // 日分布只统计「最近 7 天」：本用例的三条告警固定在 2026-10-19，
    // 随着系统日期推移会走出窗口，因此这里只校验结构，窗口语义由
    // `daily_window_counts_recent_alarms` 单独覆盖（用当前时间造一条新告警）。
    let daily = body["daily"].as_array().unwrap();
    for item in daily {
        assert!(item["date"].as_str().is_some());
        assert!(item["count"].as_i64().unwrap_or(0) >= 1);
    }
    assert!(!body["top_categories"].as_array().unwrap().is_empty());

    // 未登录不能读告警。
    let (status, _) = send(app, "GET", "/api/v2/alarms", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // 事件留痕：每次创建都发布 alarm.changed。
    let events = store.list_events_after(None).await.unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|event| event["type"] == "alarm.changed")
            .count(),
        3
    );
}

#[tokio::test]
async fn acknowledge_resolve_suppress_and_recover_follow_state_machine() {
    let (app, store, token) = app_with_token().await;
    let (_, created) = send(
        app.clone(),
        "POST",
        "/api/v2/alarms",
        Some(&token),
        Some(alarm_body("critical", "线路跳闸", "line-a", "2026-10-19T01:00:00.000+00:00")),
    )
    .await;
    let id = created["id"].as_i64().unwrap();

    let (status, body) = send(
        app.clone(),
        "POST",
        &format!("/api/v2/alarms/{id}/acknowledge"),
        Some(&token),
        Some(json!({"note": "已通知现场"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "acknowledged");
    assert_eq!(body["handled_by"], "admin");
    assert_eq!(body["handling_note"], "已通知现场");
    assert_eq!(body["revision"], 1);

    let (status, body) = send(
        app.clone(),
        "POST",
        &format!("/api/v2/alarms/{id}/resolve"),
        Some(&token),
        Some(json!({"note": "现场确认已恢复"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "resolved");
    assert_eq!(body["handling_note"], "已通知现场\n现场确认已恢复");
    assert_eq!(body["revision"], 2);

    // 已结案不能再次处置。
    let (status, _) = send(
        app.clone(),
        "POST",
        &format!("/api/v2/alarms/{id}/resolve"),
        Some(&token),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // 重开后再屏蔽，检查屏蔽到期时间写入。
    let (status, body) = send(
        app.clone(),
        "POST",
        &format!("/api/v2/alarms/{id}/reopen"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "active");
    assert_eq!(body["revision"], 3);

    let (status, body) = send(
        app.clone(),
        "POST",
        &format!("/api/v2/alarms/{id}/suppress"),
        Some(&token),
        Some(json!({"minutes": 10, "note": "检修窗口"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "suppressed");
    assert!(body["silenced_until"].as_str().unwrap().contains('T'));

    // hide_silenced 应滤掉仍在屏蔽期内的告警。
    let (status, body) = send(
        app.clone(),
        "GET",
        "/api/v2/alarms?hide_silenced=true",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["total"], 0);

    let (status, body) = send(
        app.clone(),
        "POST",
        &format!("/api/v2/alarms/{id}/recover"),
        Some(&token),
        Some(json!({"note": "装置恢复上报"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["recovered"], true);

    // 全部处置动作都写审计。
    let audits = store.list_audit(50).await.unwrap();
    assert_eq!(
        audits
            .iter()
            .filter(|entry| entry["action"] == "alarm.transition")
            .count(),
        5
    );
}

#[tokio::test]
async fn duplicate_report_merges_into_one_record() {
    let (app, _store, token) = app_with_token().await;
    let mut body = alarm_body("warning", "装置通信中断", "line-a", "2026-10-19T01:00:00.000+00:00");
    body["dedup_key"] = json!("dev-a:comm_lost");
    let (status, first) = send(
        app.clone(),
        "POST",
        "/api/v2/alarms",
        Some(&token),
        Some(body.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(first["deduplicated"], false);

    body["occurred_at"] = json!("2026-10-19T02:00:00.000+00:00");
    let (status, second) = send(app, "POST", "/api/v2/alarms", Some(&token), Some(body)).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(second["id"], first["id"]);
    assert_eq!(second["deduplicated"], true);
    assert_eq!(second["revision"], 1);
}
