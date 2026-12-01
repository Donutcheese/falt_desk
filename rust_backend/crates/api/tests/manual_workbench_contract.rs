use api::{router, AppState, platform_log::PlatformLogWriter};
use axum::{body::Body, http::{Request, StatusCode}};
use http_body_util::BodyExt;
use persistence::Store;
use serde_json::{json, Value};
use tower::ServiceExt;

#[tokio::test]
async fn manual_archive_validates_orientation_and_preserves_distances_on_retry() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("archive.sqlite");
    let store = Store::connect(&path).await.unwrap();
    store.bootstrap_admin("admin", "test-password").await.unwrap();
    let principal = store.authenticate("admin", "test-password").await.unwrap().unwrap();
    store.upsert_generic("branches", "line-1", &json!({
        "branch_id":"line-1", "name":"样例线", "m_station":"甲站", "n_station":"乙站", "length_km":1000
    })).await.unwrap();
    let state = AppState::from_env(store.clone(), &path, PlatformLogWriter::open(&path).unwrap());
    let token = state.sessions.issue_session(principal).unwrap();
    let app = router(state);
    let recording = |name: &str| {
        let text = std::fs::read_to_string(format!("{}/../../../../matlab/{name}.dat", env!("CARGO_MANIFEST_DIR"))).unwrap();
        let mut bytes = b"1 1 2026 1 1 0 0 0 0 625 1 0 0 0 0 0 \n".to_vec();
        for line in text.lines() {
            let value: i16 = line.split(',').nth(3).unwrap().parse::<f64>().unwrap() as i16;
            for _ in 0..3 { bytes.extend(value.to_le_bytes()); }
        }
        json!({"name":format!("{name}.all"), "data_hex":bytes.iter().map(|byte|format!("{byte:02x}")).collect::<String>()})
    };
    let id = uuid::Uuid::new_v4();
    let mut body = json!({
        "algorithm":"legacy", "mode":"double", "format":"all", "phase":"A",
        "file_a":recording("M1346"), "file_b":recording("M2346"),
        "line_length_km":1000, "wave_speed_km_per_ms":299.79, "search_window_us":4000,
        "first_wave_sigma":5, "sampling_interval_ms":0.0016,
        "archive":{"branch_id":"line-1","line_name":"样例线","m_station":"乙站","n_station":"甲站","request_id":id}
    });
    let send = |body: &Value| app.clone().oneshot(Request::builder().method("POST")
        .uri("/api/v2/manual-location/archive").header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json").body(Body::from(body.to_string())).unwrap());
    assert_eq!(send(&body).await.unwrap().status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert!(store.get_fault(&format!("manual-{id}")).await.unwrap().is_none());
    body["archive"]["m_station"] = json!("甲站");
    body["archive"]["n_station"] = json!("乙站");
    for _ in 0..2 {
        let response = send(&body).await.unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&bytes));
    }
    let fault = store.get_fault(&format!("manual-{id}")).await.unwrap().unwrap();
    assert_eq!(fault.line_id.as_deref(), Some("line-1"));
    assert_eq!(fault.status, "pending");
    let m = fault.distance_a_km.unwrap();
    let n = fault.distance_b_km.unwrap();
    assert!((0.0..=1000.0).contains(&m) && (0.0..=1000.0).contains(&n));
    assert!((m + n - 1000.0).abs() < 1e-6);
}

#[tokio::test]
async fn policy_patch_changes_only_policy_and_manual_requires_permission() {
    let dir=tempfile::tempdir().unwrap(); let path=dir.path().join("workbench.sqlite");
    let store=Store::connect(&path).await.unwrap();
    store.bootstrap_admin("admin","test-password").await.unwrap();
    let principal=store.authenticate("admin","test-password").await.unwrap().unwrap();
    let state=AppState::from_env(store.clone(),&path,PlatformLogWriter::open(&path).unwrap());
    let token=state.sessions.issue_session(principal).unwrap(); let app=router(state);
    let response=app.clone().oneshot(Request::builder().method("POST").uri("/api/v2/manual-location/analyze").header("content-type","application/json").body(Body::from(json!({"algorithm":"legacy","mode":"single","format":"all","file_a":{"name":"a.all","data_hex":"00"},"line_length_km":100,"wave_speed_km_per_ms":299.79,"search_window_us":4000,"first_wave_sigma":5,"phase":"A"}).to_string())).unwrap()).await.unwrap();
    assert_eq!(response.status(),StatusCode::UNAUTHORIZED);
    store.upsert_generic("field_line_calc","line-1",&json!({"line_length_km":123.45})).await.unwrap();
    let response=app.clone().oneshot(Request::builder().method("PATCH").uri("/api/v2/field/comtrade-policy").header("authorization",format!("Bearer {token}")).header("content-type","application/json").body(Body::from(json!({"enabled":false,"destination":"","kinds":["traveling_wave_current"]}).to_string())).unwrap()).await.unwrap();
    assert_eq!(response.status(),StatusCode::OK);
    let bytes=response.into_body().collect().await.unwrap().to_bytes(); let body:Value=serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["policy"]["enabled"],false);
    assert_eq!(store.get_generic("field_line_calc","line-1").await.unwrap().unwrap().0["line_length_km"],123.45);
    for invalid in [json!({"enabled":true,"destination":"relative","kinds":["traveling_wave_current"]}),json!({"enabled":false,"destination":"","kinds":["unknown"]})] {
        let response=app.clone().oneshot(Request::builder().method("PATCH").uri("/api/v2/field/comtrade-policy").header("authorization",format!("Bearer {token}")).header("content-type","application/json").body(Body::from(invalid.to_string())).unwrap()).await.unwrap();
        assert_eq!(response.status(),StatusCode::UNPROCESSABLE_ENTITY);
    }
}

#[tokio::test]
async fn wave_f32_binary_stream_and_manual_caliper_calibration_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("caliper_roundtrip.sqlite");
    let store = Store::connect(&path).await.unwrap();
    store.bootstrap_admin("admin", "test-password").await.unwrap();
    let principal = store.authenticate("admin", "test-password").await.unwrap().unwrap();
    let gw_token = "caliper-gw-token";
    std::fs::write(api::gateway_token_path(&path), gw_token).unwrap();

    store
        .upsert_generic(
            "branches",
            "line-cal",
            &json!({
                "branch_id": "line-cal",
                "name": "校准测试线",
                "m_station": "灵州站",
                "n_station": "妙岭变",
                "length_km": 100.0,
                "wave_speed_km_per_ms": 296.4
            }),
        )
        .await
        .unwrap();
    store
        .upsert_generic(
            "field_line_calc",
            "line-cal",
            &json!({
                "line_id": "line-cal",
                "line_name": "校准测试线",
                "line_length_km": 100.0,
                "wave_speed_km_per_ms": 296.4,
                "window_ms": 5000.0
            }),
        )
        .await
        .unwrap();
    store
        .upsert_generic(
            "device_communications",
            "DEV-CAL-M",
            &json!({"device_id": "DEV-CAL-M", "line_id": "line-cal", "line_name": "校准测试线", "endpoint": "A", "phase": "A"}),
        )
        .await
        .unwrap();
    store
        .upsert_generic(
            "device_communications",
            "DEV-CAL-N",
            &json!({"device_id": "DEV-CAL-N", "line_id": "line-cal", "line_name": "校准测试线", "endpoint": "B", "phase": "A"}),
        )
        .await
        .unwrap();

    let state = AppState::from_env(store.clone(), &path, PlatformLogWriter::open(&path).unwrap());
    let token = state.sessions.issue_session(principal).unwrap();
    let app = router(state);

    let make_samples = |head: usize| -> Vec<i32> {
        let mut s = vec![0i32; 2000];
        for (idx, slot) in s.iter_mut().enumerate() {
            if idx < head {
                *slot = if idx % 2 == 0 { 3 } else { -3 };
            } else {
                let dt = (idx - head) as f64;
                *slot = (12_000.0 * (-dt / 30.0).exp()).round() as i32;
            }
        }
        s
    };

    let post_wave = |dev: &str, head: usize, key: &str| {
        let payload = json!({
            "device_id": dev,
            "packet_type": 1,
            "encoding": "i16_be_single",
            "samples": make_samples(head),
            "sample_rate_hz": 1_000_000.0,
            "ratio_u32": 1000,
            "gps_valid": true,
            "clock_text": "2026-10-19T12:00:00.000Z",
            "idempotency_key": key
        });
        app.clone().oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/internal/waves")
                .header("x-gateway-token", gw_token)
                .header("content-type", "application/json")
                .body(Body::from(payload.to_string()))
                .unwrap(),
        )
    };

    let r_m = post_wave("DEV-CAL-M", 300, "cal-m-1").await.unwrap();
    assert!(r_m.status().is_success());
    let m_json: Value = serde_json::from_slice(&r_m.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let wave_m_id = m_json["wave_id"].as_str().unwrap().to_string();

    let r_n = post_wave("DEV-CAL-N", 360, "cal-n-1").await.unwrap();
    assert!(r_n.status().is_success());
    let n_json: Value = serde_json::from_slice(&r_n.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let wave_n_id = n_json["wave_id"].as_str().unwrap().to_string();

    api::field_pipeline::follow_on_store(&store, "db-cal", &wave_m_id).await.unwrap();
    api::field_pipeline::follow_on_store(&store, "db-cal", &wave_n_id).await.unwrap();

    let faults_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/v1/operations/fault-records?offset=0&limit=10")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(faults_resp.status(), StatusCode::OK);
    let faults_json: Value =
        serde_json::from_slice(&faults_resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let fault_id = faults_json["records"][0]["record_id"].as_str().unwrap().to_string();
    let fault = store.get_fault(&fault_id).await.unwrap().unwrap();
    assert_eq!(fault.wave_file_ids.as_array().unwrap().len(), 2);

    // 1. 验证 GET /api/v2/waves/:id/f32 小端二进制流零拷贝响应
    let f32_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/api/v2/waves/{wave_m_id}/f32"))
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(f32_resp.status(), StatusCode::OK);
    assert_eq!(
        f32_resp.headers().get("content-type").unwrap(),
        "application/octet-stream"
    );
    let header_count: usize = f32_resp
        .headers()
        .get("x-wave-sample-count")
        .unwrap()
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(header_count, 2000);
    let raw_bytes = f32_resp.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(raw_bytes.len(), header_count * 4);
    for chunk in raw_bytes.chunks_exact(4) {
        let val = f32::from_le_bytes(chunk.try_into().unwrap());
        assert!(val.is_finite() && (-1.0001..=1.0001).contains(&val));
    }

    // 2. 验证独立波头标定 POST /api/v2/waves/:id/calibration 回读生效
    let cal_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v2/waves/{wave_m_id}/calibration"))
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"fault_sample_index": 312, "reflection_sample_index": 588}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cal_resp.status(), StatusCode::OK);

    let wave_meta_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/api/v2/waves/{wave_m_id}"))
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let meta_json: Value =
        serde_json::from_slice(&wave_meta_resp.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    assert_eq!(meta_json["fault_sample_index"], 312);

    // 3. 验证 manual_caliper 越界拒绝（> L 与 < 0 均返回 422 且不覆盖原距离）
    let orig_dist_a = fault.distance_a_km.unwrap();
    for (bad_a, bad_b) in [(10usize, 1800usize), (1800usize, 10usize)] {
        let bad_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/v2/manual-location/recalculate/{fault_id}"))
                    .header("authorization", format!("Bearer {token}"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "algorithm": "manual_caliper",
                            "wave_id": wave_m_id,
                            "expected_revision": fault.review_revision,
                            "save": true,
                            "marker_a_index": bad_a,
                            "marker_b_index": bad_b,
                            "wave_speed_km_per_ms": 296.4
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bad_resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }
    assert_eq!(
        store.get_fault(&fault_id).await.unwrap().unwrap().distance_a_km,
        Some(orig_dist_a)
    );

    // 4. 验证合法 manual_caliper 保存更新故障记录距离与两端波头
    // 采样率 1 MHz (1.0 μs/点)，marker_a = 400, marker_b = 440 => Δt = +40 μs = +0.04 ms
    // d_A = (100 + 296.4 * 0.04) / 2 = 55.928 km
    let ok_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v2/manual-location/recalculate/{fault_id}"))
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "algorithm": "manual_caliper",
                        "wave_id": wave_m_id,
                        "expected_revision": fault.review_revision,
                        "save": true,
                        "marker_a_index": 400,
                        "marker_b_index": 440,
                        "wave_speed_km_per_ms": 296.4
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let ok_status = ok_resp.status();
    let ok_bytes = ok_resp.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(ok_status, StatusCode::OK, "{}", String::from_utf8_lossy(&ok_bytes));
    let ok_json: Value = serde_json::from_slice(&ok_bytes).unwrap();
    assert!((ok_json["distance_a_km"].as_f64().unwrap() - 55.928).abs() < 1e-6);

    let updated_fault = store.get_fault(&fault_id).await.unwrap().unwrap();
    assert!((updated_fault.distance_a_km.unwrap() - 55.928).abs() < 1e-6);
    assert!((updated_fault.distance_b_km.unwrap() - 44.072).abs() < 1e-6);
}
