//! docx 段 10「WEB 发布」：API 进程托管前端产物的契约。
//!
//! 生产机上没有静态服务器，界面靠 `fault-platform-api` 自己的兜底路由发出，
//! 因此这里锁住四件事：根路径回入口页、深链回到入口页、带扩展名缺失产物回 404、
//! `/api` 未知路径仍然是 v2 JSON 404（不能让托管把接口错误语义吃掉）。

use std::path::Path;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use api::web_assets::WebAssets;
use api::platform_log::PlatformLogWriter;
use api::{router, AppState};
use persistence::Store;
use http_body_util::BodyExt;
use tower::ServiceExt;

struct Harness {
    app: Router,
    _dir: tempfile::TempDir,
}

async fn harness(web_dir: Option<&Path>) -> Harness {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("platform.db");
    let store = Store::connect(&db_path).await.expect("store");
    let log_root = dir.path().join("platform.log");
    let platform_log = PlatformLogWriter::open(&log_root).expect("platform log");
    let state = AppState::from_env(store, &db_path, platform_log);
    let state = match web_dir {
        Some(root) => state.with_web_assets(WebAssets::from_dir(root)),
        None => state.with_web_assets(WebAssets::disabled()),
    };
    Harness {
        app: router(state),
        _dir: dir,
    }
}

async fn call(app: Router, method: &str, uri: &str) -> (StatusCode, String, Vec<(String, String)>) {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .body(Body::empty())
        .expect("request");
    let response = app.oneshot(request).await.expect("response");
    let status = response.status();
    let headers = response
        .headers()
        .iter()
        .map(|(name, value)| {
            (
                name.as_str().to_ascii_lowercase(),
                value.to_str().unwrap_or_default().to_string(),
            )
        })
        .collect();
    let body = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    (status, String::from_utf8_lossy(&body).to_string(), headers)
}

fn write_dist(root: &Path) {
    std::fs::create_dir_all(root.join("assets")).expect("assets dir");
    std::fs::write(
        root.join("index.html"),
        "<!doctype html><div id=\"root\"></div>",
    )
    .expect("index");
    std::fs::write(
        root.join("assets").join("index-abc123.js"),
        "console.log('平台界面');",
    )
    .expect("bundle");
    std::fs::write(root.join("favicon.ico"), b"ico").expect("favicon");
}

#[tokio::test]
async fn serves_index_and_assets_with_cache_policy() {
    let dist = tempfile::tempdir().expect("dist");
    write_dist(dist.path());
    let h = harness(Some(dist.path())).await;

    let (status, body, headers) = call(h.app.clone(), "GET", "/").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("id=\"root\""), "根路径应回入口页，实际 {body}");
    let index_headers = header(&headers, "content-type");
    assert_eq!(index_headers, "text/html; charset=utf-8");
    assert_eq!(header(&headers, "cache-control"), "no-cache");
    assert_eq!(header(&headers, "x-content-type-options"), "nosniff");

    let (status, body, headers) = call(h.app.clone(), "GET", "/assets/index-abc123.js").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("平台界面"));
    assert_eq!(header(&headers, "content-type"), "text/javascript; charset=utf-8");
    assert_eq!(
        header(&headers, "cache-control"),
        "public, max-age=31536000, immutable"
    );

    let (status, _, headers) = call(h.app, "HEAD", "/favicon.ico").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(header(&headers, "content-type"), "image/x-icon");
}

#[tokio::test]
async fn deep_links_fall_back_to_index_but_missing_assets_are_404() {
    let dist = tempfile::tempdir().expect("dist");
    write_dist(dist.path());
    let h = harness(Some(dist.path())).await;

    // 前端路由（无扩展名）刷新必须回入口页，否则浏览器直接 404。
    let (status, body, _) = call(h.app.clone(), "GET", "/fault/42").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("id=\"root\""));

    // 产物缺失就是缺失，不能糊入口页骗浏览器把 JS 当 HTML 解析。
    let (status, body, _) = call(h.app.clone(), "GET", "/assets/missing-999.js").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(!body.contains("id=\"root\""));

    // 目录穿越必须被拒。
    let (status, _, _) = call(h.app, "GET", "/assets/../../Cargo.toml").await;
    assert_ne!(status, StatusCode::OK);
}

#[tokio::test]
async fn api_prefix_keeps_json_404_and_web_can_be_disabled() {
    let dist = tempfile::tempdir().expect("dist");
    write_dist(dist.path());
    let h = harness(Some(dist.path())).await;

    let (status, body, headers) = call(h.app.clone(), "GET", "/api/v2/no-such-endpoint").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(header(&headers, "content-type"), "application/json");
    assert!(body.contains("\"code\":\"not_found\""), "实际 {body}");

    // 健康接口不受托管影响。
    let (status, body, _) = call(h.app, "GET", "/api/v1/health").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("schema_revision"));

    // 显式关闭托管时根路径给出可诊断的错误，而不是空白页。
    let h = harness(None).await;
    let (status, body, _) = call(h.app, "GET", "/").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(body.contains("web_not_installed"), "实际 {body}");
}

#[tokio::test]
async fn missing_dist_reports_web_not_installed() {
    let empty = tempfile::tempdir().expect("dist");
    let h = harness(Some(empty.path())).await;
    let (status, body, _) = call(h.app, "GET", "/").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(body.contains("web_not_installed"));
    assert!(body.contains("index.html"));
}

fn header(headers: &[(String, String)], name: &str) -> String {
    headers
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.clone())
        .unwrap_or_default()
}
