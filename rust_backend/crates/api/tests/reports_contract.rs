//! docx §4.6 统计报表契约回归。
//!
//! 覆盖：故障统计（状态/类型/线路/按日）、告警统计（等级/状态/类型）、装置运行统计、
//! 报表总览、时间窗筛选、CSV 导出（四类报表）、参数校验错误码与权限。

use api::{platform_log::PlatformLogWriter, router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use domain::{FaultRecord, WaveMetadata};
use http_body_util::BodyExt;
use persistence::{LinkCommLogRecord, Store};
use serde_json::{json, Value};
use tower::ServiceExt;

async fn app_with_token() -> (axum::Router, Store, String) {
    let dir = tempfile::tempdir().unwrap();
    let path = {
        let keep = dir.into_path();
        keep.join("reports.sqlite")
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

async fn send_text(
    app: axum::Router,
    uri: &str,
    token: Option<&str>,
) -> (StatusCode, String, Option<String>) {
    let mut builder = Request::builder().method("GET").uri(uri);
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
    (status, String::from_utf8_lossy(&bytes).to_string(), content_type)
}

fn fault(record_id: &str, occurred_at: &str, line: &str, line_id: &str, fault_type: &str, status: &str) -> FaultRecord {
    FaultRecord {
        record_id: record_id.into(),
        occurred_at: occurred_at.into(),
        line: line.into(),
        line_id: Some(line_id.into()),
        fault_type: fault_type.into(),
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

fn wave_with_integrity(wave_id: &str, device_id: &str, received_at: &str, integrity: &str) -> WaveMetadata {
    let mut meta = wave(wave_id, device_id, received_at);
    meta.integrity = integrity.into();
    meta
}

async fn seed(store: &Store) {
    store
        .insert_fault(&fault(
            "f1",
            "2026-10-19T01:00:00.000+00:00",
            "固原—银川 220kV",
            "line-a",
            "单相接地",
            "pending",
        ))
        .await
        .unwrap();
    store
        .insert_fault(&fault(
            "f2",
            "2026-10-19T02:00:00.000+00:00",
            "固原—银川 220kV",
            "line-a",
            "相间短路",
            "confirmed",
        ))
        .await
        .unwrap();
    store
        .insert_fault(&fault(
            "f3",
            "2026-10-18T05:00:00.000+00:00",
            "大坝 220kV",
            "line-b",
            "未判定",
            "confirmed",
        ))
        .await
        .unwrap();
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

fn alarm_body(level: &str, category: &str, title: &str, line_id: &str, at: &str) -> Value {
    json!({
        "level": level,
        "category": category,
        "title": title,
        "content": "报表契约造数",
        "line_id": line_id,
        "line_name": "固原—银川 220kV",
        "device_id": "dev-b",
        "source": "rule",
        "occurred_at": at,
    })
}

#[tokio::test]
async fn overview_and_three_reports_aggregate_seeded_rows() {
    let (app, store, token) = app_with_token().await;
    seed(&store).await;
    for body in [
        alarm_body("critical", "线路跳闸", "线路跳闸", "line-a", "2026-10-19T01:30:00.000+00:00"),
        alarm_body("warning", "装置通信中断", "装置通信中断超过 5 分钟", "line-a", "2026-10-19T02:30:00.000+00:00"),
    ] {
        let (status, body) = send(app.clone(), "POST", "/api/v2/alarms", Some(&token), Some(body)).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
    }

    let (status, body) = send(app.clone(), "GET", "/api/v2/reports/overview", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["faults"]["total"], 3);
    assert_eq!(body["faults"]["pending"], 1);
    assert_eq!(body["alarms"]["total"], 2);
    assert_eq!(body["alarms"]["critical"], 1);
    assert_eq!(body["alarms"]["open"], 2);
    assert_eq!(body["alarms"]["recovered"], 0);
    assert_eq!(body["devices"]["registered"], 0);
    assert_eq!(body["devices"]["active"], 2);
    assert_eq!(body["devices"]["offline"], 0);
    assert_eq!(body["devices"]["comm_alarms"], 1);
    assert_eq!(body["waves"]["total"], 3);
    // 时间窗回显便于前端确认统计口径。
    assert!(body["window"]["start_at"].is_null());
    assert!(body["generated_at"].is_string());

    let (status, body) = send(app.clone(), "GET", "/api/v2/reports/faults", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 3);
    let by_status = body["by_status"].as_array().unwrap();
    let pending = by_status
        .iter()
        .find(|row| row["key"] == "pending")
        .expect("缺少 pending 分组");
    assert_eq!(pending["count"], 1);
    let confirmed = by_status
        .iter()
        .find(|row| row["key"] == "confirmed")
        .expect("缺少 confirmed 分组");
    assert_eq!(confirmed["count"], 2);
    let by_line = body["by_line"].as_array().unwrap();
    assert_eq!(by_line[0]["line_id"], "line-a");
    assert_eq!(by_line[0]["count"], 2);
    assert_eq!(by_line[0]["line_name"], "固原—银川 220kV");
    assert!(by_line[0]["last_occurred_at"].is_string());
    let daily = body["daily"].as_array().unwrap();
    let day19 = daily
        .iter()
        .find(|row| row["day"] == "2026-10-19")
        .expect("缺少 2026-10-19 日分布");
    assert_eq!(day19["count"], 2);

    // 时间窗只统计 10-19 的两条故障。
    let (status, body) = send(
        app.clone(),
        "GET",
        "/api/v2/reports/faults?start_at=2026-10-19T00:00:00Z",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 2);
    assert_eq!(body["window"]["start_at"], "2026-10-19T00:00:00");

    let (status, body) = send(app.clone(), "GET", "/api/v2/reports/alarms", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 2);
    assert_eq!(body["by_level"]["critical"], 1);
    assert_eq!(body["by_level"]["warning"], 1);
    assert_eq!(body["by_level"]["info"], 0);
    assert_eq!(body["open"], 2);
    let categories = body["by_category"].as_array().unwrap();
    assert!(categories
        .iter()
        .any(|row| row["key"] == "装置通信中断" && row["count"] == 1));

    let (status, body) = send(app.clone(), "GET", "/api/v2/reports/devices", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["registered_devices"], 0);
    assert_eq!(body["active_devices"], 2);
    assert_eq!(body["waves"], 3);
    assert_eq!(body["comm_alarms"], 1);
    let devices = body["devices"].as_array().unwrap();
    assert_eq!(devices[0]["device_id"], "dev-b");
    assert_eq!(devices[0]["waves"], 2);
    assert!(devices[0]["last_received_at"].is_string());
}

#[tokio::test]
async fn exports_four_report_csv_and_rejects_bad_params() {
    let (app, store, token) = app_with_token().await;
    seed(&store).await;

    let (status, body, content_type) =
        send_text(app.clone(), "/api/v2/reports/export?type=faults", Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(content_type.as_deref(), Some("text/csv; charset=utf-8"));
    assert!(body.starts_with('\u{feff}'), "CSV 必须带 UTF-8 BOM");
    assert!(body.contains("线路ID,线路名称,故障次数,最近发生时间,平均置信度"));
    assert!(body.contains("line-a"));

    let (status, body, _) =
        send_text(app.clone(), "/api/v2/reports/export?type=alarms", Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("线路ID,线路名称,告警次数"));

    let (status, body, _) =
        send_text(app.clone(), "/api/v2/reports/export?type=devices", Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("装置ID,波形数,最近上送时间"));
    assert!(body.contains("dev-b"));

    let (status, body, _) =
        send_text(app.clone(), "/api/v2/reports/export?type=overview", Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("指标,数值"));
    assert!(body.contains("故障总数"));

    // 未指定 type 时按总览导出。
    let (status, body, _) = send_text(app.clone(), "/api/v2/reports/export", Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("指标,数值"));

    let (status, body) = send(
        app.clone(),
        "GET",
        "/api/v2/reports/export?type=bogus",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["code"], "unsupported_type");

    let (status, body) = send(
        app.clone(),
        "GET",
        "/api/v2/reports/export?type=faults&format=json",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["code"], "unsupported_format");

    let (status, body) = send(
        app.clone(),
        "GET",
        "/api/v2/reports/faults?start_at=not-a-time",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["code"], "invalid_time_format");

    let (status, body) = send(
        app.clone(),
        "GET",
        "/api/v2/reports/alarms?start_at=2026-10-19T00:00:00Z&end_at=2026-10-18T00:00:00Z",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["code"], "invalid_time_range");

    // 未登录一律 401，报表不能匿名读。
    for uri in [
        "/api/v2/reports/overview",
        "/api/v2/reports/faults",
        "/api/v2/reports/alarms",
        "/api/v2/reports/devices",
        "/api/v2/reports/export?type=faults",
    ] {
        let (status, _) = send(app.clone(), "GET", uri, None, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{uri}");
    }
}

/// 采集端 frame_stats 上报（累计值），docx 段 42 的帧级过滤计数来源。
#[allow(clippy::too_many_arguments)]
fn frame_stat_log(
    link_id: &str,
    transport: &str,
    occurred_at: &str,
    frames_ok: u64,
    checksum_failures: u64,
    resyncs: u64,
    desync_bytes: u64,
    overflows: u64,
    bytes_in: u64,
) -> LinkCommLogRecord {
    LinkCommLogRecord {
        link_id: link_id.to_string(),
        device_id: None,
        transport: transport.to_string(),
        event: "frame_stats".to_string(),
        phase: None,
        reason: None,
        detail: Some(
            json!({
                "bytes_in": bytes_in,
                "frames_ok": frames_ok,
                "checksum_failures": checksum_failures,
                "resyncs": resyncs,
                "desync_bytes": desync_bytes,
                "overflows": overflows,
            })
            .to_string(),
        ),
        occurred_at: Some(occurred_at.to_string()),
    }
}

#[tokio::test]
async fn communication_report_aggregates_upload_and_offline() {
    let (app, store, token) = app_with_token().await;
    seed(&store).await;
    // 再补一条完整性为 partial 的波形，制造「报文异常」样本。
    store
        .register_wave(
            &wave_with_integrity("w4", "dev-c", "2026-10-19T04:00:00+00:00", "partial"),
            &[1, 2, 3, 4],
            "idem-w4",
        )
        .await
        .unwrap();
    for body in [
        alarm_body("warning", "装置通信中断", "装置通信中断超过 5 分钟", "line-a", "2026-10-19T05:00:00.000+00:00"),
        alarm_body("info", "定值变更", "线路参数已更新", "line-a", "2026-10-19T06:00:00.000+00:00"),
    ] {
        let (status, body) = send(app.clone(), "POST", "/api/v2/alarms", Some(&token), Some(body)).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
    }

    // docx 段 42：帧级计数按链路取窗口内最新一条累计值再加总，不能把历史快照累加。
    store
        .append_link_comm_logs(&[
            frame_stat_log(
                "link-a",
                "serial",
                "2026-10-19T06:00:00.000+00:00",
                120,
                3,
                7,
                41,
                1,
                81920,
            ),
            frame_stat_log(
                "link-a",
                "serial",
                "2026-10-19T06:01:00.000+00:00",
                200,
                5,
                9,
                55,
                1,
                102400,
            ),
            frame_stat_log(
                "link-b",
                "tcp",
                "2026-10-19T06:01:00.000+00:00",
                80,
                0,
                0,
                0,
                0,
                40960,
            ),
        ])
        .await
        .unwrap();

    let (status, body) = send(
        app.clone(),
        "GET",
        "/api/v2/reports/communication",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total_waves"], 4);
    assert_eq!(body["complete_waves"], 3);
    assert_eq!(body["incomplete_waves"], 1);
    assert_eq!(body["integrity_rate"], 0.75);
    assert_eq!(body["error_rate"], 0.25);
    // 3 条完整波形落在同一天，日均上送量等于当天条数。
    assert_eq!(body["avg_uploads_per_day"], 4.0);
    let daily = body["daily"].as_array().unwrap();
    assert_eq!(daily.len(), 1);
    assert_eq!(daily[0]["day"], "2026-10-19");
    assert_eq!(daily[0]["count"], 4);

    let devices = body["devices"].as_array().unwrap();
    let dev_b = devices
        .iter()
        .find(|row| row["device_id"] == "dev-b")
        .expect("缺少 dev-b 上送明细");
    assert_eq!(dev_b["waves"], 2);
    // 两条上送间隔 1 小时。
    let interval = dev_b["avg_interval_seconds"].as_f64().unwrap();
    assert!((interval - 3600.0).abs() < 1.0, "上送间隔应为 3600 秒，实际 {interval}");

    // 终端离线次数按通信类告警统计，定值变更不计入。
    assert_eq!(body["offline"]["total"], 1);
    assert_eq!(body["offline"]["devices"], 1);
    assert!(body["offline"]["last_at"].is_string());

    // 帧级校验：link-a 取更新的 200/5，link-b 取 80/0，合计 280/5。
    assert_eq!(body["frame"]["frames_ok"], 280);
    assert_eq!(body["frame"]["checksum_failures"], 5);
    assert_eq!(body["frame"]["resyncs"], 9);
    assert_eq!(body["frame"]["overflows"], 1);
    assert_eq!(body["frame"]["bytes_in"], 143_360);
    let frame_rate = body["frame"]["error_rate"].as_f64().expect("有帧样本必须给错误率");
    assert!((frame_rate - 5.0 / 285.0).abs() < 1e-9, "帧级错误率应为 5/285，实际 {frame_rate}");
    assert!(body["frame"]["caliber"].as_str().unwrap().contains("分帧器"));
    let frame_links = body["frame"]["links"].as_array().unwrap();
    assert_eq!(frame_links.len(), 2, "每条链路只留最新一条累计值");
    let link_a = frame_links
        .iter()
        .find(|row| row["link_id"] == "link-a")
        .expect("缺少 link-a 帧级计数");
    assert_eq!(link_a["frames_ok"], 200);
    assert_eq!(link_a["transport"], "serial");
    assert_eq!(link_a["reported_at"], "2026-10-19T06:01:00.000+00:00");

    // 空时间窗没有波形时不返回 0 比例，避免误导为「全部异常」。
    let (status, body) = send(
        app.clone(),
        "GET",
        "/api/v2/reports/communication?start_at=2026-10-20T00:00:00Z",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total_waves"], 0);
    assert!(body["integrity_rate"].is_null());
    assert!(body["error_rate"].is_null());
    assert_eq!(body["offline"]["total"], 0);
    assert!(body["frame"]["error_rate"].is_null(), "无帧级上报时错误率必须为 null");
    assert!(body["frame"]["links"].as_array().unwrap().is_empty());

    // CSV 导出含通讯明细表头与装置行。
    let (status, body, content_type) =
        send_text(app.clone(), "/api/v2/reports/export?type=communication", Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(content_type.as_deref(), Some("text/csv; charset=utf-8"));
    assert!(body.starts_with('\u{feff}'), "CSV 必须带 UTF-8 BOM");
    assert!(body.contains("装置ID,波形数,首次上送时间,最近上送时间,平均上送间隔秒"));
    assert!(body.contains("dev-b"));

    // 未登录同样 401。
    let (status, _) = send(
        app.clone(),
        "GET",
        "/api/v2/reports/communication",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}
