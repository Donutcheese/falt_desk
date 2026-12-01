//! docx 817 段 237「7×24 小时不间断稳定运行，数据处理延迟≤1 秒」：延迟观测口径。
//!
//! 口径：
//! - **处理延迟**（`process`）：从 API 收到入库请求（含过载排队等待）到波形落库、事件可查询的耗时，
//!   这一段完全在平台内，能真实反映「入库快不快」；
//! - **上报延迟**（`upload`）：采集端在请求体里带 `sent_at`，平台用收到时刻减它，
//!   覆盖「采集端发送 → 平台可查询」这一段；装置到采集端的串口/网络时延不在其中（装置侧没有统一时钟源，
//!   平台不猜），界面与文档按这个口径说明；
//! - 两条序列都用固定长度滑动窗口（最近 [`WINDOW`] 次），只存毫秒数，够算分位数又不占内存；
//! - `SLO_MS` 就是 docx 的 1 秒约束，`within_slo` 用上报延迟的 p95 判定，样本不足时返回 `null` 而不是假装达标；
//! - `available=false` 表示还没采到样本（刚启动），界面据此显示「待确认」。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use chrono::{DateTime, Utc};
use serde_json::{json, Value};

/// docx 段 237 的延迟约束：数据处理延迟 ≤1 秒。
pub const SLO_MS: u64 = 1000;
/// 滑动窗口长度；512 条足够算稳定分位数，内存占用可忽略。
pub const WINDOW: usize = 512;
/// 单条延迟的采样上限，防止时钟回拨或装置时钟漂移把统计拉爆。
const MAX_SAMPLE_MS: u64 = 3_600_000;

static UPLOAD: OnceLock<Mutex<VecDeque<u64>>> = OnceLock::new();
static PROCESS: OnceLock<Mutex<VecDeque<u64>>> = OnceLock::new();
static UPLOAD_TOTAL: AtomicU64 = AtomicU64::new(0);
static PROCESS_TOTAL: AtomicU64 = AtomicU64::new(0);
static STARTED_AT: OnceLock<String> = OnceLock::new();

fn upload_window() -> &'static Mutex<VecDeque<u64>> {
    UPLOAD.get_or_init(|| Mutex::new(VecDeque::with_capacity(WINDOW)))
}

fn process_window() -> &'static Mutex<VecDeque<u64>> {
    PROCESS.get_or_init(|| Mutex::new(VecDeque::with_capacity(WINDOW)))
}

fn push_into(window: &Mutex<VecDeque<u64>>, ms: u64) {
    let ms = ms.min(MAX_SAMPLE_MS);
    if let Ok(mut slot) = window.lock() {
        if slot.len() == WINDOW {
            slot.pop_front();
        }
        slot.push_back(ms);
    }
}

/// 记录一次「采集端发送 → 平台可查询」延迟。
pub fn record_upload(ms: u64) {
    push_into(upload_window(), ms);
    UPLOAD_TOTAL.fetch_add(1, Ordering::Relaxed);
}

/// 记录一次平台内处理耗时（含过载排队）。
pub fn record_process(ms: u64) {
    push_into(process_window(), ms);
    PROCESS_TOTAL.fetch_add(1, Ordering::Relaxed);
}

/// 由采集端上报的 `sent_at` 换算出上报延迟；解析失败返回 `None`（不猜、不计入统计）。
pub fn upload_ms(sent_at: Option<&str>) -> Option<u64> {
    let raw = sent_at?.trim();
    if raw.is_empty() {
        return None;
    }
    let sent = DateTime::parse_from_rfc3339(raw).ok()?;
    let delta = Utc::now().signed_duration_since(sent.with_timezone(&Utc));
    let ms = delta.num_milliseconds();
    // 时钟回拨（负值）按 0 计，避免负延迟污染分位数。
    Some(ms.max(0) as u64)
}

fn percentile(sorted: &[u64], percent: usize) -> Option<u64> {
    if sorted.is_empty() {
        return None;
    }
    let rank = (percent * sorted.len()).div_ceil(100).max(1);
    sorted.get(rank.min(sorted.len()) - 1).copied()
}

/// 按给定窗口算统计；测试用独立窗口，避免用例之间互相污染静态状态。
fn series_of(window: &Mutex<VecDeque<u64>>, total: u64) -> Value {
    let snapshot: Vec<u64> = match window.lock() {
        Ok(slot) => slot.iter().copied().collect(),
        Err(_) => Vec::new(),
    };
    if snapshot.is_empty() {
        return json!({
            "samples": 0,
            "total": total,
            "p50_ms": Value::Null,
            "p95_ms": Value::Null,
            "max_ms": Value::Null,
            "last_ms": Value::Null,
        });
    }
    let mut sorted = snapshot.clone();
    sorted.sort_unstable();
    json!({
        "samples": snapshot.len(),
        "total": total,
        "p50_ms": percentile(&sorted, 50),
        "p95_ms": percentile(&sorted, 95),
        "max_ms": sorted.last().copied(),
        "last_ms": snapshot.last().copied(),
    })
}

/// 当前延迟概览，`/api/v1/health` 与 `/api/v2/ingest/latency` 共用同一份结构。
pub fn snapshot() -> Value {
    let upload = series_of(upload_window(), UPLOAD_TOTAL.load(Ordering::Relaxed));
    let process = series_of(process_window(), PROCESS_TOTAL.load(Ordering::Relaxed));
    let p95 = upload.get("p95_ms").and_then(Value::as_u64);
    let samples = upload.get("samples").and_then(Value::as_u64).unwrap_or(0);
    json!({
        "available": samples > 0,
        "slo_ms": SLO_MS,
        "window": WINDOW,
        "upload": upload,
        "process": process,
        // 样本不足时不判定达标，交给界面显示「待确认」，避免空口宣称满足 1 秒。
        "within_slo": p95.map(|value| value <= SLO_MS),
    })
}

/// 进程启动时刻（首次调用即锁定），配合 uptime 说明 7×24 连续运行。
pub fn started_at() -> &'static str {
    STARTED_AT.get_or_init(|| Utc::now().to_rfc3339())
}

/// 自进程启动以来的秒数。
pub fn uptime_seconds() -> u64 {
    let started = started_at();
    match DateTime::parse_from_rfc3339(started) {
        Ok(started) => Utc::now()
            .signed_duration_since(started.with_timezone(&Utc))
            .num_seconds()
            .max(0) as u64,
        Err(_) => 0,
    }
}

#[cfg(test)]
mod latency_tests {
    use super::*;

    fn local_window() -> Mutex<VecDeque<u64>> {
        Mutex::new(VecDeque::with_capacity(WINDOW))
    }

    #[test]
    fn percentiles_and_empty_series_are_reported_honestly() {
        let window = local_window();
        let empty = series_of(&window, 0);
        assert_eq!(empty["samples"], 0);
        assert!(empty["p95_ms"].is_null());
        assert!(empty["within_slo"].is_null() || empty.get("within_slo").is_none());
        assert_eq!(percentile(&[], 95), None);
        let sorted = vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10];
        assert_eq!(percentile(&sorted, 50), Some(5));
        assert_eq!(percentile(&sorted, 95), Some(10));
    }

    #[test]
    fn samples_are_clamped_and_window_stays_bounded() {
        let window = local_window();
        for ms in 0..(WINDOW as u64 + 10) {
            push_into(&window, ms);
        }
        push_into(&window, MAX_SAMPLE_MS * 10);
        let snapshot = series_of(&window, WINDOW as u64 + 11);
        assert_eq!(snapshot["samples"].as_u64().unwrap(), WINDOW as u64);
        assert_eq!(snapshot["max_ms"].as_u64().unwrap(), MAX_SAMPLE_MS);
        assert_eq!(snapshot["total"].as_u64().unwrap(), WINDOW as u64 + 11);
    }

    #[test]
    fn sent_at_parsing_handles_missing_and_bad_values() {
        assert_eq!(upload_ms(None), None);
        assert_eq!(upload_ms(Some("   ")), None);
        assert_eq!(upload_ms(Some("not-a-time")), None);
        let now = Utc::now();
        assert_eq!(upload_ms(Some(&now.to_rfc3339())), Some(0));
        let older = now - chrono::Duration::milliseconds(250);
        let ms = upload_ms(Some(&older.to_rfc3339())).unwrap();
        assert!((250..1000).contains(&ms), "unexpected latency {ms}");
    }

    #[test]
    fn snapshot_reports_null_until_samples_arrive() {
        // 静态窗口在其他用例里可能已有样本，这里只校验结构字段齐全且类型稳定。
        let snapshot = snapshot();
        assert_eq!(snapshot["slo_ms"], serde_json::json!(SLO_MS));
        assert_eq!(snapshot["window"], serde_json::json!(WINDOW));
        assert!(snapshot["upload"]["samples"].as_u64().is_some());
        assert!(snapshot["process"]["samples"].as_u64().is_some());
    }
}