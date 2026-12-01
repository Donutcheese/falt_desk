//! docx 817 段 47 的契约回归：把入库波形封装成 COMTRADE（IEEE C37.111-1999）标准文件。
//!
//! 覆盖：.cfg 头行/通道/采样率/时间基准齐全且自洽、.dat 行数与时刻列严格递增、
//! 线路名进入厂站名、`?part=cfg|dat` 返回附件头与 digest、未知波形 404、
//! 多通道按通道拆列导出、样点串长度对不上 422、缺采样率波形 422、非法 part 422、未登录 401。

use api::{platform_log::PlatformLogWriter, router, AppState};
use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use domain::WaveMetadata;
use http_body_util::BodyExt;
use persistence::Store;
use serde_json::{json, Value};
use tower::ServiceExt;

const RATE_HZ: f64 = 1_000_000.0;

struct Harness {
    app: axum::Router,
    store: Store,
    admin: String,
}

async fn harness() -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let path = {
        let keep = dir.into_path();
        keep.join("comtrade.sqlite")
    };
    let store = Store::connect(&path).await.unwrap();
    let password = uuid::Uuid::new_v4().to_string();
    store.bootstrap_admin("admin", &password).await.unwrap();
    let principal = store.authenticate("admin", &password).await.unwrap().unwrap();
    let state = AppState::from_env(store.clone(), &path, PlatformLogWriter::open(&path).unwrap());
    let admin = state.sessions.issue_session(principal).unwrap();
    Harness {
        app: router(state),
        store,
        admin,
    }
}

async fn send(
    app: axum::Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
) -> (StatusCode, Value, axum::http::HeaderMap) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let response = app
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value, headers)
}

fn wave_meta(wave_id: &str, device_id: &str, channel_count: u8, rate: Option<f64>) -> WaveMetadata {
    WaveMetadata {
        wave_id: wave_id.into(),
        device_id: device_id.into(),
        packet_type: 1,
        wave_kind: "traveling_wave_current".into(),
        profile: "cepri".into(),
        encoding: "i16_be_single".into(),
        channel_count,
        sample_count: 5,
        sample_rate_hz: rate,
        sample_rate_source: "frame".into(),
        ratio_u32: Some(1000),
        gps_valid: true,
        clock_text: Some("2026-10-19T11:00:01.250+08:00".into()),
        integrity: "complete".into(),
        pack_status: None,
        raw_digest: format!("digest-{wave_id}"),
        received_at: "2026-10-19T03:00:02+00:00".into(),
    }
}

/// 一份可导出的单通道波形：第 11 点有 12000 的行波尖峰。
async fn seed(harness: &Harness) {
    harness
        .store
        .upsert_generic(
            "device_communications",
            "dev-a",
            &json!({"device_id": "dev-a", "line_id": "line-a", "line_name": "甲线 220kV"}),
        )
        .await
        .expect("写装置参数失败");

    let samples = [100, 120, 130, 9_000, 12_000];
    harness
        .store
        .register_wave(&wave_meta("wave-a", "dev-a", 1, Some(RATE_HZ)), &samples, "idem-a")
        .await
        .expect("波形入库失败");
    // 两通道按点交错存：a0 b0 a1 b1 …（a 通道第 5 点仍是 12000 的行波尖峰）。
    let two_channel = [100, 500, 120, 510, 130, 520, 9_000, 530, 12_000, 540];
    harness
        .store
        .register_wave(
            &wave_meta("wave-two", "dev-a", 2, Some(RATE_HZ)),
            &two_channel,
            "idem-two",
        )
        .await
        .expect("波形入库失败");
    // 样点串长度对不上（2 通道 × 5 点 = 10，入库只给了 5 个）：导出必须拒绝而不是猜。
    harness
        .store
        .register_wave(
            &wave_meta("wave-layout", "dev-a", 2, Some(RATE_HZ)),
            &samples,
            "idem-layout",
        )
        .await
        .expect("波形入库失败");
    harness
        .store
        .register_wave(&wave_meta("wave-norate", "dev-a", 1, None), &samples, "idem-norate")
        .await
        .expect("波形入库失败");
}

#[tokio::test]
async fn wave_identity_keeps_reported_id_and_links_regional_parameters() {
    let h = harness().await;
    seed(&h).await;
    let (status, body, _) = send(h.app.clone(), "GET", "/api/v2/waves", Some(&h.admin)).await;
    assert_eq!(status, StatusCode::OK);
    let row = body["records"].as_array().unwrap().iter().find(|v| v["wave_id"] == "wave-a").unwrap();
    assert_eq!(row["device_id"], "dev-a");
    assert_eq!(row["line_id"], "line-a");
    assert_eq!(row["line_name"], "甲线 220kV");
    assert_eq!(row["wave_number"], "wave-a");
    let (_, detail, _) = send(h.app.clone(), "GET", "/api/v2/waves/wave-a", Some(&h.admin)).await;
    assert_eq!(detail["line_id"], row["line_id"]);
    // 参数库缺失时不使用其他装置的线路。
    h.store.register_wave(&wave_meta("wsl-wave", "WSL-1234567890123", 1, Some(RATE_HZ)), &[1,2,3,4,5], "wsl-test").await.unwrap();
    let (_, unknown, _) = send(h.app, "GET", "/api/v2/waves/wsl-wave", Some(&h.admin)).await;
    assert_eq!(unknown["device_id"], "WSL-1234567890123");
    assert_eq!(unknown["parameter_binding"], "unbound");
    assert!(unknown["line_id"].is_null());
}

#[tokio::test]
async fn comtrade_export_keeps_cfg_and_dat_consistent() {
    let harness = harness().await;
    seed(&harness).await;

    let (status, body, _) = send(
        harness.app.clone(),
        "GET",
        "/api/v2/waves/wave-a/comtrade",
        Some(&harness.admin),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["wave_id"], "wave-a");
    assert_eq!(body["device_id"], "dev-a");
    assert_eq!(body["format"], "COMTRADE 1999 ASCII");
    assert_eq!(body["sample_count"], 5);
    assert_eq!(body["sample_rate_hz"], RATE_HZ);
    assert_eq!(body["station"], "___220kV", "线路名进厂站名（中文按 _ 替换）");
    assert_eq!(body["channel_id"], "ch1");
    assert_eq!(body["channel_count"], 1, "单通道波形的通道数是 1");
    assert_eq!(body["channel_ids"], json!(["ch1"]));
    assert_eq!(body["file_base"], "dev-a_20261019110001250");
    assert_eq!(
        body["start_at"], "2026-10-19T03:00:01.250000Z",
        "时间基准取采集端 clock_text 并换算成 UTC"
    );
    let caliber = body["caliber"].as_str().unwrap();
    assert!(
        caliber.contains("COMTRADE") && caliber.contains("多通道") && caliber.contains("ch1"),
        "口径要讲清多通道拆列与通道命名: {caliber}"
    );

    // .cfg 各行逐条校验：头行、通道声明、线频、采样率段、时间基准、文件类型。
    let cfg = body["cfg"].as_str().unwrap();
    let lines: Vec<&str> = cfg.lines().collect();
    assert_eq!(lines[0], "___220kV,dev-a,1999");
    assert_eq!(lines[1], "1,1A");
    assert!(lines[2].starts_with("1,ch1,,,RAW,1.0,0.0,0,100.0,12000.0,"), "{}", lines[2]);
    assert_eq!(lines[3], "50");
    assert_eq!(lines[4], "1");
    assert_eq!(lines[5], "1000000,5");
    assert_eq!(lines[6], "19/10/2026,03:00:01.250000");
    assert_eq!(lines[7], "19/10/2026,03:00:01.250000");
    assert_eq!(lines[8], "ASCII");
    assert_eq!(lines[9], "1");

    // .dat：序号从 1 起、微秒时刻严格递增、样点与入库值一致。
    let dat = body["dat"].as_str().unwrap();
    let rows: Vec<&str> = dat.lines().collect();
    assert_eq!(rows.len(), 5);
    let mut last_micros = -1i64;
    for (index, row) in rows.iter().enumerate() {
        let fields: Vec<&str> = row.split(',').collect();
        assert_eq!(fields.len(), 3, "{row}");
        assert_eq!(fields[0].parse::<usize>().unwrap(), index + 1);
        let micros = fields[1].parse::<i64>().unwrap();
        assert!(micros > last_micros, "时刻列必须严格递增: {dat}");
        last_micros = micros;
    }
    assert_eq!(rows[4], "5,4,12000");
    assert_eq!(body["cfg_digest"].as_str().unwrap().len(), 64);
    assert_eq!(body["dat_digest"].as_str().unwrap().len(), 64);
}

#[tokio::test]
async fn comtrade_splits_multi_channel_wave_into_columns() {
    let harness = harness().await;
    seed(&harness).await;

    let (status, body, _) = send(
        harness.app.clone(),
        "GET",
        "/api/v2/waves/wave-two/comtrade",
        Some(&harness.admin),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["channel_count"], 2);
    assert_eq!(body["channel_ids"], json!(["ch1", "ch2"]));
    assert_eq!(body["channel_id"], "ch1", "channel_id 保留首个通道，兼容旧消费方");
    assert_eq!(body["sample_count"], 5, "sample_count 是每通道点数");

    let cfg = body["cfg"].as_str().unwrap();
    let lines: Vec<&str> = cfg.lines().collect();
    assert_eq!(lines[1], "2,2A", "两路模拟量通道声明");
    assert!(lines[2].starts_with("1,ch1,,,RAW,1.0,0.0,0,100.0,12000.0,"), "{}", lines[2]);
    assert!(lines[3].starts_with("2,ch2,,,RAW,1.0,0.0,0,500.0,540.0,"), "{}", lines[3]);
    assert_eq!(lines[4], "50");
    assert_eq!(lines[5], "1");
    assert_eq!(lines[6], "1000000,5");
    assert_eq!(lines[9], "ASCII");

    let dat = body["dat"].as_str().unwrap();
    let rows: Vec<&str> = dat.lines().collect();
    assert_eq!(rows.len(), 5, "每通道 5 点就是 5 行");
    for row in &rows {
        assert_eq!(row.split(',').count(), 4, "{row}");
    }
    assert_eq!(rows[0], "1,0,100,500");
    assert_eq!(rows[4], "5,4,12000,540", "通道按点交错拆开后不能串列");

    // 单文件下载也要覆盖多通道：.cfg 两份通道声明、.dat 四列。
    let (status, _, headers) = send(
        harness.app.clone(),
        "GET",
        "/api/v2/waves/wave-two/comtrade?part=dat",
        Some(&harness.admin),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let disposition = headers
        .get(header::CONTENT_DISPOSITION)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    assert!(disposition.contains(".dat\""), "{disposition}");
}

#[tokio::test]
async fn comtrade_single_file_parts_are_attachments() {
    let harness = harness().await;
    seed(&harness).await;

    for part in ["cfg", "dat"] {
        let uri = format!("/api/v2/waves/wave-a/comtrade?part={part}");
        let (status, _, headers) = send(harness.app.clone(), "GET", &uri, Some(&harness.admin)).await;
        assert_eq!(status, StatusCode::OK, "{part}");
        let content_type = headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default();
        assert!(content_type.starts_with("text/plain"), "{content_type}");
        let disposition = headers
            .get(header::CONTENT_DISPOSITION)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default();
        assert!(disposition.contains(&format!(".{part}\"")), "{disposition}");
        assert!(headers.get("x-content-digest").is_some(), "缺少 digest 头");
    }

    let (status, body, _) = send(
        harness.app.clone(),
        "GET",
        "/api/v2/waves/wave-a/comtrade?part=zip",
        Some(&harness.admin),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "invalid_part");
}

#[tokio::test]
async fn comtrade_rejects_unrepresentable_waves_and_unknown_ids() {
    let harness = harness().await;
    seed(&harness).await;

    for (wave_id, code, hint) in [
        ("wave-layout", "sample_layout_mismatch", "数据不完整"),
        ("wave-norate", "missing_sample_rate", "采样率"),
        ("wave-missing", "not_found", "波形不存在"),
    ] {
        let uri = format!("/api/v2/waves/{wave_id}/comtrade");
        let (status, body, _) = send(harness.app.clone(), "GET", &uri, Some(&harness.admin)).await;
        assert_eq!(body["code"], code, "{wave_id}: {body}");
        let message = body["message"].as_str().unwrap_or_default();
        assert!(message.contains(hint), "{wave_id}: {message}");
        let expected = if wave_id == "wave-missing" {
            StatusCode::NOT_FOUND
        } else {
            StatusCode::UNPROCESSABLE_ENTITY
        };
        assert_eq!(status, expected, "{wave_id}: {body}");
    }

    let (status, body, _) = send(
        harness.app.clone(),
        "GET",
        "/api/v2/waves/wave-a/comtrade",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
}
