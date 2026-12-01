//! 地区数据库管理 API。只登记和初始化，不切换全站业务库，也不删除物理库。

use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use persistence::{CreateRegion, Purpose, RegionalError};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{auth, AppState};

#[derive(Debug, Deserialize)]
pub struct CreateBody {
    pub code: String,
    pub name: String,
    #[serde(default)]
    pub purpose: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct PatchBody {
    pub expected_revision: i64,
    pub name: Option<String>,
    pub disabled: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct InitializeBody {
    pub expected_revision: i64,
}

fn service(state: &AppState) -> persistence::RegionalDatabaseService {
    persistence::RegionalDatabaseService::new(state.store.clone(), state.regional.clone().reload())
}

fn error_response(error: RegionalError) -> Response {
    let status = match error.http_class() {
        "conflict" => StatusCode::CONFLICT,
        "not_found" => StatusCode::NOT_FOUND,
        "busy" => StatusCode::CONFLICT,
        "invalid" => StatusCode::UNPROCESSABLE_ENTITY,
        _ => StatusCode::UNPROCESSABLE_ENTITY,
    };
    (
        status,
        Json(json!({
            "code": error.code(),
            "message": error.to_string(),
            "request_id": uuid::Uuid::new_v4().to_string(),
        })),
    )
        .into_response()
}

fn bad_json(rejection: JsonRejection) -> Response {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({
            "code": "bad_json",
            "message": "请求体不是合法 JSON 或缺少必填字段",
            "request_id": uuid::Uuid::new_v4().to_string(),
            "details": { "reason": rejection.body_text() },
        })),
    )
        .into_response()
}

async fn require_any(
    state: &AppState,
    headers: &HeaderMap,
    permissions: &[&str],
) -> Result<domain::Principal, Response> {
    let mut denied = None;
    for permission in permissions {
        match auth::require_v2(state, headers, permission).await {
            Ok(principal) => return Ok(principal),
            Err(response) if response.status() == StatusCode::UNAUTHORIZED => return Err(response),
            Err(response) => denied = Some(response),
        }
    }
    Err(denied.unwrap_or_else(|| crate::v2(StatusCode::FORBIDDEN, "forbidden", "权限不足")))
}

fn context_conflict(headers: &HeaderMap, database_id: &str) -> Option<Response> {
    let header = headers.get("x-database-id").and_then(|value| value.to_str().ok())?;
    if header == database_id {
        None
    } else {
        Some(crate::v2(
            StatusCode::CONFLICT,
            "context_conflict",
            "请求头里的地区与路径不一致",
        ))
    }
}

fn scrub(value: &Value) -> Value {
    let text = value.to_string();
    if text.contains("mysql://") || text.contains("mariadb://") {
        json!({
            "code": "response_redacted",
            "message": "响应含连接串，已拒绝返回",
            "request_id": uuid::Uuid::new_v4().to_string(),
        })
    } else {
        value.clone()
    }
}

pub async fn list_databases(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let principal = match require_any(&state, &headers, &["databases.read", "databases.manage"]).await {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    match service(&state).list(&principal).await {
        Ok(body) => Json(scrub(&body)).into_response(),
        Err(error) => error_response(error),
    }
}

pub async fn create_database(
    State(state): State<AppState>,
    headers: HeaderMap,
    payload: Result<Json<CreateBody>, JsonRejection>,
) -> Response {
    let principal = match require_any(&state, &headers, &["databases.manage"]).await {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    if headers.get("x-database-id").is_some() {
        return crate::v2(
            StatusCode::CONFLICT,
            "context_conflict",
            "创建地区时不能同时指定另一个地区头",
        );
    }
    let Json(body) = match payload {
        Ok(payload) => payload,
        Err(rejection) => return bad_json(rejection),
    };
    let Some(idempotency_key) = headers
        .get("idempotency-key")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return crate::v2(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_idempotency_key",
            "创建地区必须提供 Idempotency-Key",
        );
    };
    let purpose = match body.purpose.as_deref().unwrap_or("production") {
        "acceptance" => Purpose::Acceptance,
        "production" => Purpose::Production,
        _ => {
            return crate::v2(
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_purpose",
                "purpose 只接受 acceptance 或 production",
            )
        }
    };
    match service(&state)
        .create(
            CreateRegion {
                code: body.code,
                name: body.name,
                purpose,
            },
            &principal,
            idempotency_key,
        )
        .await
    {
        Ok(result) => {
            let status = if result.replay {
                StatusCode::OK
            } else {
                StatusCode::ACCEPTED
            };
            (status, Json(scrub(&result.body))).into_response()
        }
        Err(error) => error_response(error),
    }
}

pub async fn get_database(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(database_id): Path<String>,
) -> Response {
    let principal = match require_any(&state, &headers, &["databases.read", "databases.manage"]).await {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    if let Some(response) = context_conflict(&headers, &database_id) {
        return response;
    }
    match service(&state).get(&database_id, &principal).await {
        Ok(body) => Json(scrub(&body)).into_response(),
        Err(error) => error_response(error),
    }
}

pub async fn patch_database(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(database_id): Path<String>,
    payload: Result<Json<PatchBody>, JsonRejection>,
) -> Response {
    let principal = match require_any(&state, &headers, &["databases.manage"]).await {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    if let Some(response) = context_conflict(&headers, &database_id) {
        return response;
    }
    let Json(body) = match payload {
        Ok(payload) => payload,
        Err(rejection) => return bad_json(rejection),
    };
    if body.disabled == Some(true) {
        if let Some(response) = crate::runtime_database::reject_active(&state,&database_id).await { return response; }
    }
    match service(&state)
        .patch(
            &database_id,
            body.expected_revision,
            body.name.as_deref(),
            body.disabled,
            &principal,
        )
        .await
    {
        Ok(body) => Json(scrub(&body)).into_response(),
        Err(error) => error_response(error),
    }
}

pub async fn delete_database(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(database_id): Path<String>,
) -> Response {
    let principal = match require_any(&state, &headers, &["databases.manage"]).await {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    if let Some(response) = context_conflict(&headers, &database_id) {
        return response;
    }
    if let Some(response) = crate::runtime_database::reject_active(&state,&database_id).await { return response; }
    match service(&state).unregister(&database_id, &principal).await {
        Ok(body) => Json(scrub(&body)).into_response(),
        Err(error) => error_response(error),
    }
}

pub async fn drop_preview(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(database_id): Path<String>,
) -> Response {
    if let Err(response) = require_any(&state, &headers, &["databases.manage"]).await {
        return response;
    }
    if let Some(response) = context_conflict(&headers, &database_id) {
        return response;
    }
    match service(&state).drop_preview(&database_id, state.pools.inflight_of(&database_id)).await {
        Ok(body) => Json(scrub(&body)).into_response(),
        Err(error) => error_response(error),
    }
}

#[derive(Debug, Deserialize)]
pub struct DropConfirmBody {
    pub database_id: String,
    pub database_name: String,
    pub config_revision: i64,
}

const COPY_TABLES: &[&str] = &["device_communications", "device_settings", "trunks", "branches"];

#[derive(Debug, Deserialize)]
pub struct CopyBody {
    pub source_database_id: String,
    pub tables: Vec<String>,
}

pub async fn copy_parameters(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(database_id): Path<String>,
    payload: Result<Json<CopyBody>, JsonRejection>,
) -> Response {
    let principal = match require_any(&state, &headers, &["databases.manage"]).await {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    let Json(body) = match payload {
        Ok(payload) => payload,
        Err(rejection) => return bad_json(rejection),
    };
    if body.tables.is_empty() || body.tables.iter().any(|table| !COPY_TABLES.contains(&table.as_str())) {
        return error_response(persistence::RegionalError::rejected(
            "invalid",
            "copy_scope",
            "只能复制装置通信、定值、干线和支线参数，不复制波形、故障、审计或历史",
        ));
    }
    if body.source_database_id == database_id {
        return error_response(persistence::RegionalError::rejected(
            "invalid",
            "copy_source",
            "来源地区和目标地区不能相同",
        ));
    }
    let empty = HeaderMap::new();
    let source = match crate::database_context::business_store(&state, &empty, None, None, Some(&body.source_database_id)).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    let target = match crate::database_context::business_store(&state, &empty, None, None, Some(&database_id)).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    match persistence::copy_parameter_tables(&source, &target, &body.tables, &principal.subject).await {
        Ok(mut copied) => {
            if let Some(object) = copied.as_object_mut() {
                object.insert("source_database_id".to_string(), json!(body.source_database_id));
            }
            Json(copied).into_response()
        }
        Err(error) => error_response(error),
    }
}

pub async fn drop_physical(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(database_id): Path<String>,
    payload: Result<Json<DropConfirmBody>, JsonRejection>,
) -> Response {
    let principal = match require_any(&state, &headers, &["databases.manage"]).await {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    let Json(body) = match payload {
        Ok(payload) => payload,
        Err(rejection) => return bad_json(rejection),
    };
    if body.database_id != database_id {
        return error_response(persistence::RegionalError::rejected(
            "conflict",
            "confirm_mismatch",
            "路径中的地区标识与确认体不一致",
        ));
    }
    if let Some(response) = context_conflict(&headers, &database_id) {
        return response;
    }
    if let Some(response) = crate::runtime_database::reject_active(&state,&database_id).await { return response; }
    let watched = database_id.clone();
    match service(&state)
        .drop_physical(
            &database_id,
            &body.database_name,
            body.config_revision,
            || state.pools.inflight_of(&watched),
            &principal,
        )
        .await
    {
        Ok(body) => Json(scrub(&body)).into_response(),
        Err(error) => error_response(error),
    }
}

pub async fn check_database(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(database_id): Path<String>,
) -> Response {
    let principal = match require_any(&state, &headers, &["databases.manage"]).await {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    if let Some(response) = context_conflict(&headers, &database_id) {
        return response;
    }
    if let Err(error) = service(&state).get(&database_id, &principal).await {
        return error_response(error);
    }
    match service(&state).check(&database_id).await {
        Ok(body) => Json(scrub(&body)).into_response(),
        Err(error) => error_response(error),
    }
}

pub async fn initialize_database(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(database_id): Path<String>,
    payload: Result<Json<InitializeBody>, JsonRejection>,
) -> Response {
    let principal = match require_any(&state, &headers, &["databases.manage"]).await {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    if let Some(response) = context_conflict(&headers, &database_id) {
        return response;
    }
    let Json(body) = match payload {
        Ok(payload) => payload,
        Err(rejection) => return bad_json(rejection),
    };
    match service(&state)
        .initialize(&database_id, body.expected_revision, &principal)
        .await
    {
        Ok(body) => (StatusCode::ACCEPTED, Json(scrub(&body))).into_response(),
        Err(error) => error_response(error),
    }
}
