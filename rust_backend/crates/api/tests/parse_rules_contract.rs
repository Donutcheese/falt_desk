//! docx 段 79「报文解析：兼容主流电力通讯规约，支持自定义报文解析规则，适配不同型号采集终端」
//! 的 HTTP 层契约回归。
//!
//! 覆盖：规则台账读写（同名覆盖、删除 404）、规则校验给出 `invalid_rule` 机器码、
//! 用实际报文试抽取（命中/未命中都如实回报）、试抽取并留档后能查到带原始帧 HEX 的记录、
//! 只读账号能试算但不能留档。
//!
//! 规则匹配与字段解码在 `domain::parse_rules` 里单测，这里只验证 HTTP 语义与落库效果。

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
    waves_only: String,
}

async fn harness() -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.into_path().join("parse-rules.sqlite");
    let store = Store::connect(&path).await.unwrap();
    store.bootstrap_admin("admin", "nari").await.unwrap();
    let admin_principal = store.authenticate("admin", "nari").await.unwrap().unwrap();
    let user_id = admin_principal.user_id;
    let state = AppState::from_env(store, &path, PlatformLogWriter::open(&path).unwrap());
    let admin = state.sessions.issue_session(admin_principal).unwrap();
    // 只给波形读权限的账号：能试算，但写规则 / 留档都要 403。
    let waves_only = state
        .sessions
        .issue_session(Principal {
            subject: "viewer".into(),
            user_id,
            roles: Vec::new(),
            permissions: vec!["waves.read".into()],
        })
        .unwrap();
    Harness {
        app: router(state),
        admin,
        waves_only,
    }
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
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or_else(|_| {
            json!({"raw": String::from_utf8_lossy(&bytes).to_string()})
        }),
    )
}

/// 一条「68 帧头 + 12 字节」的厂家私有报文规则：偏移 4 起 2 字节大端、比例 0.1 km。
fn rule_body(priority: i64) -> Value {
    json!({
        "enabled": true,
        "priority": priority,
        "description": "厂家 A 故障报文：长度、故障距离、相别",
        "match": {"frame_type": 104, "min_len": 8},
        "fields": [
            {"name": "故障距离", "offset": 4, "kind": "u16", "order": "big", "scale": 0.1, "unit": "km"},
            {"name": "相别", "offset": 6, "kind": "u8"}
        ]
    })
}

#[tokio::test]
async fn rule_crud_roundtrip_and_same_name_overwrite() {
    let harness = harness().await;
    let (status, body) = send(harness.app.clone(), "GET", "/api/v2/parse-rules", &harness.admin, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["total"], 0);
    assert_eq!(body["enabled"], 0);
    assert!(body["caliber"].as_str().unwrap().contains("命中第一条即停"));

    let (status, body) = send(
        harness.app.clone(),
        "PUT",
        "/api/v2/parse-rules/vendor-a-fault",
        &harness.admin,
        Some(rule_body(10)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["created"], true);
    assert_eq!(body["rule"]["name"], "vendor-a-fault");
    assert_eq!(body["rule"]["field_count"], 2);

    // 同名再写一次是覆盖：不新增第二条，`created=false` 且优先级被改掉。
    let (status, body) = send(
        harness.app.clone(),
        "PUT",
        "/api/v2/parse-rules/vendor-a-fault",
        &harness.admin,
        Some(rule_body(5)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["created"], false);

    let (_, body) = send(harness.app.clone(), "GET", "/api/v2/parse-rules", &harness.admin, None).await;
    assert_eq!(body["total"], 1);
    assert_eq!(body["enabled"], 1);
    assert_eq!(body["rules"][0]["priority"], 5);
    assert_eq!(body["rules"][0]["match"]["frame_type"], 104);
    assert_eq!(body["rules"][0]["fields"][0]["name"], "故障距离");

    // 健康视图也要能一条命令看到规则装没装上。
    let (status, body) = send(harness.app.clone(), "GET", "/api/v1/health", &harness.admin, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["parse_rules"]["total"], 1);
    assert_eq!(body["parse_rules"]["enabled"], 1);
    assert_eq!(body["parse_rules"]["available"], true);

    let (status, body) = send(
        harness.app.clone(),
        "DELETE",
        "/api/v2/parse-rules/vendor-a-fault",
        &harness.admin,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["deleted"], true);
    // 再删一次必须 404，不能假装成功。
    let (status, body) = send(
        harness.app.clone(),
        "DELETE",
        "/api/v2/parse-rules/vendor-a-fault",
        &harness.admin,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["code"], "parse_rule_not_found");
}

#[tokio::test]
async fn invalid_rules_carry_machine_codes() {
    let harness = harness().await;
    let mut empty_fields = rule_body(10);
    empty_fields["fields"] = json!([]);
    let (status, body) = send(
        harness.app.clone(),
        "PUT",
        "/api/v2/parse-rules/bad-rule",
        &harness.admin,
        Some(empty_fields),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["code"], "invalid_rule");
    assert_eq!(body["details"]["reason"], "empty_fields");

    let mut duplicated = rule_body(10);
    duplicated["fields"] = json!([
        {"name": "相别", "offset": 6, "kind": "u8"},
        {"name": "相别", "offset": 7, "kind": "u8"}
    ]);
    let (_, body) = send(
        harness.app.clone(),
        "PUT",
        "/api/v2/parse-rules/dup-field",
        &harness.admin,
        Some(duplicated),
    )
    .await;
    assert_eq!(body["details"]["reason"], "duplicate_field_name");
    assert!(body["message"].as_str().unwrap().contains("重复"));

    // 规则名以路径为准：路径里带斜杠会被路由吃掉，换成非法字符验证校验分支。
    let (status, body) = send(
        harness.app.clone(),
        "PUT",
        "/api/v2/parse-rules/bad%20name",
        &harness.admin,
        Some(rule_body(10)),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["details"]["reason"], "invalid_name");

    let (_, body) = send(harness.app.clone(), "GET", "/api/v2/parse-rules", &harness.admin, None).await;
    assert_eq!(body["total"], 0, "被拒的规则不能落库");
}

#[tokio::test]
async fn preview_extracts_fields_from_a_real_frame() {
    let harness = harness().await;
    send(
        harness.app.clone(),
        "PUT",
        "/api/v2/parse-rules/vendor-a-fault",
        &harness.admin,
        Some(rule_body(10)),
    )
    .await;

    // 68 12 A0 FF 00 4A 03 68 16：偏移 4..6 = 0x004A → 7.4 km；偏移 6 = 0x03。
    let (status, body) = send(
        harness.app.clone(),
        "POST",
        "/api/v2/parse-rules/preview",
        &harness.admin,
        Some(json!({"hex": "68 12 A0 FF 00 4A 03 68 16", "frame_type": 104})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["matched"], true);
    assert_eq!(body["rule"], "vendor-a-fault");
    assert_eq!(body["frame_len"], 9);
    assert_eq!(body["fields"][0]["name"], "故障距离");
    assert_eq!(body["fields"][0]["value"], 7.4);
    assert_eq!(body["fields"][0]["unit"], "km");
    assert_eq!(body["fields"][1]["value"], 3);
    assert_eq!(body["recorded"], Value::Null);

    // 帧类型不匹配时如实回未命中，并给出该核对什么。
    let (status, body) = send(
        harness.app.clone(),
        "POST",
        "/api/v2/parse-rules/preview",
        &harness.admin,
        Some(json!({"hex": "68 12 A0 FF 00 4A 03", "frame_type": 105})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["matched"], false);
    assert!(body["warnings"][0].as_str().unwrap().contains("核对帧类型"));

    let (status, body) = send(
        harness.app.clone(),
        "POST",
        "/api/v2/parse-rules/preview",
        &harness.admin,
        Some(json!({"hex": "68 1"})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["code"], "hex");
}

#[tokio::test]
async fn recording_a_preview_leaves_an_audit_trail_with_the_raw_frame() {
    let harness = harness().await;
    send(
        harness.app.clone(),
        "PUT",
        "/api/v2/parse-rules/vendor-a-fault",
        &harness.admin,
        Some(rule_body(10)),
    )
    .await;

    let (status, body) = send(
        harness.app.clone(),
        "POST",
        "/api/v2/parse-rules/preview",
        &harness.admin,
        Some(json!({
            "hex": "6812A0FF004A036816",
            "frame_type": 104,
            "packet_type": 3,
            "record": true
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["recorded"], 1);

    let (status, body) = send(
        harness.app.clone(),
        "GET",
        "/api/v2/parse-rules/hits?limit=10",
        &harness.admin,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 1);
    let hit = &body["hits"][0];
    assert_eq!(hit["rule"], "vendor-a-fault");
    assert_eq!(hit["frame_len"], 9);
    assert_eq!(hit["frame_type"], 104);
    assert_eq!(hit["packet_type"], 3);
    // 原始帧 HEX 随留档一起存：事后能逐字节复核这个值是怎么算出来的。
    assert_eq!(hit["raw_hex"], "6812A0FF004A036816");
    assert_eq!(hit["values"][0]["value"], 7.4);

    // 未命中时不留档，但要说明为什么没留。
    let (status, body) = send(
        harness.app.clone(),
        "POST",
        "/api/v2/parse-rules/preview",
        &harness.admin,
        Some(json!({"hex": "6812A0FF004A03", "frame_type": 105, "record": true})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["recorded"], Value::Null);
    assert!(body["record_skipped"].as_str().unwrap().contains("未写留档"));

    let (_, body) = send(
        harness.app.clone(),
        "GET",
        "/api/v2/parse-rules/hits",
        &harness.admin,
        None,
    )
    .await;
    assert_eq!(body["total"], 1, "未命中的试算不能污染留档");
}

#[tokio::test]
async fn read_only_tokens_can_try_but_not_write() {
    let harness = harness().await;
    let (status, body) = send(
        harness.app.clone(),
        "PUT",
        "/api/v2/parse-rules/vendor-a-fault",
        &harness.waves_only,
        Some(rule_body(10)),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "forbidden");

    // 先由管理员装好规则，只读账号才能试算。
    send(
        harness.app.clone(),
        "PUT",
        "/api/v2/parse-rules/vendor-a-fault",
        &harness.admin,
        Some(rule_body(10)),
    )
    .await;
    let (status, body) = send(
        harness.app.clone(),
        "POST",
        "/api/v2/parse-rules/preview",
        &harness.waves_only,
        Some(json!({"hex": "6812A0FF004A036816", "frame_type": 104})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["matched"], true);

    let (status, body) = send(
        harness.app.clone(),
        "POST",
        "/api/v2/parse-rules/preview",
        &harness.waves_only,
        Some(json!({"hex": "6812A0FF004A036816", "frame_type": 104, "record": true})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "record_requires_write");

    // 留档列表要 realtime.read，只读波形账号也看不到。
    let (status, _) = send(
        harness.app.clone(),
        "GET",
        "/api/v2/parse-rules/hits",
        &harness.waves_only,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}
