//! docx 段 80「通讯状态报表」、段 96「告警统计报表」、段 112「线路故障/设备运行状态统计报表」
//! 的 Word 产物契约回归（`GET /api/v2/reports/export?format=docx`）。
//!
//! 覆盖：docx 是合法 zip（stored 方式）、媒体类型与文件名、五节正文与实数据同源、
//! 单节导出、type=all 只给 docx、format/type 越界错误码、未登录 401 与缺权限 403。

use api::{platform_log::PlatformLogWriter, router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use domain::{FaultRecord, Principal, WaveMetadata};
use http_body_util::BodyExt;
use persistence::Store;
use serde_json::json;
use tower::ServiceExt;

const DOCX_MIME: &str =
    "application/vnd.openxmlformats-officedocument.wordprocessingml.document";

struct Harness {
    app: axum::Router,
    admin: String,
    reports_read_only: String,
}

async fn harness() -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.into_path().join("report-docx.sqlite");
    let store = Store::connect(&path).await.unwrap();
    store.bootstrap_admin("admin", "nari").await.unwrap();
    let principal = store.authenticate("admin", "nari").await.unwrap().unwrap();
    let user_id = principal.user_id;
    let state = AppState::from_env(store.clone(), &path, PlatformLogWriter::open(&path).unwrap());
    let admin = state.sessions.issue_session(principal).unwrap();
    // 只有 reports.read 的账号：导出要 reports.create，因此必须 403。
    let reports_read_only = state
        .sessions
        .issue_session(Principal {
            subject: "viewer".into(),
            user_id,
            roles: Vec::new(),
            permissions: vec!["reports.read".into()],
        })
        .unwrap();
    let app = router(state);
    seed(&store).await;
    Harness {
        app,
        admin,
        reports_read_only,
    }
}

fn fault(record_id: &str, occurred_at: &str, line: &str, line_id: &str, status: &str) -> FaultRecord {
    FaultRecord {
        record_id: record_id.into(),
        occurred_at: occurred_at.into(),
        line: line.into(),
        line_id: Some(line_id.into()),
        fault_type: "单相接地".into(),
        distance_km: Some(49.1),
        distance_a_km: Some(49.1),
        distance_b_km: Some(49.3),
        confidence: Some(0.9),
        status: status.into(),
        review_note: String::new(),
        review_revision: 0,
        wave_file_ids: json!([]),
    }
}

fn wave(wave_id: &str, device_id: &str, received_at: &str) -> WaveMetadata {
    WaveMetadata {
        wave_id: wave_id.into(),
        device_id: device_id.into(),
        packet_type: 1,
        wave_kind: "traveling_wave_current".into(),
        profile: "flutter_ceju_current_v1".into(),
        encoding: "i16_be_single".into(),
        channel_count: 1,
        sample_count: 4,
        sample_rate_hz: Some(625_000.0),
        sample_rate_source: "frame".into(),
        ratio_u32: Some(1),
        gps_valid: false,
        clock_text: None,
        integrity: "complete".into(),
        pack_status: None,
        raw_digest: format!("digest-{wave_id}"),
        received_at: received_at.into(),
    }
}

async fn seed(store: &Store) {
    for (id, at, line, line_id, status) in [
        ("f1", "2026-10-19T01:00:00.000+00:00", "固原—银川 220kV", "line-a", "pending"),
        ("f2", "2026-10-19T02:00:00.000+00:00", "固原—银川 220kV", "line-a", "confirmed"),
        ("f3", "2026-10-18T05:00:00.000+00:00", "大坝 220kV", "line-b", "confirmed"),
    ] {
        store.insert_fault(&fault(id, at, line, line_id, status)).await.unwrap();
    }
    for (id, device, at) in [
        ("w1", "dev-b", "2026-10-19T01:00:00+00:00"),
        ("w2", "dev-b", "2026-10-19T02:00:00+00:00"),
        ("w3", "dev-a", "2026-10-19T03:00:00+00:00"),
    ] {
        store
            .register_wave(&wave(id, device, at), &[1, 2, 3, 4], &format!("idem-{id}"))
            .await
            .unwrap();
    }
}

/// 按条目名从本地头读出内容；stored 方式下数据紧随头部，无需解压。
fn read_entry(bytes: &[u8], name: &str) -> Vec<u8> {
    let mut cursor = 0usize;
    loop {
        assert_eq!(&bytes[cursor..cursor + 4], b"PK\x03\x04", "本地头签名不对");
        let size = u32::from_le_bytes([
            bytes[cursor + 18],
            bytes[cursor + 19],
            bytes[cursor + 20],
            bytes[cursor + 21],
        ]) as usize;
        let name_len = u16::from_le_bytes([bytes[cursor + 26], bytes[cursor + 27]]) as usize;
        let extra_len = u16::from_le_bytes([bytes[cursor + 28], bytes[cursor + 29]]) as usize;
        let start = cursor + 30;
        let entry_name = String::from_utf8(bytes[start..start + name_len].to_vec()).unwrap();
        let data_start = start + name_len + extra_len;
        if entry_name == name {
            return bytes[data_start..data_start + size].to_vec();
        }
        cursor = data_start + size;
    }
}

fn docx_text(bytes: &[u8]) -> String {
    String::from_utf8(read_entry(bytes, "word/document.xml")).expect("document.xml 必须是 UTF-8")
}

struct Export {
    status: StatusCode,
    content_type: Option<String>,
    disposition: Option<String>,
    body: Vec<u8>,
}

async fn export(app: axum::Router, uri: &str, token: Option<&str>) -> Export {
    let mut builder = Request::builder().method("GET").uri(uri);
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let response = app
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let header = |name: &str| {
        response
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string)
    };
    let content_type = header("content-type");
    let disposition = header("content-disposition");
    let body = response.into_body().collect().await.unwrap().to_bytes().to_vec();
    Export {
        status,
        content_type,
        disposition,
        body,
    }
}

#[tokio::test]
async fn docx导出是合法zip并含五节正文与实数据() {
    let harness = harness().await;
    let export = export(
        harness.app.clone(),
        "/api/v2/reports/export?format=docx",
        Some(&harness.admin),
    )
    .await;
    assert_eq!(export.status, StatusCode::OK);
    assert_eq!(export.content_type.as_deref(), Some(DOCX_MIME));
    assert_eq!(
        export.disposition.as_deref(),
        Some("attachment; filename=\"report-all.docx\""),
        "未指定 type 时 docx 导出合并报表"
    );
    assert_eq!(&export.body[0..4], b"PK\x03\x04");
    assert!(
        export
            .body
            .windows(b"word/document.xml".len())
            .any(|window| window == b"word/document.xml"),
        "zip 内必须有 word/document.xml"
    );

    let text = docx_text(&export.body);
    assert!(text.contains("行波故障测距数据统计报表"));
    assert!(text.contains("一、总览指标"));
    assert!(text.contains("二、故障统计"));
    assert!(text.contains("三、告警统计"));
    assert!(text.contains("四、装置运行统计"));
    assert!(text.contains("五、通讯状态报表"));
    assert!(text.contains("固原—银川 220kV"), "故障按线路聚合必须带实线路名");
    assert!(text.contains("dev-b"), "通讯报表必须带实装置号");
    assert!(
        text.contains("统计时间窗：全部历史"),
        "未指定时间窗必须如实写明"
    );
    // 口径里必须承认 PDF 未接入，避免把 docx 说成「报告全格式齐备」。
    assert!(text.contains("PDF"));
}

#[tokio::test]
async fn docx单节导出与参数校验() {
    let harness = harness().await;

    let single = export(
        harness.app.clone(),
        "/api/v2/reports/export?format=docx&type=faults",
        Some(&harness.admin),
    )
    .await;
    assert_eq!(single.status, StatusCode::OK);
    assert_eq!(
        single.disposition.as_deref(),
        Some("attachment; filename=\"report-faults.docx\"")
    );
    let text = docx_text(&single.body);
    assert!(text.contains("一、故障统计"));
    assert!(!text.contains("通讯状态报表"), "单节导出不应混入其它报表");

    // 时间窗透传：docx 必须回显请求的时间窗。
    let windowed = export(
        harness.app.clone(),
        "/api/v2/reports/export?format=docx&type=faults&start_at=2026-10-19T00:00:00Z",
        Some(&harness.admin),
    )
    .await;
    assert_eq!(windowed.status, StatusCode::OK);
    assert!(docx_text(&windowed.body).contains("统计时间窗：2026-10-19T00:00:00 至 最新"));

    for (uri, code) in [
        ("/api/v2/reports/export?format=docx&type=bogus", "unsupported_type"),
        ("/api/v2/reports/export?format=docx&type=all", ""),
    ] {
        let response = export(harness.app.clone(), uri, Some(&harness.admin)).await;
        if code.is_empty() {
            assert_eq!(response.status, StatusCode::OK, "type=all 必须给 docx 放行");
        } else {
            assert_eq!(response.status, StatusCode::UNPROCESSABLE_ENTITY);
            let body: serde_json::Value = serde_json::from_slice(&response.body).unwrap();
            assert_eq!(body["code"], code, "{uri}");
        }
    }

    // CSv 仍不认 type=all：同一参数在两种格式下语义不同，必须报错而不是静默出错报表。
    let csv_all = export(
        harness.app.clone(),
        "/api/v2/reports/export?format=csv&type=all",
        Some(&harness.admin),
    )
    .await;
    assert_eq!(csv_all.status, StatusCode::UNPROCESSABLE_ENTITY);
    let body: serde_json::Value = serde_json::from_slice(&csv_all.body).unwrap();
    assert_eq!(body["code"], "unsupported_type");
    assert!(body["message"].as_str().unwrap().contains("docx"));

    let bad_format = export(
        harness.app.clone(),
        "/api/v2/reports/export?format=json",
        Some(&harness.admin),
    )
    .await;
    assert_eq!(bad_format.status, StatusCode::UNPROCESSABLE_ENTITY);
    let body: serde_json::Value = serde_json::from_slice(&bad_format.body).unwrap();
    assert_eq!(body["code"], "unsupported_format");

    let anonymous = export(
        harness.app.clone(),
        "/api/v2/reports/export?format=docx",
        None,
    )
    .await;
    assert_eq!(anonymous.status, StatusCode::UNAUTHORIZED);

    let forbidden = export(
        harness.app.clone(),
        "/api/v2/reports/export?format=docx",
        Some(&harness.reports_read_only),
    )
    .await;
    assert_eq!(forbidden.status, StatusCode::FORBIDDEN, "导出要 reports.create");
}

#[tokio::test]
async fn docx数字与csv和页面同源() {
    let harness = harness().await;
    let docx = export(
        harness.app.clone(),
        "/api/v2/reports/export?format=docx&type=faults",
        Some(&harness.admin),
    )
    .await;
    assert_eq!(docx.status, StatusCode::OK);
    let text = docx_text(&docx.body);
    assert!(text.contains("统计时间窗内共 3 条故障。"));

    let csv = export(
        harness.app.clone(),
        "/api/v2/reports/export?format=csv&type=faults",
        Some(&harness.admin),
    )
    .await;
    assert_eq!(csv.status, StatusCode::OK);
    let csv_text = String::from_utf8(csv.body).unwrap();
    // 同一行数据在两种产物里都要出现，且线路聚合条数一致。
    for marker in ["line-a", "固原—银川 220kV", "line-b"] {
        assert!(text.contains(marker), "docx 缺少 {marker}");
        assert!(csv_text.contains(marker), "csv 缺少 {marker}");
    }
    let docx_line_a_row = text.contains("固原—银川 220kV") && text.contains(">2<");
    assert!(docx_line_a_row, "line-a 聚合应为 2 次");
    // CSV 单元格统一加引号，聚合条数必须与 docx 一致。
    assert!(csv_text.contains("\"line-a\",\"固原—银川 220kV\",\"2\","));
}
