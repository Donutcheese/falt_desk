//! docx 段 45：初步数据预处理——极值过滤、空值剔除、标记异常原始数据。
//!
//! 定位：解析之后、入库之前的一道纯函数预处理。它不碰数据库、不碰网络，
//! 只负责把「这一帧样点能不能入库、入库前要不要钳位、有哪些可疑特征」说清楚。
//!
//! 三条口径（写死在这里，避免调用方各自发明）：
//!
//! 1. **极值过滤用钳位，不删样点。** 行波测距依赖首波到达的样点序号，
//!    删样点会让时序整体错位；超出编码量程的值钳到边界并计数，原始报文的
//!    摘要（`raw_digest`）仍按上报原值计算，方便与装置报文逐字节核对。
//! 2. **空值剔除只针对「没有数据」的帧。** 样点为空、或样点数少于下限，
//!    这种帧进不了波形表，转异常留存（`ingest_quarantine`）等人工处置；
//!    正常的「电流很小」不算空值，不许拿阈值当坏数据判据。
//! 3. **其余可疑特征只打标记，不改数据。** 饱和、长零段、非零占比过低都记录到
//!    质量报告里（`GET /api/v2/waves/{id}/quality`），由人看，不自动丢。

use serde::{Deserialize, Serialize};

/// 预处理口径的中文说明（随接口与文档一起下发，避免各处口径不一致）。
pub const WAVE_QUALITY_CALIBER: &str = "初步数据预处理（docx 段 45）：极值过滤把超出编码量程的样点钳位到边界并计数（不删样点，避免破坏首波时序），空值剔除只针对「样点为空/样点数不足」的帧并转异常留存；饱和、长零段、非零占比过低只打标记不改数据。原始样点摘要仍按上报原值计算，入库样点经过钳位。";

/// 编码量程默认按 i16（-32768..=32767）判定，和采集端主用编码 `i16_be_*` 对齐。
pub const DEFAULT_FULL_SCALE: i32 = 32767;
/// 少于此样点数的帧视为「空值」，转异常留存（一个工频周期 20 ms @ 1 MHz 也有 2 万点）。
pub const DEFAULT_MIN_SAMPLES: usize = 8;
/// 连续零样点达到此长度算「长零段」，标记可疑（不丢帧）。
pub const DEFAULT_MAX_ZERO_RUN: usize = 64;
/// 非零样点占比低于此值算「无信号」，标记可疑（不丢帧）。
pub const DEFAULT_MIN_NONZERO_RATIO: f64 = 0.02;

pub const ENV_FULL_SCALE: &str = "FAULT_PLATFORM_WAVE_FULL_SCALE";
pub const ENV_MIN_SAMPLES: &str = "FAULT_PLATFORM_WAVE_MIN_SAMPLES";
pub const ENV_MAX_ZERO_RUN: &str = "FAULT_PLATFORM_WAVE_MAX_ZERO_RUN";
pub const ENV_MIN_NONZERO_RATIO: &str = "FAULT_PLATFORM_WAVE_MIN_NONZERO_RATIO";

/// 可以入库。
pub const VERDICT_OK: &str = "ok";
/// 可以入库，但有可疑特征。
pub const VERDICT_SUSPECT: &str = "suspect";
/// 不许入库：样点为空或不足，转异常留存。
pub const VERDICT_REJECTED: &str = "rejected";

pub const FLAG_EMPTY_SAMPLES: &str = "empty_samples";
pub const FLAG_TOO_FEW_SAMPLES: &str = "too_few_samples";
pub const FLAG_EXTREME_CLAMPED: &str = "extreme_clamped";
pub const FLAG_SATURATED: &str = "saturated_samples";
pub const FLAG_FLATLINE: &str = "flatline_channel";
pub const FLAG_LOW_SIGNAL: &str = "low_signal";

/// 预处理阈值；全部可用环境变量调，默认值按现网 i16 编码与 1 MHz 采样估的。
#[derive(Debug, Clone, PartialEq)]
pub struct WaveQualityPolicy {
    /// 编码量程（正负对称），超出即钳位。
    pub full_scale: i32,
    /// 样点数下限，低于即判空值。
    pub min_samples: usize,
    /// 长零段阈值（连续零样点数）。
    pub max_zero_run: usize,
    /// 非零占比下限。
    pub min_nonzero_ratio: f64,
}

impl Default for WaveQualityPolicy {
    fn default() -> Self {
        Self {
            full_scale: DEFAULT_FULL_SCALE,
            min_samples: DEFAULT_MIN_SAMPLES,
            max_zero_run: DEFAULT_MAX_ZERO_RUN,
            min_nonzero_ratio: DEFAULT_MIN_NONZERO_RATIO,
        }
    }
}

impl WaveQualityPolicy {
    /// 从环境变量读；读不了或非法时回落默认值并给一条中文告警（不静默）。
    pub fn from_env() -> (Self, Vec<String>) {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    /// 可测版本：`get` 是「变量名 → 原始值」的查询函数。
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> (Self, Vec<String>) {
        let mut warnings = Vec::new();
        let mut policy = Self::default();

        if let Some(raw) = non_empty(get(ENV_FULL_SCALE)) {
            match raw.parse::<i64>() {
                Ok(value) if (1..=i64::from(i32::MAX)).contains(&value) => {
                    policy.full_scale = value as i32;
                }
                _ => warnings.push(format!(
                    "{ENV_FULL_SCALE}={raw} 非法（需要 1..=2147483647 的整数），极值判定沿用默认 {DEFAULT_FULL_SCALE}"
                )),
            }
        }
        if let Some(raw) = non_empty(get(ENV_MIN_SAMPLES)) {
            match raw.parse::<usize>() {
                Ok(value) if value >= 1 => policy.min_samples = value,
                _ => warnings.push(format!(
                    "{ENV_MIN_SAMPLES}={raw} 非法（需要 ≥1 的整数），空值判定沿用默认 {DEFAULT_MIN_SAMPLES}"
                )),
            }
        }
        if let Some(raw) = non_empty(get(ENV_MAX_ZERO_RUN)) {
            match raw.parse::<usize>() {
                Ok(value) if value >= 1 => policy.max_zero_run = value,
                _ => warnings.push(format!(
                    "{ENV_MAX_ZERO_RUN}={raw} 非法（需要 ≥1 的整数），长零段判定沿用默认 {DEFAULT_MAX_ZERO_RUN}"
                )),
            }
        }
        if let Some(raw) = non_empty(get(ENV_MIN_NONZERO_RATIO)) {
            match raw.parse::<f64>() {
                Ok(value) if value.is_finite() && (0.0..=1.0).contains(&value) => {
                    policy.min_nonzero_ratio = value;
                }
                _ => warnings.push(format!(
                    "{ENV_MIN_NONZERO_RATIO}={raw} 非法（需要 0..=1 的小数），无信号判定沿用默认 {DEFAULT_MIN_NONZERO_RATIO}"
                )),
            }
        }
        (policy, warnings)
    }

    /// 阈值随质量报告一起下发，现场看报告就知道判定标准。
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "full_scale": self.full_scale,
            "min_samples": self.min_samples,
            "max_zero_run": self.max_zero_run,
            "min_nonzero_ratio": self.min_nonzero_ratio,
        })
    }
}

fn non_empty(value: Option<String>) -> Option<String> {
    value
        .map(|raw| raw.trim().to_string())
        .filter(|raw| !raw.is_empty())
}

/// 一帧样点的预处理结论。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WaveQuality {
    /// 检查了多少样点。
    pub checked: usize,
    /// 极值钳位的样点数。
    pub clamped: usize,
    /// 钳位后落在量程边界上的样点数（物理饱和，不一定是坏数据）。
    pub saturated: usize,
    /// 最长连续零样点段长度。
    pub zero_run_max: usize,
    /// 非零样点占比。
    pub nonzero_ratio: f64,
    /// `ok` / `suspect` / `rejected`。
    pub verdict: String,
    /// 机器码标记，按字典序去重。
    pub flags: Vec<String>,
    /// 预处理后的样点（极值已钳位）；`rejected` 时保持原样，便于留存原值。
    pub filtered: Vec<i32>,
}

impl WaveQuality {
    pub fn accepted(&self) -> bool {
        self.verdict != VERDICT_REJECTED
    }

    pub fn has_flag(&self, flag: &str) -> bool {
        self.flags.iter().any(|item| item == flag)
    }

    /// 报告体（不含样点本身），接口与库表共用。
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "checked": self.checked,
            "clamped": self.clamped,
            "saturated": self.saturated,
            "zero_run_max": self.zero_run_max,
            "nonzero_ratio": self.nonzero_ratio,
            "verdict": self.verdict,
            "flags": self.flags,
        })
    }
}

/// 预处理主函数：极值过滤（钳位）+ 空值判定 + 可疑特征标记。
pub fn assess(samples: &[i32], policy: &WaveQualityPolicy) -> WaveQuality {
    let checked = samples.len();
    if checked == 0 {
        return WaveQuality {
            checked: 0,
            clamped: 0,
            saturated: 0,
            zero_run_max: 0,
            nonzero_ratio: 0.0,
            verdict: VERDICT_REJECTED.into(),
            flags: vec![FLAG_EMPTY_SAMPLES.into()],
            filtered: Vec::new(),
        };
    }

    let limit = policy.full_scale;
    let mut filtered = Vec::with_capacity(checked);
    let mut clamped = 0_usize;
    let mut saturated = 0_usize;
    let mut zero_run_max = 0_usize;
    let mut zero_run = 0_usize;
    let mut nonzero = 0_usize;

    for &sample in samples {
        let bounded = sample.clamp(-limit, limit);
        if bounded != sample {
            clamped += 1;
        }
        if bounded.abs() == limit {
            saturated += 1;
        }
        if bounded == 0 {
            zero_run += 1;
            zero_run_max = zero_run_max.max(zero_run);
        } else {
            zero_run = 0;
            nonzero += 1;
        }
        filtered.push(bounded);
    }

    let nonzero_ratio = nonzero as f64 / checked as f64;
    let mut flags = Vec::new();
    if checked < policy.min_samples {
        flags.push(FLAG_TOO_FEW_SAMPLES.to_string());
    }
    if clamped > 0 {
        flags.push(FLAG_EXTREME_CLAMPED.to_string());
    }
    if saturated > 0 {
        flags.push(FLAG_SATURATED.to_string());
    }
    if zero_run_max >= policy.max_zero_run {
        flags.push(FLAG_FLATLINE.to_string());
    }
    if nonzero_ratio < policy.min_nonzero_ratio {
        flags.push(FLAG_LOW_SIGNAL.to_string());
    }
    flags.sort();
    flags.dedup();

    let verdict = if checked < policy.min_samples {
        VERDICT_REJECTED
    } else if flags.is_empty() {
        VERDICT_OK
    } else {
        VERDICT_SUSPECT
    };

    WaveQuality {
        checked,
        clamped,
        saturated,
        zero_run_max,
        nonzero_ratio,
        verdict: verdict.to_string(),
        flags,
        filtered,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy() -> WaveQualityPolicy {
        WaveQualityPolicy::default()
    }

    #[test]
    fn extreme_samples_are_clamped_without_dropping_indices() {
        let samples = vec![0, 40_000, -40_000, 100, i32::MIN, 7, 8, 9];
        let report = assess(&samples, &policy());
        assert_eq!(report.checked, 8);
        assert_eq!(report.filtered.len(), 8, "钳位不许删样点，时序要保住");
        assert_eq!(report.filtered[1], DEFAULT_FULL_SCALE);
        assert_eq!(report.filtered[2], -DEFAULT_FULL_SCALE);
        assert_eq!(report.filtered[4], -DEFAULT_FULL_SCALE);
        assert_eq!(report.clamped, 3);
        assert!(report.has_flag(FLAG_EXTREME_CLAMPED));
        assert!(report.has_flag(FLAG_SATURATED));
        assert_eq!(report.verdict, VERDICT_SUSPECT);
        assert!(report.accepted());
    }

    #[test]
    fn empty_and_short_frames_are_rejected_instead_of_stored() {
        let empty = assess(&[], &policy());
        assert_eq!(empty.verdict, VERDICT_REJECTED);
        assert!(empty.has_flag(FLAG_EMPTY_SAMPLES));
        assert!(!empty.accepted());

        let short = assess(&[1, 2, 3], &policy());
        assert_eq!(short.verdict, VERDICT_REJECTED);
        assert!(short.has_flag(FLAG_TOO_FEW_SAMPLES));
        assert_eq!(short.filtered.len(), 3, "被拒的帧保留原样，便于原值留存");
    }

    #[test]
    fn small_currents_are_not_treated_as_empty_values() {
        // 现场常态：线路空载时电流很小但不为零，绝不能当空值丢掉。
        let samples = vec![1, -1, 2, -2, 1, -1, 3, -3];
        let report = assess(&samples, &policy());
        assert_eq!(report.verdict, VERDICT_OK);
        assert!(report.flags.is_empty(), "flags={:?}", report.flags);
    }

    #[test]
    fn long_zero_runs_and_low_signal_are_marked_but_kept() {
        let mut samples = vec![0_i32; DEFAULT_MAX_ZERO_RUN + 4];
        samples[0] = 12;
        let report = assess(&samples, &policy());
        assert!(report.has_flag(FLAG_FLATLINE));
        assert!(report.has_flag(FLAG_LOW_SIGNAL));
        assert_eq!(report.verdict, VERDICT_SUSPECT);
        assert!(report.accepted(), "可疑特征只标记，不许自动丢");
        assert_eq!(report.zero_run_max, DEFAULT_MAX_ZERO_RUN + 3);
    }

    #[test]
    fn flags_are_sorted_and_deduplicated() {
        let samples = vec![0_i32; DEFAULT_MAX_ZERO_RUN];
        let report = assess(&samples, &policy());
        let mut sorted = report.flags.clone();
        sorted.sort();
        assert_eq!(report.flags, sorted);
        let unique: std::collections::BTreeSet<_> = report.flags.iter().collect();
        assert_eq!(unique.len(), report.flags.len());
    }

    #[test]
    fn policy_env_parsing_keeps_defaults_and_explains_bad_values() {
        let (defaulted, warnings) = WaveQualityPolicy::from_lookup(|_| None);
        assert_eq!(defaulted, WaveQualityPolicy::default());
        assert!(warnings.is_empty(), "没配置就不该告警");

        let (custom, warnings) = WaveQualityPolicy::from_lookup(|name| match name {
            ENV_FULL_SCALE => Some(" 1000 ".into()),
            ENV_MIN_SAMPLES => Some("4".into()),
            ENV_MAX_ZERO_RUN => Some("8".into()),
            ENV_MIN_NONZERO_RATIO => Some("0.5".into()),
            _ => None,
        });
        assert_eq!(custom.full_scale, 1000);
        assert_eq!(custom.min_samples, 4);
        assert_eq!(custom.max_zero_run, 8);
        assert_eq!(custom.min_nonzero_ratio, 0.5);
        assert!(warnings.is_empty());

        let (fallback, warnings) = WaveQualityPolicy::from_lookup(|name| match name {
            ENV_FULL_SCALE => Some("0".into()),
            ENV_MIN_SAMPLES => Some("0".into()),
            ENV_MAX_ZERO_RUN => Some("-3".into()),
            ENV_MIN_NONZERO_RATIO => Some("2.5".into()),
            _ => None,
        });
        assert_eq!(fallback, WaveQualityPolicy::default());
        assert_eq!(warnings.len(), 4, "四个非法值都要点名");
        assert!(warnings.iter().all(|line| line.contains("沿用默认")));
    }

    #[test]
    fn policy_json_carries_thresholds_for_the_report() {
        let json = WaveQualityPolicy::default().to_json();
        assert_eq!(json["full_scale"], DEFAULT_FULL_SCALE);
        assert_eq!(json["min_samples"], DEFAULT_MIN_SAMPLES);
        assert_eq!(json["max_zero_run"], DEFAULT_MAX_ZERO_RUN);
        assert_eq!(json["min_nonzero_ratio"], DEFAULT_MIN_NONZERO_RATIO);
    }

    #[test]
    fn report_json_matches_struct_fields() {
        let report = assess(&[0, 40_000, -1, 2, 3, 4, 5, 6], &policy());
        let json = report.to_json();
        assert_eq!(json["checked"], 8);
        assert_eq!(json["clamped"], 1);
        assert_eq!(json["verdict"], report.verdict.as_str());
        assert!(json.get("filtered").is_none(), "报告体不带样点本体");
    }
}
