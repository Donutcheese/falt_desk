//! 管理迁移路由；目标路径与存储错误不回显给客户端。
use crate::{require_v2, v2, AppState};
use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde_json::{json, Value};

fn failure(error: persistence::MigrationError) -> Response {
    let status = match error.code() {
        "store" => StatusCode::SERVICE_UNAVAILABLE,
        "migration_invalid" | "backup_required" | "idempotency_invalid" => {
            StatusCode::UNPROCESSABLE_ENTITY
        }
        _ => StatusCode::CONFLICT,
    };
    let mut body = json!({"code":error.code(),"message":"迁移请求未执行，请检查预览、备份及目标条件","request_id":uuid::Uuid::new_v4().to_string()});
    if let Some(rule) = error.rule() {
        body["details"] = json!({"field":"target","rule":rule});
    }
    (status, Json(body)).into_response()
}
pub async fn preview(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let principal = match require_v2(&state, &headers, "admin.migrations.manage").await {
        Ok(value) => value,
        Err(response) => return response,
    };
    if body.get("dry_run") != Some(&json!(true)) {
        return v2(
            StatusCode::UNPROCESSABLE_ENTITY,
            "migration_invalid",
            "预览必须指定 dry_run=true",
        );
    }
    match state.store.preview_migration(&principal.subject).await {
        Ok(value) => Json(value).into_response(),
        Err(error) => failure(error),
    }
}
pub async fn execute(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let principal = match require_v2(&state, &headers, "admin.migrations.manage").await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let key = headers
        .get("idempotency-key")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    let root = state
        .platform_log
        .logs_dir()
        .parent()
        .expect("日志具有数据目录");
    match state
        .store
        .execute_migration(&principal.subject, &body, key, root)
        .await
    {
        Ok(job_id) => (StatusCode::ACCEPTED, Json(json!({"job_id":job_id}))).into_response(),
        Err(error) => failure(error),
    }
}
pub async fn cleanup(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let principal = match require_v2(&state, &headers, "admin.migrations.manage").await {
        Ok(value) => value,
        Err(response) => return response,
    };
    match state
        .store
        .cleanup_migration(
            &principal.subject,
            body.get("preview_id").and_then(Value::as_str),
        )
        .await
    {
        Ok(count) => {
            if state
                .store
                .append_audit(
                    &principal.subject,
                    &principal.subject,
                    "migration.cleanup",
                    "migration",
                    "preview",
                    "success",
                    "仅释放预览，保留全部备份与源表",
                )
                .await
                .is_err()
            {
                return v2(StatusCode::SERVICE_UNAVAILABLE, "store", "清理审计写入失败");
            }
            Json(json!({"removed_previews":count,"backups_retained":true})).into_response()
        }
        Err(error) => failure(error),
    }
}
pub async fn backups(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(response) = require_v2(&state, &headers, "admin.backups.read").await {
        return response;
    }
    match state.store.list_backups().await {
        Ok(value) => Json(value).into_response(),
        Err(_) => v2(StatusCode::SERVICE_UNAVAILABLE, "store", "备份列表读取失败"),
    }
}
pub async fn create_backup(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let principal = match require_v2(&state, &headers, "admin.backups.write").await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let request = json!({"subject":principal.subject});
    let job = match state
        .store
        .create_job("backup", &request, None, None, "queued")
        .await
    {
        Ok(job) => job,
        Err(_) => return v2(StatusCode::SERVICE_UNAVAILABLE, "store", "备份任务创建失败"),
    };
    let id = job.clone();
    let directory = state
        .platform_log
        .logs_dir()
        .parent()
        .expect("数据目录")
        .join("backups");
    tokio::spawn(async move {
        let result = state.store.backup_to(&directory).await;
        let (status, payload) = match result {
            Ok((backup_id, digest)) => {
                ("succeeded", json!({"backup_id":backup_id,"digest":digest}))
            }
            Err(error) => (
                "failed",
                json!({"code":backup_failure_code(&error),"message":"备份失败"}),
            ),
        };
        let _ = state
            .store
            .finish_maintenance_job(&id, status, &payload)
            .await;
    });
    (StatusCode::ACCEPTED, Json(json!({"job_id":job}))).into_response()
}

pub(crate) fn backup_failure_code(error: &persistence::StoreError) -> &'static str {
    fn disk_full(error: &std::io::Error) -> bool {
        #[cfg(windows)]
        {
            matches!(error.raw_os_error(), Some(39 | 112))
        }
        #[cfg(not(windows))]
        {
            error.raw_os_error() == Some(28)
        }
    }
    let full = match error {
        persistence::StoreError::Io(error) => disk_full(error),
        persistence::StoreError::Sql(sqlx_error) => match sqlx_error.as_database_error() {
            Some(error) => matches!(error.code().as_deref(), Some("13" | "1021" | "1114")),
            None => false,
        },
        _ => false,
    };
    if full {
        "storage_full"
    } else {
        "backup_failed"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn backup_disk_full_keeps_contract_error_code() {
        #[cfg(windows)]
        let code = 112;
        #[cfg(not(windows))]
        let code = 28;
        let error = persistence::StoreError::Io(std::io::Error::from_raw_os_error(code));
        assert_eq!(backup_failure_code(&error), "storage_full");
        assert_eq!(
            backup_failure_code(&persistence::StoreError::Io(std::io::Error::from(
                std::io::ErrorKind::PermissionDenied
            ))),
            "backup_failed"
        );
    }
}
