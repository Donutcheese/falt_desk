//! docx 817 段 48 的契约回归：未完成配对组包的波形超过 24 小时后弹出 FIFO。
//!
//! 覆盖：超时波形被清退并留痕、未超时波形留在等待队列、已组包波形不被动到、
//! 清退后组包不再捡起它、人工重新入队后重新参与组包、审计留痕、TTL 参数校验与未登录 401。

use api::{platform_log::PlatformLogWriter, router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use domain::WaveMetadata;
use http_body_util::BodyExt;
use persistence::Store;
use serde_json::{json, Value};
use tower::ServiceExt;

const RATE_HZ: f64 = 1_000_000.0;
const SAMPLE_COUNT: usize = 64;

struct Harness {
    app: axum::Router,
    store: Store,
    admin: String,
}

async fn harness() -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let path = {
        let keep = dir.into_path();
        keep.join("pairing.sqlite")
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

fn wave_meta(wave_id: &str, device_id: &str, received_at: &str) -> WaveMetadata {
    WaveMetadata {
        wave_id: wave_id.into(),
        device_id: device_id.into(),
        packet_type: 1,
        wave_kind: "traveling_wave_current".into(),
        profile: "cepri".into(),
        encoding: "i16_be_single".into(),
        channel_count: 1,
        sample_count: SAMPLE_COUNT as u64,
        sample_rate_hz: Some(RATE_HZ),
        sample_rate_source: "frame".into(),
        ratio_u32: Some(1000),
        gps_valid: true,
        clock_text: Some("2026-10-19 11:00:01.000".into()),
        integrity: "complete".into(),
        pack_status: None,
        raw_digest: format!("digest-{wave_id}"),
        received_at: received_at.into(),
    }
}

fn samples() -> Vec<i32> {
    let mut samples = vec![0i32; SAMPLE_COUNT];
    samples[10] = 12_000;
    samples
}

async fn put_wave(store: &Store, wave_id: &str, device: &str, received_at: &str) {
    store
        .register_wave(&wave_meta(wave_id, device, received_at), &samples(), &format!("idem-{wave_id}"))
        .await
        .expect("波形入库失败");
}

/// 三台装置：line-a 两台（同线路，可配对）、line-b 一台（永远等不到对端）。
async fn seed(harness: &Harness) {
    for (device, line) in [("dev-a", "line-a"), ("dev-b", "line-a"), ("dev-c", "line-b")] {
        harness
            .store
            .upsert_generic(
                "device_communications",
                device,
                &json!({
                    "device_id": device,
                    "line_id": line,
                    "line_name": format!("{line} 220kV"),
                }),
            )
            .await
            .expect("写装置参数失败");
    }
    // 两条超时（received_at 早于 25 小时前）、一条刚到的。
    let old = (chrono::Utc::now() - chrono::Duration::hours(25)).to_rfc3339();
    let fresh = (chrono::Utc::now() - chrono::Duration::minutes(5)).to_rfc3339();
    put_wave(&harness.store, "wave-old-a", "dev-a", &old).await;
    put_wave(&harness.store, "wave-old-b", "dev-c", &old).await;
    put_wave(&harness.store, "wave-fresh", "dev-b", &fresh).await;
}

#[tokio::test]
async fn pairing_timeout_evicts_stale_waves_and_keeps_fresh_ones() {
    let harness = harness().await;
    seed(&harness).await;

    // 手动清退：默认 TTL 24 小时，只应清退两条超时波形。
    let (status, outcome) = send(
        harness.app.clone(),
        "POST",
        "/api/v2/packets/pairing-evictions",
        Some(&harness.admin),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{outcome}");
    assert_eq!(outcome["ttl_seconds"], 86_400);
    assert_eq!(outcome["evicted"], 2, "{outcome}");
    assert_eq!(outcome["waiting"], 1, "{outcome}");
    let items = outcome["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    for item in items {
        assert!(item["waited_seconds"].as_i64().unwrap() >= 86_400, "{item}");
        assert!(item["reason"].as_str().unwrap().contains("TTL"), "{item}");
    }
    let evicted_ids: Vec<&str> = items.iter().map(|item| item["wave_id"].as_str().unwrap()).collect();
    assert!(evicted_ids.contains(&"wave-old-a"), "{evicted_ids:?}");
    assert!(evicted_ids.contains(&"wave-old-b"), "{evicted_ids:?}");
    // 清退记录带上线路归属，便于按线路核对缺配对情况。
    let old_b = items.iter().find(|item| item["wave_id"] == "wave-old-b").unwrap();
    assert_eq!(old_b["line_id"], "line-b");
    assert_eq!(old_b["device_id"], "dev-c");

    // 留痕可查，且刚到的波形不在其中。
    let (status, list) = send(
        harness.app.clone(),
        "GET",
        "/api/v2/packets/pairing-evictions?limit=10",
        Some(&harness.admin),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(list["total"], 2, "{list}");
    assert_eq!(list["ttl_seconds"], 86_400);
    assert_eq!(list["sweep_interval_seconds"], 600);
    let caliber = list["caliber"].as_str().unwrap();
    assert!(caliber.contains("pack_status"), "{caliber}");
    let records = list["records"].as_array().unwrap();
    assert!(records.iter().all(|row| row["wave_id"] != "wave-fresh"), "{list}");

    // 再扫一次不再重复清退（幂等），刚到的波形仍在等待。
    let (status, again) = send(
        harness.app.clone(),
        "POST",
        "/api/v2/packets/pairing-evictions",
        Some(&harness.admin),
        Some(json!({ "ttl_seconds": 86_400 })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{again}");
    assert_eq!(again["evicted"], 0, "{again}");
    let (_, list) = send(
        harness.app.clone(),
        "GET",
        "/api/v2/packets/pairing-evictions?limit=10",
        Some(&harness.admin),
        None,
    )
    .await;
    assert_eq!(list["total"], 2, "重复清退不应新增记录：{list}");

    // 组包只捡剩下的那条，不会把已清退的波形拉回来。
    let (status, packed) = send(
        harness.app.clone(),
        "POST",
        "/api/v2/packets",
        Some(&harness.admin),
        Some(json!({ "window_ms": 60000 })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{packed}");
    let packed_ids: Vec<String> = packed["packets"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|packet| packet["wave_ids"].as_array().unwrap().clone())
        .map(|value| value.as_str().unwrap().to_string())
        .collect();
    assert!(packed_ids.contains(&"wave-fresh".to_string()), "{packed}");
    assert!(!packed_ids.contains(&"wave-old-a".to_string()), "{packed}");
    assert!(!packed_ids.contains(&"wave-old-b".to_string()), "{packed}");

    // 审计留痕。
    let (status, audit) = send(
        harness.app.clone(),
        "GET",
        "/api/v2/audit-logs?action=packet.pairing.evict&limit=10",
        Some(&harness.admin),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{audit}");
    assert_eq!(audit["total"], 2, "两次清退都应留痕：{audit}");
}

#[tokio::test]
async fn requeue_puts_evicted_wave_back_into_pairing_queue() {
    let harness = harness().await;
    seed(&harness).await;
    let (status, _) = send(
        harness.app.clone(),
        "POST",
        "/api/v2/packets/pairing-evictions",
        Some(&harness.admin),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let (status, requeued) = send(
        harness.app.clone(),
        "POST",
        "/api/v2/packets/pairing-evictions/wave-old-a/requeue",
        Some(&harness.admin),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{requeued}");
    assert_eq!(requeued["wave_id"], "wave-old-a");
    assert!(requeued["requeued_at"].is_string(), "{requeued}");
    assert!(requeued["requeued_by"].is_string(), "{requeued}");

    // 重新入队后，组包能再次捡到它。
    let (status, packed) = send(
        harness.app.clone(),
        "POST",
        "/api/v2/packets",
        Some(&harness.admin),
        Some(json!({ "window_ms": 60000 })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{packed}");
    let packed_ids: Vec<String> = packed["packets"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|packet| packet["wave_ids"].as_array().unwrap().clone())
        .map(|value| value.as_str().unwrap().to_string())
        .collect();
    assert!(packed_ids.contains(&"wave-old-a".to_string()), "{packed}");

    // 不存在的波形重新入队 → 404。
    let (status, body) = send(
        harness.app.clone(),
        "POST",
        "/api/v2/packets/pairing-evictions/wave-ghost/requeue",
        Some(&harness.admin),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["code"], "eviction_not_found");
}

#[tokio::test]
async fn pairing_eviction_validates_ttl_and_requires_login() {
    let harness = harness().await;
    seed(&harness).await;

    // TTL 太小 → 422，且不产生清退记录。
    let (status, body) = send(
        harness.app.clone(),
        "POST",
        "/api/v2/packets/pairing-evictions",
        Some(&harness.admin),
        Some(json!({ "ttl_seconds": 1 })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "invalid_ttl");
    let (_, list) = send(
        harness.app.clone(),
        "GET",
        "/api/v2/packets/pairing-evictions",
        Some(&harness.admin),
        None,
    )
    .await;
    assert_eq!(list["total"], 0, "{list}");

    // 未登录：清退、列表、重新入队都要 401。
    for (method, uri) in [
        ("GET", "/api/v2/packets/pairing-evictions"),
        ("POST", "/api/v2/packets/pairing-evictions"),
        ("POST", "/api/v2/packets/pairing-evictions/wave-old-a/requeue"),
    ] {
        let (status, body) = send(harness.app.clone(), method, uri, None, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {uri}: {body}");
    }
}
