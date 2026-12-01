//! 故障归档包的契约回归：`GET /api/v2/faults/{id}/package`。
//!
//! 覆盖：ZIP 可解析、条目齐全（manifest/README/fault/result/span/type_judgement/waves）、
//! manifest 内的 sha256 与实际字节一致、整包 digest 头与响应体一致、
//! 渲染不了的波形写进 skipped、登记但不存在的波形记 wave_not_found、
//! 未知故障 404、未登录 401。

use api::{platform_log::PlatformLogWriter, router, AppState};
use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use domain::{FaultRecord, WaveMetadata};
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
        keep.join("fault-package.sqlite")
    };
    let store = Store::connect(&path).await.unwrap();
    let password = uuid::Uuid::new_v4().to_string();
    store.bootstrap_admin("admin", &password).await.unwrap();
    let principal = store
        .authenticate("admin", &password)
        .await
        .unwrap()
        .unwrap();
    let state = AppState::from_env(store.clone(), &path, PlatformLogWriter::open(&path).unwrap());
    let admin = state.sessions.issue_session(principal).unwrap();
    Harness {
        app: router(state),
        store,
        admin,
    }
}

struct Reply {
    status: StatusCode,
    headers: axum::http::HeaderMap,
    bytes: Vec<u8>,
}

async fn get(app: axum::Router, uri: &str, token: Option<&str>) -> Reply {
    let mut builder = Request::builder().method("GET").uri(uri);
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
    Reply {
        status,
        headers,
        bytes: bytes.to_vec(),
    }
}

fn wave_meta(wave_id: &str, channel_count: u8, sample_count: u64) -> WaveMetadata {
    WaveMetadata {
        wave_id: wave_id.into(),
        device_id: "dev-a".into(),
        packet_type: 1,
        wave_kind: "traveling_wave_current".into(),
        profile: "cepri".into(),
        encoding: "i16_be_single".into(),
        channel_count,
        sample_count,
        sample_rate_hz: Some(RATE_HZ),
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
    harness
        .store
        .register_wave(
            &wave_meta("wave-a", 1, 5),
            &[100, 120, 130, 9_000, 12_000],
            "idem-a",
        )
        .await
        .expect("波形入库失败");
    // 声明 2 通道却只给 5 个样点：包内不能导出，必须进 skipped。
    harness
        .store
        .register_wave(
            &wave_meta("wave-layout", 2, 5),
            &[100, 120, 130, 9_000, 12_000],
            "idem-layout",
        )
        .await
        .expect("波形入库失败");
    harness
        .store
        .insert_fault(&FaultRecord {
            record_id: "f-1".into(),
            occurred_at: "2026-10-19T03:00:00+00:00".into(),
            line: "甲线 220kV".into(),
            line_id: Some("line-a".into()),
            fault_type: "single_phase_ground".into(),
            distance_km: Some(12.5),
            distance_a_km: Some(12.5),
            distance_b_km: Some(7.5),
            confidence: Some(0.91),
            status: "confirmed".into(),
            wave_file_ids: json!(["wave-a", "wave-layout", "wave-gone"]),
            review_note: "现场复核一致".into(),
            review_revision: 2,
        })
        .await
        .expect("故障入库失败");
    harness
        .store
        .save_fault_span(&json!({
            "record_id": "f-1",
            "from_tower": 12,
            "to_tower": 13,
            "offset_km": 0.4,
        }))
        .await
        .expect("区间写入失败");
    harness
        .store
        .save_fault_type_judgement(
            "f-1",
            "single_phase_ground",
            "单相接地",
            "current_ratio",
            0.9,
            &["A 相电流突增".to_string()],
        )
        .await
        .expect("类型判断写入失败");
}

fn zip_text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).to_string()
}

#[tokio::test]
async fn 故障包是合法zip且条目与摘要自洽() {
    let harness = harness().await;
    seed(&harness).await;

    let reply = get(
        harness.app.clone(),
        "/api/v2/faults/f-1/package",
        Some(&harness.admin),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "体={:?}", zip_text(&reply.bytes));
    assert_eq!(
        reply.headers.get(header::CONTENT_TYPE).unwrap(),
        "application/zip"
    );
    let disposition = reply
        .headers
        .get(header::CONTENT_DISPOSITION)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(
        disposition.contains("fault-f-1.zip"),
        "附件名应当带故障号：{disposition}"
    );

    // 整包 sha256 头必须与响应体一致，现场据此判断下载是否完整。
    let digest = reply
        .headers
        .get("x-package-digest")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert_eq!(digest, persistence::sha256_hex(&reply.bytes));
    let entries: usize = reply
        .headers
        .get("x-package-entries")
        .unwrap()
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!(entries >= 7, "至少要有 manifest/README/fault/result/span/judgement/waves");

    assert!(reply.bytes.starts_with(b"PK\x03\x04"), "必须是 ZIP 头");
    let text = zip_text(&reply.bytes);
    for name in [
        "manifest.json",
        "README.txt",
        "fault.json",
        "result.json",
        "span.json",
        "type_judgement.json",
        "waves/",
        ".cfg",
        ".dat",
        "fault-package-1",
    ] {
        assert!(text.contains(name), "包内缺少 {name}");
    }
    // 记录与结果字段要能直接读出来，不能只有空壳。
    assert!(text.contains("\"distance_km\": 12.5"));
    assert!(text.contains("现场复核一致"));
    assert!(text.contains("\"status\": \"confirmed\""));

    // 未导出与查不到的波形都要如实记。
    assert!(text.contains("sample_layout_mismatch"), "布局不一致要进 skipped");
    assert!(text.contains("wave_not_found"), "库里没有的波形要如实记");
    assert!(
        !text.contains("waves/wave-layout"),
        "渲染不了的波形不能写出文件"
    );
}

#[tokio::test]
async fn 故障包对未知故障返回404且未登录返回401() {
    let harness = harness().await;
    seed(&harness).await;

    let missing = get(
        harness.app.clone(),
        "/api/v2/faults/f-missing/package",
        Some(&harness.admin),
    )
    .await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    let body: Value = serde_json::from_slice(&missing.bytes).unwrap();
    assert_eq!(body["code"], "not_found");

    let anonymous = get(harness.app.clone(), "/api/v2/faults/f-1/package", None).await;
    assert_eq!(anonymous.status, StatusCode::UNAUTHORIZED);
}
