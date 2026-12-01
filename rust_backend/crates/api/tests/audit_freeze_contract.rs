//! docx §4.5 日志固化、导出与归档的契约回归。
//!
//! 覆盖：写入即追加 SHA-256 固化链、篡改可定位、归档搬运与校验和、归档列表与导出、
//! 非法时间 422 与未登录 401。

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
        keep.join("audit-freeze.sqlite")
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
    let (status, bytes) = send_raw(app, method, uri, token, body).await;
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

async fn send_raw(
    app: axum::Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Vec<u8>) {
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
    (status, bytes.to_vec())
}

async fn seed_audits(store: &Store) {
    for index in 0..3 {
        store
            .append_audit(
                "tester",
                "tester",
                "test.one",
                "audit",
                &format!("res-{index}"),
                "success",
                &format!("第 {index} 条测试日志"),
            )
            .await
            .expect("写审计失败");
    }
}

#[tokio::test]
async fn audit_chain_verifies_and_detects_tampering() {
    let (app, store, token) = app_with_token().await;
    seed_audits(&store).await;

    // 告警处置走「状态变更 + 审计」同事务写入，同样必须带固化链（回归过 missing_chain 空洞）。
    let (status, alarm) = send(
        app.clone(),
        "POST",
        "/api/v2/alarms",
        Some(&token),
        Some(json!({
            "level": "warning",
            "category": "装置通信中断",
            "title": "装置通信中断",
            "line_id": "line-a",
            "device_id": "dev-a",
            "content": "连续 11 次召测超时",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "alarm={alarm}");
    let alarm_id = alarm["id"].as_i64().unwrap();
    let (status, _) = send(
        app.clone(),
        "POST",
        &format!("/api/v2/alarms/{alarm_id}/acknowledge"),
        Some(&token),
        Some(json!({ "note": "已通知运维班组" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, report) = send(
        app.clone(),
        "GET",
        "/api/v2/audit-logs/integrity",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "report={report}");
    assert_eq!(report["verified"], true, "report={report}");
    // 3 条种子日志 + 告警创建 + 告警处置。
    assert_eq!(report["checked"], 5);
    assert_eq!(report["missing_chain"], 0, "report={report}");
    assert!(report["first_bad_entry"].is_null());
    assert!(report["archive_anchor"].is_null());
    let head = report["head_hash"].as_str().unwrap().to_string();
    assert_eq!(head.len(), 64, "head={head}");
    assert!(report["caliber"].as_str().unwrap().contains("SHA-256"));

    // 篡改第二条日志详情：固化链必须报错并定位到该条。
    store
        .tamper_audit_detail(2, "被悄悄改写的内容")
        .await
        .expect("篡改失败");
    let (status, broken) = send(
        app.clone(),
        "GET",
        "/api/v2/audit-logs/integrity",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(broken["verified"], false, "broken={broken}");
    assert_eq!(broken["first_bad_entry"], 2);
    assert_eq!(broken["checked"], 1);

    let (status, _) = send(
        app.clone(),
        "GET",
        "/api/v2/audit-logs/integrity",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn archive_moves_logs_and_keeps_chain() {
    let (app, store, token) = app_with_token().await;
    seed_audits(&store).await;

    // 归档截止时间在将来：3 条日志全部搬运。
    let (status, archived) = send(
        app.clone(),
        "POST",
        "/api/v2/audit-logs/archive",
        Some(&token),
        Some(json!({ "before_at": "2999-01-01T00:00:00" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "archived={archived}");
    assert_eq!(archived["archived"], 3);
    assert_eq!(archived["row_count"], 3);
    let checksum = archived["checksum"].as_str().unwrap().to_string();
    assert_eq!(checksum.len(), 64);
    let archive_id = archived["archive_id"].as_str().unwrap().to_string();
    assert_eq!(archived["from_id"], 1);
    assert_eq!(archived["to_id"], 3);

    // 在线日志已清空（只留下归档动作自身写的一条）。
    let (status, listed) = send(
        app.clone(),
        "GET",
        "/api/v2/audit-logs?action=test.one",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed["total"], 0, "listed={listed}");
    let (status, archive_actions) = send(
        app.clone(),
        "GET",
        "/api/v2/audit-logs?action=audit.archive",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(archive_actions["total"], 1);

    // 归档后固化链从归档链尾继续，仍然校验通过。
    let (status, report) = send(
        app.clone(),
        "GET",
        "/api/v2/audit-logs/integrity",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(report["verified"], true, "report={report}");
    assert_eq!(report["checked"], 1);
    let anchor = report["archive_anchor"].as_str().unwrap().to_string();
    assert_eq!(anchor.len(), 64);

    // 归档列表与导出。
    let (status, archives) = send(
        app.clone(),
        "GET",
        "/api/v2/audit-logs/archives",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(archives["total"], 1);
    assert_eq!(archives["archives"][0]["archive_id"], archive_id.as_str());
    assert_eq!(archives["archives"][0]["row_count"], 3);
    assert_eq!(archives["archives"][0]["checksum"], checksum.as_str());

    let (status, bytes) = send_raw(
        app.clone(),
        "GET",
        &format!("/api/v2/audit-logs/archives/{archive_id}/export"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let csv = String::from_utf8(bytes).unwrap();
    assert!(csv.starts_with("\u{feff}"), "CSV 需要 UTF-8 BOM");
    assert!(csv.contains("前序哈希") && csv.contains("本条哈希"));
    assert!(csv.contains("test.one") && csv.contains("第 2 条测试日志"));
    assert!(csv.contains(&checksum[..8]) || csv.contains("entry_hash") || csv.lines().count() >= 4);

    let (status, missing) = send(
        app.clone(),
        "GET",
        "/api/v2/audit-logs/archives/no-such-archive/export",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(missing["code"], "archive_not_found");

    // 非法截止时间 422，避免误归档。
    for bad in ["2026-13-19", "not-a-time", ""] {
        let (status, rejected) = send(
            app.clone(),
            "POST",
            "/api/v2/audit-logs/archive",
            Some(&token),
            Some(json!({ "before_at": bad })),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "bad={bad}");
        assert_eq!(rejected["code"], "invalid_time_format");
    }

    // 未登录。
    for (method, uri, body) in [
        ("POST", "/api/v2/audit-logs/archive", Some(json!({ "before_at": "2999-01-01" }))),
        ("GET", "/api/v2/audit-logs/archives", None),
    ] {
        let (status, _) = send(app.clone(), method, uri, None, body).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "uri={uri}");
    }
}

#[tokio::test]
async fn watchdog_check_raises_integrity_alarm() {
    let (app, store, token) = app_with_token().await;
    seed_audits(&store).await;

    // 正常链路：巡检通过，不产生任何告警。
    let (status, result) = send(
        app.clone(),
        "POST",
        "/api/v2/audit-logs/integrity/check",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "result={result}");
    assert_eq!(result["verified"], true, "result={result}");
    assert!(result["alarm_id"].is_null(), "result={result}");
    let (_, alarms) = send(app.clone(), "GET", "/api/v2/alarms", Some(&token), None).await;
    assert_eq!(alarms["total"], 0, "alarms={alarms}");

    // 篡改一条明细：巡检失败、生成 critical 预警、可定位到异常条目。
    store
        .tamper_audit_detail(2, "被悄悄改写的内容")
        .await
        .expect("篡改失败");
    let (status, result) = send(
        app.clone(),
        "POST",
        "/api/v2/audit-logs/integrity/check",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "result={result}");
    assert_eq!(result["verified"], false, "result={result}");
    assert_eq!(result["report"]["first_bad_entry"], 2, "result={result}");
    let alarm_id = result["alarm_id"].as_i64().expect("应生成预警告警");
    let (_, alarms) = send(app.clone(), "GET", "/api/v2/alarms", Some(&token), None).await;
    assert_eq!(alarms["total"], 1, "alarms={alarms}");
    assert_eq!(alarms["records"][0]["level"], "critical", "alarms={alarms}");
    assert_eq!(alarms["records"][0]["title"], "审计日志固化链校验失败");
    assert_eq!(alarms["records"][0]["category"], "日志完整性");
    assert!(alarms["records"][0]["content"]
        .as_str()
        .unwrap()
        .contains("首个异常条目 2"));

    // 重复巡检复用同一条告警，不刷屏。
    let (_, again) = send(
        app.clone(),
        "POST",
        "/api/v2/audit-logs/integrity/check",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(again["alarm_id"], alarm_id, "again={again}");
    assert_eq!(again["alarm_deduplicated"], true, "again={again}");
    let (_, alarms) = send(app.clone(), "GET", "/api/v2/alarms", Some(&token), None).await;
    assert_eq!(alarms["total"], 1, "alarms={alarms}");

    // 巡检状态挂进固化报告，页面据此展示「自动预警」结果。
    let (status, report) = send(
        app.clone(),
        "GET",
        "/api/v2/audit-logs/integrity",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "report={report}");
    assert_eq!(report["watchdog"]["last_ok"], false, "report={report}");
    assert!(report["watchdog"]["checks"].as_u64().unwrap() >= 2);
    assert!(report["watchdog"]["failures"].as_u64().unwrap() >= 1);
    assert_eq!(report["watchdog"]["alarm_title"], "审计日志固化链校验失败");
    assert!(report["watchdog"]["enabled"].is_boolean());

    // 巡检属于运维动作：未登录 401。
    let (status, _) = send(
        app.clone(),
        "POST",
        "/api/v2/audit-logs/integrity/check",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}
