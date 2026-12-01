//! 需求⑤「数据库浏览」的契约回归：`GET /api/v2/db/tables` 与 `/api/v2/db/tables/{key}/rows`。
//!
//! 覆盖：12 张表按章节分成 params / realtime / history 三组；行数是筛选后的总数；
//! 排序、精确/模糊筛选、分页各自生效；导出 CSV 的列头与行数自洽（带 BOM）；
//! 未登录 401、只有 waves.read 的账号能看业务表但看不了审计日志（403）。

use api::{platform_log::PlatformLogWriter, router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use domain::{FaultRecord, Principal};
use http_body_util::BodyExt;
use persistence::Store;
use serde_json::{json, Value};
use tower::ServiceExt;

struct Harness {
    app: axum::Router,
    admin: String,
    waves_only: String,
    store: Store,
}

async fn harness() -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.into_path().join("db-browser.sqlite");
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
    let waves_only = state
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
        waves_only,
        store,
    }
}

async fn request(
    app: axum::Router,
    uri: &str,
    token: Option<&str>,
) -> (StatusCode, Vec<u8>, Option<String>) {
    let mut builder = Request::builder().uri(uri);
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let response = app
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, bytes.to_vec(), content_type)
}

async fn get_json(app: axum::Router, uri: &str, token: Option<&str>) -> (StatusCode, Value) {
    let (status, bytes, _) = request(app, uri, token).await;
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

fn fault(record_id: &str, line_id: &str, fault_type: &str, occurred_at: &str) -> FaultRecord {
    FaultRecord {
        record_id: record_id.into(),
        occurred_at: occurred_at.into(),
        line: format!("{line_id} 220kV"),
        line_id: Some(line_id.into()),
        fault_type: fault_type.into(),
        distance_km: Some(12.5),
        distance_a_km: Some(12.5),
        distance_b_km: Some(7.5),
        confidence: Some(0.91),
        status: "confirmed".into(),
        wave_file_ids: json!([]),
        review_note: String::new(),
        review_revision: 0,
    }
}

async fn seed(harness: &Harness) {
    for (record_id, line_id, fault_type, occurred_at) in [
        ("f-1", "line-a", "single_phase_ground", "2026-10-19T03:00:00+00:00"),
        ("f-2", "line-b", "phase_to_phase", "2026-10-20T04:00:00+00:00"),
        ("f-3", "line-a", "single_phase_ground", "2026-10-21T05:00:00+00:00"),
    ] {
        harness
            .store
            .insert_fault(&fault(record_id, line_id, fault_type, occurred_at))
            .await
            .unwrap();
    }
    // 审计日志表要 audit.read，这里造一行确认「能看目录、看不到行」的差异。
    harness
        .store
        .append_audit(
            "admin",
            "管理员",
            "login",
            "session",
            "s-1",
            "success",
            "轮 37 契约测试",
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn tables_list_groups_kinds_and_counts() {
    let harness = harness().await;
    seed(&harness).await;

    let (status, body) = get_json(
        harness.app.clone(),
        "/api/v2/db/tables",
        Some(&harness.admin),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["read_only"], true);
    assert!(!body["caliber"].as_str().unwrap().is_empty());

    let tables = body["tables"].as_array().unwrap();
    assert_eq!(tables.len(), 12, "docx 第 6 章正好 12 张表");
    let mut params = 0;
    let mut realtime = 0;
    let mut history = 0;
    let mut fault_rows = None;
    for table in tables {
        match table["kind"].as_str().unwrap() {
            "params" => params += 1,
            "realtime" => realtime += 1,
            "history" => history += 1,
            other => panic!("未知分组：{other}"),
        }
        assert_eq!(table["read_only"], true);
        assert!(table["column_count"].as_u64().unwrap() > 0);
        if table["key"] == "fault_result" {
            fault_rows = Some(table["row_count"].as_i64().unwrap());
        }
    }
    assert_eq!((params, realtime, history), (4, 4, 4), "5.1/5.2/5.3 各 4 张");
    assert_eq!(fault_rows, Some(3), "故障结果表应有 3 行：{body}");

    let (status, only_realtime) = get_json(
        harness.app.clone(),
        "/api/v2/db/tables?kind=realtime",
        Some(&harness.admin),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(only_realtime["tables"].as_array().unwrap().len(), 4);
    assert!(only_realtime["tables"]
        .as_array()
        .unwrap()
        .iter()
        .all(|table| table["section"].as_str().unwrap().starts_with("5.2")));

    let (status, rejected) = get_json(
        harness.app.clone(),
        "/api/v2/db/tables?kind=everything",
        Some(&harness.admin),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(rejected["code"], "invalid_kind");
}

#[tokio::test]
async fn rows_page_orders_filters_and_exports_csv() {
    let harness = harness().await;
    seed(&harness).await;

    let (status, page) = get_json(
        harness.app.clone(),
        "/api/v2/db/tables/fault_result/rows?limit=2&order_by=%E7%BB%93%E6%9E%9CID&direction=desc",
        Some(&harness.admin),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["total"], 3, "total 应是筛选后的总行数");
    assert_eq!(page["returned"], 2);
    assert_eq!(page["limit"], 2);
    let rows = page["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["结果ID"], "f-3", "按结果 ID 倒序第一行应是 f-3：{page}");
    assert_eq!(rows[1]["结果ID"], "f-2");
    assert!(page["columns"].as_array().unwrap().len() >= 8);

    let (status, second_page) = get_json(
        harness.app.clone(),
        "/api/v2/db/tables/fault_result/rows?limit=2&offset=2&order_by=%E7%BB%93%E6%9E%9CID&direction=desc",
        Some(&harness.admin),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let rows = second_page["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["结果ID"], "f-1");

    // 模糊筛选：单相接地两行。
    let (status, filtered) = get_json(
        harness.app.clone(),
        "/api/v2/db/tables/fault_result/rows?filter_column=%E6%95%85%E9%9A%9C%E7%B1%BB%E5%9E%8B&filter_value=single&filter_mode=contains",
        Some(&harness.admin),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(filtered["total"], 2, "{filtered}");
    assert_eq!(filtered["rows"].as_array().unwrap().len(), 2);

    // 精确筛选：线路编号 line-a 两行；line-b 一行。
    let (status, exact) = get_json(
        harness.app.clone(),
        "/api/v2/db/tables/fault_result/rows?filter_column=%E7%BA%BF%E8%B7%AF%E7%BC%96%E5%8F%B7&filter_value=line-b&filter_mode=equals",
        Some(&harness.admin),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(exact["total"], 1, "{exact}");
    assert_eq!(exact["rows"][0]["结果ID"], "f-2");

    // 精确筛选不该把 line-a 也命中（模糊才会）。
    let (status, no_match) = get_json(
        harness.app.clone(),
        "/api/v2/db/tables/fault_result/rows?filter_column=%E7%BA%BF%E8%B7%AF%E7%BC%96%E5%8F%B7&filter_value=line&filter_mode=equals",
        Some(&harness.admin),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(no_match["total"], 0, "精确筛选不该模糊命中：{no_match}");

    // 导出：CSV 带 BOM、表头是 docx 列名、行数 = total。
    let (status, bytes, content_type) = request(
        harness.app.clone(),
        "/api/v2/db/tables/fault_result/rows?export=1",
        Some(&harness.admin),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(content_type.as_deref(), Some("text/csv; charset=utf-8"));
    assert_eq!(&bytes[..3], &[0xEF, 0xBB, 0xBF], "CSV 应带 UTF-8 BOM");
    let text = String::from_utf8(bytes[3..].to_vec()).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 4, "表头 + 3 行数据：{text}");
    assert!(lines[0].starts_with("结果ID,"), "表头应是 docx 列名：{}", lines[0]);
    assert!(lines[1].contains("f-"), "数据行应包含故障 id：{}", lines[1]);
}

#[tokio::test]
async fn unknown_table_and_column_are_rejected() {
    let harness = harness().await;

    let (status, body) = get_json(
        harness.app.clone(),
        "/api/v2/db/tables/no_such_table/rows",
        Some(&harness.admin),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["code"], "unknown_db_table");

    let (status, body) = get_json(
        harness.app.clone(),
        "/api/v2/db/tables/fault_result/rows?order_by=id%3B%20DROP%20TABLE%20x",
        Some(&harness.admin),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["code"], "unknown_column");

    let (status, body) = get_json(
        harness.app.clone(),
        "/api/v2/db/tables/fault_result/rows?filter_column=%E6%95%85%E9%9A%9C%E7%B1%BB%E5%9E%8B",
        Some(&harness.admin),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], "empty_filter_value");
}

#[tokio::test]
async fn audit_rows_require_audit_permission() {
    let harness = harness().await;
    seed(&harness).await;

    let (status, _) = get_json(
        harness.app.clone(),
        "/api/v2/db/tables/audit_log/rows",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, body) = get_json(
        harness.app.clone(),
        "/api/v2/db/tables/audit_log/rows",
        Some(&harness.waves_only),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "只有 waves.read 不该看审计日志：{body}");

    let (status, body) = get_json(
        harness.app.clone(),
        "/api/v2/db/tables/audit_log/rows",
        Some(&harness.admin),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["total"].as_i64().unwrap() >= 1);

    // 目录接口只要 waves.read：审计表可以出现在目录里（只有元数据），但行要 audit.read。
    let (status, catalog) = get_json(
        harness.app.clone(),
        "/api/v2/db/tables",
        Some(&harness.waves_only),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(catalog["tables"]
        .as_array()
        .unwrap()
        .iter()
        .any(|table| table["key"] == "audit_log"));
}
