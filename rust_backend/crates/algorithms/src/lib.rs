//! 测距与滤波。双端公式与生产 Python `double_end_by_times` 一致：
//! `d_A = (L + v * (t_B - t_A)) / 2`，越界拒绝，不钳位。
//! 单端保留 direct / remote 两个候选。
//! 波头这里是确定性的 Teager 主峰索引，不是 MATLAB `BdWTF3` 全候选搜索。

pub mod manual;

#[derive(Debug, Clone, PartialEq)]
pub struct DoubleEndResult {
    pub distance_from_a_km: f64,
    pub distance_from_b_km: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SingleEndCandidates {
    pub direct_km: f64,
    pub remote_km: f64,
}

pub fn double_end_by_times(
    line_length_km: f64,
    wave_speed_km_per_ms: f64,
    t_a_ms: f64,
    t_b_ms: f64,
) -> Result<DoubleEndResult, String> {
    if !line_length_km.is_finite() || line_length_km < 0.0 {
        return Err("线路长度无效".to_string());
    }
    if !wave_speed_km_per_ms.is_finite() || wave_speed_km_per_ms <= 0.0 {
        return Err("波速无效".to_string());
    }
    if !t_a_ms.is_finite() || !t_b_ms.is_finite() {
        return Err("时间无效".to_string());
    }
    let raw_a = (line_length_km + wave_speed_km_per_ms * (t_b_ms - t_a_ms)) / 2.0;
    if !raw_a.is_finite() || raw_a < 0.0 || raw_a > line_length_km {
        return Err(format!(
            "双端时间差对应距离越界: distance_from_a={raw_a:.6} km, line_length={line_length_km:.6} km"
        ));
    }
    Ok(DoubleEndResult {
        distance_from_a_km: raw_a,
        distance_from_b_km: line_length_km - raw_a,
    })
}

pub fn single_end_candidates(
    line_length_km: f64,
    wave_speed_km_per_ms: f64,
    t1_ms: f64,
    t2_ms: f64,
) -> Result<SingleEndCandidates, String> {
    if line_length_km < 0.0 || !line_length_km.is_finite() {
        return Err("线路长度无效".to_string());
    }
    if !wave_speed_km_per_ms.is_finite() || wave_speed_km_per_ms <= 0.0 {
        return Err("波速无效".to_string());
    }
    if !t1_ms.is_finite() || !t2_ms.is_finite() {
        return Err("时间无效".to_string());
    }
    let direct = wave_speed_km_per_ms * (t2_ms - t1_ms).abs() / 2.0;
    if !direct.is_finite() || direct < 0.0 || direct > line_length_km {
        return Err(format!("单端距离越界: direct={direct:.6} km"));
    }
    Ok(SingleEndCandidates {
        direct_km: direct,
        remote_km: line_length_km - direct,
    })
}

pub fn mean_detrend(samples: &[f32]) -> Vec<f32> {
    if samples.is_empty() {
        return Vec::new();
    }
    let mean = samples.iter().sum::<f32>() / samples.len() as f32;
    samples.iter().map(|value| value - mean).collect()
}

pub fn teager_energy(samples: &[f32]) -> Vec<f32> {
    if samples.len() < 3 {
        return vec![0.0; samples.len()];
    }
    let mut out = vec![0.0; samples.len()];
    for index in 1..samples.len() - 1 {
        out[index] = samples[index] * samples[index] - samples[index - 1] * samples[index + 1];
    }
    out
}

pub fn morphology_open_close(samples: &[f32], radius: usize) -> Vec<f32> {
    let radius = radius.max(1);
    let opened = dilate(&erode(samples, radius), radius);
    erode(&dilate(&opened, radius), radius)
}

pub fn gaussian_detail(samples: &[f32]) -> Vec<f32> {
    if samples.is_empty() {
        return Vec::new();
    }
    let mut smooth = vec![0.0; samples.len()];
    for index in 0..samples.len() {
        let left = if index == 0 {
            samples[0]
        } else {
            samples[index - 1]
        };
        let right = if index + 1 == samples.len() {
            samples[index]
        } else {
            samples[index + 1]
        };
        smooth[index] = left * 0.25 + samples[index] * 0.5 + right * 0.25;
    }
    samples
        .iter()
        .zip(smooth)
        .map(|(raw, low)| raw - low)
        .collect()
}

/// 返回 Teager 能量绝对值最大的内部样点。全零或样本不足时没有波头。
pub fn wavehead_index(samples: &[f32]) -> Option<usize> {
    let energy = teager_energy(samples);
    let mut best: Option<(usize, f32)> = None;
    for (index, value) in energy
        .iter()
        .copied()
        .enumerate()
        .skip(1)
        .take(energy.len().saturating_sub(2))
    {
        let magnitude = value.abs();
        if magnitude == 0.0 || !magnitude.is_finite() {
            continue;
        }
        match best {
            Some((_, current)) if magnitude <= current => {}
            _ => best = Some((index, magnitude)),
        }
    }
    best.map(|(index, _)| index)
}

fn erode(samples: &[f32], radius: usize) -> Vec<f32> {
    samples
        .iter()
        .enumerate()
        .map(|(index, _)| {
            let start = index.saturating_sub(radius);
            let end = (index + radius + 1).min(samples.len());
            samples[start..end]
                .iter()
                .copied()
                .fold(f32::INFINITY, f32::min)
        })
        .collect()
}

fn dilate(samples: &[f32], radius: usize) -> Vec<f32> {
    samples
        .iter()
        .enumerate()
        .map(|(index, _)| {
            let start = index.saturating_sub(radius);
            let end = (index + radius + 1).min(samples.len());
            samples[start..end]
                .iter()
                .copied()
                .fold(f32::NEG_INFINITY, f32::max)
        })
        .collect()
}

/// 在同一份录波里找「第二个到达波头」，供单端测距使用。
///
/// 做法：先算 Teager 能量，从 `after_index + min_separation` 开始找**第一个**局部极大，
/// 且其能量不低于首波头能量的 `threshold_ratio` 倍。返回的是样点索引。
///
/// 边界与限制：
/// - `threshold_ratio` 会被夹到 `0.0..=1.0`；`min_separation` 为 0 时至少跳过 1 个样点，
///   否则会立刻命中首波头本身。
/// - 这是能量门限启发式，不是波头到达时刻的物理解析；低信噪比或两次反射幅度差很大时
///   可能找不到或找错，调用方必须把门限、间隔与两个波头的位置一并记录到证据里。
pub fn next_wavehead(
    samples: &[f32],
    after_index: usize,
    min_separation: usize,
    threshold_ratio: f32,
) -> Option<usize> {
    let energy = teager_energy(samples);
    if energy.len() < 3 || after_index >= energy.len() {
        return None;
    }
    let ratio = if threshold_ratio.is_finite() {
        threshold_ratio.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let threshold = energy[after_index].abs() * ratio;
    let start = after_index.saturating_add(min_separation.max(1));
    if start >= energy.len().saturating_sub(1) {
        return None;
    }
    for index in start..energy.len() - 1 {
        let magnitude = energy[index].abs();
        // 能量为 0 的区域不是波头：否则 `threshold_ratio = 0` 会把第一个静默点当成到达波。
        if !magnitude.is_finite() || magnitude <= 0.0 || magnitude < threshold {
            continue;
        }
        // 必须是局部极大，避免把上升沿当到达点。
        if magnitude >= energy[index - 1].abs() && magnitude >= energy[index + 1].abs() {
            return Some(index);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn double_units_endpoints_and_bounds() {        let hit = double_end_by_times(100.0, 0.3, 1.0, 1.0).unwrap();
        assert!((hit.distance_from_a_km - 50.0).abs() < 1e-9);
        assert!((hit.distance_from_b_km - 50.0).abs() < 1e-9);
        let shifted = double_end_by_times(100.0, 0.2, 10.0, 0.0).unwrap();
        assert!((shifted.distance_from_a_km - 49.0).abs() < 1e-9);
        assert!(double_end_by_times(100.0, 0.3, 0.0, 1000.0).is_err());
        assert!(double_end_by_times(100.0, 0.3, 1000.0, 0.0).is_err());
        let edge = double_end_by_times(10.0, 0.3, 5.0, 5.0).unwrap();
        assert!((edge.distance_from_a_km - 5.0).abs() < 1e-12);
        assert!(double_end_by_times(0.0, 0.3, 1.0, 0.0).is_err());
    }

    #[test]
    fn single_keeps_two_candidates() {
        let both = single_end_candidates(80.0, 0.3, 0.0, 20.0).unwrap();
        assert!((both.direct_km - 3.0).abs() < 1e-12);
        assert!((both.remote_km - 77.0).abs() < 1e-12);
        assert!(single_end_candidates(1.0, 0.3, 0.0, 100.0).is_err());
    }

    #[test]
    fn invalid_inputs_and_endpoint_order() {
        for speed in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert!(single_end_candidates(10.0, speed, 0.0, 1.0).is_err());
        }
        assert!(single_end_candidates(10.0, 0.3, f64::NAN, 1.0).is_err());
        assert!(double_end_by_times(10.0, 1.0, -f64::MAX, f64::MAX).is_err());
        assert_eq!(
            double_end_by_times(10.0, 1.0, 10.0, 0.0)
                .unwrap()
                .distance_from_a_km,
            0.0
        );
        assert_eq!(
            double_end_by_times(10.0, 1.0, 0.0, 10.0)
                .unwrap()
                .distance_from_a_km,
            10.0
        );
        assert_eq!(
            single_end_candidates(0.0, 0.3, 1.0, 1.0).unwrap().direct_km,
            0.0
        );
    }

    #[test]
    fn filters_and_missing_wavehead() {
        let flat = mean_detrend(&[1.0, 1.0, 1.0]);
        assert!(flat.iter().all(|value| value.abs() < 1e-6));
        let pulse = [0.0, 0.0, 10.0, 0.0, 0.0];
        assert_eq!(wavehead_index(&pulse), Some(2));
        assert_eq!(wavehead_index(&[0.0, 0.0, 0.0]), None);
        let opened = morphology_open_close(&pulse, 1);
        assert_eq!(opened.len(), pulse.len());
        assert_eq!(gaussian_detail(&pulse).len(), pulse.len());
        assert_eq!(teager_energy(&pulse)[2], 100.0);
    }

    #[test]
    fn second_wavehead_respects_separation_and_threshold() {
        // 首波头在 10，第二个到达波在 1010（幅度略小）。
        let mut samples = vec![0.0f32; 2000];
        samples[10] = 1000.0;
        samples[1010] = 400.0;
        let first = wavehead_index(&samples).unwrap();
        // wavehead_index 取全局能量最大点，理论上是 10（Teager 能量与幅度平方同阶）。
        assert_eq!(first, 10);
        assert_eq!(next_wavehead(&samples, first, 32, 0.1), Some(1010));
        // 门限是能量比（能量≈幅度平方）：400²/1000² = 0.16，因此 0.2 会漏掉第二个波头。
        assert_eq!(next_wavehead(&samples, first, 32, 0.2), None);

        // 间隔太大会跳过第二个波头。
        assert_eq!(next_wavehead(&samples, first, 1500, 0.2), None);
        // 门限高于第二个波头的相对幅度就找不到。
        assert_eq!(next_wavehead(&samples, first, 32, 1.0), None);
        // 只有单脉冲时没有第二个波头。
        let mut single = vec![0.0f32; 2000];
        single[10] = 1000.0;
        assert_eq!(next_wavehead(&single, 10, 32, 0.0), None);
    }
}
