//! 需求①「按接口分级配额」的契约回归：整份产物导出单独走更小的配额。
//!
//! 覆盖：
//! - 重活（`GET /api/v2/reports/export` 等）超过 `FAULT_PLATFORM_API_QUOTA_HEAVY_PER_MINUTE` 后回 429
//!   `quota_exceeded`，带 `tier=heavy`、`limit_per_minute` 与 `Retry-After`；
//! - 普通读（故障列表、health）不受重活配额影响；
//! - 内部网关接口（ingest → api 的心跳上报）不做写配额计量，连打也不会 429；
//! - health 的 `guard.quota` 段暴露两个阈值与两个计数。

use api::{platform_log::PlatformLogWriter, router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use persistence::Store;
use serde_json::{json, Value};
use tower::ServiceExt;

const GATEWAY_TOKEN: &str = "gateway-token";
const HEAVY_LIMIT: &str = "2";
const WRITE_LIMIT: &str = "3";

struct Harness {
    app: axum::Router,
    admin: String,
}

async fn harness() -> Harness {
    // 分级配额要在 `router()` 第一次构造护栏前设好（GUARD 是进程级 OnceLock），
    // 同一测试文件里两个用例共享同一份状态，所以配额检查放在第一个用例里做完。
    std::env::set_var("FAULT_PLATFORM_API_QUOTA_HEAVY_PER_MINUTE", HEAVY_LIMIT);
    std::env::set_var("FAULT_PLATFORM_API_QUOTA_WRITE_PER_MINUTE", WRITE_LIMIT);
    // 全局速率与在途上限放宽，确保 429 只可能来自「分级配额」。
    std::env::set_var("FAULT_PLATFORM_API_RATE_PER_MINUTE", "60000");
    std::env::set_var("FAULT_PLATFORM_API_RATE_BURST", "10000");
    std::env::set_var("FAULT_PLATFORM_API_MAX_INFLIGHT", "64");

    let dir = tempfile::tempdir().unwrap();
    let path = dir.into_path().join("quota.sqlite");
    let store = Store::connect(&path).await.unwrap();
    store.bootstrap_admin("admin", "nari").await.unwrap();
    let principal = store.authenticate("admin", "nari").await.unwrap().unwrap();
    let token_file = api::gateway_token_path(&path);
    std::fs::write(&token_file, GATEWAY_TOKEN).unwrap();
    let state = AppState::from_env(store.clone(), &path, PlatformLogWriter::open(&path).unwrap());
    let admin = state.sessions.issue_session(principal).unwrap();
    Harness {
        app: router(state),
        admin,
    }
}

async fn call(app: axum::Router, method: &str, uri: &str, token: Option<&str>, body: Option<Value>) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let request = match body {
        Some(body) => {
            builder = builder.header("content-type", "application/json");
            builder.body(Body::from(body.to_string())).unwrap()
        }
        None => builder.body(Body::empty()).unwrap(),
    };
    let response = app.oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let parsed = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    // 把 Retry-After 折进返回体，方便断言（body 是 JSON 时不动原结构）。
    if let Some(value) = headers.get("retry-after") {
        let retry_after = value.to_str().unwrap_or("").to_string();
        return (status, json!({ "body": parsed, "retry_after": retry_after }));
    }
    (status, parsed)
}

#[tokio::test]
async fn heavy_export_is_quota_limited_but_reads_and_internal_writes_are_not() {
    let Harness { app, admin } = harness().await;

    // 普通读不受重活配额影响：连打 5 次故障列表都应是 200。
    for index in 0..5 {
        let (status, _) = call(app.clone(), "GET", "/api/v2/reports/faults?limit=1", Some(&admin), None).await;
        assert_eq!(status, StatusCode::OK, "第 {index} 次读故障列表应放行");
    }

    // 内部网关心跳连打 6 次：不进入写配额（否则 1000 台心跳会被自己的配额打死）。
    for index in 0..6 {
        let heartbeat = json!({
            "reports": [{
                "device_id": "QUOTA-DEV-01",
                "records": [{
                    "clock": "2026-10-22T16:00:00Z",
                    "power_source": 3,
                    "battery_mv": 12300,
                    "temperature_c": 275,
                    "current_a": 41
                }]
            }]
        });
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v2/internal/device-working-status")
                    .header("content-type", "application/json")
                    .header("x-gateway-token", GATEWAY_TOKEN)
                    .body(Body::from(heartbeat.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "第 {index} 次心跳上报应放行（内部接口不计量写配额）");
    }

    // 重活：额度 2 次/分钟，第 3 次必须 429。
    // 精密浏览 32 块及概览，普通窗口即使不存在也不能提前耗尽导出配额。
    for index in 0..40 {
        let (status, _) = call(app.clone(), "GET", "/api/v2/waves/missing/window?start_sample=0&end_sample_exclusive=8192&max_bins=8192", Some(&admin), None).await;
        assert_ne!(status, StatusCode::TOO_MANY_REQUESTS, "第 {index} 次普通窗口读取不应消耗导出配额");
    }
    let mut limited = None;
    for index in 0..3 {
        let (status, value) = call(
            app.clone(),
            "GET",
            "/api/v2/reports/export?format=pdf",
            Some(&admin),
            None,
        )
        .await;
        if status == StatusCode::OK {
            assert!(index < 2, "第 {index} 次导出不该放行");
        } else {
            limited = Some(value);
            assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        }
    }
    let limited = limited.expect("第 3 次导出应被重活配额拦下");
    let body = limited.get("body").cloned().unwrap_or_else(|| limited.clone());
    assert_eq!(body["code"], "quota_exceeded");
    assert_eq!(body["tier"], "heavy");
    assert_eq!(body["limit_per_minute"], 2);
    assert!(body["retry_after_ms"].as_u64().unwrap_or(0) >= 1);

    // 写配额仍然是 3：登录本身是写请求，但第一个用例里已用掉 1 次，这里不再重复登录。
    let status = call(
        app.clone(),
        "POST",
        "/api/v2/faults/no-such-fault/archive",
        Some(&admin),
        Some(json!({})),
    )
    .await
    .0;
    assert!(
        status == StatusCode::NOT_FOUND || status == StatusCode::ACCEPTED || status == StatusCode::OK,
        "写配额内应放行到业务层（404 表示故障不存在，也是放行），实际 {status}"
    );

    // health 暴露配额阈值与计数（health 不在重活前缀里，不会被这条规则拦）。
    let (status, health) = call(app.clone(), "GET", "/api/v1/health", None, None).await;
    assert_eq!(status, StatusCode::OK);
    let guard = &health["guard"];
    assert_eq!(guard["quota"]["heavy_per_minute"], 2);
    assert_eq!(guard["quota"]["write_per_minute"], 3);
    assert!(guard["quota"]["heavy_limited_total"].as_u64().unwrap_or(0) >= 1);
    assert!(guard["caliber"].as_str().unwrap_or("").contains("重活"));
}

#[tokio::test]
async fn quota_requires_login_like_every_other_protected_route() {
    let Harness { app, admin } = harness().await;
    // 未登录时导出接口先被鉴权挡住（401），不会泄露出「配额」这种内部状态。
    let (status, _) = call(app.clone(), "GET", "/api/v2/reports/export?format=pdf", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    // 带令牌时普通读正常。
    let (status, _) = call(app, "GET", "/api/v2/reports/faults?limit=1", Some(&admin), None).await;
    assert_eq!(status, StatusCode::OK);
}
