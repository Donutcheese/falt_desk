//! 需求①（工业级稳定性）：任务表 `jobs` 的历史清理。
//!
//! docx 段 236 的保留策略覆盖冷数据表与审计日志，但没管任务表：单端测距、波形导入、故障归档、
//! 诊断每跑一次都会留一行 `jobs`，长期运行会把在线库撑大，最终拖慢 `jobs` 上的查询与备份。
//! 这里按固定间隔删「已经结束且够老」的任务行，运行中的任务一律不动。
//!
//! 口径：
//! - 只删 `succeeded` / `failed` / `cancelled`；`queued` / `running` 保留（正在跑的任务不能被清）。
//! - 保留天数默认 30 天，`FAULT_PLATFORM_JOBS_RETENTION_DAYS=0` 显式关闭清理。
//! - 每轮清理写一条审计 `action = system.job_retention`，让「什么时候清了多少」可追溯。

use std::sync::atomic::{AtomicU64, Ordering};

use chrono::{Duration, Utc};
use tracing::{info, warn};

use crate::AppState;

/// 保留天数环境变量。
pub const JOBS_RETENTION_ENV: &str = "FAULT_PLATFORM_JOBS_RETENTION_DAYS";
/// 清理间隔环境变量（秒）。
pub const JOBS_SWEEP_ENV: &str = "FAULT_PLATFORM_JOBS_SWEEP_SECONDS";
/// 默认保留 30 天。
pub const DEFAULT_RETENTION_DAYS: i64 = 30;
pub const MIN_RETENTION_DAYS: i64 = 1;
pub const MAX_RETENTION_DAYS: i64 = 3_650;
/// 默认每小时扫一次。
pub const DEFAULT_SWEEP_SECONDS: i64 = 3_600;
pub const MIN_SWEEP_SECONDS: i64 = 60;
pub const MAX_SWEEP_SECONDS: i64 = 86_400;

/// 口径文案：给运维面板与文档引用，说明「删谁、留谁、多久」。
pub const JOBS_RETENTION_CALIBER: &str = "任务表按保留天数自动清理已结束的任务（succeeded / failed / cancelled），运行中的任务一律保留；默认保留 30 天，可设 FAULT_PLATFORM_JOBS_RETENTION_DAYS 调整，设 0 关闭。每轮清理写一条审计 action=system.job_retention。";

/// 进程内累计清理条数（给指标与面板看）。
static PRUNED_TOTAL: AtomicU64 = AtomicU64::new(0);

/// 进程启动以来清理掉的历史任务行数。
pub fn pruned_total() -> u64 {
    PRUNED_TOTAL.load(Ordering::Relaxed)
}

/// 解析清理配置：保留天数（`None` = 关闭）与扫描间隔。
pub fn resolve_job_retention(
    days: Option<&str>,
    sweep_seconds: Option<&str>,
) -> (Option<i64>, i64, Vec<String>) {
    let mut warnings = Vec::new();
    let days = match parse_int(
        JOBS_RETENTION_ENV,
        days,
        MIN_RETENTION_DAYS,
        MAX_RETENTION_DAYS,
        DEFAULT_RETENTION_DAYS,
        &mut warnings,
    ) {
        0 => None,
        value => Some(value),
    };
    let sweep = parse_int(
        JOBS_SWEEP_ENV,
        sweep_seconds,
        MIN_SWEEP_SECONDS,
        MAX_SWEEP_SECONDS,
        DEFAULT_SWEEP_SECONDS,
        &mut warnings,
    );
    (days, sweep, warnings)
}

fn parse_int(
    name: &str,
    raw: Option<&str>,
    min: i64,
    max: i64,
    default: i64,
    warnings: &mut Vec<String>,
) -> i64 {
    let Some(text) = raw.map(str::trim).filter(|text| !text.is_empty()) else {
        return default;
    };
    match text.parse::<i64>() {
        // 0 是「关闭」的显式写法，不能当越界回落。
        Ok(0) => 0,
        Ok(value) if (min..=max).contains(&value) => value,
        Ok(value) => {
            warnings.push(format!("{name}={value} 超出 {min}..={max}，已回落默认 {default}"));
            default
        }
        Err(_) => {
            warnings.push(format!("{name}={text} 不是整数，已回落默认 {default}"));
            default
        }
    }
}

/// 扫一轮：删掉早于 `days` 天前创建的已结束任务，返回删除行数。
pub async fn sweep_once(state: &AppState, days: i64) -> Result<u64, String> {
    let cutoff = (Utc::now() - Duration::days(days)).to_rfc3339();
    let targets = crate::database_context::list_ready_business(state)
        .await
        .map_err(|error| format!("任务表清理无法读取就绪地区：{error}"))?;
    let mut removed = 0u64;
    for target in &targets {
        let lease = match crate::database_context::checkout_business(state, target).await {
            Ok(lease) => lease,
            Err(error) => {
                warn!(database_id = %target.database_id, "{error}");
                continue;
            }
        };
        match lease.prune_finished_jobs(&cutoff).await {
            Ok(count) => removed += count,
            Err(error) => warn!(database_id = %target.database_id, "任务表清理失败：{error}"),
        }
    }
    if removed == 0 {
        return Ok(0);
    }
    PRUNED_TOTAL.fetch_add(removed, Ordering::Relaxed);
    info!("已清理 {removed} 条早于 {cutoff} 的历史任务（保留 {days} 天）");
    if let Err(error) = state
        .store
        .append_audit(
            "system",
            "任务清理",
            "system.job_retention",
            "job",
            "prune",
            "succeeded",
            &format!("清理了 {removed} 条早于 {cutoff} 的已结束任务（保留 {days} 天）"),
        )
        .await
    {
        warn!("任务清理写审计失败：{error}");
    }
    Ok(removed)
}

/// 启动后台清理任务；`FAULT_PLATFORM_JOBS_RETENTION_DAYS=0` 时不启动。
pub fn spawn_job_retention(state: AppState) {
    let days_env = std::env::var(JOBS_RETENTION_ENV).ok();
    let sweep_env = std::env::var(JOBS_SWEEP_ENV).ok();
    let (days, sweep, warnings) = resolve_job_retention(days_env.as_deref(), sweep_env.as_deref());
    for warning in warnings {
        warn!("{warning}");
    }
    let Some(days) = days else {
        info!("任务表清理已关闭（{JOBS_RETENTION_ENV}=0）");
        return;
    };
    info!("任务表清理已启动：保留 {days} 天，每 {sweep} 秒扫一次");
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(std::time::Duration::from_secs(sweep.max(1) as u64));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // 第一拍立即返回：启动后先扫一次，避免重启频繁时一直不清理。
        loop {
            ticker.tick().await;
            if let Err(error) = sweep_once(&state, days).await {
                warn!("{error}");
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 缺省保留三十天且每小时扫一次() {
        let (days, sweep, warnings) = resolve_job_retention(None, None);
        assert_eq!(days, Some(DEFAULT_RETENTION_DAYS));
        assert_eq!(sweep, DEFAULT_SWEEP_SECONDS);
        assert!(warnings.is_empty());
    }

    #[test]
    fn 零表示关闭清理() {
        let (days, _, warnings) = resolve_job_retention(Some("0"), None);
        assert_eq!(days, None);
        assert!(warnings.is_empty(), "0 是显式关闭，不该有回落告警：{warnings:?}");
    }

    #[test]
    fn 越界与非法值一律回落默认并记来源() {
        let (days, sweep, warnings) = resolve_job_retention(Some("9999"), Some("5"));
        assert_eq!(days, Some(DEFAULT_RETENTION_DAYS));
        assert_eq!(sweep, DEFAULT_SWEEP_SECONDS);
        assert_eq!(warnings.len(), 2);
        assert!(warnings[0].contains(JOBS_RETENTION_ENV), "{warnings:?}");
        assert!(warnings[1].contains(JOBS_SWEEP_ENV), "{warnings:?}");

        let (days, _, warnings) = resolve_job_retention(Some("abc"), Some(""));
        assert_eq!(days, Some(DEFAULT_RETENTION_DAYS));
        assert_eq!(warnings.len(), 1);
    }

    #[test]
    fn 边界值直接采用() {
        let (days, sweep, warnings) = resolve_job_retention(Some("1"), Some("60"));
        assert_eq!(days, Some(1));
        assert_eq!(sweep, 60);
        assert!(warnings.is_empty());

        let (days, sweep, _) = resolve_job_retention(Some("3650"), Some("86400"));
        assert_eq!(days, Some(3650));
        assert_eq!(sweep, 86_400);
    }
}
