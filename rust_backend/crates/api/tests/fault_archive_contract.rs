//! 故障自动归档的契约回归：`POST/GET /api/v2/faults/{id}/archive` 与
//! `GET /api/v2/faults/{id}/archive/file`。
//!
//! 覆盖：触发归档返回 202 且任务入队、后台一轮循环后状态变 succeeded、落盘文件的
//! 字节数与摘要和状态接口一致、下载得到的 ZIP 与手动「下载故障归档包」同源、
//! 重复触发复用同一个任务、未归档时下载 404、未知故障 404、未登录 401。

use api::{fault_archive, platform_log::PlatformLogWriter, router, AppState};
use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use domain::{FaultRecord, WaveMetadata};
use http_body_util::BodyExt;
use persistence::Store;
use serde_json::{json, Value};
use tower::ServiceExt;

const RATE_HZ: f64 = 1_000_000.0;

/// 归档目录走进程级环境变量：两个用例并行会互相覆盖，这里统一串行。
/// 用异步互斥，避免 `MutexGuard` 跨 await（clippy::await_holding_lock）。
static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct Harness {
    app: axum::Router,
    state: AppState,
    store: Store,
    admin: String,
    archive_dir: std::path::PathBuf,
}

async fn harness() -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let keep = dir.into_path();
    let path = keep.join("fault-archive.sqlite");
    let archive_dir = keep.join("fault-packages");
    std::env::set_var("FAULT_PLATFORM_FAULT_ARCHIVE_DIR", &archive_dir);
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
        app: router(state.clone()),
        state,
        store,
        admin,
        archive_dir,
    }
}

struct Reply {
    status: StatusCode,
    headers: axum::http::HeaderMap,
    bytes: Vec<u8>,
}

async fn request(
    app: axum::Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
) -> Reply {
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
    Reply {
        status,
        headers,
        bytes: bytes.to_vec(),
    }
}

fn wave_meta(wave_id: &str) -> WaveMetadata {
    WaveMetadata {
        wave_id: wave_id.into(),
        device_id: "dev-a".into(),
        packet_type: 1,
        wave_kind: "traveling_wave_current".into(),
        profile: "cepri".into(),
        encoding: "i16_be_single".into(),
        channel_count: 1,
        sample_count: 5,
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
        .register_wave(&wave_meta("wave-a"), &[100, 120, 130, 9_000, 12_000], "idem-a")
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
            wave_file_ids: json!(["wave-a"]),
            review_note: "现场复核一致".into(),
            review_revision: 2,
        })
        .await
        .expect("故障入库失败");
}

fn body_json(reply: &Reply) -> Value {
    serde_json::from_slice(&reply.bytes).unwrap_or_else(|error| {
        panic!(
            "响应不是 JSON：{error}；体={}",
            String::from_utf8_lossy(&reply.bytes)
        )
    })
}

#[tokio::test]
async fn 触发归档后后台循环落盘且下载与状态一致() {
    let _guard = ENV_LOCK.lock().await;
    let harness = harness().await;
    seed(&harness).await;
    let token = harness.admin.clone();

    // 归档前：状态是 none，下载 404。
    let before = request(
        harness.app.clone(),
        "GET",
        "/api/v2/faults/f-1/archive",
        Some(&token),
    )
    .await;
    assert_eq!(before.status, StatusCode::OK);
    assert_eq!(body_json(&before)["status"], "none");
    let missing = request(
        harness.app.clone(),
        "GET",
        "/api/v2/faults/f-1/archive/file",
        Some(&token),
    )
    .await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    assert_eq!(body_json(&missing)["code"], "archive_missing");

    // 触发：202 + 排队。
    let trigger = request(
        harness.app.clone(),
        "POST",
        "/api/v2/faults/f-1/archive",
        Some(&token),
    )
    .await;
    assert_eq!(trigger.status, StatusCode::ACCEPTED);
    let queued = body_json(&trigger);
    assert_eq!(queued["status"], "queued");
    assert_eq!(queued["existing"], false);
    assert!(!queued["job_id"].as_str().unwrap_or_default().is_empty());

    // 重复触发：复用同一任务，不重复建。
    let again = request(
        harness.app.clone(),
        "POST",
        "/api/v2/faults/f-1/archive",
        Some(&token),
    )
    .await;
    assert_eq!(again.status, StatusCode::ACCEPTED);
    let repeated = body_json(&again);
    assert_eq!(repeated["existing"], true);
    assert_eq!(repeated["job_id"], queued["job_id"]);

    // 后台一轮：扫到故障 → 处理队列 → 落盘。
    let outcome = fault_archive::run_once(&harness.state).await;
    assert_eq!(outcome["succeeded"], 1, "一轮应成功归档 1 条：{outcome}");

    let after = request(
        harness.app.clone(),
        "GET",
        "/api/v2/faults/f-1/archive",
        Some(&token),
    )
    .await;
    assert_eq!(after.status, StatusCode::OK);
    let status = body_json(&after);
    assert_eq!(status["status"], "succeeded");
    assert_eq!(status["bytes"], json!(status["bytes"]));
    let bytes = status["bytes"].as_u64().expect("字节数缺失") as usize;
    let digest = status["digest"].as_str().expect("摘要缺失").to_string();
    assert!(bytes > 0);
    assert_eq!(digest.len(), 64, "摘要是 sha256 十六进制：{digest}");
    assert!(status["file_name"]
        .as_str()
        .unwrap_or_default()
        .ends_with(".zip"));

    // 落盘文件确实存在，大小与状态一致。
    let file = fault_archive::archive_path("management", "f-1");
    assert!(file.starts_with(&harness.archive_dir));
    assert!(file.is_file(), "归档包没有落盘：{file:?}");
    assert_eq!(std::fs::metadata(&file).unwrap().len() as usize, bytes);

    // 下载：与手动下载同源，摘要头一致，ZIP 头正确。
    let download = request(
        harness.app.clone(),
        "GET",
        "/api/v2/faults/f-1/archive/file",
        Some(&token),
    )
    .await;
    assert_eq!(download.status, StatusCode::OK);
    assert_eq!(
        download.headers.get(header::CONTENT_TYPE).unwrap(),
        "application/zip"
    );
    assert_eq!(
        download.headers.get("x-package-digest").unwrap().to_str().unwrap(),
        digest
    );
    assert_eq!(download.bytes.len(), bytes);
    assert_eq!(&download.bytes[..4], b"PK\x03\x04");
    let text = String::from_utf8_lossy(&download.bytes);
    assert!(text.contains("manifest.json"));
    assert!(text.contains("fault-package-1"));
    assert!(text.contains("waves/"));
}

#[tokio::test]
async fn 归档触发要求登录且未知故障返回404() {
    let _guard = ENV_LOCK.lock().await;
    let harness = harness().await;
    seed(&harness).await;

    let anonymous = request(
        harness.app.clone(),
        "POST",
        "/api/v2/faults/f-1/archive",
        None,
    )
    .await;
    assert_eq!(anonymous.status, StatusCode::UNAUTHORIZED);

    let unknown = request(
        harness.app.clone(),
        "POST",
        "/api/v2/faults/no-such-fault/archive",
        Some(&harness.admin),
    )
    .await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND);
    assert_eq!(body_json(&unknown)["code"], "not_found");

    let unknown_status = request(
        harness.app.clone(),
        "GET",
        "/api/v2/faults/no-such-fault/archive",
        Some(&harness.admin),
    )
    .await;
    assert_eq!(unknown_status.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn 相同故障号在两个地区归档后下载仍隔离() {
    let _guard = ENV_LOCK.lock().await;
    let dir = tempfile::tempdir().unwrap().into_path();
    let archive_dir = dir.join("fault-packages");
    std::env::set_var("FAULT_PLATFORM_FAULT_ARCHIVE_DIR", &archive_dir);
    let management_path = dir.join("management.sqlite");
    let store = Store::connect(&management_path).await.unwrap();
    let password = uuid::Uuid::new_v4().to_string();
    store.bootstrap_admin("admin", &password).await.unwrap();
    let principal = store.authenticate("admin", &password).await.unwrap().unwrap();
    let path_a = dir.join("region-a.sqlite");
    let path_b = dir.join("region-b.sqlite");
    let region_a = insert_region(&store, &path_a, "region-a").await;
    let region_b = insert_region(&store, &path_b, "region-b").await;
    seed_fault(&path_a, "甲线 220kV", &[100, 120, 130, 9_000, 12_000]).await;
    seed_fault(&path_b, "乙线 110kV", &[1, 2, 3, 4, 5]).await;
    let state = AppState::from_env(
        store,
        &management_path,
        PlatformLogWriter::open(&management_path).unwrap(),
    );
    let token = state.sessions.issue_session(principal).unwrap();
    let outcome = fault_archive::run_once(&state).await;
    assert_eq!(outcome["succeeded"], 2, "{outcome}");
    let file_a = fault_archive::archive_path(&region_a, "f-1");
    let file_b = fault_archive::archive_path(&region_b, "f-1");
    assert_ne!(file_a, file_b);
    let bytes_a = std::fs::read(&file_a).unwrap();
    let bytes_b = std::fs::read(&file_b).unwrap();
    assert_ne!(bytes_a, bytes_b);
    let app = router(state.clone());
    let download_a = request_region(app.clone(), &token, &region_a).await;
    let download_b = request_region(app, &token, &region_b).await;
    assert_eq!(download_a.status, StatusCode::OK, "{}", String::from_utf8_lossy(&download_a.bytes));
    assert_eq!(download_b.status, StatusCode::OK, "{}", String::from_utf8_lossy(&download_b.bytes));
    assert_eq!(download_a.bytes, bytes_a);
    assert_eq!(download_b.bytes, bytes_b);
    assert_ne!(
        download_a.headers.get("x-package-digest").unwrap(),
        download_b.headers.get("x-package-digest").unwrap()
    );
    let restarted_store = Store::connect(&management_path).await.unwrap();
    let restarted_principal = restarted_store
        .authenticate("admin", &password)
        .await
        .unwrap()
        .unwrap();
    let restarted = AppState::from_env(
        restarted_store,
        &management_path,
        PlatformLogWriter::open(&management_path).unwrap(),
    );
    let restarted_token = restarted.sessions.issue_session(restarted_principal).unwrap();
    let again = request_region(router(restarted), &restarted_token, &region_a).await;
    assert_eq!(again.status, StatusCode::OK, "{}", String::from_utf8_lossy(&again.bytes));
    assert_eq!(again.bytes, bytes_a);
}

async fn insert_region(store: &Store, file: &std::path::Path, name: &str) -> String {
    Store::connect(file).await.unwrap();
    let database_id = uuid::Uuid::new_v4().to_string();
    let now = chrono::Utc::now().to_rfc3339();
    let database_name = file.to_string_lossy().replace('\'', "");
    store
        .execute_raw(&format!(
            "INSERT INTO regional_databases(database_id, code, name, server_profile_id, database_name, state, config_revision, is_default, origin, failure_code, failure_message, schema_revision, request_hash, idempotency_key, active_task_id, created_at, updated_at) VALUES ('{database_id}', '{name}', '{name}', 'configured-server', '{database_name}', 'ready', 1, 0, 'provisioned', NULL, NULL, NULL, NULL, NULL, NULL, '{now}', '{now}')"
        ))
        .await
        .unwrap();
    database_id
}

async fn seed_fault(path: &std::path::Path, line: &str, samples: &[i32]) {
    let store = Store::connect(path).await.unwrap();
    store
        .register_wave(&wave_meta("wave-a"), samples, "idem-a")
        .await
        .unwrap();
    store
        .insert_fault(&FaultRecord {
            record_id: "f-1".into(),
            occurred_at: "2026-10-19T03:00:00+00:00".into(),
            line: line.into(),
            line_id: Some("line-a".into()),
            fault_type: "single_phase_ground".into(),
            distance_km: Some(12.5),
            distance_a_km: Some(12.5),
            distance_b_km: Some(7.5),
            confidence: Some(0.91),
            status: "confirmed".into(),
            wave_file_ids: json!(["wave-a"]),
            review_note: line.into(),
            review_revision: 2,
        })
        .await
        .unwrap();
}

async fn request_region(app: axum::Router, token: &str, database_id: &str) -> Reply {
    let response = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/v2/faults/f-1/archive/file")
                .header("authorization", format!("Bearer {token}"))
                .header("x-database-id", database_id)
                .body(Body::empty())
                .unwrap(),
        )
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
