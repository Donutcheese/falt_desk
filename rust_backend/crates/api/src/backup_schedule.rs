//! docx 段 242「数据库定期自动备份」：按固定间隔在后台创建数据库备份，并按保留份数清理旧备份。
//!
//! 备份本身复用 `Store::backup_to`（SQLite 走 `VACUUM INTO`，MariaDB 走逻辑快照），
//! 本模块只负责「什么时候备份」「备份完怎么校验」「保留多少份」这三件事：
//!
//! - 定时：默认每 24 小时一次，`FAULT_PLATFORM_BACKUP_INTERVAL_SECONDS=0` 关闭；
//! - 校验：每轮备份成功后立刻重读文件重算 sha256，与登记的 digest 比对；
//! - 保留：默认留 7 份，超出部分连文件一起删除（`FAULT_PLATFORM_BACKUP_RETAIN`）。
//!
//! 定时任务失败只写日志与任务记录，不 panic、不影响接口可用性。

use std::path::{Path, PathBuf};
use std::time::Duration;

use axum::extract::{Path as AxumPath, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use persistence::Store;
use serde_json::{json, Value};

use crate::{require_v2, store_response, v2, AppState};

/// 默认备份间隔：24 小时。
const DEFAULT_INTERVAL_SECONDS: u64 = 86_400;

/// 默认保留份数。
const DEFAULT_RETAIN: i64 = 7;

/// 环境变量：备份间隔（秒），0 表示关闭定时备份。
const INTERVAL_ENV: &str = "FAULT_PLATFORM_BACKUP_INTERVAL_SECONDS";

/// 环境变量：保留份数。
const RETAIN_ENV: &str = "FAULT_PLATFORM_BACKUP_RETAIN";

/// 台账口径：随接口下发，避免前端自己编一套说法。
pub const SCHEDULE_CALIBER: &str = "定时备份按固定间隔在后台创建数据库备份，每轮成功后立刻校验 digest 并按保留份数\
     清理更旧的备份；间隔为 0 表示定时备份已关闭，只能手动创建；保留份数取 1–365，清理只针对备份目录里的备份文件。";

/// 生效的备份间隔（秒），0 表示关闭。
pub fn configured_interval_seconds() -> u64 {
    std::env::var(INTERVAL_ENV)
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_INTERVAL_SECONDS)
}

/// 生效的保留份数。
pub fn configured_retain() -> i64 {
    std::env::var(RETAIN_ENV)
        .ok()
        .and_then(|value| value.trim().parse::<i64>().ok())
        .map(|value| value.clamp(1, 365))
        .unwrap_or(DEFAULT_RETAIN)
}

fn configured_interval() -> Option<Duration> {
    match configured_interval_seconds() {
        0 => None,
        seconds => Some(Duration::from_secs(seconds)),
    }
}

/// 备份目录：与手动备份保持一致（日志目录的兄弟目录 `backups`）。
pub fn backup_directory(state: &AppState) -> PathBuf {
    state
        .platform_log
        .logs_dir()
        .parent()
        .expect("数据目录")
        .join("backups")
}

/// 执行一轮备份：建任务 → 备份 → 校验 → 清理旧备份 → 收尾任务与审计。
///
/// 返回本轮结果（同时写进任务记录的 `result_json`），供日志与接口查看。
pub async fn run_backup_round(store: &Store, directory: &Path, actor: &str) -> Value {
    let retain = configured_retain();
    let request = json!({"trigger": "schedule", "retain": retain});
    let job = match store
        .create_job("backup", &request, None, None, "queued")
        .await
    {
        Ok(job) => job,
        Err(error) => {
            tracing::warn!(error = %error, "定时备份任务创建失败");
            return json!({"ok": false, "code": "job_create_failed", "message": "定时备份任务创建失败"});
        }
    };
    let (status, payload) = match store.backup_to(directory).await {
        Ok((backup_id, digest)) => {
            let verify = store.verify_backup(&backup_id).await.ok().flatten();
            let verified = verify
                .as_ref()
                .and_then(|value| value.get("ok"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let pruned = store.prune_backups(retain).await.ok();
            let removed = pruned
                .as_ref()
                .and_then(|value| value.get("removed"))
                .and_then(Value::as_i64)
                .unwrap_or(0);
            (
                "succeeded",
                json!({
                    "ok": true,
                    "trigger": "schedule",
                    "backup_id": backup_id,
                    "digest": digest,
                    "verified": verified,
                    "verify": verify,
                    "retain": retain,
                    "pruned": pruned,
                    "removed": removed,
                }),
            )
        }
        Err(error) => {
            let code = crate::migrations::backup_failure_code(&error);
            (
                "failed",
                json!({"ok": false, "trigger": "schedule", "code": code, "message": "定时备份失败"}),
            )
        }
    };
    let _ = store.finish_maintenance_job(&job, status, &payload).await;
    let detail = if status == "succeeded" {
        format!(
            "定时备份完成：任务 {job}，备份 {}，校验 {}，清理 {} 份旧备份",
            payload["backup_id"].as_str().unwrap_or("—"),
            if payload["verified"].as_bool().unwrap_or(false) {
                "通过"
            } else {
                "未通过"
            },
            payload["removed"].as_i64().unwrap_or(0),
        )
    } else {
        format!(
            "定时备份失败：任务 {job}，错误码 {}",
            payload["code"].as_str().unwrap_or("backup_failed")
        )
    };
    let _ = store
        .append_audit(
            actor,
            actor,
            "admin.backup.schedule",
            "backup",
            &job,
            if status == "succeeded" {
                "success"
            } else {
                "failure"
            },
            &detail,
        )
        .await;
    payload
}

/// 启动定时备份循环。进程起来先等满一个间隔再备份，避免与启动期迁移抢资源。
pub fn spawn_backup_schedule(store: Store, directory: PathBuf) {
    let Some(interval) = configured_interval() else {
        tracing::info!("定时备份已关闭（{INTERVAL_ENV}=0）");
        return;
    };
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(interval).await;
            let outcome = run_backup_round(&store, &directory, "system:backup-scheduler").await;
            if outcome["ok"].as_bool() == Some(false) {
                tracing::warn!(%outcome, "定时备份失败");
            } else {
                tracing::info!(%outcome, "定时备份完成");
            }
        }
    });
}

/// `GET /api/v2/admin/backups/schedule`：定时备份配置与最近几次运行结果。
pub async fn schedule_view(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(response) = require_v2(&state, &headers, "admin.backups.read").await {
        return response;
    }
    let jobs = match state.store.latest_backup_jobs(5).await {
        Ok(value) => value,
        Err(error) => return store_response(error, true),
    };
    let interval = configured_interval_seconds();
    let retain = configured_retain();
    Json(json!({
        "enabled": interval > 0,
        "interval_seconds": interval,
        "retain": retain,
        "caliber": SCHEDULE_CALIBER,
        "recent_runs": jobs["records"].clone(),
        "recent_total": jobs["total"].clone(),
    }))
    .into_response()
}

/// `POST /api/v2/admin/backups/prune`：手动按保留份数清理旧备份。
pub async fn prune_backups_center(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Option<Json<PruneBody>>,
) -> Response {
    let principal = match require_v2(&state, &headers, "admin.backups.write").await {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    let keep = body
        .and_then(|Json(body)| body.keep)
        .unwrap_or_else(configured_retain);
    if !(1..=365).contains(&keep) {
        return v2(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_keep",
            &format!("keep 必须在 [1, 365] 之间，收到 {keep}"),
        );
    }
    match state.store.prune_backups(keep).await {
        Ok(outcome) => {
            let removed = outcome["removed"].as_i64().unwrap_or(0);
            let _ = state
                .store
                .append_audit(
                    &principal.subject,
                    &principal.subject,
                    "admin.backup.prune",
                    "backup",
                    "retention",
                    "success",
                    &format!("按保留份数清理旧备份：保留 {keep} 份，删除 {removed} 份"),
                )
                .await;
            Json(outcome).into_response()
        }
        Err(error) => store_response(error, true),
    }
}

/// `GET /api/v2/admin/backups/:backup_id/verify`：重读备份文件校验 digest。
pub async fn verify_backup_center(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(backup_id): AxumPath<String>,
) -> Response {
    if let Err(response) = require_v2(&state, &headers, "admin.backups.read").await {
        return response;
    }
    match state.store.verify_backup(&backup_id).await {
        Ok(Some(report)) => Json(report).into_response(),
        Ok(None) => v2(
            StatusCode::NOT_FOUND,
            "backup_not_found",
            &format!("没有找到该备份记录：{backup_id}"),
        ),
        Err(error) => store_response(error, true),
    }
}

#[derive(Debug, serde::Deserialize)]
pub struct PruneBody {
    #[serde(default)]
    keep: Option<i64>,
}
