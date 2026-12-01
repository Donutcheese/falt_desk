//! docx 817 段 228 计算容错的契约回归。
//!
//! 覆盖：按线路判定可计算/暂停、暂停线路隔离、参数补齐后恢复、批次列表/详情、
//! 隔离清单、审计留痕与未登录 401。

use api::{platform_log::PlatformLogWriter, router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use domain::WaveMetadata;
use http_body_util::BodyExt;
use persistence::Store;
use serde_json::{json, Value};
use tower::ServiceExt;

const RATE_HZ: f64 = 1_000_000.0;
const SAMPLE_COUNT: usize = 1000;

async fn app_with_token() -> (axum::Router, Store, String) {
    let dir = tempfile::tempdir().unwrap();
    let path = {
        let keep = dir.into_path();
        keep.join("compute.sqlite")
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

fn wave_meta(wave_id: &str, device_id: &str, clock_text: &str, received_at: &str) -> WaveMetadata {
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
        clock_text: Some(clock_text.into()),
        integrity: "complete".into(),
        pack_status: None,
        raw_digest: format!("digest-{wave_id}"),
        received_at: received_at.into(),
    }
}

fn pulse_samples(index: usize) -> Vec<i32> {
    let mut samples = vec![0i32; SAMPLE_COUNT];
    samples[index] = 12_000;
    samples
}

/// 三台装置、三条波形：line-a 两条同窗、line-b 一条；line-a 配了线路参数，line-b 没有。
async fn seed(store: &Store) {
    for (device, line) in [("dev-a", "line-a"), ("dev-b", "line-a"), ("dev-c", "line-b")] {
        store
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
    store
        .upsert_generic(
            "branches",
            "line-a",
            &json!({ "branch_id": "line-a", "name": "line-a 220kV", "length_km": 100.0, "wave_speed_km_per_ms": 0.298 }),
        )
        .await
        .expect("写支路参数失败");
    for (wave_id, device, clock, received) in [
        ("wave-a1", "dev-a", "2026-10-19 11:00:01.100", "2026-10-19T11:00:01.500+00:00"),
        ("wave-a2", "dev-b", "2026-10-19 11:00:01.000", "2026-10-19T11:00:02.500+00:00"),
        ("wave-b1", "dev-c", "2026-10-19 11:00:07.000", "2026-10-19T11:00:07.500+00:00"),
    ] {
        store
            .register_wave(&wave_meta(wave_id, device, clock, received), &pulse_samples(10), &format!("idem-{wave_id}"))
            .await
            .expect("波形入库失败");
    }
}

async fn build_packets(app: &axum::Router, token: &str) {
    let (status, built) = send(
        app.clone(),
        "POST",
        "/api/v2/packets",
        Some(token),
        Some(json!({ "window_ms": 60000 })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "build={built}");
}

#[tokio::test]
async fn compute_batch_pauses_incomplete_line_and_keeps_others_running() {
    let (app, store, token) = app_with_token().await;
    seed(&store).await;
    build_packets(&app, &token).await;

    // 1) 执行批次：line-a 参数齐全可计算；line-b 只有 1 条波形被暂停并隔离。
    let (status, batch) = send(
        app.clone(),
        "POST",
        "/api/v2/compute/batches",
        Some(&token),
        Some(json!({ "window_ms": 60000 })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "batch={batch}");
    assert_eq!(batch["status"], "partial", "batch={batch}");
    assert_eq!(batch["total"], 2);
    assert_eq!(batch["ready"], 1);
    assert_eq!(batch["paused"], 1);
    let items = batch["items"].as_array().expect("items");
    let line_a = items
        .iter()
        .find(|item| item["line_id"] == json!("line-a"))
        .expect("line-a 明细");
    assert_eq!(line_a["status"], "ready");
    assert_eq!(line_a["wave_count"], 2);
    let line_b = items
        .iter()
        .find(|item| item["line_id"] == json!("line-b"))
        .expect("line-b 明细");
    assert_eq!(line_b["status"], "paused");
    assert_eq!(line_b["reason"], "insufficient_waves");
    assert_eq!(line_b["reason_label"], "波形不足");
    let isolated = batch["isolated_lines"].as_array().expect("isolated_lines");
    assert_eq!(isolated, &vec![json!("line-b")]);

    // docx 段 234：可计算线路要真正落双端诊断，而不是只统计「可计算」。
    assert_eq!(batch["diagnose"], true, "batch={batch}");
    assert_eq!(batch["diagnosed"], 1, "batch={batch}");
    assert_eq!(batch["diagnosis_failed"], 0, "batch={batch}");
    assert_eq!(batch["diagnosis_skipped"], 0, "batch={batch}");
    let line_a_diagnosis = &line_a["diagnosis"];
    assert_eq!(line_a_diagnosis["attempted"], true, "diagnosis={line_a_diagnosis}");
    assert_eq!(line_a_diagnosis["status"], "succeeded");
    assert!(line_a_diagnosis["job_id"].as_str().is_some());
    assert!(line_a_diagnosis["distance_from_a_km"].as_f64().is_some());
    assert_eq!(line_b["diagnosis"], json!(null));
    // 诊断后组包状态落到 diagnosed，任务 ID 可在组包详情里复核。
    let packet_id = line_a_diagnosis["packet_id"].as_str().unwrap();
    let (status, packet) = send(
        app.clone(),
        "GET",
        &format!("/api/v2/packets/{packet_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "packet={packet}");
    assert_eq!(packet["status"], "diagnosed");

    // 2) 列表与详情、隔离清单。
    let (status, list) = send(app.clone(), "GET", "/api/v2/compute/batches", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list["total"], 1);
    let batch_id = batch["batch_id"].as_str().unwrap();
    let (status, detail) = send(
        app.clone(),
        "GET",
        &format!("/api/v2/compute/batches/{batch_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(detail["batch_id"], json!(batch_id));
    let detail_items = detail["items"].as_array().unwrap();
    assert_eq!(detail_items.len(), 2);
    // 明细里的中文说明要落库，复核时看不到原因就等于没有记录异常。
    let detail_b = detail_items
        .iter()
        .find(|item| item["line_id"] == json!("line-b"))
        .expect("line-b 明细");
    assert!(detail_b["message"]
        .as_str()
        .unwrap()
        .contains("双端计算至少需要 2 条"));
    // docx 段 234：诊断结果要落库，刷新后再查明细仍能看到诊断成功与距离。
    assert_eq!(detail["diagnosed"], json!(1));
    assert_eq!(detail["diagnosis_failed"], json!(0));
    assert_eq!(detail["diagnose"], json!(true));
    let detail_a = detail_items
        .iter()
        .find(|item| item["line_id"] == json!("line-a"))
        .expect("line-a 明细");
    assert_eq!(detail_a["diagnosis"]["status"], "succeeded");
    assert!(detail_a["diagnosis"]["job_id"].as_str().is_some());
    assert!(detail_a["diagnosis"]["distance_from_a_km"].as_f64().is_some());
    let (status, isolated_center) = send(app.clone(), "GET", "/api/v2/compute/isolated", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    let isolated_rows = isolated_center["records"].as_array().unwrap();
    assert_eq!(isolated_rows.len(), 1);
    assert_eq!(isolated_rows[0]["line_id"], "line-b");
    assert_eq!(isolated_rows[0]["reason"], "insufficient_waves");

    // 3) 审计留痕。
    let (status, audits) = send(
        app.clone(),
        "GET",
        "/api/v2/audit-logs?action=compute.batch",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(audits["total"], 1);
    assert!(audits["records"][0]["detail"]
        .as_str()
        .unwrap()
        .contains("可计算 1，暂停 1"));

    // 4) 补齐 line-b 第二条波形后重跑：两条线路都可计算，不再隔离。
    store
        .register_wave(
            &wave_meta("wave-b2", "dev-d", "2026-10-19 11:00:07.000", "2026-10-19T11:00:08.500+00:00"),
            &pulse_samples(10),
            "idem-wave-b2",
        )
        .await
        .unwrap();
    store
        .upsert_generic(
            "device_communications",
            "dev-d",
            &json!({ "device_id": "dev-d", "line_id": "line-b", "line_name": "line-b 220kV" }),
        )
        .await
        .unwrap();
    store
        .upsert_generic(
            "branches",
            "line-b",
            &json!({ "branch_id": "line-b", "name": "line-b 220kV", "length_km": 80.0, "wave_speed_km_per_ms": 0.298 }),
        )
        .await
        .unwrap();
    build_packets(&app, &token).await;
    let (status, recovered) = send(
        app.clone(),
        "POST",
        "/api/v2/compute/batches",
        Some(&token),
        Some(json!({ "window_ms": 60000 })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "recovered={recovered}");
    assert_eq!(recovered["status"], "succeeded", "recovered={recovered}");
    assert_eq!(recovered["ready"], 2);
    assert_eq!(recovered["paused"], 0);
    let (status, isolated_after) = send(app.clone(), "GET", "/api/v2/compute/isolated", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    // 历史批次里 line-b 仍是暂停记录，所以隔离清单按最近一次判定解释（这里保留历史行）。
    assert!(isolated_after["caliber"].as_str().unwrap().contains("最近一次暂停判定"));

    // 5) 未登录 401、未知批次 404。
    let (status, _) = send(app.clone(), "POST", "/api/v2/compute/batches", None, Some(json!({}))).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, missing) = send(
        app.clone(),
        "GET",
        "/api/v2/compute/batches/00000000-0000-0000-0000-000000000000",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(missing["code"], "batch_not_found");
}

/// docx 段 234：调用方可以明确关掉「顺带诊断」，只做线路判定（例如先看参数齐不齐）。
#[tokio::test]
async fn compute_batch_can_skip_diagnosis() {
    let (app, store, token) = app_with_token().await;
    seed(&store).await;
    build_packets(&app, &token).await;

    let (status, batch) = send(
        app.clone(),
        "POST",
        "/api/v2/compute/batches",
        Some(&token),
        Some(json!({ "window_ms": 60000, "diagnose": false })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "batch={batch}");
    assert_eq!(batch["diagnose"], false);
    assert_eq!(batch["ready"], 1);
    assert_eq!(batch["diagnosed"], 0);
    assert_eq!(batch["diagnosis_skipped"], 1);
    let items = batch["items"].as_array().expect("items");
    let line_a = items
        .iter()
        .find(|item| item["line_id"] == json!("line-a"))
        .expect("line-a 明细");
    assert_eq!(line_a["diagnosis"], json!(null));
    // 没有执行诊断时组包状态不应被改写。
    let (status, packets) = send(
        app.clone(),
        "GET",
        "/api/v2/packets?limit=20",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let rows = packets["records"].as_array().unwrap();
    assert!(rows.iter().all(|row| row["status"] != json!("diagnosed")));
    let (status, jobs) = send(
        app.clone(),
        "GET",
        "/api/v2/diagnosis/jobs?limit=5",
        Some(&token),
        None,
    )
    .await;
    if status == StatusCode::OK {
        assert_eq!(jobs["total"], 0, "jobs={jobs}");
    }
}
