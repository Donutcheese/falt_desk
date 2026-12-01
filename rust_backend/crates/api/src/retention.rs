//! 事件表保留清理的后台任务。
//!
//! 契约（`contracts/openapi-v2.yaml` `/api/v2/events`）要求至少保留 10000 条、至少 24 小时；
//! 这两条是**下限**，不是删除阈值。清理不会删除近期事件，也不会把刚上线的少量事件清空。
//! 被清掉的游标会让客户端在下次续订时按契约收到 `resync_required(cursor_expired)`。

use std::time::Duration;

use crate::AppState;

/// 默认保留时长（小时），可用 `FAULT_PLATFORM_EVENT_RETENTION_HOURS` 覆盖。
const DEFAULT_RETAIN_HOURS: i64 = 24;
/// 默认至少保留条数，可用 `FAULT_PLATFORM_EVENT_RETENTION_MIN_EVENTS` 覆盖。
const DEFAULT_RETAIN_MIN_EVENTS: i64 = 10_000;
/// 清理间隔：10 分钟足够追上写入速度，又不会频繁扫表。
const SWEEP_INTERVAL: Duration = Duration::from_secs(600);

fn configured_retention() -> (i64, i64) {
    let hours = std::env::var("FAULT_PLATFORM_EVENT_RETENTION_HOURS")
        .ok()
        .and_then(|value| value.parse::<i64>().ok())
        .filter(|value| *value >= 0)
        .unwrap_or(DEFAULT_RETAIN_HOURS);
    let minimum = std::env::var("FAULT_PLATFORM_EVENT_RETENTION_MIN_EVENTS")
        .ok()
        .and_then(|value| value.parse::<i64>().ok())
        .filter(|value| *value >= 0)
        .unwrap_or(DEFAULT_RETAIN_MIN_EVENTS);
    (hours, minimum)
}

/// 启动后台清理循环。失败只记日志，不影响服务可用性。
pub fn spawn_event_retention(state: AppState) {
    let (hours, minimum) = configured_retention();
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(SWEEP_INTERVAL);
        loop {
            ticker.tick().await;
            let Ok(targets) = crate::database_context::list_ready_business(&state).await else {
                tracing::warn!("事件保留清理无法读取就绪地区");
                continue;
            };
            for target in targets {
            let Ok(lease) = crate::database_context::checkout_business(&state, &target).await else {
                tracing::warn!(database_id = %target.database_id, "事件保留清理借出地区失败，继续其他地区");
                continue;
            };
            match lease.trim_events(hours, minimum).await {
                Ok(0) => {}
                Ok(deleted) => {
                    tracing::info!(deleted, hours, minimum, "事件保留清理完成");
                }
                Err(error) => tracing::warn!(error = %error, "事件保留清理失败"),
            }
            }
        }
    });
}

/// 冷归档默认间隔（秒），可用 `FAULT_PLATFORM_ARCHIVE_INTERVAL_SECONDS` 覆盖；0 表示关闭定时任务。
const DEFAULT_ARCHIVE_INTERVAL_SECONDS: u64 = 86_400;

fn configured_archive_interval() -> Option<Duration> {
    let seconds = std::env::var("FAULT_PLATFORM_ARCHIVE_INTERVAL_SECONDS")
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_ARCHIVE_INTERVAL_SECONDS);
    if seconds == 0 {
        None
    } else {
        Some(Duration::from_secs(seconds))
    }
}

/// 供接口展示：当前冷归档间隔秒数，0 表示定时任务关闭。
pub fn configured_archive_interval_seconds() -> u64 {
    configured_archive_interval()
        .map(|interval| interval.as_secs())
        .unwrap_or(0)
}

/// docx 段 236：定时把超过热数据保留期的历史行搬进冷归档。
///
/// 第一次扫描要等满一个间隔才执行：进程重启不应该立刻动数据，给运维留出观察窗口；
/// 需要马上归档时用 `POST /api/v2/retention/run` 手动触发。
pub fn spawn_cold_archive_sweep(state: AppState) {
    let Some(interval) = configured_archive_interval() else {
        tracing::info!("冷归档定时任务已关闭（FAULT_PLATFORM_ARCHIVE_INTERVAL_SECONDS=0）");
        return;
    };
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(interval).await;
            let Ok(targets) = crate::database_context::list_ready_business(&state).await else {
                tracing::warn!("冷归档无法读取就绪地区");
                continue;
            };
            for target in targets {
            let Ok(lease) = crate::database_context::checkout_business(&state, &target).await else {
                tracing::warn!(database_id = %target.database_id, "冷归档借出地区失败，继续其他地区");
                continue;
            };
            match lease.run_cold_retention(false, "scheduler").await {
                Ok(outcome) => {
                    let archived = outcome["archived_total"].as_i64().unwrap_or(0);
                    if archived > 0 {
                        tracing::info!(archived, "冷归档定时任务完成");
                    }
                }
                Err(error) => tracing::warn!(error = %error, "冷归档定时任务失败"),
            }
            }
        }
    });
}
