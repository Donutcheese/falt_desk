//! docx 817 段 231「系统过载保护」：高并发数据场景下自动限流、排队处理。
//!
//! 口径：
//! - 限流对象是**采集端入库**（`POST /api/v1/internal/waves`）这条最容易被突发流量打满的写入路径；
//! - 并发上限与排队上限都可用环境变量调，默认 8 / 64，现场按机器规格改，不用改代码；
//! - 排队不是无限等：等待超过 `FAULT_PLATFORM_OVERLOAD_WAIT_MS`（默认 2000ms）就拒绝，
//!   避免请求堆积把内存和连接池一起拖死；
//! - 拒绝时返回 429 + `Retry-After`，采集端按该提示退避重传，数据不会丢；
//! - 拒绝事件写审计（10 秒内最多一条），`/api/v1/health` 暴露实时水位，前端状态条可观测。

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{json, Value};
use tokio::sync::Notify;

/// 默认并发上限；采集端单条波形入库主要是 IO + JSON 解析，8 条并发足够吃满单机磁盘。
pub const DEFAULT_MAX_CONCURRENT: usize = 8;
/// 默认排队上限；排队 64 条约等于 64 MB 级内存占用，超过就拒绝。
pub const DEFAULT_MAX_QUEUED: usize = 64;
/// 默认最长排队等待；超过就按过载拒绝，让采集端退避重传。
pub const DEFAULT_WAIT_MS: u64 = 2000;
/// 拒绝审计的最小间隔，避免过载时把审计表写爆。
const AUDIT_THROTTLE: Duration = Duration::from_secs(10);

static ACTIVE: AtomicUsize = AtomicUsize::new(0);
static QUEUED: AtomicUsize = AtomicUsize::new(0);
static ACCEPTED: AtomicU64 = AtomicU64::new(0);
static REJECTED: AtomicU64 = AtomicU64::new(0);
static LAST_REJECTED_AT: OnceLock<Mutex<Option<String>>> = OnceLock::new();
static LAST_AUDITED: OnceLock<Mutex<Option<Instant>>> = OnceLock::new();
static WAKEUP: OnceLock<Arc<Notify>> = OnceLock::new();

fn wakeup() -> &'static Arc<Notify> {
    WAKEUP.get_or_init(|| Arc::new(Notify::new()))
}

fn last_rejected_slot() -> &'static Mutex<Option<String>> {
    LAST_REJECTED_AT.get_or_init(|| Mutex::new(None))
}

fn last_audited_slot() -> &'static Mutex<Option<Instant>> {
    LAST_AUDITED.get_or_init(|| Mutex::new(None))
}

fn env_usize(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|value| value.trim().parse::<usize>().ok())
        .unwrap_or(default)
}

/// 并发上限：`FAULT_PLATFORM_MAX_CONCURRENT_INGEST`，clamp 到 1..=256。
pub fn max_concurrent() -> usize {
    env_usize("FAULT_PLATFORM_MAX_CONCURRENT_INGEST", DEFAULT_MAX_CONCURRENT).clamp(1, 256)
}

/// 排队上限：`FAULT_PLATFORM_MAX_QUEUED_INGEST`，0 表示不排队、满并发即拒绝。
pub fn max_queued() -> usize {
    env_usize("FAULT_PLATFORM_MAX_QUEUED_INGEST", DEFAULT_MAX_QUEUED).min(4096)
}

/// 最长排队等待：`FAULT_PLATFORM_OVERLOAD_WAIT_MS`，clamp 到 1..=60000。
pub fn wait_ms() -> u64 {
    std::env::var("FAULT_PLATFORM_OVERLOAD_WAIT_MS")
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_WAIT_MS)
        .clamp(1, 60_000)
}

/// 触发过载的原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RejectReason {
    /// 排队数已超过上限，直接拒绝。
    QueueFull,
    /// 排队等待超时。
    QueueTimeout,
}

impl RejectReason {
    pub fn code(self) -> &'static str {
        match self {
            RejectReason::QueueFull => "queue_full",
            RejectReason::QueueTimeout => "queue_timeout",
        }
    }

    fn label(self) -> &'static str {
        match self {
            RejectReason::QueueFull => "排队已满",
            RejectReason::QueueTimeout => "排队超时",
        }
    }
}

/// 拒绝时给采集端的建议退避时间。
pub fn retry_after_ms() -> u64 {
    wait_ms().max(200)
}

/// 拿到的并发槽位；drop 时自动归还并唤醒排队者。
#[derive(Debug)]
pub struct Slot {
    _private: (),
}

impl Drop for Slot {
    fn drop(&mut self) {
        ACTIVE.fetch_sub(1, Ordering::SeqCst);
        wakeup().notify_waiters();
    }
}

/// 申请一个入库并发槽位：有空位直接进；没空位排队；排队满或排队超时则拒绝。
pub async fn acquire() -> Result<Slot, RejectReason> {
    let limit = max_concurrent();
    let queue_limit = max_queued();
    let deadline = Instant::now() + Duration::from_millis(wait_ms());
    loop {
        let active = ACTIVE.load(Ordering::SeqCst);
        if active < limit {
            if ACTIVE
                .compare_exchange(active, active + 1, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
            {
                ACCEPTED.fetch_add(1, Ordering::Relaxed);
                return Ok(Slot { _private: () });
            }
            continue;
        }
        let queued = QUEUED.fetch_add(1, Ordering::SeqCst) + 1;
        if queued > queue_limit {
            QUEUED.fetch_sub(1, Ordering::SeqCst);
            reject(RejectReason::QueueFull);
            return Err(RejectReason::QueueFull);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            QUEUED.fetch_sub(1, Ordering::SeqCst);
            reject(RejectReason::QueueTimeout);
            return Err(RejectReason::QueueTimeout);
        }
        let notified = wakeup().notified();
        tokio::pin!(notified);
        let outcome = tokio::time::timeout(remaining, &mut notified).await;
        QUEUED.fetch_sub(1, Ordering::SeqCst);
        if outcome.is_err() {
            reject(RejectReason::QueueTimeout);
            return Err(RejectReason::QueueTimeout);
        }
    }
}

fn reject(reason: RejectReason) {
    REJECTED.fetch_add(1, Ordering::Relaxed);
    if let Ok(mut slot) = last_rejected_slot().lock() {
        *slot = Some(format!("{} {}", chrono::Utc::now().to_rfc3339(), reason.code()));
    }
}

/// 是否该为这次拒绝写审计（10 秒内最多一条）。
pub fn should_audit_rejection() -> bool {
    let Ok(mut slot) = last_audited_slot().lock() else {
        return false;
    };
    let now = Instant::now();
    match *slot {
        Some(last) if now.duration_since(last) < AUDIT_THROTTLE => false,
        _ => {
            *slot = Some(now);
            true
        }
    }
}

/// 拒绝响应：429 + Retry-After，body 里带机器码方便采集端判断。
pub fn rejected_response(reason: RejectReason) -> Response {
    let retry_after = retry_after_ms();
    let body = json!({
        "detail": format!("系统繁忙（{}），已触发过载保护，请稍后重试", reason.label()),
        "code": "overload_rejected",
        "reason": reason.code(),
        "retry_after_ms": retry_after,
        "caliber": "并发与排队上限由 FAULT_PLATFORM_MAX_CONCURRENT_INGEST / FAULT_PLATFORM_MAX_QUEUED_INGEST 控制；被拒绝的波形不会入库，采集端需退避重传。",
    });
    (
        StatusCode::TOO_MANY_REQUESTS,
        [(header::RETRY_AFTER, (retry_after / 1000).max(1).to_string())],
        axum::Json(body),
    )
        .into_response()
}

/// 当前水位；`state` 三档：`normal` / `busy`（并发达到 75%）/ `saturated`（并发打满）。
pub fn snapshot() -> Value {
    let limit = max_concurrent();
    let queue_limit = max_queued();
    let active = ACTIVE.load(Ordering::SeqCst);
    let queued = QUEUED.load(Ordering::SeqCst);
    let busy_line = (limit as f64 * 0.75).ceil() as usize;
    let state = if active >= limit {
        "saturated"
    } else if active >= busy_line.max(1) {
        "busy"
    } else {
        "normal"
    };
    let last_rejected_at = last_rejected_slot()
        .lock()
        .ok()
        .and_then(|slot| slot.clone());
    json!({
        "state": state,
        "limit": limit,
        "queue_limit": queue_limit,
        "wait_ms": wait_ms(),
        "active": active,
        "queued": queued,
        "accepted": ACCEPTED.load(Ordering::Relaxed),
        "rejected": REJECTED.load(Ordering::Relaxed),
        "last_rejected_at": last_rejected_at,
        "caliber": "限流对象为采集端波形入库；并发满 75% 记为 busy，打满记为 saturated；拒绝计数从进程启动累计。",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 环境变量是进程级的，这里串行跑，避免并行测试互相改配置。
    /// 用 async-aware 的锁，因为这几个用例里要跨 await 持有它。
    static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    #[tokio::test]
    async fn saturated_limit_rejects_when_queue_is_full() {
        let _guard = ENV_LOCK.lock().await;
        std::env::set_var("FAULT_PLATFORM_MAX_CONCURRENT_INGEST", "1");
        std::env::set_var("FAULT_PLATFORM_MAX_QUEUED_INGEST", "0");
        std::env::set_var("FAULT_PLATFORM_OVERLOAD_WAIT_MS", "50");
        let first = acquire().await.expect("第一个请求应拿到槽位");
        assert_eq!(snapshot()["state"], "saturated");
        let rejected = acquire().await.unwrap_err();
        assert_eq!(rejected, RejectReason::QueueFull);
        assert!(snapshot()["rejected"].as_u64().unwrap() >= 1);
        drop(first);
        // 槽位归还后能重新拿到。
        let again = acquire().await.expect("释放后应能再次拿到槽位");
        drop(again);
        std::env::remove_var("FAULT_PLATFORM_MAX_CONCURRENT_INGEST");
        std::env::remove_var("FAULT_PLATFORM_MAX_QUEUED_INGEST");
        std::env::remove_var("FAULT_PLATFORM_OVERLOAD_WAIT_MS");
    }

    #[tokio::test]
    async fn waiting_times_out_when_no_slot_is_released() {
        let _guard = ENV_LOCK.lock().await;
        std::env::set_var("FAULT_PLATFORM_MAX_CONCURRENT_INGEST", "1");
        std::env::set_var("FAULT_PLATFORM_MAX_QUEUED_INGEST", "4");
        std::env::set_var("FAULT_PLATFORM_OVERLOAD_WAIT_MS", "80");
        let held = acquire().await.unwrap();
        let started = Instant::now();
        let rejected = acquire().await.unwrap_err();
        assert_eq!(rejected, RejectReason::QueueTimeout);
        assert!(started.elapsed() >= Duration::from_millis(60));
        drop(held);
        std::env::remove_var("FAULT_PLATFORM_MAX_CONCURRENT_INGEST");
        std::env::remove_var("FAULT_PLATFORM_MAX_QUEUED_INGEST");
        std::env::remove_var("FAULT_PLATFORM_OVERLOAD_WAIT_MS");
    }

    #[tokio::test]
    async fn retry_after_is_never_zero_seconds() {
        let _guard = ENV_LOCK.lock().await;
        std::env::set_var("FAULT_PLATFORM_OVERLOAD_WAIT_MS", "1200");
        assert_eq!(retry_after_ms(), 1200);
        std::env::set_var("FAULT_PLATFORM_OVERLOAD_WAIT_MS", "1");
        assert_eq!(retry_after_ms(), 200);
        std::env::remove_var("FAULT_PLATFORM_OVERLOAD_WAIT_MS");
    }
}
