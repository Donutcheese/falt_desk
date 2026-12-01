//! docx 段 117–225「数据表结构」只读兼容接口的契约回归。
//!
//! 覆盖：12 张表目录齐全、参数表 JSON 字段被摊成 docx 列、平台没有的数据源给 NULL、
//! 未知表给 `unknown_docx_table`、审计日志表单独要 `audit.read` 权限。
//!
//! 建视图 / 列名 / 取值逻辑在 `persistence::docx_views` 的单测与集成测试里，
//! 这里只验证 HTTP 层语义。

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
    let path = dir.into_path().join("docx-compat.sqlite");
    let store = Store::connect(&path).await.unwrap();
    store.bootstrap_admin("admin", "nari").await.unwrap();
    store
        .upsert_generic(
            "device_communications",
            "1",
            &json!({
                "device_numeric_id": "1",
                "line_id": "LINE-001",
                "line_name": "宁东一线",
                "communication_method": "光纤",
                "protocol": "IEC 60870-5-104",
                "reserved_01": "备用一",
            }),
        )
        .await
        .unwrap();
    store
        .append_audit("admin", "管理员", "wave.import", "wave", "W-1", "success", "导入波形")
        .await
        .unwrap();
    let admin_principal = store.authenticate("admin", "nari").await.unwrap().unwrap();
    let state = AppState::from_env(store, &path, PlatformLogWriter::open(&path).unwrap());
    let admin_user_id = admin_principal.user_id;
    let admin = state.sessions.issue_session(admin_principal).unwrap();
    // 只给波形读权限的账号：能看参数表，不能看审计日志。
    // 会话里存的是签发时的权限快照（resolve_session_principal 只复核账号是否启用），
    // 所以这里复用 admin 的 user_id、把权限裁到 waves.read 即可。
    let waves_only = state
        .sessions
        .issue_session(Principal {
            subject: "viewer".into(),
            user_id: admin_user_id,
            roles: vec![],
            permissions: vec!["waves.read".into()],
        })
        .unwrap();
    let app = router(state);
    Harness {
        app,
        admin,
        waves_only,
    }
}

async fn get(app: axum::Router, path: &str, token: &str) -> (StatusCode, Value) {
    let request = Request::builder()
        .method("GET")
        .uri(path)
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let response = app.oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let value = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| json!({"raw": String::from_utf8_lossy(&bytes).to_string()}));
    (status, value)
}

#[tokio::test]
async fn catalog_lists_twelve_tables_with_docx_names_and_read_only_flag() {
    let h = harness().await;
    let (status, body) = get(h.app, "/api/v2/compat/docx-tables", &h.admin).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 12, "docx 第 6 章 12 张表: {body}");
    assert_eq!(body["read_only"], true, "必须明确只读: {body}");
    let tables = body["tables"].as_array().expect("tables 数组");
    for entry in tables {
        let view = entry["view"].as_str().unwrap_or("");
        assert!(view.starts_with("tb_"), "视图名与 docx 表名同形：{entry}");
        assert!(!entry["columns"].as_array().unwrap().is_empty());
        assert_eq!(entry["read_only"], true);
    }
    assert!(tables.iter().any(|entry| entry["view"] == "tb_audit_log"));
    assert!(tables.iter().any(|entry| entry["view"] == "tb_device_info"));
    // 目录带行数：参数表 1 条、干线参数表 0 条（不存在的表给 0，不是缺项）。
    assert_eq!(body["row_counts"]["device_communications"], 1);
    assert_eq!(body["row_counts"]["trunks"], 0);
}

#[tokio::test]
async fn rows_project_parameter_body_and_keep_unavailable_columns_null() {
    let h = harness().await;
    let (status, body) = get(
        h.app,
        "/api/v2/compat/docx-tables/device_communications/rows?limit=10",
        &h.admin,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["view"], "tb_device_communications");
    assert_eq!(body["section"], "5.1.1");
    assert_eq!(body["returned"], 1);
    let row = &body["rows"][0];
    assert_eq!(row["装置ID"], "1");
    assert_eq!(row["线路名称"], "宁东一线");
    assert_eq!(row["装置通讯方式"], "光纤");
    assert_eq!(row["预留接口1"], "备用一");
    // 平台不采集的列给 NULL，且原因写在 columns[].source 里。
    assert_eq!(row["装置通讯延时"], Value::Null);
    let delay = body["columns"]
        .as_array()
        .unwrap()
        .iter()
        .find(|column| column["name"] == "装置通讯延时")
        .expect("列清单里要有「装置通讯延时」");
    assert!(
        delay["source"].as_str().unwrap_or("").contains("不采集"),
        "空列要写清原因：{delay}"
    );
    // 前端靠这个布尔量统计缺口，不用去猜 source 里的措辞。
    assert_eq!(delay["empty"], true, "空列要标 empty：{delay}");
    let line = body["columns"]
        .as_array()
        .unwrap()
        .iter()
        .find(|column| column["name"] == "线路名称")
        .expect("列清单里要有「线路名称」");
    assert_eq!(line["empty"], false, "有值的列不能标 empty：{line}");
}

#[tokio::test]
async fn unknown_table_is_rejected_with_machine_code() {
    let h = harness().await;
    let (status, body) = get(h.app, "/api/v2/compat/docx-tables/no_such/rows", &h.admin).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["code"], "unknown_docx_table");
    assert!(
        body["message"]
            .as_str()
            .unwrap_or("")
            .contains("GET /api/v2/compat/docx-tables"),
        "报错要指路：{body}"
    );
}

#[tokio::test]
async fn audit_rows_require_audit_permission() {
    let h = harness().await;
    // 有 waves.read 就能看参数表。
    let (status, body) = get(
        h.app.clone(),
        "/api/v2/compat/docx-tables/device_communications/rows",
        &h.waves_only,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // 但审计日志要 audit.read：看得见波形不等于看得见谁改了什么。
    let (status, body) = get(
        h.app.clone(),
        "/api/v2/compat/docx-tables/audit_log/rows",
        &h.waves_only,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["code"], "forbidden");
    let (status, body) = get(h.app, "/api/v2/compat/docx-tables/audit_log/rows", &h.admin).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["returned"], 1);
    assert_eq!(body["rows"][0]["操作人"], "管理员");
    assert_eq!(body["rows"][0]["日志类型"], "操作");
}

#[tokio::test]
async fn rows_require_authentication() {
    let h = harness().await;
    let (status, body) = get(h.app, "/api/v2/compat/docx-tables", "not-a-token").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(body["code"], "unauthorized");
}
