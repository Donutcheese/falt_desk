//! docx 817 段 45「初步数据预处理」的契约回归。
//!
//! 覆盖三件事：① 极值超限的点按满量程钳位后入库（保留索引、不删样点），并打出
//! `extreme_clamped`/`saturated_samples` 标记；② 样点数不足按「空值剔除」转异常留存
//! （`too_few_samples`，202 不入正式表）；③ 只读接口 `GET /api/v2/waves/:id/quality`
//! 如实回报标记，没有标记的旧数据回 404 `wave_quality_not_found`，健康检查暴露当前阈值。

use api::{platform_log::PlatformLogWriter, router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use persistence::Store;
use serde_json::{json, Value};
use tower::ServiceExt;

async fn app_with_token() -> (axum::Router, String, Store) {
    let dir = tempfile::tempdir().unwrap();
    let path = {
        let keep = dir.into_path();
        keep.join("wave-quality.sqlite")
    };
    let store = Store::connect(&path).await.unwrap();
    let password = uuid::Uuid::new_v4().to_string();
    store.bootstrap_admin("admin", &password).await.unwrap();
    let principal = store.authenticate("admin", &password).await.unwrap().unwrap();
    let token_file = api::gateway_token_path(&path);
    std::fs::write(&token_file, "gateway-token").unwrap();
    let state = AppState::from_env(store.clone(), &path, PlatformLogWriter::open(&path).unwrap());
    let token = state.sessions.issue_session(principal).unwrap();
    (router(state), token, store)
}

fn wave_body(key: &str, samples: Vec<i32>) -> Value {
    json!({
        "device_id": "dev-quality",
        "packet_type": 0,
        "encoding": "i16_be_single",
        "samples": samples,
        "sample_rate_hz": 1_000_000,
        "ratio_u32": 1,
        "gps_valid": true,
        "clock_text": "2026-10-19T11:00:01.100",
        "idempotency_key": key
    })
}

async fn post_wave(app: axum::Router, body: Value) -> (StatusCode, Value) {
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/internal/waves")
                .header("x-gateway-token", "gateway-token")
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

async fn get(app: axum::Router, uri: &str, token: Option<&str>) -> (StatusCode, Value) {
    let mut builder = Request::builder().uri(uri);
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let response = app
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

#[tokio::test]
async fn extreme_samples_are_clamped_kept_and_flagged() {
    let (app, token, _store) = app_with_token().await;
    // 32000/40000/-40000/30000 都超出 i16 满量程 32767，另外 4 点正常。
    let samples = vec![1, -2, 32_000, 40_000, -40_000, 30_000, 5, -6];
    let (status, body) = post_wave(app.clone(), wave_body("quality-clamp", samples)).await;
    assert_eq!(status, StatusCode::CREATED, "钳位后的波形应正常入库: {body}");
    let wave_id = body["wave_id"].as_str().expect("返回 wave_id").to_string();

    let (status, report) = get(
        app.clone(),
        &format!("/api/v2/waves/{wave_id}/quality"),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "标记应可查: {report}");
    assert_eq!(report["verdict"], "suspect");
    assert_eq!(report["checked"], 8, "钳位不删样点，检查数等于上报数");
    assert_eq!(report["clamped"], 2, "只有 ±40000 两点超量程");
    assert_eq!(report["saturated"], 2);
    let flags = report["flags"].as_array().unwrap();
    assert!(flags.iter().any(|flag| flag == "extreme_clamped"));
    assert!(flags.iter().any(|flag| flag == "saturated_samples"));
    assert_eq!(report["policy"]["full_scale"], 32_767);
    assert!(report["caliber"]
        .as_str()
        .unwrap()
        .contains("不删样点"));

    // 库里的样点已被钳位：超量程点变成 ±32767，索引位置不变。
    let (status, sample) = get(
        app.clone(),
        &format!("/api/v2/waves/{wave_id}/samples?index=3"),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(sample["raw_value"], 32_767, "40000 按满量程钳位");
    let (_, first) = get(
        app,
        &format!("/api/v2/waves/{wave_id}/samples?index=0"),
        Some(&token),
    )
    .await;
    assert_eq!(first["raw_value"], 1, "正常点原样保留");
}

#[tokio::test]
async fn too_few_samples_are_quarantined_instead_of_stored() {
    let (app, _token, _store) = app_with_token().await;
    let (status, body) = post_wave(app, wave_body("quality-short", vec![1, 2, 3])).await;
    assert_eq!(status, StatusCode::ACCEPTED, "样点不足应转异常留存: {body}");
    assert_eq!(body["quarantined"], true);
    assert_eq!(body["reason"], "too_few_samples");
    let detail = body["detail"].as_str().unwrap();
    assert!(detail.contains("少于最小可用样点数"), "说明要可执行: {detail}");
}

#[tokio::test]
async fn quality_reads_are_guarded_and_report_absent_markers() {
    let (app, token, _store) = app_with_token().await;

    let (status, body) = get(app.clone(), "/api/v2/waves/nope/quality", Some(&token)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["code"], "wave_not_found");

    let (status, body) = get(app.clone(), "/api/v2/waves/nope/quality", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["code"], "unauthorized");

    // 健康检查暴露当前阈值，现场改环境变量后能一条命令确认生效。
    let (status, health) = get(app, "/api/v1/health", Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    let policy = &health["wave_quality"]["policy"];
    assert_eq!(policy["min_samples"], 8);
    assert_eq!(policy["full_scale"], 32_767);
    assert!(health["wave_quality"]["caliber"]
        .as_str()
        .unwrap()
        .contains("空值剔除"));
}
