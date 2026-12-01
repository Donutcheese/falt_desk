//! docx 段 48：未完成配对组包的故障数据在 24 小时后弹出 FIFO。
//!
//! 这里的「FIFO」是「等待配对」这一层语义：波形已经入库（`waves`），但没等到同线路同时间窗的
//! 对端波形，因此进不了组包。超时后由本模块把这类波形从等待队列里弹出去、留痕备查，
//! 并且允许人工重新入队。
//!
//! 两条驱动路径：
//! - 后台定时任务（默认每 10 分钟扫一次，TTL 默认 24 小时），进程起来先等满一个间隔再扫；
//! - 运维手动触发 `POST /api/v2/packets/pairing-evictions`，用来补扫或验证。

use std::time::Duration;

/// docx 段 48 的默认 TTL：24 小时。
const DEFAULT_TTL_SECONDS: i64 = 86_400;

/// 默认扫描间隔：10 分钟。TTL 是 24 小时，扫得勤一点只是让清退更及时。
const DEFAULT_SWEEP_SECONDS: u64 = 600;

/// 环境变量：配对等待 TTL（秒）。
const TTL_ENV: &str = "FAULT_PLATFORM_PAIRING_TTL_SECONDS";

/// 环境变量：扫描间隔（秒），0 表示关闭定时任务。
const SWEEP_ENV: &str = "FAULT_PLATFORM_PAIRING_SWEEP_SECONDS";

/// 生效的配对等待 TTL（秒）。
pub fn configured_ttl_seconds() -> i64 {
    std::env::var(TTL_ENV)
        .ok()
        .and_then(|value| value.trim().parse::<i64>().ok())
        .filter(|value| *value >= 60)
        .unwrap_or(DEFAULT_TTL_SECONDS)
}

fn configured_sweep_interval() -> Option<Duration> {
    let seconds = std::env::var(SWEEP_ENV)
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_SWEEP_SECONDS);
    if seconds == 0 {
        None
    } else {
        Some(Duration::from_secs(seconds))
    }
}

/// 供接口展示：扫描间隔秒数，0 表示定时任务关闭。
pub fn configured_sweep_interval_seconds() -> u64 {
    configured_sweep_interval()
        .map(|interval| interval.as_secs())
        .unwrap_or(0)
}

/// 启动配对超时清退循环。失败只记日志，不影响接口可用性。
pub fn spawn_pairing_eviction(state: crate::AppState) {
    let Some(interval) = configured_sweep_interval() else {
        tracing::info!("配对超时清退定时任务已关闭（{SWEEP_ENV}=0）");
        return;
    };
    let ttl = configured_ttl_seconds();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(interval).await;
            let Ok(targets) = crate::database_context::list_ready_business(&state).await else {
                tracing::warn!("配对清退无法读取就绪地区");
                continue;
            };
            for target in targets {
            let Ok(lease) = crate::database_context::checkout_business(&state, &target).await else {
                tracing::warn!(database_id = %target.database_id, "配对清退借出地区失败，继续其他地区");
                continue;
            };
            match lease.evict_stale_pairing_waves(ttl, 2_000).await {
                Ok(outcome) => {
                    let evicted = outcome["evicted"].as_i64().unwrap_or(0);
                    if evicted > 0 {
                        tracing::info!(evicted, ttl, "配对超时清退完成");
                    }
                }
                Err(error) => tracing::warn!(error = %error, "配对超时清退失败"),
            }
            }
        }
    });
}

/// 台账口径说明，随接口一起下发，避免前端自己编一套说法。
pub const EVICTION_CALIBER: &str = "只清退「等不到对端波形」的等待项：已组包（pack_status=packed）\
    的波形不动，波形本体也不删除，清退只把 pack_status 置为 expired 并写一条留痕；\
    TTL 按采集端 received_at 起算，默认 24 小时；重新入队后该波形会回到等待队列，下次组包可再次参与。";
