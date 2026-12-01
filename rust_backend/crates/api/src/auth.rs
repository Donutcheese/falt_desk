//! 鉴权：静态 token（开发）、会话、网关头、V1/V2 错误体形状。

use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::Response;
use domain::Principal;
use persistence::legacy_principal;

use crate::{store_response, v1, v2, AppState};

#[cfg(feature = "dev-static-tokens")]
pub const DEV_STATIC_ENV: &str = "FL_DEV_STATIC_TOKENS";
pub const GATEWAY_HEADER: &str = "x-gateway-token";

/// 编译期启用 `dev-static-tokens` 且运行时 `FL_DEV_STATIC_TOKENS=1` 时静态 token 才生效。
pub fn dev_static_tokens_enabled() -> bool {
    #[cfg(feature = "dev-static-tokens")]
    {
        std::env::var(DEV_STATIC_ENV).ok().as_deref() == Some("1")
    }
    #[cfg(not(feature = "dev-static-tokens"))]
    {
        false
    }
}

/// 进程启动时调用：非 `1` 的 `FL_DEV_STATIC_TOKENS` 打一条 warning。
pub fn warn_dev_static_tokens_misconfigured() {
    #[cfg(feature = "dev-static-tokens")]
    if let Ok(value) = std::env::var(DEV_STATIC_ENV) {
        if !value.is_empty() && value != "1" {
            eprintln!(
                "警告：{}={value}，开发静态令牌未启用（须精确为 1）",
                DEV_STATIC_ENV
            );
        }
    }
}

#[cfg(feature = "dev-static-tokens")]
pub fn emit_dev_static_tokens_warning() {
    if dev_static_tokens_enabled() {
        eprintln!(
            "警告：仅开发静态令牌已启用（{}=1）；禁止用于 release 或生产环境。",
            DEV_STATIC_ENV
        );
    }
}

#[cfg(not(feature = "dev-static-tokens"))]
pub fn emit_dev_static_tokens_warning() {}

/// 静态 admin 主体：显式权限清单（契约 §1，不含 `*`、不含 `links.commands.debug_frame`）。
pub fn static_admin_principal() -> Principal {
    Principal {
        subject: "admin".into(),
        user_id: None,
        roles: vec!["admin".into()],
        permissions: ADMIN_PERMISSIONS.iter().map(|s| (*s).into()).collect(),
    }
}

/// 静态 operator 主体（契约 §1 operator 25 项）。
pub fn static_operator_principal() -> Principal {
    Principal {
        subject: "operator".into(),
        user_id: None,
        roles: vec!["operator".into()],
        permissions: OPERATOR_PERMISSIONS.iter().map(|s| (*s).into()).collect(),
    }
}

pub fn static_gateway_principal() -> Principal {
    legacy_principal("gateway")
}

const OPERATOR_PERMISSIONS: &[&str] = &[
    "alarms.read",
    "alarms.write",
    "analysis.read",
    "analysis.run",
    "audit.read",
    "devices.read",
    "diagnostics.read",
    "events.read",
    "exports.create",
    "faults.read",
    "faults.review",
    "jobs.cancel",
    "jobs.read",
    "links.commands.submit",
    "links.read",
    "location.write",
    "monitor.read",
    "notifications.read",
    "notifications.write",
    "parameters.read",
    "parameters.write",
    "realtime.read",
    "reports.create",
    "topology.read",
    "waves.import",
    "waves.read",
];

const ADMIN_PERMISSIONS: &[&str] = &[
    "admin.backups.read",
    "admin.backups.write",
    "admin.migrations.manage",
    "admin.users.manage",
    "alarms.read",
    "alarms.write",
    "analysis.read",
    "analysis.run",
    "audit.read",
    "devices.read",
    "devices.reset",
    "diagnostics.read",
    "diagnostics.write",
    "events.read",
    "exports.create",
    "faults.read",
    "faults.review",
    "jobs.cancel",
    "jobs.read",
    "links.commands.submit",
    "links.manage",
    "links.read",
    "location.write",
    "monitor.read",
    "notifications.read",
    "notifications.write",
    "ops.ha.switchover",
    "ops.manage",
    "parameters.read",
    "parameters.write",
    "realtime.read",
    "reports.create",
    "topology.read",
    "topology.write",
    "waves.import",
    "waves.read",
    "databases.read",
    "databases.manage",
];

pub fn bearer(headers: &HeaderMap) -> Option<String> {
    let value = headers.get("authorization")?.to_str().ok()?;
    let token = value.strip_prefix("Bearer ")?.trim();
    if token.is_empty() {
        None
    } else {
        Some(token.to_string())
    }
}

pub fn gateway_token_header(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(GATEWAY_HEADER)?.to_str().ok()?.trim();
    if value.is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}

/// 恒定时间比较（UTF-8 字节）；空期望或空呈现均为 false；长度固定上界 512。
pub fn secret_matches(expected: &str, presented: &str) -> bool {
    const MAX: usize = 512;
    if expected.is_empty() || presented.is_empty() {
        return false;
    }
    if expected.len() > MAX || presented.len() > MAX {
        return false;
    }
    let a = expected.as_bytes();
    let b = presented.as_bytes();
    let mut diff = a.len() ^ b.len();
    for i in 0..MAX {
        let left = a.get(i).copied().unwrap_or(0) as usize;
        let right = b.get(i).copied().unwrap_or(0) as usize;
        diff |= left ^ right;
    }
    diff == 0
}

pub async fn require_v1(
    state: &AppState,
    headers: &HeaderMap,
    permission: &str,
) -> Result<Principal, Response> {
    let Some(token) = bearer(headers) else {
        return Err(v1(StatusCode::UNAUTHORIZED, "需要认证"));
    };
    if state.bearer_static_tokens_active() {
        if secret_matches(state.admin_token(), &token) {
            return allow_v1(static_admin_principal(), permission);
        }
        if secret_matches(state.operator_token(), &token) {
            return allow_v1(static_operator_principal(), permission);
        }
    }
    match resolve_session_principal(state, &token).await {
        Ok(principal) => allow_v1(principal, permission),
        Err(error) => Err(session_resolve_error_v1(error)),
    }
}

pub async fn require_v2(
    state: &AppState,
    headers: &HeaderMap,
    permission: &str,
) -> Result<Principal, Response> {
    let Some(token) = bearer(headers) else {
        return Err(v2(StatusCode::UNAUTHORIZED, "unauthorized", "需要认证"));
    };
    if state.bearer_static_tokens_active() {
        if secret_matches(state.admin_token(), &token) {
            return allow_v2(static_admin_principal(), permission);
        }
        if secret_matches(state.operator_token(), &token) {
            return allow_v2(static_operator_principal(), permission);
        }
    }
    match resolve_session_principal(state, &token).await {
        Ok(principal) => allow_v2(principal, permission),
        Err(error) => Err(session_resolve_error_v2(error)),
    }
}

/// V1 internal 写库：只认 `X-Gateway-Token`，忽略 Bearer。
pub async fn require_gateway_v1(
    state: &AppState,
    headers: &HeaderMap,
    permission: &str,
) -> Result<Principal, Response> {
    let Some(token) = gateway_token_header(headers) else {
        return Err(v1(StatusCode::UNAUTHORIZED, "需要网关令牌"));
    };
    if !secret_matches(&state.gateway_token, &token) {
        return Err(v1(StatusCode::UNAUTHORIZED, "网关令牌无效"));
    }
    allow_v1(static_gateway_principal(), permission)
}

/// V2 internal 写库：只认 `X-Gateway-Token`；缺/无效 → `gateway_unauthorized`。
pub async fn require_gateway_v2(
    state: &AppState,
    headers: &HeaderMap,
    permission: &str,
) -> Result<Principal, Response> {
    let Some(token) = gateway_token_header(headers) else {
        return Err(v2(
            StatusCode::UNAUTHORIZED,
            "gateway_unauthorized",
            "需要网关令牌",
        ));
    };
    if !secret_matches(&state.gateway_token, &token) {
        return Err(v2(
            StatusCode::UNAUTHORIZED,
            "gateway_unauthorized",
            "网关令牌无效",
        ));
    }
    allow_v2(static_gateway_principal(), permission)
}

/// `/api/v1/internal/*` 路由层：只认 `X-Gateway-Token`；配了签名密钥还要校验报文签名。
pub async fn gateway_internal_v1_middleware(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    if let Err(response) = require_gateway_v1(&state, request.headers(), "ingestion.write").await {
        return response;
    }
    let request = match verify_frame_signature(&state, request, false).await {
        Ok(request) => request,
        Err(response) => return response,
    };
    next.run(request).await
}

/// `/api/v2/internal/*` 路由层：缺/无效 → `gateway_unauthorized`；配了签名密钥还要校验报文签名。
/// 待 oas `/api/v2/internal/blobs/{sha256}`、`/api/v2/internal/waves` 实现后，在 nest 内至少一条 route 之后再挂 layer。
pub async fn gateway_internal_v2_middleware(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    if let Err(response) = require_gateway_v2(&state, request.headers(), "ingestion.write").await {
        return response;
    }
    let request = match verify_frame_signature(&state, request, true).await {
        Ok(request) => request,
        Err(response) => return response,
    };
    next.run(request).await
}

/// 报文签名校验（docx 段 243「防篡改」）。
///
/// 未配置密钥 → 原样放行（历史行为）；配置后必须带 `x-frame-timestamp` 与
/// `x-frame-signature`，签名覆盖「时间戳 + 原始请求体字节」，时间戳超出 ±300 秒即拒。
/// 校验需要读完整请求体，读出来后再拼回请求交给下游 handler，所以这里给了明确上限。
async fn verify_frame_signature(
    state: &AppState,
    request: Request,
    v2_shape: bool,
) -> Result<Request, Response> {
    let Some(signer) = state.frame_signing.as_ref() else {
        return Ok(request);
    };
    let (parts, body) = request.into_parts();
    let limit = domain::frame_signature::MAX_SIGNED_BODY_BYTES;
    let bytes = match axum::body::to_bytes(body, limit).await {
        Ok(bytes) => bytes,
        Err(_) => {
            return Err(frame_signature_rejection(
                v2_shape,
                StatusCode::PAYLOAD_TOO_LARGE,
                "signature_body_too_large",
                "报文超过可校验大小上限，无法校验签名",
            ))
        }
    };
    let header = |name: &str| parts.headers.get(name).and_then(|value| value.to_str().ok());
    let timestamp = header(domain::frame_signature::FRAME_TIMESTAMP_HEADER);
    let signature = header(domain::frame_signature::FRAME_SIGNATURE_HEADER);
    let now = domain::frame_signature::now_epoch_seconds();
    if let Err(error) = signer.verify(timestamp, signature, &bytes, now) {
        return Err(frame_signature_rejection(
            v2_shape,
            StatusCode::UNAUTHORIZED,
            error.code(),
            error.message(),
        ));
    }
    Ok(Request::from_parts(parts, axum::body::Body::from(bytes)))
}

fn frame_signature_rejection(
    v2_shape: bool,
    status: StatusCode,
    code: &str,
    message: &str,
) -> Response {
    if v2_shape {
        v2(status, code, message)
    } else {
        v1(status, message)
    }
}

fn allow_v1(principal: Principal, permission: &str) -> Result<Principal, Response> {
    if principal.allows(permission) {
        Ok(principal)
    } else {
        Err(v1(StatusCode::FORBIDDEN, "权限不足"))
    }
}

fn allow_v2(principal: Principal, permission: &str) -> Result<Principal, Response> {
    if principal.allows(permission) {
        Ok(principal)
    } else {
        Err(v2(StatusCode::FORBIDDEN, "forbidden", "权限不足"))
    }
}

/// 供 `me` 等 handler 直接复用 store 会话解析（V2 形状）。
pub async fn session_principal_v2(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<Principal, Response> {
    let Some(token) = bearer(headers) else {
        return Err(v2(StatusCode::UNAUTHORIZED, "unauthorized", "需要认证"));
    };
    if state.bearer_static_tokens_active() {
        if secret_matches(state.admin_token(), &token) {
            return Ok(static_admin_principal());
        }
        if secret_matches(state.operator_token(), &token) {
            return Ok(static_operator_principal());
        }
    }
    resolve_session_principal(state, &token)
        .await
        .map_err(session_resolve_error_v2)
}

#[derive(Debug)]
enum SessionResolveError {
    InvalidSession,
    Store(persistence::StoreError),
}

fn session_resolve_error_v1(error: SessionResolveError) -> Response {
    match error {
        SessionResolveError::InvalidSession => {
            v1(StatusCode::UNAUTHORIZED, "需要认证")
        }
        SessionResolveError::Store(store_error) => store_response(store_error, false),
    }
}

fn session_resolve_error_v2(error: SessionResolveError) -> Response {
    match error {
        SessionResolveError::InvalidSession => {
            v2(StatusCode::UNAUTHORIZED, "unauthorized", "会话失效")
        }
        SessionResolveError::Store(store_error) => store_response(store_error, true),
    }
}

async fn resolve_session_principal(
    state: &AppState,
    token: &str,
) -> Result<Principal, SessionResolveError> {
    let Some(principal) = state.sessions.principal_for_token(token) else {
        return Err(SessionResolveError::InvalidSession);
    };
    let Some(user_id) = principal.user_id else {
        return Err(SessionResolveError::InvalidSession);
    };
    match state.store.is_user_enabled(user_id).await {
        Ok(true) => Ok(principal),
        Ok(false) => {
            state.sessions.logout(token);
            Err(SessionResolveError::InvalidSession)
        }
        Err(error) => Err(SessionResolveError::Store(error)),
    }
}

#[cfg(test)]
mod secret_matches_tests {
    use super::secret_matches;

    #[test]
    fn secret_matches_rejects_length_mismatch() {
        assert!(!secret_matches("abcd", "abc"));
        assert!(!secret_matches("abc", "abcd"));
    }

    #[test]
    fn secret_matches_equal_length_match_and_mismatch() {
        assert!(secret_matches("token-a", "token-a"));
        assert!(!secret_matches("token-a", "token-b"));
    }
}

#[cfg(test)]
mod require_v1_response_tests {
    use axum::http::{HeaderMap, HeaderValue, StatusCode};
    use http_body_util::BodyExt;
    use persistence::{Store, StoreError};

    use crate::platform_log::PlatformLogWriter;
    use crate::AppState;

    use super::{
        require_v1, session_resolve_error_v1, session_resolve_error_v2, SessionResolveError,
    };

    async fn response_json(response: axum::response::Response) -> serde_json::Value {
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes();
        serde_json::from_slice(&bytes).expect("json")
    }

    fn assert_v1_detail_shape(json: &serde_json::Value) {
        assert!(json.get("detail").is_some());
        assert!(json.get("code").is_none());
    }

    fn assert_v2_code_shape(json: &serde_json::Value) {
        assert!(json.get("code").is_some());
        assert!(json.get("detail").is_none());
    }

    async fn test_state() -> AppState {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth-v1-test.sqlite");
        std::mem::forget(dir);
        std::fs::write(&path, b"").unwrap();
        let store = Store::connect(&path).await.expect("store");
        store
            .bootstrap_admin("admin", "test-admin-pass")
            .await
            .expect("bootstrap");
        let platform_log = PlatformLogWriter::open(&path).expect("logs");
        AppState::from_env(store, &path, platform_log)
    }

    #[tokio::test]
    async fn require_v1_without_credentials_returns_v1_detail() {
        let state = test_state().await;
        let headers = HeaderMap::new();
        let response = require_v1(&state, &headers, "parameters.read")
            .await
            .expect_err("must fail");
        let json = response_json(response).await;
        assert_v1_detail_shape(&json);
    }

    #[tokio::test]
    async fn require_v1_invalid_bearer_returns_v1_detail() {
        let state = test_state().await;
        let mut headers = HeaderMap::new();
        headers.insert(
            "authorization",
            HeaderValue::from_static("Bearer not-a-real-session"),
        );
        let response = require_v1(&state, &headers, "parameters.read")
            .await
            .expect_err("must fail");
        let json = response_json(response).await;
        assert_v1_detail_shape(&json);
    }

    #[tokio::test]
    async fn require_v1_disabled_user_returns_v1_detail() {
        let state = test_state().await;
        let principal = state
            .store
            .authenticate("admin", "test-admin-pass")
            .await
            .expect("login")
            .expect("admin");
        let user_id = principal.user_id.expect("user_id");
        let token = state.sessions.issue_session(principal).expect("session");
        state.store.set_user_disabled(user_id).await.expect("disable");
        let mut headers = HeaderMap::new();
        headers.insert(
            "authorization",
            HeaderValue::from_str(&format!("Bearer {token}")).expect("header"),
        );
        let response = require_v1(&state, &headers, "parameters.read")
            .await
            .expect_err("must fail");
        let json = response_json(response).await;
        assert_v1_detail_shape(&json);
    }

    #[tokio::test]
    async fn require_v1_store_failure_returns_v1_detail_not_v2_code() {
        let response = session_resolve_error_v1(SessionResolveError::Store(
            StoreError::Message("会话校验存储失败".into()),
        ));
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let json = response_json(response).await;
        assert_v1_detail_shape(&json);
    }

    #[tokio::test]
    async fn session_resolve_store_still_returns_v2_for_v2_wrapper() {
        let response = session_resolve_error_v2(SessionResolveError::Store(
            StoreError::Message("会话校验存储失败".into()),
        ));
        let json = response_json(response).await;
        assert_v2_code_shape(&json);
        assert_eq!(json.get("code").and_then(|v| v.as_str()), Some("store"));
    }
}
