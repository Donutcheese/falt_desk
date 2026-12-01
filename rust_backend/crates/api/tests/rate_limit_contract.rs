//! 需求①「工业级稳定性」限流与登录防爆破的契约回归。
//!
//! 覆盖三件事：
//! 1. 同一来源打满突发量后回 429（带 `Retry-After` 与退避毫秒），换一个来源不受影响；
//! 2. 连续登录失败达阈值后登录接口回 429，成功登录清零，不会把正常管理员锁在门外；
//! 3. 健康视图暴露限流阈值与计数（运维能看见「是不是被限了」）。
//!
//! 客户端标识由 `X-Forwarded-For` 提供（生产经 frp/nginx 反代时由代理写），这里用不同 IP
//! 模拟不同客户端；没有代理头的直连请求会归到同一个 `direct` 桶。

use api::{platform_log::PlatformLogWriter, router, AppState};
use axum::body::Body;
use axum::http::{HeaderValue, Request, StatusCode};
use http_body_util::BodyExt;
use persistence::Store;
use serde_json::Value;
use tower::ServiceExt;

const RATE_PER_MINUTE: &str = "120";
const RATE_BURST: &str = "5";
const LOGIN_FAILURES: &str = "3";

fn configure_env() {
    std::env::set_var("FAULT_PLATFORM_API_RATE_PER_MINUTE", RATE_PER_MINUTE);
    std::env::set_var("FAULT_PLATFORM_API_RATE_BURST", RATE_BURST);
    std::env::set_var("FAULT_PLATFORM_API_LOGIN_FAILURES", LOGIN_FAILURES);
}

async fn app() -> axum::Router {
    configure_env();
    let dir = tempfile::tempdir().unwrap();
    let path = {
        let keep = dir.into_path();
        keep.join("rate-limit.sqlite")
    };
    let store = Store::connect(&path).await.unwrap();
    store.bootstrap_admin("admin", "admin-password").await.unwrap();
    let writer = PlatformLogWriter::open(&path).unwrap();
    let state = AppState::from_env(store, &path, writer);
    router(state)
}

async fn json_of(response: axum::response::Response) -> Value {
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

fn with_ip(mut builder: axum::http::request::Builder, ip: &str) -> axum::http::request::Builder {
    builder = builder.header("x-forwarded-for", HeaderValue::from_str(ip).unwrap());
    builder
}

fn health(ip: &str) -> Request<Body> {
    with_ip(Request::builder().uri("/api/v1/health"), ip)
        .body(Body::empty())
        .unwrap()
}

fn login_request(ip: &str, password: &str) -> Request<Body> {
    with_ip(Request::builder().method("POST").uri("/api/v2/auth/login"), ip)
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::json!({ "username": "admin", "password": password }).to_string(),
        ))
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rate_limit_login_throttle_and_health_counters() {
    let app = app().await;

    // —— 阶段一：连续登录失败达阈值后锁定 ——
    let attacker = "203.0.113.7";
    for attempt in 1..=3 {
        let response = app
            .clone()
            .oneshot(login_request(attacker, "wrong-password"))
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            StatusCode::UNAUTHORIZED,
            "第 {attempt} 次失败应回 401（阈值 3）"
        );
    }
    let response = app
        .clone()
        .oneshot(login_request(attacker, "wrong-password"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(
        response
            .headers()
            .get(axum::http::header::RETRY_AFTER)
            .is_some(),
        "登录锁定的 429 必须带 Retry-After"
    );
    let body = json_of(response).await;
    assert_eq!(body["code"], "too_many_login_failures");
    assert!(body["retry_after_ms"].as_u64().unwrap_or_default() > 0);
    assert_eq!(body["login_failure_limit"], 3);
    // 锁定期间即使口令正确也回 429（窗口过后才恢复）。
    let response = app
        .clone()
        .oneshot(login_request(attacker, "admin-password"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);

    // —— 阶段二：另一个来源不受影响，且成功登录会清零失败计数 ——
    let admin_ip = "203.0.113.8";
    let response = app
        .clone()
        .oneshot(login_request(admin_ip, "admin-password"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = json_of(response).await;
    assert!(body["token"].as_str().unwrap_or_default().len() > 16);

    // 该来源连错两次（未达阈值）后，正确登录仍能进，并清掉失败计数。
    for _ in 0..2 {
        let response = app
            .clone()
            .oneshot(login_request(admin_ip, "nope"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }
    let response = app
        .clone()
        .oneshot(login_request(admin_ip, "admin-password"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    // —— 阶段三：同一来源打满突发量后限流，换来源不受影响 ——
    let flood = "203.0.113.9";
    for index in 1..=5 {
        let response = app.clone().oneshot(health(flood)).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK, "突发量内第 {index} 个请求应放行");
    }
    let response = app.clone().oneshot(health(flood)).await.unwrap();
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    let retry_header = response
        .headers()
        .get(axum::http::header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string)
        .unwrap_or_default();
    assert!(!retry_header.is_empty(), "限流 429 必须带 Retry-After");
    let body = json_of(response).await;
    assert_eq!(body["code"], "rate_limited");
    assert_eq!(body["limit_per_minute"], 120);
    assert_eq!(body["burst"], 5);
    assert!(body["retry_after_ms"].as_u64().unwrap_or_default() > 0);

    let response = app
        .clone()
        .oneshot(health("203.0.113.10"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK, "另一个来源必须有自己的桶");

    // —— 健康视图：阈值与计数都能看见 ——
    let response = app.oneshot(health("203.0.113.11")).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = json_of(response).await;
    let guard = &body["guard"];
    assert_eq!(guard["rate_limit_per_minute"], 120);
    assert_eq!(guard["rate_burst"], 5);
    assert_eq!(guard["login_failure_limit"], 3);
    assert!(guard["rate_limited_total"].as_u64().unwrap_or_default() >= 1);
    assert!(guard["login_lockouts_total"].as_u64().unwrap_or_default() >= 1);
    assert!(guard["tracked_clients"].as_u64().unwrap_or_default() >= 3);
    assert!(guard["caliber"]
        .as_str()
        .unwrap_or_default()
        .contains("Retry-After"));
}
