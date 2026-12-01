//! docx 817 §4.3 段 65「故障类型识别」与段 88「（AI应用预留接口）」。
//!
//! 口径：本模块只做**波形特征规则判定**，给出类型、置信度与判定依据，供复核人员确认；
//! 类型不是「真值」，最终以人工复核为准（复核可改）。规则阈值集中在本文件，便于按现场数据标定。
//! AI 通道当前为预留：`ai_available=false`，不调用任何外部模型，也不静默改写判定结果。

pub const LABEL_GROUND: &str = "接地故障";
pub const LABEL_SHORT: &str = "相间短路";
pub const LABEL_FLASHOVER: &str = "闪络";
pub const LABEL_OPEN: &str = "断线";
pub const LABEL_OVERLOAD: &str = "过载";
pub const LABEL_UNKNOWN: &str = "未分类";

pub const SOURCE_RULES: &str = "rules";
pub const SOURCE_CALLER: &str = "caller";
pub const SOURCE_UNCLASSIFIED: &str = "unclassified";

/// 波头判定门限：峰值相对底噪小于该倍数时认为没有显著行波波头。
pub const HEAD_MIN_PEAK_TO_NOISE: f64 = 3.0;
/// 波头位置门限：取峰值与 3 倍底噪中较大者的该比例。
pub const HEAD_THRESHOLD_RATIO: f64 = 0.35;
/// 参与「波头计数」的幅值下限（相对峰值）。
pub const SECOND_HEAD_RATIO: f64 = 0.5;
/// 两个波头之间的最小样点间隔，避免把同一波头的振铃算成第二个波头。
pub const HEAD_MIN_SEPARATION: usize = 5;
/// 脉宽统计用的幅值下限（相对峰值）。
pub const PULSE_WIDTH_RATIO: f64 = 0.2;
/// 尾部偏移占比达到该值时判为接地故障（存在持续零序/直流分量）。
pub const TAIL_OFFSET_RATIO: f64 = 0.2;
/// 闪络的脉宽占比上限（%）。
pub const FLASHOVER_MAX_WIDTH_PCT: f64 = 2.0;
/// 断线的脉宽占比区间与峰值比上限（低置信度提示）。
pub const OPEN_MIN_WIDTH_PCT: f64 = 2.0;
pub const OPEN_MAX_WIDTH_PCT: f64 = 20.0;
pub const OPEN_MAX_PEAK_TO_NOISE: f64 = 6.0;
/// 过载判定：平均幅值 / 额定电流达到该值且没有显著波头。
pub const OVERLOAD_MEAN_RATIO: f64 = 1.1;

/// 波形特征：全部为标量，便于写入审计与展示。
#[derive(Debug, Clone)]
pub struct WaveFeatures {
    pub sample_count: usize,
    pub baseline: f64,
    pub peak: f64,
    pub noise: f64,
    pub peak_to_noise: f64,
    pub head_index: Option<usize>,
    pub pulse_width: usize,
    pub pulse_width_pct: f64,
    pub tail_offset_ratio: f64,
    pub heads: usize,
    /// 平均幅值 / 额定电流；未给额定电流时为 None。
    pub mean_to_rated: Option<f64>,
}

/// 判定结果：`source` 区分「规则判定」「调用方指定」「未分类」。
#[derive(Debug, Clone)]
pub struct Classification {
    pub code: String,
    pub label: String,
    pub confidence: f64,
    pub source: String,
    pub evidence: Vec<String>,
    pub ai_available: bool,
    pub ai_message: String,
}

fn median(values: &mut [f64]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    values.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mid = values.len() / 2;
    if values.len() % 2 == 0 {
        (values[mid - 1] + values[mid]) / 2.0
    } else {
        values[mid]
    }
}

/// 提取波形特征。空波形返回全零特征，调用方按「未分类」处理。
pub fn extract_features(samples: &[i32]) -> WaveFeatures {
    let count = samples.len();
    if count == 0 {
        return WaveFeatures {
            sample_count: 0,
            baseline: 0.0,
            peak: 0.0,
            noise: 0.0,
            peak_to_noise: 0.0,
            head_index: None,
            pulse_width: 0,
            pulse_width_pct: 0.0,
            tail_offset_ratio: 0.0,
            heads: 0,
            mean_to_rated: None,
        };
    }
    let head_len = (count / 20).max(1);
    let mut head_values: Vec<f64> = samples[..head_len].iter().map(|v| *v as f64).collect();
    let baseline = median(&mut head_values);
    let mut deviations: Vec<f64> = samples[..head_len].iter().map(|v| (*v as f64 - baseline).abs()).collect();
    // MAD → 标准差近似（1.4826），对单点毛刺不敏感。
    let noise = median(&mut deviations) * 1.4826;

    let mut peak = 0.0_f64;
    for value in samples.iter() {
        let deviation = (*value as f64 - baseline).abs();
        if deviation > peak {
            peak = deviation;
        }
    }
    let peak_to_noise = if noise > 0.0 { peak / noise } else { peak };

    let head_threshold = (peak * HEAD_THRESHOLD_RATIO).max(3.0 * noise);
    let head_index = if peak_to_noise >= HEAD_MIN_PEAK_TO_NOISE {
        samples
            .iter()
            .position(|value| (*value as f64 - baseline).abs() >= head_threshold)
    } else {
        None
    };

    let mut pulse_width = 0_usize;
    if let Some(head) = head_index {
        let limit = peak * PULSE_WIDTH_RATIO;
        for value in &samples[head..] {
            if (*value as f64 - baseline).abs() >= limit {
                pulse_width += 1;
            } else {
                break;
            }
        }
    }
    let pulse_width_pct = if count > 0 {
        pulse_width as f64 * 100.0 / count as f64
    } else {
        0.0
    };

    let tail_len = (count / 10).max(1);
    let tail_mean = samples[count - tail_len..]
        .iter()
        .map(|v| *v as f64)
        .sum::<f64>()
        / tail_len as f64;
    let tail_offset_ratio = if peak > 0.0 {
        (tail_mean - baseline) / peak
    } else {
        0.0
    };

    let mut heads = 0_usize;
    if peak > 0.0 {
        let threshold = peak * SECOND_HEAD_RATIO;
        let mut last_index: Option<usize> = None;
        for (index, value) in samples.iter().enumerate() {
            if (*value as f64 - baseline).abs() >= threshold {
                let separated = last_index.is_none_or(|last| index.saturating_sub(last) >= HEAD_MIN_SEPARATION);
                if separated {
                    heads += 1;
                }
                last_index = Some(index);
            }
        }
    }

    WaveFeatures {
        sample_count: count,
        baseline,
        peak,
        noise,
        peak_to_noise,
        head_index,
        pulse_width,
        pulse_width_pct,
        tail_offset_ratio,
        heads,
        mean_to_rated: None,
    }
}

/// 带额定电流时补出「平均幅值 / 额定」特征（只在给了额定电流时生效）。
pub fn with_rated_current(mut features: WaveFeatures, samples: &[i32], rated_current: Option<f64>) -> WaveFeatures {
    features.mean_to_rated = match rated_current {
        Some(rated) if rated.is_finite() && rated > 0.0 && !samples.is_empty() => {
            let mean = samples.iter().map(|value| (*value as f64).abs()).sum::<f64>() / samples.len() as f64;
            Some(mean / rated)
        }
        _ => None,
    };
    features
}

fn evidence(features: &WaveFeatures) -> Vec<String> {
    let mut items = vec![
        format!("峰值/底噪 = {:.2}", features.peak_to_noise),
        format!("波头数 = {}", features.heads),
        format!("脉宽占比 = {:.2}%", features.pulse_width_pct),
        format!("尾部偏移占比 = {:.2}", features.tail_offset_ratio),
    ];
    if let Some(ratio) = features.mean_to_rated {
        items.push(format!("平均幅值/额定 = {:.2}", ratio));
    }
    items
}

fn result(code: &str, label: &str, confidence: f64, source: &str, features: &WaveFeatures) -> Classification {
    Classification {
        code: code.to_string(),
        label: label.to_string(),
        confidence,
        source: source.to_string(),
        evidence: evidence(features),
        ai_available: false,
        ai_message: "AI 故障类型通道已预留，当前版本未接入模型；上面是波形规则判定结果，需人工复核确认。"
            .to_string(),
    }
}

/// 规则判定。顺序即优先级：无波头 → 尾部持续偏移（接地）→ 多波头（短路）→ 窄脉冲（闪络）→ 中等脉宽（断线）。
pub fn classify_by_rules(features: &WaveFeatures) -> Classification {
    if features.sample_count == 0 {
        return result("unknown", LABEL_UNKNOWN, 0.0, SOURCE_UNCLASSIFIED, features);
    }
    if features.peak_to_noise < HEAD_MIN_PEAK_TO_NOISE {
        if let Some(ratio) = features.mean_to_rated {
            if ratio >= OVERLOAD_MEAN_RATIO {
                return result("overload", LABEL_OVERLOAD, 0.6, SOURCE_RULES, features);
            }
        }
        return result("unknown", LABEL_UNKNOWN, 0.3, SOURCE_UNCLASSIFIED, features);
    }
    if features.tail_offset_ratio.abs() >= TAIL_OFFSET_RATIO {
        return result("ground", LABEL_GROUND, 0.55, SOURCE_RULES, features);
    }
    if features.heads >= 2 {
        return result("short", LABEL_SHORT, 0.6, SOURCE_RULES, features);
    }
    if features.pulse_width_pct <= FLASHOVER_MAX_WIDTH_PCT {
        return result("flashover", LABEL_FLASHOVER, 0.6, SOURCE_RULES, features);
    }
    if features.pulse_width_pct >= OPEN_MIN_WIDTH_PCT
        && features.pulse_width_pct <= OPEN_MAX_WIDTH_PCT
        && features.peak_to_noise < OPEN_MAX_PEAK_TO_NOISE
    {
        return result("open_conductor", LABEL_OPEN, 0.4, SOURCE_RULES, features);
    }
    result("unknown", LABEL_UNKNOWN, 0.3, SOURCE_UNCLASSIFIED, features)
}

/// 直接从样点判定（含可选额定电流）。
pub fn classify_samples(samples: &[i32], rated_current: Option<f64>) -> Classification {
    let features = with_rated_current(extract_features(samples), samples, rated_current);
    classify_by_rules(&features)
}

/// 调用方显式指定类型时，判定结果以调用方为准，只回带来源标记。
pub fn caller_classification(label: &str) -> Classification {
    Classification {
        code: "caller".to_string(),
        label: label.to_string(),
        confidence: 0.0,
        source: SOURCE_CALLER.to_string(),
        evidence: vec!["类型由调用方在诊断请求中指定，未经规则判定。".to_string()],
        ai_available: false,
        ai_message: "AI 故障类型通道已预留，当前版本未接入模型；类型来自调用方指定。".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pulse(samples: &mut [i32], index: usize, value: i32) {
        samples[index] = value;
    }

    fn classify(samples: &[i32], rated: Option<f64>) -> Classification {
        classify_samples(samples, rated)
    }

    #[test]
    fn empty_waveform_is_unclassified() {
        let result = classify(&[], None);
        assert_eq!(result.label, LABEL_UNKNOWN);
        assert_eq!(result.source, SOURCE_UNCLASSIFIED);
        assert_eq!(result.confidence, 0.0);
    }

    #[test]
    fn flat_waveform_without_rated_is_unclassified() {
        let result = classify(&vec![0; 480], None);
        assert_eq!(result.label, LABEL_UNKNOWN);
        assert!(result.evidence.iter().any(|item| item.contains("波头数 = 0")));
    }

    #[test]
    fn steady_current_above_rating_is_overload() {
        let samples = vec![1200; 480];
        let result = classify(&samples, Some(1000.0));
        assert_eq!(result.label, LABEL_OVERLOAD);
        assert_eq!(result.source, SOURCE_RULES);
        assert!(result.evidence.iter().any(|item| item.contains("平均幅值/额定 = 1.20")));
    }

    #[test]
    fn narrow_pulse_is_flashover() {
        let mut samples = vec![0; 480];
        pulse(&mut samples, 10, 12_000);
        let result = classify(&samples, None);
        assert_eq!(result.label, LABEL_FLASHOVER);
        assert_eq!(result.confidence, 0.6);
    }

    #[test]
    fn sustained_tail_offset_is_ground_fault() {
        let mut samples = vec![0; 480];
        pulse(&mut samples, 10, 1000);
        for value in samples.iter_mut().skip(300) {
            *value = 400;
        }
        let result = classify(&samples, None);
        assert_eq!(result.label, LABEL_GROUND);
    }

    #[test]
    fn two_comparable_heads_is_short_circuit() {
        let mut samples = vec![0; 480];
        pulse(&mut samples, 10, 1000);
        pulse(&mut samples, 200, 900);
        let result = classify(&samples, None);
        assert_eq!(result.label, LABEL_SHORT);
        assert!(result.evidence.iter().any(|item| item.contains("波头数 = 2")));
    }

    #[test]
    fn medium_width_low_peak_is_open_conductor() {
        let mut samples = vec![0i32; 480];
        for (index, value) in samples.iter_mut().enumerate().take(48) {
            *value = if index % 2 == 0 { 20 } else { -20 };
        }
        for value in samples.iter_mut().skip(200).take(12) {
            *value = 100;
        }
        let result = classify(&samples, None);
        assert_eq!(result.label, LABEL_OPEN);
        assert_eq!(result.confidence, 0.4);
    }

    #[test]
    fn caller_type_wins_and_marks_source() {
        let result = caller_classification("单相接地");
        assert_eq!(result.label, "单相接地");
        assert_eq!(result.source, SOURCE_CALLER);
        assert!(!result.ai_available);
        assert!(result.ai_message.contains("预留"));
    }

    #[test]
    fn features_expose_head_and_pulse_width() {
        let mut samples = vec![0; 480];
        pulse(&mut samples, 10, 12_000);
        let features = extract_features(&samples);
        assert_eq!(features.head_index, Some(10));
        assert_eq!(features.heads, 1);
        assert_eq!(features.pulse_width, 1);
        assert!(features.tail_offset_ratio.abs() < 0.05);
    }

    #[test]
    fn rated_current_is_only_added_when_provided() {
        let samples = vec![500i32; 480];
        let features = extract_features(&samples);
        assert!(features.mean_to_rated.is_none());
        let with_rated = with_rated_current(features, &samples, Some(1000.0));
        assert_eq!(with_rated.mean_to_rated, Some(0.5));
    }
}
