//! 库容与保留概览的契约回归：`GET /api/v2/system/database`。
//!
//! 覆盖：未登录 401；普通账号（没有 ops.manage）403；管理员拿到表清单、行数合计、
//! 库规模、保留策略与增长风险；口径写清「行数是 COUNT(*)、字节来源、只读」。
//! 断言不写死具体行数（库里数据会变），只校验结构与自洽关系。

use api::{platform_log::PlatformLogWriter, router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use domain::Principal;
use http_body_util::BodyExt;
use persistence::Store;
use serde_json::Value;
use tower::ServiceExt;

struct Harness {
    app: axum::Router,
    admin: String,
    viewer: String,
}

async fn harness() -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.into_path().join("db-usage.sqlite");
    let store = Store::connect(&path).await.unwrap();
    store.bootstrap_admin("admin", "nari").await.unwrap();
    let admin_principal = store.authenticate("admin", "nari").await.unwrap().unwrap();
    let state = AppState::from_env(
        store.clone(),
        &path,
        PlatformLogWriter::open(&path).unwrap(),
    );
    let admin_user_id = admin_principal.user_id;
    let admin = state.sessions.issue_session(admin_principal).unwrap();
    let viewer = state
        .sessions
        .issue_session(Principal {
            subject: "viewer".into(),
            user_id: admin_user_id,
            roles: Vec::new(),
            permissions: vec!["waves.read".into()],
        })
        .unwrap();
    Harness {
        app: router(state),
        admin,
        viewer,
    }
}

async fn request(app: axum::Router, token: Option<&str>) -> (StatusCode, Value) {
    let mut builder = Request::builder().uri("/api/v2/system/database");
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let response = app.oneshot(builder.body(Body::empty()).unwrap()).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

#[tokio::test]
async fn 未登录与无权限账号都看不到库容() {
    let harness = harness().await;
    let (status, _) = request(harness.app.clone(), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, body) = request(harness.app.clone(), Some(&harness.viewer)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], serde_json::json!("forbidden"));
}

#[tokio::test]
async fn 管理员拿到库容与保留概览() {
    let harness = harness().await;
    let (status, body) = request(harness.app, Some(&harness.admin)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["dialect"], serde_json::json!("sqlite"));
    let tables = body["tables"].as_array().expect("tables 应为数组");
    assert!(tables.len() >= 20, "平台表至少 20 张，实际 {}", tables.len());
    assert_eq!(body["table_count"], serde_json::json!(tables.len() as i64));
    let total_rows = body["total_rows"].as_i64().expect("total_rows 应为整数");
    let sum: i64 = tables
        .iter()
        .map(|row| row["rows"].as_i64().unwrap_or(0))
        .sum();
    assert_eq!(total_rows, sum);
    assert_eq!(body["largest"].as_array().map(|rows| rows.len()), Some(3));
    assert!(body["retention"].is_array(), "retention 应为数组");
    assert!(body["growth_risks"].is_array(), "growth_risks 应为数组");
    assert!(
        body["policies_disabled"].is_array(),
        "policies_disabled 应为数组（有策略但停用的表单列）"
    );
    assert!(body["total_bytes"].is_u64() || body["total_bytes"].is_null());
    let caliber = body["caliber"].as_str().unwrap_or_default();
    assert!(caliber.contains("COUNT(*)"), "口径要写清行数怎么来");
    assert!(caliber.contains("只读"), "口径要写清只读");
    assert!(
        caliber.contains("没登记策略"),
        "口径要写清无界增长点只算没登记策略的表"
    );
    assert!(body["schema_revision"].as_str().map(|text| !text.is_empty()) == Some(true));
}
