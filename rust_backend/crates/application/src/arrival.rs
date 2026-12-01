//! 波头到达时刻估计。
//!
//! 约定（与 `AGENTS.md` 的度量要求一致）：
//! - 样点按 `sample_rate_hz` 换算成毫秒，不假设固定采样率；
//! - 波头索引来自 `algorithms::wavehead_index`（Teager 主峰），不是 MATLAB `BdWTF3` 全候选搜索；
//! - 绝对时刻优先用装置 GPS 时标（`clock_text`），没有 GPS 时只用接收时间，并显式标注来源，
//!   由调用方决定是否允许参与双端测距。

use algorithms::wavehead_index;
use chrono::{DateTime, NaiveDateTime, Utc};
use domain::WaveMetadata;
use thiserror::Error;

/// 到达时刻的时标来源。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArrivalClock {
    /// 装置 GPS 时标可用，跨装置可直接比较。
    GpsSynchronized,
    /// 只有平台接收时间，跨装置不可直接比较。
    ReceiveOnly,
}

impl ArrivalClock {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::GpsSynchronized => "gps",
            Self::ReceiveOnly => "receive",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ArrivalEstimate {
    /// 波头在样点数组中的索引。
    pub head_index: usize,
    /// 波头相对首样点的偏移（毫秒）。
    pub offset_ms: f64,
    /// 首样点的绝对时刻（Unix 毫秒，浮点保留亚毫秒）。
    pub sample_origin_ms: f64,
    pub clock: ArrivalClock,
    /// 实际参与换算的时标原文（便于追溯）。
    pub clock_text: String,
}

impl ArrivalEstimate {
    /// 波头绝对到达时刻（毫秒）。
    pub fn arrival_ms(&self) -> f64 {
        self.sample_origin_ms + self.offset_ms
    }
}

#[derive(Debug, Error, Clone, PartialEq)]
pub enum ArrivalError {
    #[error("波形完整性为 {0}，不能参与测距")]
    IntegrityNotComplete(String),
    #[error("采样率缺失或无效，无法换算到达时刻")]
    MissingSampleRate,
    #[error("样点数不一致：元数据 {expected}，实际 {actual}")]
    SampleCountMismatch { expected: u64, actual: usize },
    #[error("未检测到波头（样点全零或过短）")]
    NoWavehead,
    #[error("时标无法解析（clock_text={clock_text:?}，received_at={received_at:?}）")]
    ClockUnparsable {
        clock_text: Option<String>,
        received_at: String,
    },
}

/// 计算波头到达时刻。`samples` 必须是该波形的原始样点（i32，未标定）。
pub fn estimate_arrival(
    wave: &WaveMetadata,
    samples: &[i32],
) -> Result<ArrivalEstimate, ArrivalError> {
    if wave.integrity != "complete" {
        return Err(ArrivalError::IntegrityNotComplete(wave.integrity.clone()));
    }
    if wave.sample_count != samples.len() as u64 {
        return Err(ArrivalError::SampleCountMismatch {
            expected: wave.sample_count,
            actual: samples.len(),
        });
    }
    let Some(rate_hz) = wave
        .sample_rate_hz
        .filter(|value| value.is_finite() && *value > 0.0)
    else {
        return Err(ArrivalError::MissingSampleRate);
    };

    let signal: Vec<f32> = samples.iter().map(|value| *value as f32).collect();
    let Some(head_index) = wavehead_index(&signal) else {
        return Err(ArrivalError::NoWavehead);
    };
    let offset_ms = head_index as f64 / rate_hz * 1000.0;

    let gps_clock = wave
        .clock_text
        .as_deref()
        .and_then(parse_clock_ms)
        .map(|ms| (ms, wave.clock_text.clone().unwrap_or_default()));
    let receive_clock = parse_clock_ms(&wave.received_at);

    let unparsable = || ArrivalError::ClockUnparsable {
        clock_text: wave.clock_text.clone(),
        received_at: wave.received_at.clone(),
    };
    let (sample_origin_ms, clock, clock_text) = match (wave.gps_valid, gps_clock, receive_clock) {
        (true, Some((ms, text)), _) => (ms, ArrivalClock::GpsSynchronized, text),
        (true, None, Some(ms)) => (ms, ArrivalClock::ReceiveOnly, wave.received_at.clone()),
        (true, None, None) => return Err(unparsable()),
        (false, _, Some(ms)) => (ms, ArrivalClock::ReceiveOnly, wave.received_at.clone()),
        (false, _, None) => return Err(unparsable()),
    };

    Ok(ArrivalEstimate {
        head_index,
        offset_ms,
        sample_origin_ms,
        clock,
        clock_text,
    })
}

/// 解析时标为 Unix 毫秒。支持 RFC3339 与常见的无时区写法（无时区按 UTC 解释）。
///
/// 入库的 `clock_text` 由 `protocol-core` 渲染为
/// `2014-04-23 23:17:53.000 (us=0, ns=0)` 这类带微秒/纳秒括注的形式，这里先截掉括注再解析，
/// 否则自身的时标格式会解析失败、被迫退回接收时间。
pub fn parse_clock_ms(text: &str) -> Option<f64> {
    let raw = text.trim();
    let trimmed = raw
        .split(" (")
        .next()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(raw);
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(parsed) = DateTime::parse_from_rfc3339(trimmed) {
        // 整秒 + 纳秒小数，避免 timestamp_millis 已经含毫秒导致重复累加。
        return Some(
            parsed.timestamp() as f64 * 1000.0 + f64::from(parsed.timestamp_subsec_nanos()) / 1e6,
        );
    }
    const FORMATS: [&str; 4] = [
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%d %H:%M:%S",
    ];
    for format in FORMATS {
        if let Ok(parsed) = NaiveDateTime::parse_from_str(trimmed, format) {
            return Some(parsed.and_utc().timestamp_millis() as f64);
        }
    }
    None
}

/// 把 Unix 毫秒格式化成 RFC3339（UTC，毫秒精度），用于结果表与审计。
pub fn format_ms(ms: f64) -> String {
    let whole = ms.trunc() as i64;
    match DateTime::<Utc>::from_timestamp_millis(whole) {
        Some(value) => value.to_rfc3339(),
        None => ms.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wave(clock: Option<&str>, gps: bool, rate: f64, sample_count: u64) -> WaveMetadata {
        WaveMetadata {
            wave_id: "w-1".into(),
            device_id: "dev-1".into(),
            packet_type: 1,
            wave_kind: "traveling_wave_current".into(),
            profile: "test".into(),
            encoding: "i16_be_single".into(),
            channel_count: 1,
            sample_count,
            sample_rate_hz: Some(rate),
            sample_rate_source: "frame".into(),
            ratio_u32: Some(1000),
            gps_valid: gps,
            clock_text: clock.map(str::to_string),
            integrity: "complete".into(),
            pack_status: None,
            raw_digest: "digest".into(),
            received_at: "2026-10-19T03:00:00.500+00:00".into(),
        }
    }

    #[test]
    fn pulse_offset_uses_real_sample_rate() {
        // 1 MHz：第 500 个样点 = 0.5 ms。
        let mut samples = vec![0i32; 1000];
        samples[500] = 10_000;
        let estimate = estimate_arrival(
            &wave(Some("2026-10-19T11:00:00"), true, 1e6, 1000),
            &samples,
        )
        .expect("应能定位波头");
        assert_eq!(estimate.head_index, 500);
        assert!((estimate.offset_ms - 0.5).abs() < 1e-9);
        assert_eq!(estimate.clock, ArrivalClock::GpsSynchronized);
        assert!((estimate.arrival_ms() - (estimate.sample_origin_ms + 0.5)).abs() < 1e-9);
    }

    #[test]
    fn clock_forms_parse_and_compare() {
        let rfc = parse_clock_ms("2026-10-19T11:00:00.250+00:00").expect("RFC3339");
        let naive = parse_clock_ms("2026-10-19T11:00:00.250").expect("无时区");
        assert!((rfc - naive).abs() < 1e-6);
        assert!(parse_clock_ms("").is_none());
        assert!(parse_clock_ms("不是时间").is_none());
        // 同一时刻的两种写法应给出相同的 UTC 毫秒。
        let z = parse_clock_ms("2026-10-19T11:00:00Z").expect("Z 结尾");
        assert!((z - parse_clock_ms("2026-10-19T11:00:00").unwrap()).abs() < 1e-6);
    }

    #[test]
    fn stored_clock_text_with_us_ns_suffix_parses() {
        // 入库格式由 protocol-core 渲染，带 `(us=..., ns=...)` 括注；必须与裸时标解析结果一致。
        let stamped = parse_clock_ms("2014-04-23 23:17:53.000 (us=0, ns=0)").expect("带括注时标");
        let bare = parse_clock_ms("2014-04-23 23:17:53.000").expect("裸时标");
        assert!((stamped - bare).abs() < 1e-6);
        let with_nanos =
            parse_clock_ms("2014-04-23 23:17:53.250 (us=250, ns=0)").expect("毫秒括注");
        assert!((with_nanos - bare - 250.0).abs() < 1e-6);
        // 只有括注、没有时标时仍视为无法解析。
        assert!(parse_clock_ms("(us=0, ns=0)").is_none());
    }

    #[test]
    fn missing_gps_falls_back_to_receive_clock() {
        let mut samples = vec![0i32; 100];
        samples[10] = 100;
        let estimate = estimate_arrival(
            &wave(Some("2026-10-19T11:00:00"), false, 1e6, 100),
            &samples,
        )
        .expect("回退到接收时间");
        assert_eq!(estimate.clock, ArrivalClock::ReceiveOnly);
        assert_eq!(estimate.clock_text, "2026-10-19T03:00:00.500+00:00");
    }

    #[test]
    fn rejects_incomplete_or_inconsistent_wave() {
        let mut samples = vec![0i32; 10];
        samples[5] = 100;
        let mut meta = wave(Some("2026-10-19T11:00:00"), true, 1e6, 10);
        meta.sample_count = 11;
        assert_eq!(
            estimate_arrival(&meta, &samples),
            Err(ArrivalError::SampleCountMismatch {
                expected: 11,
                actual: 10
            })
        );

        let mut meta = wave(Some("2026-10-19T11:00:00"), true, 1e6, 10);
        meta.integrity = "partial".into();
        assert_eq!(
            estimate_arrival(&meta, &samples),
            Err(ArrivalError::IntegrityNotComplete("partial".into()))
        );

        let mut meta = wave(Some("2026-10-19T11:00:00"), true, 1e6, 10);
        meta.sample_rate_hz = None;
        assert_eq!(
            estimate_arrival(&meta, &samples),
            Err(ArrivalError::MissingSampleRate)
        );
    }

    #[test]
    fn flat_wave_has_no_wavehead() {
        let samples = vec![0i32; 64];
        assert_eq!(
            estimate_arrival(&wave(Some("2026-10-19T11:00:00"), true, 1e6, 64), &samples),
            Err(ArrivalError::NoWavehead)
        );
    }

    #[test]
    fn format_ms_round_trips_to_rfc3339() {
        let ms = parse_clock_ms("2026-10-19T11:00:00.123").unwrap();
        assert_eq!(format_ms(ms), "2026-10-19T11:00:00.123+00:00");
    }
}
