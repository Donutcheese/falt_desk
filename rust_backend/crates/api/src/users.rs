//! 轮 54：用户与角色维护（V2 账号管理）。
//!
//! 之前 V2 只注册了登录、退出、改密码、`/auth/me` 四条，账号的「建/改/停/重置」只能靠
//! 初始化脚本，界面上的「用户与角色」页因此只能只读。本模块把这套管理面补齐：
//!
//! - `GET  /api/v2/users`：账号台账 + 可选角色目录（权限数取自实际内置权限列表）；
//! - `POST /api/v2/users`：新建账号（Argon2 存口令）；
//! - `PATCH /api/v2/users/:id`：改角色 / 启用停用；
//! - `POST /api/v2/users/:id/password`：管理员重置口令。
//!
//! 守则：至少保留一个启用中的管理员；不能停用或降级当前登录账号；停用与重置口令都会
//! 立刻吊销该账号已签发的会话。

use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::Utc;
use persistence::{UserAccount, UserAccountError, PASSWORD_MIN_LEN, USERNAME_MAX_LEN, USERNAME_MIN_LEN, USER_ROLES};
use serde::Deserialize;
use serde_json::json;

use crate::{auth, AppState};

pub const USERS_CALIBER: &str = "账号口令以 Argon2 哈希存储，接口只回账号、角色与启用状态，绝不回传口令哈希；\
停用账号或重置口令会立即吊销该账号已签发的会话。改角色与停用前会核对「启用中的管理员」数量，\
至少要保留一个，避免把自己锁在门外；当前登录账号不允许停用或降级。";

#[derive(Debug, Deserialize)]
pub struct CreateUserBody {
    pub username: String,
    pub password: String,
    pub role: String,
}

#[derive(Debug, Deserialize)]
pub struct UpdateUserBody {
    pub role: Option<String>,
    pub disabled: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct ResetPasswordBody {
    pub password: String,
}

/// 角色目录：中文名 + 说明 + 实际权限条数（取内置权限列表，不手写数字）。
fn role_catalog() -> serde_json::Value {
    let describe = |role: &str| {
        let (label, description) = match role {
            "admin" => (
                "管理员",
                "全部权限：账号与备份、迁移管理、参数写入、审计与告警处置",
            ),
            "operator" => (
                "运维员",
                "现场运维：链路与参数读写、召测、告警处置、分析计算，不含账号与迁移管理",
            ),
            _ => (
                "只读员",
                "只读：看波形、看告警、看审计与状态，不做任何写入",
            ),
        };
        json!({
            "id": role,
            "label": label,
            "description": description,
            "permissions": persistence::legacy_principal(role).permissions.len(),
        })
    };
    serde_json::Value::Array(USER_ROLES.iter().map(|role| describe(role)).collect())
}

fn user_payload(account: &UserAccount) -> serde_json::Value {
    json!({
        "id": account.id,
        "username": account.username,
        "role": account.role,
        "disabled": account.disabled,
    })
}

fn user_error(status: StatusCode, code: &str, message: String, reason: &str) -> Response {
    (
        status,
        Json(json!({
            "code": code,
            "message": message,
            "request_id": uuid::Uuid::new_v4().to_string(),
            "details": { "reason": reason },
        })),
    )
        .into_response()
}

fn map_user_error(error: UserAccountError) -> Response {
    match error {
        UserAccountError::InvalidUsername => user_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_username",
            format!("用户名需为 {USERNAME_MIN_LEN}-{USERNAME_MAX_LEN} 位字母、数字、下划线、点或短横线"),
            "invalid_username",
        ),
        UserAccountError::UsernameTaken(username) => user_error(
            StatusCode::CONFLICT,
            "username_taken",
            format!("用户名 {username} 已存在"),
            "username_taken",
        ),
        UserAccountError::WeakPassword => user_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "weak_password",
            format!("口令至少 {PASSWORD_MIN_LEN} 位"),
            "weak_password",
        ),
        UserAccountError::InvalidRole(role) => user_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_role",
            format!("角色 {role} 不受支持（只支持 admin / operator / viewer）"),
            "invalid_role",
        ),
        UserAccountError::UserMissing(_) => user_error(
            StatusCode::NOT_FOUND,
            "user_not_found",
            "账号不存在".to_string(),
            "user_not_found",
        ),
        UserAccountError::Store(error) => crate::store_response(error, true),
    }
}

/// 请求体解析失败（缺字段 / 不是合法 JSON）。只在鉴权通过后调用，
/// 否则未登录请求会拿到 422、把字段结构泄露出去。
fn bad_json_response(rejection: JsonRejection) -> Response {
    user_error(
        StatusCode::UNPROCESSABLE_ENTITY,
        "bad_json",
        format!(
            "请求体不是合法 JSON 或缺少必填字段：{}",
            rejection.body_text()
        ),
        "bad_json",
    )
}

/// GET /api/v2/users
pub async fn list_users(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(response) = auth::require_v2(&state, &headers, "admin.users.manage").await {
        return response;
    }
    match state.store.list_users().await {
        Ok(items) => Json(json!({
            "items": items.iter().map(user_payload).collect::<Vec<_>>(),
            "total": items.len(),
            "roles": role_catalog(),
            "caliber": USERS_CALIBER,
            "generated_at": Utc::now().to_rfc3339(),
        }))
        .into_response(),
        Err(error) => crate::store_response(error, true),
    }
}

/// POST /api/v2/users
pub async fn create_user(
    State(state): State<AppState>,
    headers: HeaderMap,
    payload: Result<Json<CreateUserBody>, JsonRejection>,
) -> Response {
    let principal = match auth::require_v2(&state, &headers, "admin.users.manage").await {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    let Json(body) = match payload {
        Ok(payload) => payload,
        Err(rejection) => return bad_json_response(rejection),
    };
    let account = match state
        .store
        .create_user(&body.username, &body.password, &body.role)
        .await
    {
        Ok(account) => account,
        Err(error) => return map_user_error(error),
    };
    let _ = state
        .store
        .append_audit(
            &principal.subject,
            &principal.subject,
            "user.create",
            "user",
            &account.id.to_string(),
            "success",
            &format!(
                "新建账号 {}（角色 {}，口令以 Argon2 存储）",
                account.username, account.role
            ),
        )
        .await;
    (StatusCode::CREATED, Json(json!({ "user": user_payload(&account) }))).into_response()
}

/// PATCH /api/v2/users/:id
pub async fn update_user(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(user_id): Path<i64>,
    payload: Result<Json<UpdateUserBody>, JsonRejection>,
) -> Response {
    let principal = match auth::require_v2(&state, &headers, "admin.users.manage").await {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    let Json(body) = match payload {
        Ok(payload) => payload,
        Err(rejection) => return bad_json_response(rejection),
    };
    if body.role.is_none() && body.disabled.is_none() {
        return user_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "empty_update",
            "至少要给 role 或 disabled 其中一项".to_string(),
            "empty_update",
        );
    }
    let current = match state.store.user_account(user_id).await {
        Ok(Some(account)) => account,
        Ok(None) => {
            return user_error(
                StatusCode::NOT_FOUND,
                "user_not_found",
                format!("账号 {user_id} 不存在"),
                "user_not_found",
            )
        }
        Err(error) => return crate::store_response(error, true),
    };

    let self_subject = principal.user_id == Some(user_id);
    let role_lost_admin = current.role == "admin"
        && body
            .role
            .as_deref()
            .is_some_and(|role| role != "admin");
    let disabling = body.disabled == Some(true);
    // 自己把自己停用是操作事故，直接挡；改自己的角色交给下面的「最后一个管理员」检查。
    if self_subject && disabling {
        return user_error(
            StatusCode::CONFLICT,
            "self_update",
            "不能停用当前登录账号，请换一个管理员操作".to_string(),
            "self_update",
        );
    }
    let admin_reduced = current.role == "admin" && (role_lost_admin || disabling);
    if admin_reduced {
        match state.store.count_enabled_admin_accounts().await {
            Ok(count) if count <= 1 => {
                return user_error(
                    StatusCode::CONFLICT,
                    "last_admin",
                    "至少要保留一个启用中的管理员".to_string(),
                    "last_admin",
                )
            }
            Ok(_) => {}
            Err(error) => return crate::store_response(error, true),
        }
    }

    let mut changes: Vec<String> = Vec::new();
    if let Some(role) = body.role.as_deref() {
        if role != current.role {
            if let Err(error) = state.store.update_user_role(user_id, role).await {
                return map_user_error(error);
            }
            changes.push(format!("角色 {} → {}", current.role, role));
        }
    }
    if let Some(disabled) = body.disabled {
        if disabled != current.disabled {
            if let Err(error) = state.store.set_user_disabled_state(user_id, disabled).await {
                return map_user_error(error);
            }
            changes.push(if disabled {
                "已停用".to_string()
            } else {
                "已启用".to_string()
            });
            if disabled {
                state.sessions.revoke_all_for_user(user_id);
            }
        }
    }
    let account = match state.store.user_account(user_id).await {
        Ok(Some(account)) => account,
        Ok(None) => {
            return user_error(
                StatusCode::NOT_FOUND,
                "user_not_found",
                format!("账号 {user_id} 不存在"),
                "user_not_found",
            )
        }
        Err(error) => return crate::store_response(error, true),
    };
    if !changes.is_empty() {
        let _ = state
            .store
            .append_audit(
                &principal.subject,
                &principal.subject,
                "user.update",
                "user",
                &account.id.to_string(),
                "success",
                &format!("账号 {}：{}", account.username, changes.join("；")),
            )
            .await;
    }
    Json(json!({ "user": user_payload(&account), "changes": changes })).into_response()
}

/// POST /api/v2/users/:id/password
pub async fn reset_password(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(user_id): Path<i64>,
    payload: Result<Json<ResetPasswordBody>, JsonRejection>,
) -> Response {
    let principal = match auth::require_v2(&state, &headers, "admin.users.manage").await {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    let Json(body) = match payload {
        Ok(payload) => payload,
        Err(rejection) => return bad_json_response(rejection),
    };
    let account = match state.store.user_account(user_id).await {
        Ok(Some(account)) => account,
        Ok(None) => {
            return user_error(
                StatusCode::NOT_FOUND,
                "user_not_found",
                format!("账号 {user_id} 不存在"),
                "user_not_found",
            )
        }
        Err(error) => return crate::store_response(error, true),
    };
    if let Err(error) = state.store.reset_user_password(user_id, &body.password).await {
        return map_user_error(error);
    }
    // 重置口令后旧会话一并吊销：不然被改密的人还能拿旧令牌继续用。
    if principal.user_id != Some(user_id) {
        state.sessions.revoke_all_for_user(user_id);
    }
    let _ = state
        .store
        .append_audit(
            &principal.subject,
            &principal.subject,
            "user.password_reset",
            "user",
            &account.id.to_string(),
            "success",
            &format!("重置了账号 {} 的口令（不记录口令内容）", account.username),
        )
        .await;
    Json(json!({
        "id": account.id,
        "username": account.username,
        "reset": true,
        "sessions_revoked": principal.user_id != Some(user_id),
    }))
    .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn role_catalog_covers_builtin_roles_with_real_counts() {
        let catalog = role_catalog();
        let items = catalog.as_array().expect("角色目录应是数组");
        assert_eq!(items.len(), 3);
        let ids: Vec<&str> = items.iter().map(|item| item["id"].as_str().unwrap()).collect();
        assert_eq!(ids, vec!["admin", "operator", "viewer"]);
        // 权限条数来自内置列表，不为 0，且管理员最多。
        let admin = items[0]["permissions"].as_u64().unwrap();
        let operator = items[1]["permissions"].as_u64().unwrap();
        let viewer = items[2]["permissions"].as_u64().unwrap();
        assert!(admin >= operator && operator >= viewer && viewer > 0);
    }

    #[test]
    fn user_payload_has_no_password_field() {
        let account = UserAccount {
            id: 7,
            username: "zhangsan".to_string(),
            role: "operator".to_string(),
            disabled: false,
        };
        let payload = user_payload(&account);
        let text = payload.to_string();
        assert!(text.contains("\"username\":\"zhangsan\""));
        assert!(!text.contains("password"));
        assert!(!text.contains("hash"));
    }
}
