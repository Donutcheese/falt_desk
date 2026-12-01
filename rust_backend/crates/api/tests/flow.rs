use std::time::Duration;

use api::{router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use domain::FaultRecord;
use http_body_util::BodyExt;
use persistence::Store;
use serde_json::{json, Value};
use tower::ServiceExt;

async fn app() -> axum::Router {
    let file = tempfile::NamedTempFile::new().unwrap();
    let path = file.path().to_path_buf();
    // NamedTempFile 删除时会删文件；连接前保留路径并泄漏句柄到进程结束。
    std::mem::forget(file);
    let store = Store::connect(&path).await.unwrap();
    store
        .bootstrap_admin("root", "correct-horse")
        .await
        .unwrap();
    store
        .insert_fault(&FaultRecord {
            record_id: "F-1".into(),
            occurred_at: "2026-09-30T00:00:00Z".into(),
            line: "固原-银川".into(),
            line_id: Some("L1".into()),
            fault_type: "单相接地".into(),
            distance_km: None,
            distance_a_km: None,
            distance_b_km: None,
            confidence: None,
            status: "pending".into(),
            wave_file_ids: json!({}),
            review_note: "".into(),
            review_revision: 0,
        })
        .await
        .unwrap();
    router(AppState::with_tokens_for_integration_test(
        store,
        "gateway-token",
        "operator-token",
        "admin-token",
    ))
}

async fn json_body(response: axum::response::Response) -> Value {
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes)
        .unwrap_or(json!({"raw": String::from_utf8_lossy(&bytes).to_string()}))
}

#[tokio::test]
async fn health_fault_review_wave_and_location() {
    let app = app().await;
    let health = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(health.status(), StatusCode::OK);
    let body = json_body(health).await;
    assert_eq!(body["migration_status"], "current");

    let denied = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/operations/fault-records")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);

    let listed = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/operations/fault-records?line_id=L1&limit=1")
                .header("authorization", "Bearer operator-token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(listed.status(), StatusCode::OK);
    let page = json_body(listed).await;
    assert_eq!(page["total"], 1);
    assert_eq!(page["records"][0]["distance_km"], Value::Null);

    let review = app.clone().oneshot(
        Request::builder().method("POST").uri("/api/v2/faults/F-1/reviews")
            .header("authorization", "Bearer operator-token")
            .header("content-type", "application/json")
            .body(Body::from(r#"{"status":"confirmed","note":"现场核对","expected_revision":0,"actor":"伪造身份"}"#))
            .unwrap(),
    ).await.unwrap();
    assert_eq!(review.status(), StatusCode::OK);
    let conflict = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v2/faults/F-1/reviews")
                .header("authorization", "Bearer operator-token")
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"status":"error","note":"迟到","expected_revision":0}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(conflict.status(), StatusCode::CONFLICT);

    let readonly = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/parameters/traveling_wave_files")
                .header("authorization", "Bearer operator-token")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"record":{"id":"x"}}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(readonly.status(), StatusCode::FORBIDDEN);

    let wave = app.clone().oneshot(
        Request::builder().method("POST").uri("/api/v1/internal/waves")
            .header("x-gateway-token", "gateway-token")
            .header("content-type", "application/json")
            .body(Body::from(r#"{"device_id":"WFL25-20260705001","packet_type":1,"encoding":"i16_be_single","samples":[1,-2,32767,-32768],"sample_rate_hz":1000000,"ratio_u32":1,"gps_valid":true,"clock_text":"t","idempotency_key":"same"}"#))
            .unwrap(),
    ).await.unwrap();
    assert_eq!(wave.status(), StatusCode::CREATED);
    let meta = json_body(wave).await;
    let wave_id = meta["wave_id"].as_str().unwrap();
    let again = app.clone().oneshot(
        Request::builder().method("POST").uri("/api/v1/internal/waves")
            .header("x-gateway-token", "gateway-token")
            .header("content-type", "application/json")
            .body(Body::from(r#"{"device_id":"WFL25-20260705001","packet_type":1,"encoding":"i16_be_single","samples":[1,-2,32767,-32768],"sample_rate_hz":1000000,"ratio_u32":1,"gps_valid":true,"clock_text":"t","idempotency_key":"same"}"#))
            .unwrap(),
    ).await.unwrap();
    let again_body = json_body(again).await;
    assert_eq!(again_body["wave_id"], wave_id);

    let sample = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/v2/waves/{wave_id}/samples?index=2"))
                .header("authorization", "Bearer operator-token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let sample_body = json_body(sample).await;
    assert_eq!(sample_body["raw_value"], 32767);
    assert!(sample_body["physical_value"].is_null());

    let login = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v2/auth/login")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"username":"root","password":"wrong"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(login.status(), StatusCode::UNAUTHORIZED);

    let login = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v2/auth/login")
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"username":"root","password":"correct-horse"}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(login.status(), StatusCode::OK);
    let token = json_body(login).await["token"]
        .as_str()
        .unwrap()
        .to_string();

    let topo = app.clone().oneshot(
        Request::builder().method("PUT").uri("/api/v2/topology")
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(Body::from(r#"{"expected_version":0,"body":{"nodes":[{"id":"A"},{"id":"B"}],"edges":[{"from":"A","to":"B","length_km":12.5}]}}"#))
            .unwrap(),
    ).await.unwrap();
    assert_eq!(topo.status(), StatusCode::OK, "{:?}", json_body(topo).await);

    let bad = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/v2/topology")
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"expected_version":1,"body":{"edges":[{"length_km":-1}]}}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad.status(), StatusCode::UNPROCESSABLE_ENTITY);

    let job = app.clone().oneshot(
        Request::builder().method("POST").uri("/api/v2/location/jobs")
            .header("authorization", "Bearer operator-token")
            .header("content-type", "application/json")
            .body(Body::from(r#"{"mode":"double","line_length_km":100,"wave_speed_km_per_ms":0.3,"t_a_ms":1,"t_b_ms":1,"endpoint_a":"A","endpoint_b":"B"}"#))
            .unwrap(),
    ).await.unwrap();
    assert_eq!(job.status(), StatusCode::ACCEPTED);
    let job_body = json_body(job).await;
    assert!((job_body["result"]["distance_from_a_km"].as_f64().unwrap() - 50.0).abs() < 1e-9);

    let outside = app.clone().oneshot(
        Request::builder().method("POST").uri("/api/v2/location/jobs")
            .header("authorization", "Bearer operator-token")
            .header("content-type", "application/json")
            .body(Body::from(r#"{"mode":"double","line_length_km":10,"wave_speed_km_per_ms":0.3,"t_a_ms":0,"t_b_ms":1000}"#))
            .unwrap(),
    ).await.unwrap();
    let outside_body = json_body(outside).await;
    assert_eq!(outside_body["status"], "failed");
    assert!(outside_body["result"]["distance_km"].is_null());

    for body in [
        r#"{"mode":"double","line_length_km":100,"wave_speed_km_per_ms":299.79}"#,
        r#"{"mode":"double","line_length_km":100,"wave_speed_km_per_ms":299.79,"t_a_ms":0}"#,
        r#"{"mode":"single","line_length_km":80,"wave_speed_km_per_ms":299.79}"#,
        r#"{"mode":"double_end","line_length_km":100,"wave_speed_km_per_ms":299.79,"t_a_ms":0,"t_b_ms":0.3336}"#,
    ] {
        let rejected = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v2/location/jobs")
                    .header("authorization", "Bearer operator-token")
                    .header("content-type", "application/json")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        let rejected_body = json_body(rejected).await;
        assert_eq!(rejected_body["status"], "failed", "{body}");
        assert!(
            rejected_body["result"]["distance_from_a_km"].is_null(),
            "{body}"
        );
        assert!(rejected_body["result"]["direct_km"].is_null(), "{body}");
        assert!(rejected_body["result"]["error"].is_string(), "{body}");
    }

    let viewer = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/parameters/device_settings")
                .header("authorization", "Bearer gateway-token")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"record":{"device_id":"d1"}}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(viewer.status(), StatusCode::UNAUTHORIZED);
    let _ = Duration::from_millis(1);
}

#[tokio::test]
async fn export_reads_every_page_for_get_and_post() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let path = file.path().to_path_buf();
    std::mem::forget(file);
    let store = Store::connect(&path).await.unwrap();
    for index in 0..=1000 {
        store
            .insert_fault(&FaultRecord {
                record_id: format!("F-{index:04}"),
                occurred_at: "2026-09-30T00:00:00Z".into(),
                line: "固原-银川".into(),
                line_id: Some("L1".into()),
                fault_type: "单相接地".into(),
                distance_km: None,
                distance_a_km: Some(12.5),
                distance_b_km: None,
                confidence: None,
                status: "pending".into(),
                wave_file_ids: json!({}),
                review_note: "".into(),
                review_revision: 0,
            })
            .await
            .unwrap();
    }
    let app = router(AppState::with_tokens_for_integration_test(
        store,
        "gateway-token",
        "operator-token",
        "admin-token",
    ));
    let denied = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v2/exports")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);

    for method in ["GET", "POST"] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri("/api/v2/exports")
                    .header("authorization", "Bearer operator-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{method}");
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let csv = String::from_utf8(bytes.to_vec()).unwrap();
        let rows = csv.lines().filter(|line| !line.is_empty()).count();
        assert_eq!(rows, 1002, "{method} 应包含表头和全部 1001 条");
        assert!(csv.contains("F-0000"), "{method}");
        assert!(csv.contains("F-1000"), "{method}");
        assert!(csv.contains("12.5"), "{method}");
    }
}
