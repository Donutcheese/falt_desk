//! docx 段 10「WEB 发布」：由 API 进程托管前端构建产物。
//!
//! 生产机上 `FaultLocation-API` 是唯一常驻的 HTTP 进程。把 `web/dist` 挂到它的兜底路由后，
//! 现场直接用浏览器打开 `http://<主机>:18443/` 就能用平台界面，不必额外装静态服务器、
//! 也不用把界面装成桌面程序。三条约定必须保持：
//!
//! 1. 只接管非 `/api` 路径；`/api*` 的未知路径仍然返回 v2 JSON 404，接口语义不因托管而改变；
//! 2. 目录由 `FAULT_PLATFORM_WEB_DIR` 指定，未设置时回退到可执行文件同级的 `web/`；
//! 3. 产物缺失时如实返回 `web_not_installed`，而不是糊一个空白页让现场以为「后端挂了」。

use std::path::{Path, PathBuf};

use axum::body::Body;
use axum::extract::State;
use axum::http::{header, HeaderValue, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};

use crate::AppState;

/// 前端产物目录的环境变量名。
pub const ENV_WEB_DIR: &str = "FAULT_PLATFORM_WEB_DIR";
/// 未配置时按「可执行文件同级目录」找的默认子目录名。
pub const DEFAULT_WEB_DIR: &str = "web";
/// 单页应用入口文件。
pub const INDEX_FILE: &str = "index.html";

/// 托管口径（写进文档与响应，避免现场把「没拷产物」当成后端故障）。
pub const WEB_HOSTING_CALIBER: &str = "前端产物由 API 进程按请求读磁盘：目录默认取可执行文件同级的 web/，可用 FAULT_PLATFORM_WEB_DIR 覆盖；/api 前缀不参与托管，未知接口仍是 v2 JSON 404；目录或 index.html 缺失返回 web_not_installed。";

/// 前端产物托管配置。
#[derive(Clone, Debug)]
pub struct WebAssets {
    root: Option<PathBuf>,
}

impl WebAssets {
    /// 按环境变量或可执行文件位置确定目录；目录不存在也不算错——托管时会给出明确错误。
    pub fn from_env() -> Self {
        if let Ok(value) = std::env::var(ENV_WEB_DIR) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return Self {
                    root: Some(PathBuf::from(trimmed)),
                };
            }
        }
        let fallback = std::env::current_exe().ok().and_then(|exe| {
            exe.parent()
                .map(|dir| dir.join(DEFAULT_WEB_DIR))
        });
        Self { root: fallback }
    }

    /// 精确指定目录（集成测试与本地预览用）。
    pub fn from_dir(root: impl Into<PathBuf>) -> Self {
        Self {
            root: Some(root.into()),
        }
    }

    /// 显式关闭托管（只当纯接口服务用的部署形态）。
    pub fn disabled() -> Self {
        Self { root: None }
    }

    pub fn root(&self) -> Option<&Path> {
        self.root.as_deref()
    }

    /// 目录里真的存在入口文件时才算装好了。
    pub fn is_installed(&self) -> bool {
        self.root
            .as_ref()
            .map(|root| root.join(INDEX_FILE).is_file())
            .unwrap_or(false)
    }
}

/// 解析请求路径为安全的相对片段；`..`、反斜杠、百分号编码与控制字符一律拒绝。
fn safe_segments(path: &str) -> Option<Vec<String>> {
    let trimmed = path.trim_matches('/');
    if trimmed.is_empty() {
        return Some(Vec::new());
    }
    let mut segments = Vec::new();
    for raw in trimmed.split('/') {
        if raw.is_empty() || raw == "." || raw == ".." {
            return None;
        }
        if raw.contains('\\') || raw.contains('\0') || raw.contains('%') {
            return None;
        }
        if raw.chars().any(char::is_control) || raw.len() > 200 {
            return None;
        }
        segments.push(raw.to_string());
    }
    Some(segments)
}

/// 扩展名 → `Content-Type`。前端产物只可能用到这十几种，保持静态表比引依赖可靠。
fn content_type_for(name: &str) -> &'static str {
    let extension = name
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .unwrap_or_default();
    match extension.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "ttf" => "font/ttf",
        "txt" | "md" => "text/plain; charset=utf-8",
        "webmanifest" => "application/manifest+json",
        "wasm" => "application/wasm",
        _ => "application/octet-stream",
    }
}

/// 缓存策略：入口页每次回源（不然升级后浏览器还拿旧 HTML），带哈希的产物长缓存。
fn cache_control_for(relative: &str) -> &'static str {
    if relative == INDEX_FILE {
        "no-cache"
    } else if relative.starts_with("assets/") {
        "public, max-age=31536000, immutable"
    } else {
        "public, max-age=3600"
    }
}

/// 兜底路由：`/api` 交回 JSON 404，其余路径按前端产物托管。
pub async fn serve_web(State(state): State<AppState>, method: Method, uri: Uri) -> Response {
    let path = uri.path();
    if path == "/api" || path.starts_with("/api/") {
        return crate::v2(StatusCode::NOT_FOUND, "not_found", "接口不存在");
    }
    if method != Method::GET && method != Method::HEAD {
        return (
            StatusCode::METHOD_NOT_ALLOWED,
            [(header::ALLOW, HeaderValue::from_static("GET, HEAD"))],
            crate::v2(
                StatusCode::METHOD_NOT_ALLOWED,
                "method_not_allowed",
                "前端产物只支持 GET/HEAD",
            ),
        )
            .into_response();
    }

    let Some(root) = state.web_root().map(Path::to_path_buf) else {
        return crate::v2(
            StatusCode::NOT_FOUND,
            "web_not_installed",
            &format!("前端产物目录未配置：设置 {ENV_WEB_DIR} 指向 web/dist 后重试"),
        );
    };

    let Some(segments) = safe_segments(path) else {
        return crate::v2(StatusCode::BAD_REQUEST, "bad_path", "路径不合法");
    };
    let requested = if segments.is_empty() {
        INDEX_FILE.to_string()
    } else {
        segments.join("/")
    };

    let mut served = requested.clone();
    let candidate = root.join(&requested);
    let mut exists = tokio::fs::metadata(&candidate)
        .await
        .map(|meta| meta.is_file())
        .unwrap_or(false);
    if !exists && requested != INDEX_FILE {
        // 带扩展名说明要的是具体文件，缺了就是 404；不带扩展名按单页应用深链回入口页。
        let looks_like_asset = requested
            .rsplit('/')
            .next()
            .map(|name| name.contains('.'))
            .unwrap_or(false);
        if looks_like_asset {
            return (
                StatusCode::NOT_FOUND,
                [(header::CONTENT_TYPE, HeaderValue::from_static("text/plain; charset=utf-8"))],
                "资源不存在",
            )
                .into_response();
        }
        served = INDEX_FILE.to_string();
        exists = root.join(INDEX_FILE).is_file();
    }
    if !exists {
        return crate::v2(
            StatusCode::NOT_FOUND,
            "web_not_installed",
            &format!("前端产物缺失：{} 下没有 {INDEX_FILE}", root.display()),
        );
    }

    let bytes = match tokio::fs::read(root.join(&served)).await {
        Ok(bytes) => bytes,
        Err(error) => {
            tracing::warn!(path = %root.join(&served).display(), %error, "前端产物读取失败");
            return crate::v2(
                StatusCode::INTERNAL_SERVER_ERROR,
                "web_read_failed",
                &format!("前端产物读取失败：{error}"),
            );
        }
    };

    let body = if method == Method::HEAD {
        Body::empty()
    } else {
        Body::from(bytes)
    };
    let mut response = Response::new(body);
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(content_type_for(&served)),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(cache_control_for(&served)),
    );
    headers.insert(
        header::HeaderName::from_static("x-content-type-options"),
        HeaderValue::from_static("nosniff"),
    );
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_segments_allows_plain_asset_paths() {
        assert_eq!(safe_segments("/"), Some(Vec::new()));
        assert_eq!(
            safe_segments("/assets/index-abc.js"),
            Some(vec!["assets".to_string(), "index-abc.js".to_string()])
        );
        assert_eq!(
            safe_segments("/fault/42"),
            Some(vec!["fault".to_string(), "42".to_string()])
        );
    }

    #[test]
    fn safe_segments_rejects_traversal_and_encoded_paths() {
        assert_eq!(safe_segments("/../Cargo.toml"), None);
        assert_eq!(safe_segments("/assets/../../secret"), None);
        assert_eq!(safe_segments("/assets\\index.js"), None);
        assert_eq!(safe_segments("/%2e%2e/index.html"), None);
    }

    #[test]
    fn content_type_and_cache_policy_cover_vite_output() {
        assert_eq!(content_type_for("index.html"), "text/html; charset=utf-8");
        assert_eq!(
            content_type_for("assets/index-ABC.js"),
            "text/javascript; charset=utf-8"
        );
        assert_eq!(content_type_for("assets/index.css"), "text/css; charset=utf-8");
        assert_eq!(content_type_for("favicon.ico"), "image/x-icon");
        assert_eq!(content_type_for("vendor.woff2"), "font/woff2");
        assert_eq!(content_type_for("chunk"), "application/octet-stream");
        assert_eq!(cache_control_for(INDEX_FILE), "no-cache");
        assert_eq!(
            cache_control_for("assets/index-abc.js"),
            "public, max-age=31536000, immutable"
        );
        assert_eq!(cache_control_for("favicon.ico"), "public, max-age=3600");
    }

    #[test]
    fn web_assets_installed_only_when_index_exists() {
        let dir = tempfile::tempdir().unwrap();
        let assets = WebAssets::from_dir(dir.path());
        assert!(!assets.is_installed());
        std::fs::write(dir.path().join(INDEX_FILE), "<div id=\"root\"></div>").unwrap();
        assert!(assets.is_installed());
        assert!(!WebAssets::disabled().is_installed());
    }
}
