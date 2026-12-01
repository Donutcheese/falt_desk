//! 需求①「工业级稳定性」的入站护栏：按客户端限流 + 请求级超时 + 在途请求上限。
//!
//! 三件事各自解决一个具体失效模式：
//!
//! 1. **按客户端令牌桶限流**：单个来源打满速率就回 429 并给 `Retry-After`，防止一个
//!    脚本/一台机器把连接池和 CPU 吃干净（登录失败另有更严的次数限制，见 `login_blocked`）。
//! 2. **请求级超时**：为什么不直接挂 `tower_http::timeout::TimeoutLayer` —— 本平台有 SSE
//!    事件流与几个「一次渲染整份产物」的下载接口（报表 PDF/DOCX、故障包 ZIP、COMTRADE、
//!    CSV 导出），它们要么天生长连接、要么耗时随数据量增长；统一超时会把正常请求误杀。
//!    这里做成**显式豁免清单 + 其余请求统一超时**。
//! 3. **在途请求上限**：满了快速回 503，避免数据库连接池与工作线程被慢请求堆死。
//! 4. **入站连接数上限**：在 accept 之后按连接占用名额，满了直接回 503 `too_many_connections`
//!    并关连接，防止 slowloris 式长连接把文件描述符与内存吃光（连接级，比请求级更靠前）。
//!
//! 全部量都可运维调（非法值回落默认并 warn，不会因为一次误配置让服务起不来）：
//! - `FAULT_PLATFORM_API_RATE_PER_MINUTE`（默认 600，0 表示关闭限流，上限 60000）
//! - `FAULT_PLATFORM_API_RATE_BURST`（默认 120，范围 1..10000）
//! - `FAULT_PLATFORM_API_LOGIN_FAILURES`（默认 10 次/分钟，0 表示关闭，上限 1000）
//! - `FAULT_PLATFORM_API_QUOTA_HEAVY_PER_MINUTE`（默认 30，0 表示关闭重活分级配额；重活＝整份产物渲染/下载）
//! - `FAULT_PLATFORM_API_QUOTA_WRITE_PER_MINUTE`（默认 120，0 表示关闭写请求分级配额；写＝非 GET 业务接口，内部网关接口除外）
//! - `FAULT_PLATFORM_API_TIMEOUT_MS`（默认 30000，范围 100..600000）
//! - `FAULT_PLATFORM_API_MAX_INFLIGHT`（默认 64，范围 1..4096）
//! - `FAULT_PLATFORM_API_MAX_CONNECTIONS`（默认 256，范围 8..8192）
//! - `FAULT_PLATFORM_API_CONNECTION_ACQUIRE_MS`（默认 100，范围 1..5000）
//!
//! 客户端标识优先取 `capture_client_ip` 挂上的 `X-Forwarded-For` / `X-Real-IP`（经 frp/nginx
//! 反代时由代理写），没有代理头时统一归到 `direct` —— 直连 127.0.0.1 的部署里所有请求共享
//! 一个桶，这是如实行为，文档里也写明「要按真实客户端限流，前置代理必须设置 XFF」。

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use std::future::Future;
use std::pin::Pin;
use std::task::{Context as TaskContext, Poll};

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::serve::IncomingStream;
use axum::{Json, Router};
use serde_json::{json, Value};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tower::Service;

/// 口径：面板与健康视图上都按这段原文解释护栏边界，避免"看起来像限流"却说不清。
pub const GUARD_CALIBER: &str = "入站护栏做六件事：①同一来源的整份产物导出（PDF/DOCX/故障包/COMTRADE/CSV/审计归档/数据库行导出）单独走更小的「重活」配额，超过就回 429，防止有人用导出把进程按死；②普通来源超过速率上限就回 429 并给 Retry-After，满额时调用方应退避而不是重试风暴；③同一来源连续登录失败超过阈值后，登录接口回 429（防止在线爆破，成功登录会清零）；④单个请求超过超时阈值就回 504，避免慢请求长期占着连接与连接池；⑤在途请求超过上限就立刻回 503；⑥本机同时打开的入站连接数超过上限时，新连接先等 100 毫秒名额，仍拿不到就回 503 `too_many_connections` 并关闭连接（防止 slowloris 长连接把文件描述符与内存吃光）。写请求（非 GET 业务接口）还单独走「写」配额，内部网关接口不计量。SSE 事件流与整份产物下载（报表 PDF/DOCX、故障包、COMTRADE、CSV 导出）在超时与在途名额的豁免清单里，但仍受限流约束、仍需鉴权。客户端标识取 X-Forwarded-For / X-Real-IP，缺代理头时归到 direct 共享一个桶。";

pub const DEFAULT_TIMEOUT_MS: u64 = 30_000;
pub const MIN_TIMEOUT_MS: u64 = 100;
pub const MAX_TIMEOUT_MS: u64 = 600_000;
pub const DEFAULT_MAX_INFLIGHT: usize = 64;
pub const MAX_MAX_INFLIGHT: usize = 4_096;
pub const DEFAULT_RATE_PER_MINUTE: u32 = 600;
pub const MAX_RATE_PER_MINUTE: u32 = 60_000;
pub const DEFAULT_RATE_BURST: u32 = 120;
pub const MAX_RATE_BURST: u32 = 10_000;
pub const DEFAULT_LOGIN_FAILURES: u32 = 10;
pub const MAX_LOGIN_FAILURES: u32 = 1_000;
/// 登录失败计数窗口：窗口内失败次数达阈值就开始回 429。
pub const LOGIN_FAILURE_WINDOW: Duration = Duration::from_secs(60);

pub const DEFAULT_QUOTA_HEAVY_PER_MINUTE: u32 = 30;
pub const DEFAULT_QUOTA_WRITE_PER_MINUTE: u32 = 120;
pub const MAX_QUOTA_PER_MINUTE: u32 = 60_000;

/// 重活：一次调用就要整份渲染/打包/导出（PDF、DOCX、故障包、COMTRADE、CSV、审计归档下载、数据库行导出）。
/// 这些接口比普通读贵两三个数量级，所以单独一个更小的配额，避免有人拿导出把进程按死。
pub const HEAVY_PREFIXES: &[&str] = &[
    "/api/v2/reports/export",
    "/api/v2/audit-logs/export",
];

/// 内部网关接口（ingest → api）不做写配额：它们是机器间调用，已有 gateway token 与过载闸门。
pub const INTERNAL_PREFIX: &str = "/api/v2/internal/";
/// 令牌桶条目超过这个数量才做一次过期清理，避免每次请求都扫全表。
const BUCKET_PRUNE_THRESHOLD: usize = 1_024;
const BUCKET_STALE_AFTER: Duration = Duration::from_secs(600);

/// 长连接 / 整份产物渲染的豁免前缀。命中即不套超时，也不占在途名额（但仍受限流）。
pub const BYPASS_PREFIXES: &[&str] = &[
    "/api/v2/events",
    "/api/v2/reports/export",
    "/api/v2/audit-logs/export",
    "/api/v2/audit-logs/archives",
    "/api/v2/faults/",
    "/api/v2/waves/",
    "/api/v2/db/tables/",
];

/// 纯函数：把环境变量原文解析成「超时毫秒 + 在途上限」。
///
/// 非法（空串、非数字、0、越界）一律回落默认值；越界不静默接受，由调用方记 warn。
pub fn resolve(timeout_ms: Option<&str>, max_inflight: Option<&str>) -> (u64, usize, Vec<String>) {
    let mut warnings = Vec::new();
    let timeout = match timeout_ms.map(str::trim).filter(|value| !value.is_empty()) {
        None => DEFAULT_TIMEOUT_MS,
        Some(raw) => match raw.parse::<u64>() {
            Ok(value) if (MIN_TIMEOUT_MS..=MAX_TIMEOUT_MS).contains(&value) => value,
            Ok(value) => {
                warnings.push(format!(
                    "FAULT_PLATFORM_API_TIMEOUT_MS={value} 超出 {MIN_TIMEOUT_MS}..={MAX_TIMEOUT_MS}，已回落默认 {DEFAULT_TIMEOUT_MS}"
                ));
                DEFAULT_TIMEOUT_MS
            }
            Err(_) => {
                warnings.push(format!(
                    "FAULT_PLATFORM_API_TIMEOUT_MS={raw} 不是整数，已回落默认 {DEFAULT_TIMEOUT_MS}"
                ));
                DEFAULT_TIMEOUT_MS
            }
        },
    };
    let inflight = match max_inflight.map(str::trim).filter(|value| !value.is_empty()) {
        None => DEFAULT_MAX_INFLIGHT,
        Some(raw) => match raw.parse::<usize>() {
            Ok(value) if (1..=MAX_MAX_INFLIGHT).contains(&value) => value,
            Ok(value) => {
                warnings.push(format!(
                    "FAULT_PLATFORM_API_MAX_INFLIGHT={value} 超出 1..={MAX_MAX_INFLIGHT}，已回落默认 {DEFAULT_MAX_INFLIGHT}"
                ));
                DEFAULT_MAX_INFLIGHT
            }
            Err(_) => {
                warnings.push(format!(
                    "FAULT_PLATFORM_API_MAX_INFLIGHT={raw} 不是整数，已回落默认 {DEFAULT_MAX_INFLIGHT}"
                ));
                DEFAULT_MAX_INFLIGHT
            }
        },
    };
    (timeout, inflight, warnings)
}

/// 限流配置：每分钟允许的请求数（0 = 关闭）、允许的突发量、登录失败次数阈值（0 = 关闭）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RateConfig {
    pub per_minute: u32,
    pub burst: u32,
    pub login_failures: u32,
}

impl RateConfig {
    pub fn disabled(&self) -> bool {
        self.per_minute == 0
    }

    pub fn default_values() -> Self {
        Self {
            per_minute: DEFAULT_RATE_PER_MINUTE,
            burst: DEFAULT_RATE_BURST,
            login_failures: DEFAULT_LOGIN_FAILURES,
        }
    }
}

fn parse_u32(
    name: &str,
    raw: Option<&str>,
    min: u32,
    max: u32,
    default: u32,
    warnings: &mut Vec<String>,
) -> u32 {
    match raw.map(str::trim).filter(|value| !value.is_empty()) {
        None => default,
        Some(text) => match text.parse::<u32>() {
            Ok(value) if (min..=max).contains(&value) => value,
            Ok(value) => {
                warnings.push(format!(
                    "{name}={value} 超出 {min}..={max}，已回落默认 {default}"
                ));
                default
            }
            Err(_) => {
                warnings.push(format!("{name}={text} 不是整数，已回落默认 {default}"));
                default
            }
        },
    }
}

/// 纯函数：解析三个限流量。`FAULT_PLATFORM_API_RATE_PER_MINUTE=0` 表示显式关闭限流。
pub fn resolve_rate(
    per_minute: Option<&str>,
    burst: Option<&str>,
    login_failures: Option<&str>,
) -> (RateConfig, Vec<String>) {
    let mut warnings = Vec::new();
    let per_minute = parse_u32(
        "FAULT_PLATFORM_API_RATE_PER_MINUTE",
        per_minute,
        0,
        MAX_RATE_PER_MINUTE,
        DEFAULT_RATE_PER_MINUTE,
        &mut warnings,
    );
    let burst = parse_u32(
        "FAULT_PLATFORM_API_RATE_BURST",
        burst,
        1,
        MAX_RATE_BURST,
        DEFAULT_RATE_BURST,
        &mut warnings,
    );
    let login_failures = parse_u32(
        "FAULT_PLATFORM_API_LOGIN_FAILURES",
        login_failures,
        0,
        MAX_LOGIN_FAILURES,
        DEFAULT_LOGIN_FAILURES,
        &mut warnings,
    );
    (
        RateConfig {
            per_minute,
            burst,
            login_failures,
        },
        warnings,
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuotaTier {
    Heavy,
    Write,
}

impl QuotaTier {
    pub fn as_str(self) -> &'static str {
        match self {
            QuotaTier::Heavy => "heavy",
            QuotaTier::Write => "write",
        }
    }

    pub fn label_cn(self) -> &'static str {
        match self {
            QuotaTier::Heavy => "整份产物导出",
            QuotaTier::Write => "写请求",
        }
    }
}

/// 分级配额：`0` 表示该级不启用。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QuotaConfig {
    pub heavy_per_minute: u32,
    pub write_per_minute: u32,
}

impl QuotaConfig {
    pub fn default_values() -> Self {
        Self {
            heavy_per_minute: DEFAULT_QUOTA_HEAVY_PER_MINUTE,
            write_per_minute: DEFAULT_QUOTA_WRITE_PER_MINUTE,
        }
    }

    fn limit_of(&self, tier: QuotaTier) -> u32 {
        match tier {
            QuotaTier::Heavy => self.heavy_per_minute,
            QuotaTier::Write => self.write_per_minute,
        }
    }
}

/// 解析两个分级配额；`0` 表示关闭该级。
pub fn resolve_quota(heavy: Option<&str>, write: Option<&str>) -> (QuotaConfig, Vec<String>) {
    let mut warnings = Vec::new();
    let heavy_per_minute = parse_u32(
        "FAULT_PLATFORM_API_QUOTA_HEAVY_PER_MINUTE",
        heavy,
        0,
        MAX_QUOTA_PER_MINUTE,
        DEFAULT_QUOTA_HEAVY_PER_MINUTE,
        &mut warnings,
    );
    let write_per_minute = parse_u32(
        "FAULT_PLATFORM_API_QUOTA_WRITE_PER_MINUTE",
        write,
        0,
        MAX_QUOTA_PER_MINUTE,
        DEFAULT_QUOTA_WRITE_PER_MINUTE,
        &mut warnings,
    );
    (
        QuotaConfig {
            heavy_per_minute,
            write_per_minute,
        },
        warnings,
    )
}

/// 判定一个请求落在哪一级配额里；`None` 表示不额外计量（只受全局速率限制）。
pub fn quota_tier(path: &str, method: &str) -> Option<QuotaTier> {
    if path.starts_with(INTERNAL_PREFIX) {
        return None;
    }
    let method = method.to_ascii_uppercase();
    let is_read = method == "GET" || method == "HEAD";
    // 重活都是「读一个整份产物」：GET 且落在导出/下载前缀里。
    let parts: Vec<_> = path.trim_matches('/').split('/').collect();
    let full_artifact = HEAVY_PREFIXES.contains(&path)
        || matches!(parts.as_slice(), ["api", "v2", "waves", _, "comtrade"]
            | ["api", "v2", "faults", _, "package"]
            | ["api", "v2", "faults", _, "archive", "file"]
            | ["api", "v2", "audit-logs", "archives", _, "export"]
            | ["api", "v2", "retention", "archives", _, "export"]);
    if is_read && full_artifact {
        return Some(QuotaTier::Heavy);
    }
    if is_read || method == "OPTIONS" {
        return None;
    }
    Some(QuotaTier::Write)
}

/// 数据库行列表属于普通读，只有显式 CSV 导出才消耗重活配额。
fn request_quota_tier(path: &str, method: &str, query: Option<&str>) -> Option<QuotaTier> {
    let explicit_export = query.unwrap_or("").split('&').any(|pair| matches!(pair.split_once('='), Some(("export", "1" | "true" | "csv"))));
    if matches!(method, "GET" | "HEAD") && path.starts_with("/api/v2/db/tables/") && path.ends_with("/rows") && explicit_export { Some(QuotaTier::Heavy) }
    else { quota_tier(path, method) }
}

pub fn is_long_running(path: &str) -> bool {
    if matches!(path, "/api/v2/manual-location/analyze" | "/api/v2/manual-location/archive") { return true; }
    BYPASS_PREFIXES
        .iter()
        .any(|prefix| path == *prefix || path.starts_with(prefix))
}

#[derive(Debug, Clone)]
pub struct GuardConfig {
    pub timeout: Duration,
    pub max_inflight: usize,
    pub rate: RateConfig,
    pub quota: QuotaConfig,
}

impl GuardConfig {
    pub fn from_env() -> Self {
        let read = |name: &str| std::env::var(name).ok();
        let timeout_env = read("FAULT_PLATFORM_API_TIMEOUT_MS");
        let inflight_env = read("FAULT_PLATFORM_API_MAX_INFLIGHT");
        let (timeout_ms, inflight, mut warnings) =
            resolve(timeout_env.as_deref(), inflight_env.as_deref());
        let rate_env = read("FAULT_PLATFORM_API_RATE_PER_MINUTE");
        let burst_env = read("FAULT_PLATFORM_API_RATE_BURST");
        let login_env = read("FAULT_PLATFORM_API_LOGIN_FAILURES");
        let (rate, rate_warnings) =
            resolve_rate(rate_env.as_deref(), burst_env.as_deref(), login_env.as_deref());
        warnings.extend(rate_warnings);
        let heavy_env = read("FAULT_PLATFORM_API_QUOTA_HEAVY_PER_MINUTE");
        let write_quota_env = read("FAULT_PLATFORM_API_QUOTA_WRITE_PER_MINUTE");
        let (quota, quota_warnings) = resolve_quota(heavy_env.as_deref(), write_quota_env.as_deref());
        warnings.extend(quota_warnings);
        for warning in warnings {
            tracing::warn!("{warning}");
        }
        Self {
            timeout: Duration::from_millis(timeout_ms),
            max_inflight: inflight,
            rate,
            quota,
        }
    }

    pub fn default_values() -> Self {
        Self {
            timeout: Duration::from_millis(DEFAULT_TIMEOUT_MS),
            max_inflight: DEFAULT_MAX_INFLIGHT,
            rate: RateConfig::default_values(),
            quota: QuotaConfig::default_values(),
        }
    }
}

struct Bucket {
    tokens: f64,
    last: Instant,
}

pub struct GuardState {
    pub config: GuardConfig,
    slots: Arc<Semaphore>,
    inflight: AtomicUsize,
    rejected_total: AtomicU64,
    timeout_total: AtomicU64,
    rate_limited_total: AtomicU64,
    login_lockouts_total: AtomicU64,
    buckets: Mutex<HashMap<String, Bucket>>,
    quota_buckets: Mutex<HashMap<String, Bucket>>,
    heavy_limited_total: AtomicU64,
    write_limited_total: AtomicU64,
    login_failures: Mutex<HashMap<String, VecDeque<Instant>>>,
}

impl GuardState {
    pub fn new(config: GuardConfig) -> Self {
        let slots = Arc::new(Semaphore::new(config.max_inflight));
        Self {
            config,
            slots,
            inflight: AtomicUsize::new(0),
            rejected_total: AtomicU64::new(0),
            timeout_total: AtomicU64::new(0),
            rate_limited_total: AtomicU64::new(0),
            login_lockouts_total: AtomicU64::new(0),
            buckets: Mutex::new(HashMap::new()),
            quota_buckets: Mutex::new(HashMap::new()),
            heavy_limited_total: AtomicU64::new(0),
            write_limited_total: AtomicU64::new(0),
            login_failures: Mutex::new(HashMap::new()),
        }
    }

    /// 当前请求的客户端标识：优先代理头解析出的 IP，缺代理头时归到 `direct`。
    pub fn client_key() -> String {
        persistence::client_ip::current().unwrap_or_else(|| "direct".to_string())
    }

    /// 令牌桶：返回 `None` 表示放行；`Some(retry_after_ms)` 表示该退避多久。
    pub fn take_token(&self, key: &str, now: Instant) -> Option<u64> {
        if self.config.rate.disabled() {
            return None;
        }
        let per_second = f64::from(self.config.rate.per_minute) / 60.0;
        let capacity = f64::from(self.config.rate.burst);
        let mut buckets = match self.buckets.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if buckets.len() > BUCKET_PRUNE_THRESHOLD {
            buckets.retain(|_, bucket| now.duration_since(bucket.last) < BUCKET_STALE_AFTER);
        }
        let bucket = buckets.entry(key.to_string()).or_insert(Bucket {
            tokens: capacity,
            last: now,
        });
        let elapsed = now.saturating_duration_since(bucket.last).as_secs_f64();
        bucket.last = now;
        bucket.tokens = (bucket.tokens + elapsed * per_second).min(capacity);
        if bucket.tokens >= 1.0 {
            bucket.tokens -= 1.0;
            return None;
        }
        let missing = 1.0 - bucket.tokens;
        let wait_ms = (missing / per_second * 1_000.0).ceil().max(1.0);
        Some(wait_ms as u64)
    }

    /// 分级配额的令牌桶：键是 `tier:client`，各级独立；返回 `None` 放行。
    pub fn take_quota_token(&self, tier: QuotaTier, key: &str, now: Instant) -> Option<u64> {
        let limit = self.config.quota.limit_of(tier);
        if limit == 0 {
            return None;
        }
        let per_second = f64::from(limit) / 60.0;
        // 突发等于每分钟额度：短时间攒下的额度只在额度内可用，不会额外放大。
        let capacity = f64::from(limit);
        let bucket_key = format!("{}:{}", tier.as_str(), key);
        let mut buckets = match self.quota_buckets.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if buckets.len() > BUCKET_PRUNE_THRESHOLD {
            buckets.retain(|_, bucket| now.duration_since(bucket.last) < BUCKET_STALE_AFTER);
        }
        let bucket = buckets.entry(bucket_key).or_insert(Bucket {
            tokens: capacity,
            last: now,
        });
        let elapsed = now.saturating_duration_since(bucket.last).as_secs_f64();
        bucket.last = now;
        bucket.tokens = (bucket.tokens + elapsed * per_second).min(capacity);
        if bucket.tokens >= 1.0 {
            bucket.tokens -= 1.0;
            return None;
        }
        let missing = 1.0 - bucket.tokens;
        Some((missing / per_second * 1_000.0).ceil().max(1.0) as u64)
    }

    /// 登录失败是否已被锁定；返回还要等多久（毫秒）。
    pub fn login_blocked(&self, key: &str, now: Instant) -> Option<u64> {
        if self.config.rate.login_failures == 0 {
            return None;
        }
        let mut failures = match self.login_failures.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let entry = failures.entry(key.to_string()).or_default();
        while let Some(front) = entry.front().copied() {
            if now.saturating_duration_since(front) >= LOGIN_FAILURE_WINDOW {
                entry.pop_front();
            } else {
                break;
            }
        }
        if entry.len() as u32 >= self.config.rate.login_failures {
            let oldest = entry.front().copied().unwrap_or(now);
            let remaining = LOGIN_FAILURE_WINDOW.saturating_sub(now.saturating_duration_since(oldest));
            return Some(u64::try_from(remaining.as_millis()).unwrap_or(u64::MAX));
        }
        None
    }

    /// 记一次登录失败；返回本次是否已经触发锁定（以及还要等多久）。
    pub fn note_login_failure(&self, key: &str, now: Instant) -> Option<u64> {
        if self.config.rate.login_failures == 0 {
            return None;
        }
        {
            let mut failures = match self.login_failures.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            let entry = failures.entry(key.to_string()).or_default();
            while let Some(front) = entry.front().copied() {
                if now.saturating_duration_since(front) >= LOGIN_FAILURE_WINDOW {
                    entry.pop_front();
                } else {
                    break;
                }
            }
            if entry.len() as u32 >= self.config.rate.login_failures {
                let oldest = entry.front().copied().unwrap_or(now);
                let remaining =
                    LOGIN_FAILURE_WINDOW.saturating_sub(now.saturating_duration_since(oldest));
                return Some(u64::try_from(remaining.as_millis()).unwrap_or(u64::MAX));
            }
            entry.push_back(now);
        }
        None
    }

    /// 登录成功后清零该客户端的失败计数。
    pub fn clear_login_failures(&self, key: &str) {
        let mut failures = match self.login_failures.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        failures.remove(key);
    }

    pub fn snapshot(&self) -> Value {
        let tracked = self
            .buckets
            .lock()
            .map(|buckets| buckets.len())
            .unwrap_or_default();
        json!({
            "request_timeout_ms": u64::try_from(self.config.timeout.as_millis()).unwrap_or(u64::MAX),
            "max_inflight": self.config.max_inflight,
            "inflight": self.inflight.load(Ordering::Relaxed),
            "rejected_total": self.rejected_total.load(Ordering::Relaxed),
            "timeout_total": self.timeout_total.load(Ordering::Relaxed),
            "rate_limit_per_minute": self.config.rate.per_minute,
            "rate_burst": self.config.rate.burst,
            "rate_limited_total": self.rate_limited_total.load(Ordering::Relaxed),
            "tracked_clients": tracked,
            "login_failure_limit": self.config.rate.login_failures,
            "login_lockouts_total": self.login_lockouts_total.load(Ordering::Relaxed),
            "quota": {
                "heavy_per_minute": self.config.quota.heavy_per_minute,
                "write_per_minute": self.config.quota.write_per_minute,
                "heavy_limited_total": self.heavy_limited_total.load(Ordering::Relaxed),
                "write_limited_total": self.write_limited_total.load(Ordering::Relaxed),
                "heavy_prefixes": HEAVY_PREFIXES,
            },
            "bypass_prefixes": BYPASS_PREFIXES,
            "caliber": GUARD_CALIBER,
        })
    }
}

static GUARD: OnceLock<Arc<GuardState>> = OnceLock::new();

/// 进程内只装一次：`router()` 在测试里会被多次调用，复用同一份护栏状态（计数器连续）。
pub fn install(config: GuardConfig) -> Arc<GuardState> {
    GUARD
        .get_or_init(|| Arc::new(GuardState::new(config)))
        .clone()
}

/// 健康视图用；`router()` 还没装时回落默认值，保证 health 永远有这段。
pub fn snapshot() -> Value {
    let mut value = match GUARD.get() {
        Some(guard) => guard.snapshot(),
        None => GuardState::new(GuardConfig::default_values()).snapshot(),
    };
    if let Some(object) = value.as_object_mut() {
        object.insert("connections".to_string(), connection_snapshot());
    }
    value
}

/// 登录接口用：当前客户端是否已被失败次数锁定。
pub fn login_blocked_ms() -> Option<u64> {
    let guard = GUARD.get()?;
    guard.login_blocked(&GuardState::client_key(), Instant::now())
}

/// 登录接口用：记一次失败。
pub fn record_login_failure() -> Option<u64> {
    let guard = GUARD.get()?;
    guard.note_login_failure(&GuardState::client_key(), Instant::now())
}

/// 登录接口用：成功登录清零。
pub fn clear_login_failure() {
    if let Some(guard) = GUARD.get() {
        guard.clear_login_failures(&GuardState::client_key());
    }
}

fn with_retry_after(mut response: Response, retry_after_ms: u64) -> Response {
    let seconds = retry_after_ms.div_ceil(1_000).max(1);
    if let Ok(value) = axum::http::HeaderValue::from_str(&seconds.to_string()) {
        response
            .headers_mut()
            .insert(axum::http::header::RETRY_AFTER, value);
    }
    response
}

fn rejection(status: StatusCode, code: &str, message: String, extra: Value) -> Response {
    let mut body = json!({ "code": code, "message": message });
    if let (Some(map), Some(extra_map)) = (body.as_object_mut(), extra.as_object()) {
        for (key, value) in extra_map {
            map.insert(key.clone(), value.clone());
        }
    }
    (status, Json(body)).into_response()
}

/// 登录被锁时的统一响应（handler 里调，保证 429 的报文与限流一致）。
pub fn login_rate_limited(retry_after_ms: u64) -> Response {
    let limit = GUARD
        .get()
        .map(|guard| guard.config.rate.login_failures)
        .unwrap_or(DEFAULT_LOGIN_FAILURES);
    if let Some(guard) = GUARD.get() {
        guard.login_lockouts_total.fetch_add(1, Ordering::Relaxed);
    }
    with_retry_after(
        rejection(
            StatusCode::TOO_MANY_REQUESTS,
            "too_many_login_failures",
            "登录失败次数过多，请稍后再试。".to_string(),
            json!({ "retry_after_ms": retry_after_ms, "login_failure_limit": limit }),
        ),
        retry_after_ms,
    )
}

/// 分级配额超限的统一 429。
fn quota_limited(guard: &GuardState, tier: QuotaTier, retry_after_ms: u64, path: &str) -> Response {
    match tier {
        QuotaTier::Heavy => {
            guard.heavy_limited_total.fetch_add(1, Ordering::Relaxed);
        }
        QuotaTier::Write => {
            guard.write_limited_total.fetch_add(1, Ordering::Relaxed);
        }
    }
    tracing::warn!(path = %path, tier = tier.as_str(), retry_after_ms, "请求超过分级配额，回 429");
    with_retry_after(
        rejection(
            StatusCode::TOO_MANY_REQUESTS,
            "quota_exceeded",
            format!("{}超过配额（{} 次/分钟），请稍后重试。", tier.label_cn(), guard.config.quota.limit_of(tier)),
            json!({
                "retry_after_ms": retry_after_ms,
                "tier": tier.as_str(),
                "tier_label": tier.label_cn(),
                "limit_per_minute": guard.config.quota.limit_of(tier),
            }),
        ),
        retry_after_ms,
    )
}

pub async fn guard_middleware(
    State(guard): State<Arc<GuardState>>,
    request: Request,
    next: Next,
) -> Response {
    let path = request.uri().path().to_string();

    let key = GuardState::client_key();
    if let Some(retry_after_ms) = guard.take_token(&key, Instant::now()) {
        let limited = guard.rate_limited_total.fetch_add(1, Ordering::Relaxed) + 1;
        tracing::warn!(path = %path, retry_after_ms, limited, "客户端超过入站速率上限，回 429");
        return with_retry_after(
            rejection(
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limited",
                "请求过于频繁，请稍后重试。".to_string(),
                json!({
                    "retry_after_ms": retry_after_ms,
                    "limit_per_minute": guard.config.rate.per_minute,
                    "burst": guard.config.rate.burst,
                }),
            ),
            retry_after_ms,
        );
    }

    if let Some(tier) = request_quota_tier(&path, request.method().as_str(), request.uri().query()) {
        if let Some(retry_after_ms) = guard.take_quota_token(tier, &key, Instant::now()) {
            return quota_limited(&guard, tier, retry_after_ms, &path);
        }
    }

    if is_long_running(&path) {
        return next.run(request).await;
    }

    let permit = match guard.slots.clone().try_acquire_owned() {
        Ok(permit) => permit,
        Err(_) => {
            let rejected = guard.rejected_total.fetch_add(1, Ordering::Relaxed) + 1;
            tracing::warn!(path = %path, rejected, "在途请求已达上限，快速回 503");
            return rejection(
                StatusCode::SERVICE_UNAVAILABLE,
                "too_many_inflight",
                "当前在途请求已达上限，请稍后重试。".to_string(),
                json!({
                    "retry_after_ms": 200,
                    "max_inflight": guard.config.max_inflight,
                    "inflight": guard.inflight.load(Ordering::Relaxed),
                }),
            );
        }
    };

    guard.inflight.fetch_add(1, Ordering::Relaxed);
    let result = tokio::time::timeout(guard.config.timeout, next.run(request)).await;
    guard.inflight.fetch_sub(1, Ordering::Relaxed);
    drop(permit);

    match result {
        Ok(response) => response,
        Err(_) => {
            let timed_out = guard.timeout_total.fetch_add(1, Ordering::Relaxed) + 1;
            let timeout_ms = u64::try_from(guard.config.timeout.as_millis()).unwrap_or(u64::MAX);
            tracing::warn!(path = %path, timeout_ms, timed_out, "请求超过超时阈值，回 504");
            rejection(
                StatusCode::GATEWAY_TIMEOUT,
                "request_timeout",
                format!("请求超过 {timeout_ms} 毫秒未完成，已中止。"),
                json!({ "request_timeout_ms": timeout_ms, "path": path }),
            )
        }
    }
}


// ---------------------------------------------------------------------------
// 入站连接数上限（需求①：连接级，比请求级更靠前）
// ---------------------------------------------------------------------------

pub const DEFAULT_MAX_CONNECTIONS: usize = 256;
pub const MIN_MAX_CONNECTIONS: usize = 8;
pub const MAX_MAX_CONNECTIONS: usize = 8_192;
pub const DEFAULT_CONNECTION_ACQUIRE_MS: u64 = 100;
pub const MIN_CONNECTION_ACQUIRE_MS: u64 = 1;
pub const MAX_CONNECTION_ACQUIRE_MS: u64 = 5_000;

/// 连接上限配置：`max` 是同时打开的 TCP 连接数上限，`acquire` 是排队等名额的时长
/// （超过就拒绝并关连接，避免新连接无限挂起）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConnectionLimitConfig {
    pub max: usize,
    pub acquire: Duration,
}

impl ConnectionLimitConfig {
    pub fn default_values() -> Self {
        Self {
            max: DEFAULT_MAX_CONNECTIONS,
            acquire: Duration::from_millis(DEFAULT_CONNECTION_ACQUIRE_MS),
        }
    }

    pub fn from_env() -> Self {
        let max = std::env::var("FAULT_PLATFORM_API_MAX_CONNECTIONS").ok();
        let acquire = std::env::var("FAULT_PLATFORM_API_CONNECTION_ACQUIRE_MS").ok();
        let (config, warnings) = resolve_connections(max.as_deref(), acquire.as_deref());
        for warning in warnings {
            tracing::warn!("{warning}");
        }
        config
    }
}

impl Default for ConnectionLimitConfig {
    fn default() -> Self {
        Self::default_values()
    }
}

/// 解析连接上限的两个 env：非法/越界一律回落默认并给出中文 warn 文案。
pub fn resolve_connections(
    max: Option<&str>,
    acquire_ms: Option<&str>,
) -> (ConnectionLimitConfig, Vec<String>) {
    let mut warnings = Vec::new();
    let max = parse_u32(
        "FAULT_PLATFORM_API_MAX_CONNECTIONS",
        max,
        MIN_MAX_CONNECTIONS as u32,
        MAX_MAX_CONNECTIONS as u32,
        DEFAULT_MAX_CONNECTIONS as u32,
        &mut warnings,
    ) as usize;
    let acquire = parse_u32(
        "FAULT_PLATFORM_API_CONNECTION_ACQUIRE_MS",
        acquire_ms,
        MIN_CONNECTION_ACQUIRE_MS as u32,
        MAX_CONNECTION_ACQUIRE_MS as u32,
        DEFAULT_CONNECTION_ACQUIRE_MS as u32,
        &mut warnings,
    ) as u64;
    (
        ConnectionLimitConfig {
            max,
            acquire: Duration::from_millis(acquire),
        },
        warnings,
    )
}

/// 连接名额：`active` 只统计真正进入业务的连接（被拒绝的不算），`rejected_total` 累计拒绝数。
pub struct ConnectionLimitState {
    config: ConnectionLimitConfig,
    slots: Arc<Semaphore>,
    active: AtomicUsize,
    rejected_total: AtomicU64,
}

impl ConnectionLimitState {
    pub fn new(config: ConnectionLimitConfig) -> Arc<Self> {
        Arc::new(Self {
            config,
            slots: Arc::new(Semaphore::new(config.max)),
            active: AtomicUsize::new(0),
            rejected_total: AtomicU64::new(0),
        })
    }

    pub fn config(&self) -> ConnectionLimitConfig {
        self.config
    }

    /// 等名额：拿到就返回 permit（drop 时自动归还），等不到返回 None 并计数。
    pub async fn acquire(&self) -> Option<OwnedSemaphorePermit> {
        match tokio::time::timeout(self.config.acquire, self.slots.clone().acquire_owned()).await {
            Ok(Ok(permit)) => Some(permit),
            _ => {
                self.rejected_total.fetch_add(1, Ordering::Relaxed);
                None
            }
        }
    }

    fn opened(&self) {
        self.active.fetch_add(1, Ordering::Relaxed);
    }

    fn closed(&self) {
        self.active.fetch_sub(1, Ordering::Relaxed);
    }

    pub fn active(&self) -> usize {
        self.active.load(Ordering::Relaxed)
    }

    pub fn rejected_total(&self) -> u64 {
        self.rejected_total.load(Ordering::Relaxed)
    }

    pub fn snapshot(&self) -> Value {
        json!({
            "active": self.active(),
            "max": self.config.max,
            "rejected_total": self.rejected_total(),
            "acquire_timeout_ms": self.config.acquire.as_millis(),
            "enforced": true,
        })
    }
}

static CONNECTIONS: OnceLock<Arc<ConnectionLimitState>> = OnceLock::new();

/// 进程内只装一次（服务启动时调用；测试里重复调用复用同一份名额）。
pub fn install_connection_limit(config: ConnectionLimitConfig) -> Arc<ConnectionLimitState> {
    CONNECTIONS
        .get_or_init(|| ConnectionLimitState::new(config))
        .clone()
}

/// 健康视图用；没装时回落默认值并标 `enforced=false`。
pub fn connection_snapshot() -> Value {
    match CONNECTIONS.get() {
        Some(state) => state.snapshot(),
        None => json!({
            "active": 0,
            "max": DEFAULT_MAX_CONNECTIONS,
            "rejected_total": 0,
            "acquire_timeout_ms": DEFAULT_CONNECTION_ACQUIRE_MS,
            "enforced": false,
        }),
    }
}

fn too_many_connections() -> Response {
    let mut response = (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({
            "code": "too_many_connections",
            "message": "本机入站连接已达上限，请求没有进入业务；请稍后重试，或调大 FAULT_PLATFORM_API_MAX_CONNECTIONS。",
        })),
    )
        .into_response();
    response
        .headers_mut()
        .insert("retry-after", HeaderValue::from_static("1"));
    response
}

/// 连接上挂的名额：`permit` 为 None 表示这条连接被拒绝了（只回 503，不进业务）。
pub struct ConnectionSlot {
    state: Arc<ConnectionLimitState>,
    permit: Option<OwnedSemaphorePermit>,
}

impl ConnectionSlot {
    fn granted(state: Arc<ConnectionLimitState>, permit: OwnedSemaphorePermit) -> Arc<Self> {
        state.opened();
        Arc::new(Self {
            state,
            permit: Some(permit),
        })
    }

    fn rejected(state: Arc<ConnectionLimitState>) -> Arc<Self> {
        Arc::new(Self {
            state,
            permit: None,
        })
    }
}

impl Drop for ConnectionSlot {
    fn drop(&mut self) {
        if self.permit.is_some() {
            self.state.closed();
        }
    }
}

/// 每条连接的服务：正常连接交给 router；被拒连接只回 503。
pub struct ConnectionService {
    inner: Router,
    slot: Arc<ConnectionSlot>,
}

impl Clone for ConnectionService {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
            slot: Arc::clone(&self.slot),
        }
    }
}

impl Service<Request<Body>> for ConnectionService {
    type Response = Response;
    type Error = std::convert::Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Response, Self::Error>> + Send + 'static>>;

    fn poll_ready(&mut self, context: &mut TaskContext<'_>) -> Poll<Result<(), Self::Error>> {
        <Router as Service<Request<Body>>>::poll_ready(&mut self.inner, context)
    }

    fn call(&mut self, request: Request<Body>) -> Self::Future {
        if self.slot.permit.is_none() {
            return Box::pin(async move { Ok(too_many_connections()) });
        }
        let mut inner = self.inner.clone();
        Box::pin(async move { <Router as Service<Request<Body>>>::call(&mut inner, request).await })
    }
}

/// 放进 `axum::serve` 的 make-service：每条新连接先抢一个名额，抢不到就回 503。
pub struct ConnectionLimited {
    router: Router,
    state: Arc<ConnectionLimitState>,
    reject: Router,
}

impl ConnectionLimited {
    pub fn new(router: Router, state: Arc<ConnectionLimitState>) -> Self {
        let reject = Router::new().fallback(|| async { too_many_connections() });
        Self {
            router,
            state,
            reject,
        }
    }
}

impl Service<IncomingStream<'_>> for ConnectionLimited {
    type Response = ConnectionService;
    type Error = std::convert::Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<ConnectionService, Self::Error>> + Send + 'static>>;

    fn poll_ready(&mut self, _context: &mut TaskContext<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, _stream: IncomingStream<'_>) -> Self::Future {
        let state = Arc::clone(&self.state);
        let router = self.router.clone();
        let reject = self.reject.clone();
        Box::pin(async move {
            match state.acquire().await {
                Some(permit) => Ok(ConnectionService {
                    inner: router,
                    slot: ConnectionSlot::granted(state, permit),
                }),
                None => Ok(ConnectionService {
                    inner: reject,
                    slot: ConnectionSlot::rejected(state),
                }),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::get;
    use axum::Router;
    use tower::ServiceExt;

    #[test]
    fn defaults_apply_when_env_missing() {
        let (timeout, inflight, warnings) = resolve(None, None);
        assert_eq!(timeout, DEFAULT_TIMEOUT_MS);
        assert_eq!(inflight, DEFAULT_MAX_INFLIGHT);
        assert!(warnings.is_empty());

        let (rate, warnings) = resolve_rate(None, None, None);
        assert_eq!(rate, RateConfig::default_values());
        assert!(warnings.is_empty());
    }

    #[test]
    fn invalid_values_fall_back_with_warning() {
        let (timeout, inflight, warnings) = resolve(Some("0"), Some("abc"));
        assert_eq!(timeout, DEFAULT_TIMEOUT_MS);
        assert_eq!(inflight, DEFAULT_MAX_INFLIGHT);
        assert_eq!(warnings.len(), 2);

        let (timeout, inflight, warnings) = resolve(Some("9999999"), Some("99999"));
        assert_eq!(timeout, DEFAULT_TIMEOUT_MS);
        assert_eq!(inflight, DEFAULT_MAX_INFLIGHT);
        assert_eq!(warnings.len(), 2);

        let (timeout, inflight, warnings) = resolve(Some(" 5000 "), Some(" 8 "));
        assert_eq!(timeout, 5_000);
        assert_eq!(inflight, 8);
        assert!(warnings.is_empty());
    }

    #[test]
    fn rate_config_parses_zero_as_disabled_and_clamps_out_of_range() {
        let (rate, warnings) = resolve_rate(Some("0"), Some("5"), Some("0"));
        assert!(rate.disabled());
        assert_eq!(rate.burst, 5);
        assert_eq!(rate.login_failures, 0);
        assert!(warnings.is_empty());

        let (rate, warnings) = resolve_rate(Some("9999999"), Some("abc"), Some("-3"));
        assert_eq!(rate, RateConfig::default_values());
        assert_eq!(warnings.len(), 3);

        let (rate, warnings) = resolve_rate(Some(" 120 "), Some(" 10 "), Some(" 3 "));
        assert_eq!(
            rate,
            RateConfig {
                per_minute: 120,
                burst: 10,
                login_failures: 3,
            }
        );
        assert!(warnings.is_empty());
    }

    #[test]
    fn quota_tier_classifies_heavy_write_and_read() {
        // 重活：整份产物渲染/打包/导出。
        assert_eq!(quota_tier("/api/v2/reports/export", "GET"), Some(QuotaTier::Heavy));
        assert_eq!(quota_tier("/api/v2/faults/f-1/package", "GET"), Some(QuotaTier::Heavy));
        assert_eq!(quota_tier("/api/v2/waves/w-1/comtrade", "GET"), Some(QuotaTier::Heavy));
        assert_eq!(quota_tier("/api/v2/db/tables/fault_result/rows", "GET"), None);
        assert_eq!(request_quota_tier("/api/v2/db/tables/fault_result/rows", "GET", Some("export=1")), Some(QuotaTier::Heavy));
        // 写：非 GET 业务接口。
        assert_eq!(quota_tier("/api/v2/faults/f-1/archive", "POST"), Some(QuotaTier::Write));
        assert_eq!(quota_tier("/api/v2/waves/imports", "POST"), Some(QuotaTier::Write));
        // 普通读：只受全局速率限制。
        assert_eq!(quota_tier("/api/v2/reports/faults", "GET"), None);
        // 精密浏览一次会读 32 个窗口块，不能消耗每分钟 30 次的导出配额。
        for path in [
            "/api/v2/waves/w-1/window", "/api/v2/waves/w-1/samples",
            "/api/v2/waves/w-1/quality", "/api/v2/waves/w-1/decimated",
            "/api/v2/waves/w-1", "/api/v2/faults/f-1",
            "/api/v2/audit-logs/archives",
        ] {
            assert_eq!(quota_tier(path, "GET"), None, "普通浏览不属于整份导出：{path}");
            assert_eq!(quota_tier(path, "HEAD"), None);
        }
        assert_eq!(quota_tier("/api/v1/health", "GET"), None);
        // 内部网关：机器间调用，不额外计量。
        assert_eq!(quota_tier("/api/v2/internal/device-working-status", "POST"), None);
        // 选项请求不计量。
        assert_eq!(quota_tier("/api/v2/faults/f-1/package", "OPTIONS"), None);
    }

    #[test]
    fn quota_tokens_are_isolated_per_tier_and_client() {
        let config = GuardConfig {
            quota: QuotaConfig {
                heavy_per_minute: 2,
                write_per_minute: 1,
            },
            ..GuardConfig::default_values()
        };
        let state = GuardState::new(config);
        let now = Instant::now();
        // 重活：2 次额度用完，第 3 次必须等到补满。
        assert_eq!(state.take_quota_token(QuotaTier::Heavy, "1.2.3.4", now), None);
        assert_eq!(state.take_quota_token(QuotaTier::Heavy, "1.2.3.4", now), None);
        let wait = state.take_quota_token(QuotaTier::Heavy, "1.2.3.4", now).expect("第 3 次应被配额拦");
        assert!(wait >= 1, "retry_after_ms 必须是正数：{wait}");
        // 换客户端不受影响。
        assert_eq!(state.take_quota_token(QuotaTier::Heavy, "5.6.7.8", now), None);
        // 另一级额度独立。
        assert_eq!(state.take_quota_token(QuotaTier::Write, "1.2.3.4", now), None);
        assert!(state.take_quota_token(QuotaTier::Write, "1.2.3.4", now).is_some());
        let snapshot = state.snapshot();
        assert_eq!(snapshot["quota"]["heavy_per_minute"], 2);
        assert_eq!(snapshot["quota"]["write_per_minute"], 1);
    }

    #[test]
    fn quota_zero_means_disabled() {
        let (quota, warnings) = resolve_quota(Some("0"), Some("0"));
        assert_eq!(quota.heavy_per_minute, 0);
        assert_eq!(quota.write_per_minute, 0);
        assert!(warnings.is_empty(), "{warnings:?}");
        let state = GuardState::new(GuardConfig {
            quota,
            ..GuardConfig::default_values()
        });
        let now = Instant::now();
        for _ in 0..10 {
            assert_eq!(state.take_quota_token(QuotaTier::Heavy, "1.2.3.4", now), None);
        }
    }

    #[test]
    fn quota_invalid_values_fall_back_with_warnings() {
        let (quota, warnings) = resolve_quota(Some("abc"), Some("999999"));
        assert_eq!(quota.heavy_per_minute, DEFAULT_QUOTA_HEAVY_PER_MINUTE);
        assert_eq!(quota.write_per_minute, DEFAULT_QUOTA_WRITE_PER_MINUTE);
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(warnings.iter().all(|warning| warning.contains("QUOTA")), "{warnings:?}");
    }

    #[test]
    fn long_running_paths_are_bypassed() {
        assert!(is_long_running("/api/v2/events"));
        assert!(is_long_running("/api/v2/reports/export"));
        assert!(is_long_running("/api/v2/faults/f-1/package"));
        assert!(is_long_running("/api/v2/waves/w-1/comtrade"));
        assert!(is_long_running("/api/v2/db/tables/fault_result/rows"));
        assert!(!is_long_running("/api/v2/faults"));
        assert!(!is_long_running("/api/v2/ops/frp"));
    }

    fn guard_router(guard: Arc<GuardState>) -> Router {
        Router::new()
            .route(
                "/fast",
                get(|| async { axum::Json(json!({ "ok": true })) }),
            )
            .route(
                "/slow",
                get(|| async {
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    axum::Json(json!({ "ok": true }))
                }),
            )
            .route(
                "/api/v2/events",
                get(|| async {
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    axum::Json(json!({ "stream": true }))
                }),
            )
            .layer(axum::middleware::from_fn_with_state(
                guard,
                guard_middleware,
            ))
    }

    fn guard_of(timeout_ms: u64, max_inflight: usize) -> Arc<GuardState> {
        Arc::new(GuardState::new(GuardConfig {
            timeout: Duration::from_millis(timeout_ms),
            max_inflight,
            rate: RateConfig {
                per_minute: 0,
                ..RateConfig::default_values()
            },
            quota: QuotaConfig::default_values(),
        }))
    }

    fn guard_with_rate(per_minute: u32, burst: u32, login_failures: u32) -> Arc<GuardState> {
        Arc::new(GuardState::new(GuardConfig {
            timeout: Duration::from_millis(5_000),
            max_inflight: 8,
            rate: RateConfig {
                per_minute,
                burst,
                login_failures,
            },
            quota: QuotaConfig::default_values(),
        }))
    }

    async fn body_json(response: Response) -> Value {
        let bytes = axum::body::to_bytes(response.into_body(), 8 * 1024)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    }

    fn fast_request() -> Request<axum::body::Body> {
        Request::builder()
            .uri("/fast")
            .body(axum::body::Body::empty())
            .unwrap()
    }

    #[tokio::test]
    async fn slow_request_times_out_with_504_and_counts() {
        let guard = guard_of(50, 4);
        let response = guard_router(guard.clone())
            .oneshot(Request::builder().uri("/slow").body(axum::body::Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::GATEWAY_TIMEOUT);
        let body = body_json(response).await;
        assert_eq!(body["code"], "request_timeout");
        assert_eq!(body["request_timeout_ms"], 50);
        let snapshot = guard.snapshot();
        assert_eq!(snapshot["timeout_total"], 1);
        assert_eq!(snapshot["inflight"], 0);
    }

    #[tokio::test]
    async fn bypassed_stream_is_not_timed_out() {
        let guard = guard_of(50, 4);
        let response = guard_router(guard.clone())
            .oneshot(
                Request::builder()
                    .uri("/api/v2/events")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(guard.snapshot()["timeout_total"], 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn inflight_limit_rejects_with_503() {
        let guard = guard_of(5_000, 1);
        let router = guard_router(guard.clone());
        let held = tokio::spawn({
            let router = router.clone();
            async move {
                router
                    .oneshot(
                        Request::builder()
                            .uri("/slow")
                            .body(axum::body::Body::empty())
                            .unwrap(),
                    )
                    .await
                    .unwrap()
                    .status()
            }
        });
        // 等第一个请求真正占住名额（在途计数从 0 变 1）。
        for _ in 0..100 {
            if guard.snapshot()["inflight"] == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let response = router.oneshot(fast_request()).await.unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = body_json(response).await;
        assert_eq!(body["code"], "too_many_inflight");
        assert_eq!(body["max_inflight"], 1);
        assert_eq!(held.await.unwrap(), StatusCode::OK);
        let snapshot = guard.snapshot();
        assert_eq!(snapshot["rejected_total"], 1);
        assert_eq!(snapshot["inflight"], 0);
    }

    #[tokio::test]
    async fn rate_limit_rejects_after_burst_with_retry_after() {
        let guard = guard_with_rate(60, 2, 10);
        let router = guard_router(guard.clone());
        for _ in 0..2 {
            let response = router.clone().oneshot(fast_request()).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
        }
        let response = router.clone().oneshot(fast_request()).await.unwrap();
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        let retry_header = response
            .headers()
            .get(axum::http::header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_string();
        let body = body_json(response).await;
        assert_eq!(body["code"], "rate_limited");
        assert_eq!(body["limit_per_minute"], 60);
        assert_eq!(body["burst"], 2);
        let retry_after_ms = body["retry_after_ms"].as_u64().unwrap();
        assert!(
            (900..=1_100).contains(&retry_after_ms),
            "按每分钟 60 次补一个令牌应约 1000ms，实际 {retry_after_ms}"
        );
        assert!(!retry_header.is_empty(), "429 必须带 Retry-After 头");
        assert_eq!(guard.snapshot()["rate_limited_total"], 1);

        // 补满令牌后恢复放行（这里直接把桶时间往前拨，避免测试真等 1 秒）。
        {
            let mut buckets = guard.buckets.lock().unwrap();
            let bucket = buckets.get_mut("direct").unwrap();
            bucket.tokens = 2.0;
        }
        let response = router.oneshot(fast_request()).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }

    #[test]
    fn token_bucket_keys_are_isolated_and_disabled_mode_never_limits() {
        let guard = guard_with_rate(60, 1, 10);
        let now = Instant::now();
        assert_eq!(guard.take_token("10.0.0.1", now), None);
        let retry = guard.take_token("10.0.0.1", now);
        assert!(retry.is_some());
        // 另一个客户端有自己的桶。
        assert_eq!(guard.take_token("10.0.0.2", now), None);

        let disabled = guard_with_rate(0, 1, 10);
        for _ in 0..10 {
            assert_eq!(disabled.take_token("10.0.0.1", now), None);
        }
    }

    #[test]
    fn login_failures_lock_window_and_success_clears() {
        let guard = guard_with_rate(0, 1, 3);
        let now = Instant::now();
        assert_eq!(guard.login_blocked("1.2.3.4", now), None);
        assert_eq!(guard.note_login_failure("1.2.3.4", now), None);
        assert_eq!(guard.note_login_failure("1.2.3.4", now), None);
        assert_eq!(guard.login_blocked("1.2.3.4", now), None);
        // 达到阈值后锁定，retry_after 不超过窗口长度。
        assert_eq!(guard.note_login_failure("1.2.3.4", now), None);
        let retry = guard.login_blocked("1.2.3.4", now).expect("第 3 次失败后应锁定");
        assert!(retry <= LOGIN_FAILURE_WINDOW.as_millis() as u64);
        // 成功登录清零。
        guard.clear_login_failures("1.2.3.4");
        assert_eq!(guard.login_blocked("1.2.3.4", now), None);
        // 窗口外的旧失败不再计数。
        guard.note_login_failure("5.6.7.8", now);
        guard.note_login_failure("5.6.7.8", now);
        let later = now + LOGIN_FAILURE_WINDOW + Duration::from_secs(1);
        assert_eq!(guard.login_blocked("5.6.7.8", later), None);
    }

    #[test]
    fn caliber_mentions_rate_limit_and_login_throttle() {
        assert!(GUARD_CALIBER.contains("429"));
        assert!(GUARD_CALIBER.contains("Retry-After"));
        assert!(GUARD_CALIBER.contains("登录失败"));
        assert!(GUARD_CALIBER.contains("X-Forwarded-For"));
        assert!(GUARD_CALIBER.contains("504"));
        assert!(GUARD_CALIBER.contains("503"));
        assert!(GUARD_CALIBER.contains("too_many_connections"));
    }

    #[test]
    fn connection_limits_default_and_clamp() {
        let (config, warnings) = resolve_connections(None, None);
        assert_eq!(config.max, DEFAULT_MAX_CONNECTIONS);
        assert_eq!(config.acquire, Duration::from_millis(DEFAULT_CONNECTION_ACQUIRE_MS));
        assert!(warnings.is_empty());

        // 4 低于下限 8、0 低于下限 1：两个都回落默认并各给一条中文 warn。
        let (config, warnings) = resolve_connections(Some("4"), Some("0"));
        assert_eq!(config.max, DEFAULT_MAX_CONNECTIONS);
        assert_eq!(config.acquire, Duration::from_millis(DEFAULT_CONNECTION_ACQUIRE_MS));
        assert_eq!(warnings.len(), 2, "{warnings:?}");

        let (config, warnings) = resolve_connections(Some("4096"), Some("250"));
        assert_eq!(config.max, 4096);
        assert_eq!(config.acquire, Duration::from_millis(250));
        assert!(warnings.is_empty());

        let (config, warnings) = resolve_connections(Some("abc"), Some("99999"));
        assert_eq!(config.max, DEFAULT_MAX_CONNECTIONS);
        assert_eq!(warnings.len(), 2);
    }

    #[tokio::test]
    async fn connection_slots_cap_concurrent_connections() {
        let state = ConnectionLimitState::new(ConnectionLimitConfig {
            max: 2,
            acquire: Duration::from_millis(20),
        });
        let first = state.acquire().await.expect("第一个名额应拿到");
        let second = state.acquire().await.expect("第二个名额应拿到");
        assert!(state.acquire().await.is_none(), "第三个应该等不到名额");
        assert_eq!(state.rejected_total(), 1);
        drop(first);
        let fourth = state.acquire().await;
        assert!(fourth.is_some(), "释放一个名额后应能再拿到");
        drop(second);
        drop(fourth);
        assert_eq!(state.rejected_total(), 1);
    }

    #[tokio::test]
    async fn connection_slot_tracks_active_and_releases_on_drop() {
        let state = ConnectionLimitState::new(ConnectionLimitConfig {
            max: 1,
            acquire: Duration::from_millis(10),
        });
        let permit = state.acquire().await.expect("名额应拿到");
        let slot = ConnectionSlot::granted(Arc::clone(&state), permit);
        assert_eq!(state.active(), 1);
        assert!(state.snapshot()["enforced"].as_bool().unwrap_or(false));
        drop(slot);
        assert_eq!(state.active(), 0);
        assert_eq!(state.rejected_total(), 0);
    }

    #[tokio::test]
    async fn connection_rejection_is_503_with_retry_after() {
        let response = too_many_connections();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            response.headers().get("retry-after").and_then(|value| value.to_str().ok()),
            Some("1")
        );
        let bytes = axum::body::to_bytes(response.into_body(), 4096).await.unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["code"], "too_many_connections");
        assert!(body["message"].as_str().unwrap_or("").contains("FAULT_PLATFORM_API_MAX_CONNECTIONS"));
    }
}
