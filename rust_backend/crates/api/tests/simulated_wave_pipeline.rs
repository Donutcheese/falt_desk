//! 模拟录波全链路自动化验证：
//! 1. 未上报设备预登记（允许写入、台账推导端点/站号、乐观锁版本保护、权限 401/403 与地区隔离）；
//! 2. 协议分包自动重组（`protocol_core::assembly::WaveformAssembler`，含重复包幂等）；
//! 3. 模拟行波上报入库、异相不误配、同相双端自动配对测距与故障入库（`field_pipeline::follow_on_store`）；
//! 4. 已有自动组包（`POST /api/v2/packets`）、波形真实波头回读与总览地图故障事件载荷验证。

use api::{field_pipeline::follow_on_store, platform_log::PlatformLogWriter, router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use persistence::Store;
use protocol_core::{AssemblyStatus, MonitorEvent, WaveEncoding, WaveformAssembler};
use serde_json::{json, Value};
use tower::ServiceExt;

const SAMPLE_RATE_HZ: f64 = 1_000_000.0;
const SAMPLE_COUNT: usize = 1000;
const LINE_ID: &str = "line_032";
const LINE_NAME: &str = "宁明I线";
const LINE_LENGTH_KM: f64 = 100.728;
const WAVE_SPEED_KM_PER_MS: f64 = 295.0;

struct TestHarness {
    app: axum::Router,
    store: Store,
    admin_token: String,
    viewer_token: String,
    gateway_token: String,
}

async fn setup_harness() -> TestHarness {
    let dir = tempfile::tempdir().unwrap();
    let path = {
        let keep = dir.into_path();
        keep.join("simulated_pipeline.sqlite")
    };
    let store = Store::connect(&path).await.unwrap();
    let password = uuid::Uuid::new_v4().to_string();
    store.bootstrap_admin("admin", &password).await.unwrap();

    let gateway_token = "sim-gateway-token".to_string();
    let token_file = api::gateway_token_path(&path);
    std::fs::write(&token_file, &gateway_token).unwrap();

    let state = AppState::from_env(store.clone(), &path, PlatformLogWriter::open(&path).unwrap());
    let app = router(state);

    // 验证单账密真实登录入口 `/api/v2/auth/login`（管理员）
    let (status, login_body) = send(
        app.clone(),
        "POST",
        "/api/v2/auth/login",
        None,
        None,
        Some(json!({ "username": "admin", "password": password })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "单账密登录应成功：{login_body}");
    let admin_token = login_body["token"]
        .as_str()
        .unwrap_or_else(|| panic!("应签发 token，实际返回：{login_body}"))
        .to_string();

    // 创建真实只读角色账号并走单账密登录拿只读会话令牌
    let viewer_password = format!("Viewer#{}", uuid::Uuid::new_v4());
    let (status, created_viewer) = send(
        app.clone(),
        "POST",
        "/api/v2/users",
        Some(&admin_token),
        None,
        Some(json!({
            "username": "sim_viewer",
            "password": viewer_password,
            "role": "viewer"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "创建只读账号失败：{created_viewer}");
    let (status, viewer_login) = send(
        app.clone(),
        "POST",
        "/api/v2/auth/login",
        None,
        None,
        Some(json!({ "username": "sim_viewer", "password": viewer_password })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "只读账号登录应成功：{viewer_login}");
    let viewer_token = viewer_login["token"]
        .as_str()
        .unwrap_or_else(|| panic!("应签发只读 token，实际返回：{viewer_login}"))
        .to_string();

    TestHarness {
        app,
        store,
        admin_token,
        viewer_token,
        gateway_token,
    }
}

async fn send(
    app: axum::Router,
    method: &str,
    uri: &str,
    bearer: Option<&str>,
    database_header: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(token) = bearer {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    if let Some(db_id) = database_header {
        builder = builder.header("x-database-id", db_id);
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

async fn post_internal_wave(
    app: axum::Router,
    gateway_token: &str,
    payload: Value,
) -> (StatusCode, Value) {
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/internal/waves")
                .header("x-gateway-token", gateway_token)
                .header("content-type", "application/json")
                .body(Body::from(payload.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

/// 生成含真实突变行波波头的模拟样点序列（1 MHz，1000 点，波头位于 `head_index`）。
fn simulated_traveling_wave(head_index: usize) -> Vec<i32> {
    let mut samples = vec![0i32; SAMPLE_COUNT];
    for (idx, slot) in samples.iter_mut().enumerate() {
        // 轻微背景噪声，突变前幅值极小
        if idx < head_index {
            *slot = if idx % 2 == 0 { 4 } else { -4 };
        } else {
            let dt = (idx - head_index) as f64;
            let amp = 14_000.0 * (-dt / 28.0).exp() * (1.0 - 0.35 * (dt * 0.45).sin());
            *slot = amp.round() as i32;
        }
    }
    samples
}

/// 将完整样点拆成多个协议分包并经 `WaveformAssembler` 重组（验证自动分包重组与重复包幂等）。
fn assemble_simulated_packets(
    assembler: &mut WaveformAssembler,
    device_id: &str,
    clock_text: &str,
    full_samples: &[i32],
    segments: u8,
) -> Vec<i32> {
    assert!(segments >= 2);
    let chunk_size = full_samples.len().div_ceil(usize::from(segments));
    let mut completed = None;

    for seg in 1..=segments {
        let start = usize::from(seg - 1) * chunk_size;
        let end = (start + chunk_size).min(full_samples.len());
        let slice = full_samples[start..end].to_vec();
        let waveform_bytes = slice
            .iter()
            .flat_map(|sample| i16::try_from(*sample).unwrap_or(0).to_be_bytes())
            .collect::<Vec<_>>();
        let event = MonitorEvent {
            device_id: device_id.into(),
            packet_type: 0x01,
            segment_byte_len: waveform_bytes.len() as u16,
            samples: slice,
            encoding: WaveEncoding::I16BeSingle,
            total_points: full_samples.len() as u16,
            segment_no: seg,
            total_segments: segments,
            sample_rate: 1,
            sample_rate_unit: "MHz",
            sample_rate_hz: SAMPLE_RATE_HZ,
            ratio: 1000.0,
            ratio_u32: 1000,
            gps_valid: true,
            clock_text: clock_text.into(),
            send_number_text: "SN-20261019-01".into(),
            send_number_raw: [0x26, 0x10, 0x19, 0x00, 0x00, 0x01],
            waveform_bytes,
            channel_count: 1,
        };

        let res = assembler.accept("SIM-PORT-1", &event, 10_000 + i64::from(seg) * 10);
        if seg == 1 {
            assert_eq!(res.status, AssemblyStatus::Accepted);
            // 重放第 1 包，验证分包幂等去重不会损坏会话
            let dup = assembler.accept("SIM-PORT-1", &event, 10_015);
            assert_eq!(dup.status, AssemblyStatus::Duplicate);
        } else if seg < segments {
            assert_eq!(res.status, AssemblyStatus::Accepted);
        } else {
            assert_eq!(res.status, AssemblyStatus::Completed);
            completed = Some(res.samples);
        }
    }

    let assembled = completed.expect("末包到达后应完成重组");
    assert_eq!(assembled, full_samples, "重组样点必须与原始模拟录波完全一致");
    assembled
}

#[tokio::test]
async fn unreported_device_preregistration_respects_permissions_and_region_isolation() {
    let h = setup_harness().await;

    // 1) 未上报设备查询版本返回 0、记录为空
    let (status, query) = send(
        h.app.clone(),
        "GET",
        "/api/v1/parameters/device_communications?record_key=DEV-PRE-M-A",
        Some(&h.admin_token),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{query}");
    assert_eq!(query["version"], json!(0));
    assert_eq!(query["records"], json!([]));

    let payload = json!({
        "expected_version": 0,
        "record": {
            "device_id": "DEV-PRE-M-A",
            "line_id": LINE_ID,
            "line_name": LINE_NAME,
            "endpoint": "A",
            "station_name": "中宁站750kV1号",
            "station_no": 251,
            "phase": "A"
        }
    });

    // 2) 未登录被拒绝（401）
    let (status, _) = send(
        h.app.clone(),
        "PUT",
        "/api/v2/parameters/device_communications/DEV-PRE-M-A",
        None,
        None,
        Some(payload.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // 3) 仅具读权限用户写入被拒绝（403）
    let (status, _) = send(
        h.app.clone(),
        "PUT",
        "/api/v2/parameters/device_communications/DEV-PRE-M-A",
        Some(&h.viewer_token),
        None,
        Some(payload.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // 4) 携带未知地区标识时严格拦截，不落入默认库（地区隔离）
    let (status, _) = send(
        h.app.clone(),
        "PUT",
        "/api/v2/parameters/device_communications/DEV-PRE-M-A",
        Some(&h.admin_token),
        Some("unknown-region-db"),
        Some(payload.clone()),
    )
    .await;
    assert!(
        status.is_client_error(),
        "未知地区 ID 必须被拒绝，实际状态 {status}"
    );

    // 5) 合法写权限预登记未上报设备成功
    let (status, saved) = send(
        h.app.clone(),
        "PUT",
        "/api/v2/parameters/device_communications/DEV-PRE-M-A",
        Some(&h.admin_token),
        None,
        Some(payload.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "预登记未上报设备应成功：{saved}");
    assert_eq!(saved["version"], json!(1));
    assert_eq!(saved["record"]["endpoint"], json!("A"));
    assert_eq!(saved["record"]["station_no"], json!(251));

    // 6) 再次携带过期 expected_version=0 写入应触发 409 版本冲突保护
    let (status, _) = send(
        h.app.clone(),
        "PUT",
        "/api/v2/parameters/device_communications/DEV-PRE-M-A",
        Some(&h.admin_token),
        None,
        Some(payload),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[tokio::test]
async fn simulated_wave_assembly_auto_pack_same_phase_pairing_fault_and_map_update() {
    let h = setup_harness().await;

    // 1) 通过参数 API 预登记三台尚未上报的设备（M 端 A 相、N 端 A 相、N 端 B 相）
    for (dev_id, endpoint, station_name, station_no, phase) in [
        ("DEV-NM-M-A", "A", "中宁站750kV1号", 251, "A"),
        ("DEV-NM-N-A", "B", "明山变750kV1号", 225, "A"),
        ("DEV-NM-N-B", "B", "明山变750kV1号", 225, "B"),
    ] {
        let (status, body) = send(
            h.app.clone(),
            "PUT",
            &format!("/api/v2/parameters/device_communications/{dev_id}"),
            Some(&h.admin_token),
            None,
            Some(json!({
                "expected_version": 0,
                "record": {
                    "device_id": dev_id,
                    "line_id": LINE_ID,
                    "line_name": LINE_NAME,
                    "endpoint": endpoint,
                    "station_name": station_name,
                    "station_no": station_no,
                    "phase": phase,
                }
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "预登记 {dev_id} 失败：{body}");
    }

    // 2) 配置宁明I线自动双端测距参数（长度 100.728 km，波速 295 km/ms，配对窗 5000 ms）
    let (status, policy_resp) = send(
        h.app.clone(),
        "PUT",
        "/api/v2/field/comtrade-policy",
        Some(&h.admin_token),
        None,
        Some(json!({
            "enabled": false,
            "destination": "",
            "kinds": [],
            "line_id": LINE_ID,
            "line_name": LINE_NAME,
            "line_length_km": LINE_LENGTH_KM,
            "wave_speed_km_per_ms": WAVE_SPEED_KM_PER_MS,
            "window_ms": 5000.0
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "配置线路测距参数失败：{policy_resp}");

    // 3) 模拟协议分包 -> WaveformAssembler 自动重组完整波形
    // 按既有双端公式 d_A = (L + v * (t_B - t_A)) / 2：
    // 1 MHz 下 A 波头=200 (0.200 ms)、B 波头=304 (0.304 ms) -> 理论 d_A = 65.704 km，d_B = 35.024 km
    let mut assembler = WaveformAssembler::new();
    let clock_text = "2026-10-19T12:00:00.000Z";
    let raw_m_a = simulated_traveling_wave(200);
    let raw_n_b = simulated_traveling_wave(304);
    let raw_n_a = simulated_traveling_wave(304);

    let assembled_m_a = assemble_simulated_packets(&mut assembler, "DEV-NM-M-A", clock_text, &raw_m_a, 3);
    let assembled_n_b = assemble_simulated_packets(&mut assembler, "DEV-NM-N-B", clock_text, &raw_n_b, 3);
    let assembled_n_a = assemble_simulated_packets(&mut assembler, "DEV-NM-N-A", clock_text, &raw_n_a, 3);

    // 4) 先上报 M 端 A 相 + N 端 B 相（异相），验证不误配故障、总览无故障记录
    let (s_ma, resp_ma) = post_internal_wave(
        h.app.clone(),
        &h.gateway_token,
        json!({
            "device_id": "DEV-NM-M-A",
            "packet_type": 1,
            "encoding": "i16_be_single",
            "samples": assembled_m_a,
            "sample_rate_hz": SAMPLE_RATE_HZ,
            "ratio_u32": 1000,
            "gps_valid": true,
            "clock_text": clock_text,
            "idempotency_key": "sim-wave-m-a"
        }),
    )
    .await;
    assert!(s_ma.is_success(), "M 端 A 相入库失败：{s_ma} {resp_ma}");
    let wave_m_a_id = resp_ma["wave_id"].as_str().expect("返回 wave_id").to_string();

    let (s_nb, resp_nb) = post_internal_wave(
        h.app.clone(),
        &h.gateway_token,
        json!({
            "device_id": "DEV-NM-N-B",
            "packet_type": 1,
            "encoding": "i16_be_single",
            "samples": assembled_n_b,
            "sample_rate_hz": SAMPLE_RATE_HZ,
            "ratio_u32": 1000,
            "gps_valid": true,
            "clock_text": clock_text,
            "idempotency_key": "sim-wave-n-b"
        }),
    )
    .await;
    assert!(s_nb.is_success(), "N 端 B 相入库失败：{s_nb} {resp_nb}");
    let wave_n_b_id = resp_nb["wave_id"].as_str().expect("返回 wave_id").to_string();

    follow_on_store(&h.store, "db-sim", &wave_m_a_id).await.unwrap();
    follow_on_store(&h.store, "db-sim", &wave_n_b_id).await.unwrap();

    let (status, faults_before) = send(
        h.app.clone(),
        "GET",
        "/api/v1/operations/fault-records?offset=0&limit=20",
        Some(&h.admin_token),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(faults_before["total"], json!(0), "异相双端录波不得误配故障");

    // 5) 上报 N 端 A 相（与 M 端 A 相构成同相双端），触发同相双端配对与故障入库
    let (s_na, resp_na) = post_internal_wave(
        h.app.clone(),
        &h.gateway_token,
        json!({
            "device_id": "DEV-NM-N-A",
            "packet_type": 1,
            "encoding": "i16_be_single",
            "samples": assembled_n_a,
            "sample_rate_hz": SAMPLE_RATE_HZ,
            "ratio_u32": 1000,
            "gps_valid": true,
            "clock_text": clock_text,
            "idempotency_key": "sim-wave-n-a"
        }),
    )
    .await;
    assert!(s_na.is_success(), "N 端 A 相入库失败：{s_na} {resp_na}");
    let wave_n_a_id = resp_na["wave_id"].as_str().expect("返回 wave_id").to_string();

    follow_on_store(&h.store, "db-sim", &wave_n_a_id).await.unwrap();

    // 6) 调用已有自动组包接口 `/api/v2/packets`，验证同线路同时间窗自动成包
    let (status, packed) = send(
        h.app.clone(),
        "POST",
        "/api/v2/packets",
        Some(&h.admin_token),
        None,
        Some(json!({ "window_ms": 60_000 })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "自动组包失败：{packed}");
    assert_eq!(packed["packed_waves"], json!(3));
    let packet_list = packed["packets"].as_array().expect("packets 数组");
    let line_packet = packet_list
        .iter()
        .find(|item| item["line_id"] == json!(LINE_ID))
        .expect("应按 line_032 生成自动组包");
    assert_eq!(line_packet["wave_count"], json!(3));
    assert_eq!(line_packet["device_count"], json!(3));

    // 7) 核验故障记录自动入库、双端测距物理一致性与地图更新所需字段
    let (status, faults_after) = send(
        h.app.clone(),
        "GET",
        "/api/v1/operations/fault-records?offset=0&limit=20",
        Some(&h.admin_token),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(faults_after["total"], json!(1), "同相双端应精确产出 1 条故障：{faults_after}");
    let fault = &faults_after["records"][0];
    assert_eq!(fault["line_id"], json!(LINE_ID));
    assert_eq!(fault["status"], json!("pending"));

    let dist_a = fault["distance_a_km"].as_f64().expect("distance_a_km");
    let dist_b = fault["distance_b_km"].as_f64().expect("distance_b_km");
    assert!(dist_a >= 0.0 && dist_a <= LINE_LENGTH_KM, "距 M 端越界：{dist_a}");
    assert!(dist_b >= 0.0 && dist_b <= LINE_LENGTH_KM, "距 N 端越界：{dist_b}");
    assert!(
        ((dist_a + dist_b) - LINE_LENGTH_KM).abs() < 0.05,
        "双端距离之和应等于线路全长：a={dist_a}, b={dist_b}"
    );
    let expected_a = (LINE_LENGTH_KM + WAVE_SPEED_KM_PER_MS * (0.304 - 0.200)) / 2.0;
    assert!(
        (dist_a - expected_a).abs() < 1.0,
        "双端测距应与既有公式 d_A=(L+v*(t_B-t_A))/2 吻合，理论 {expected_a:.3} km，实际 {dist_a:.3} km"
    );

    let wave_ids = fault["wave_file_ids"].as_array().expect("wave_file_ids");
    assert_eq!(wave_ids.len(), 2);
    assert!(wave_ids.contains(&json!(wave_m_a_id)));
    assert!(wave_ids.contains(&json!(wave_n_a_id)));
    assert!(!wave_ids.contains(&json!(wave_n_b_id)), "异相录波不应混入故障关联列表");

    // 8) 核验 `fault.changed` 事件已发布，可实时驱动前端总览与地图红线更新
    let events = h.store.list_events_after(None).await.unwrap();
    let fault_event = events
        .iter()
        .find(|ev| ev["type"] == "fault.changed" && ev["entity_id"] == fault["record_id"])
        .expect("故障入库必须发布 fault.changed 实时事件");
    assert_eq!(fault_event["payload"]["line_id"], json!(LINE_ID));
    assert_eq!(fault_event["payload"]["demonstrated"], json!(false));

    // 9) 核验波形详情接口返回真实台账绑定与真实算法波头索引（供波形页直接展示）
    let (status, wave_detail) = send(
        h.app.clone(),
        "GET",
        &format!("/api/v2/waves/{wave_m_a_id}"),
        Some(&h.admin_token),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "波形详情查询失败：{wave_detail}");
    assert_eq!(wave_detail["line_id"], json!(LINE_ID));
    assert_eq!(wave_detail["parameter_binding"], json!("bound"));
    let detected_head = wave_detail["fault_sample_index"]
        .as_u64()
        .expect("应返回真实算法波头索引");
    assert!(
        (detected_head as i64 - 200).abs() <= 10,
        "算法波头索引应命中模拟脉冲起点 200 附近，实际 {detected_head}"
    );
}

#[tokio::test]
async fn replay_repository_wave_pair_with_registered_ningxia_devices() {
    let h = setup_harness().await;
    let output = tempfile::tempdir().unwrap();
    let (status, policy) = send(h.app.clone(), "PUT", "/api/v2/field/comtrade-policy",
        Some(&h.admin_token), None, Some(json!({
            "enabled": true, "destination": output.path(), "kinds": ["traveling_wave_current"],
            "line_id": "line_007", "line_name": "盘州I线", "line_length_km": 207.946,
            "wave_speed_km_per_ms": 299.7, "window_ms": 2.0
        }))).await;
    assert_eq!(status, StatusCode::OK, "{policy}");
    let data = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../../data/demo数据");
    let mut assembler = WaveformAssembler::new();
    for (end, id, endpoint, station, station_no) in [
        ("M", "WFL25-20260705001", "A", "灵州站750kV3号", 225),
        ("N", "WFL25-20260705002", "B", "六盘山变750kV", 251),
    ] {
        let (status, saved) = send(h.app.clone(), "PUT",
            &format!("/api/v2/parameters/device_communications/{id}"), Some(&h.admin_token), None,
            Some(json!({"expected_version": 0, "record": {
                "device_id": id, "line_id": "line_007", "line_name": "盘州I线", "endpoint": endpoint,
                "station_name": station, "station_no": station_no, "phase": "A"
            }}))).await;
        assert_eq!(status, StatusCode::OK, "{saved}");
        let file = data.join(format!("140423231753杨马线{end}0053.all"));
        let wave = domain::wave_all::decode_all(&std::fs::read(file).unwrap()).unwrap();
        let micros = wave.header.micro_second.parse::<f64>().unwrap();
        let clock = format!("{}.{:09}Z", wave.header.clock_text().replace(' ', "T"), (micros * 1000.0).round() as u32);
        let input = &wave.channels[0][..wave.data_length];
        let assembled = assemble_simulated_packets(&mut assembler, id, &clock, input, 42);
        let (status, uploaded) = post_internal_wave(h.app.clone(), &h.gateway_token, json!({
            "device_id": id, "packet_type": 1, "encoding": "i16_be_single",
            "samples": assembled, "sample_rate_hz": wave.sample_rate_hz().unwrap(),
            "gps_valid": true, "clock_text": clock, "idempotency_key": format!("repo-replay-{end}")
        })).await;
        assert!(status.is_success(), "{uploaded}");
        follow_on_store(&h.store, "db-replay", uploaded["wave_id"].as_str().unwrap()).await.unwrap();
    }
    let (_, faults) = send(h.app.clone(), "GET", "/api/v1/operations/fault-records?limit=20",
        Some(&h.admin_token), None, None).await;
    let record = &faults["records"][0];
    assert_eq!(faults["total"], 1, "{faults}");
    assert_eq!(record["line_id"], "line_007");
    assert_eq!(record["wave_file_ids"].as_array().unwrap().len(), 2);
    let cfg_exports = std::fs::read_dir(output.path().join("db-replay").join("行波电流")).unwrap().count();
    assert_eq!(cfg_exports, 2);
    println!("真实录波回放：M端 {} km，N端 {} km，2 份 COMTRADE",
        record["distance_a_km"], record["distance_b_km"]);
}
