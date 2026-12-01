//! ALG-PRJ-0722 增强算法；与 Python py-2.0-cpp-core-migration 的执行路径对齐。
mod core;
mod signal;
use crate::manual::{Analysis, Config, Recording, Series};
use core::*;
fn series(name: &str, values: &[f64], dt: f64, start: usize, markers: Vec<usize>) -> Series {
    Series {
        name: name.into(),
        values: values.to_vec(),
        sample_interval_ms: dt,
        start_index: start,
        markers,
    }
}
fn phases(r: &Recording, phase: Option<usize>) -> Result<Vec<Features>, String> {
    if !r.sample_interval_ms.is_finite() || r.sample_interval_ms <= 0.0 || !r.trigger_ms.is_finite()
    {
        return Err("采样间隔必须为正有限值，触发时刻必须为有限值".into());
    }
    let mut out = Vec::new();
    let mut errors = Vec::new();
    for p in 0..3 {
        if phase.is_some_and(|v| v != p) {
            continue;
        }
        match process(r, p) {
            Ok(f) => out.push(f),
            Err(e) => errors.push(format!("{}相:{e}", ["A", "B", "C"][p])),
        }
    }
    if out.is_empty() {
        Err(format!("无法提取波头：{}", errors.join("；")))
    } else {
        Ok(out)
    }
}
fn amplitudes(f: &[Features]) -> [f64; 3] {
    std::array::from_fn(|p| f.iter().find(|f| f.phase == p).map_or(0.0, |f| f.peak))
}
/// 输入电流是有效样点，时间单位为 ms；自动选相不使用外部阈值替代增强管线。
/// first_wave_sigma/search_window_us 属于经典算法配置，Python 增强算法也不消费它们。
pub fn analyze(a: &Recording, b: Option<&Recording>, cfg: &Config) -> Result<Analysis, String> {
    let l = cfg.line_length_km;
    let v = cfg.wave_speed_km_per_ms;
    if !l.is_finite() || l < 0.0 || !v.is_finite() || v <= 0.0 {
        return Err("线路长度必须非负有限，波速必须正有限".into());
    }
    if cfg.phase.is_some_and(|p| p > 2) {
        return Err("相别必须为A/B/C或自动".into());
    }
    if b.is_some() && l <= 0.0 {
        return Err("双端测距必须提供正线路全长".into());
    }
    let pa = phases(a, cfg.phase)?;
    let affected_a = fault_phase(amplitudes(&pa));
    if let Some(b) = b {
        let pb = phases(b, cfg.phase)?;
        let affected_b = fault_phase(amplitudes(&pb));
        let mut chosen: Option<(Pair, f64)> = None;
        for fa in &pa {
            if let Some(fb) = pb.iter().find(|x| x.phase == fa.phase) {
                if let Some(c) = pair(fa, fb, l, v, b.trigger_ms - a.trigger_ms) {
                    let score = c.score
                        + 0.20 * fa.peak.min(fb.peak).ln_1p()
                        + if affected_a.contains(&c.phase) || affected_b.contains(&c.phase) {
                            0.15
                        } else {
                            0.0
                        };
                    if chosen.as_ref().is_none_or(|(_, s)| score > *s) {
                        chosen = Some((c, score));
                    }
                }
            }
        }
        let (c, _) = chosen.ok_or("三相均未找到[0,L]内的双端物理候选")?;
        let fa = pa.iter().find(|f| f.phase == c.phase).unwrap();
        let fb = pb.iter().find(|f| f.phase == c.phase).unwrap();
        let start = c.ia.min(c.ib).saturating_sub(500);
        let stop = (c.ia.max(c.ib) + 500)
            .min(fa.gaussian.len())
            .min(fb.gaussian.len());
        let mut plots = vec![
            series("双端原始波形·A端", &fa.raw, a.sample_interval_ms, 0, vec![]),
            series("双端原始波形·B端", &fb.raw, b.sample_interval_ms, 0, vec![]),
            series("高斯小波细节与波头·A端", &fa.gaussian, fa.dt, 0, vec![c.ia]),
            series("高斯小波细节与波头·B端", &fb.gaussian, fb.dt, 0, vec![c.ib]),
            series("BdWTF3高频输出·A端", &fa.bd, fa.dt, 0, vec![c.ia]),
            series("BdWTF3高频输出·B端", &fb.bd, fb.dt, 0, vec![c.ib]),
        ];
        if stop > start {
            plots.push(series(
                "波头局部诊断·A端包络",
                &fa.envelope[start..stop],
                fa.dt,
                start,
                vec![c.ia - start],
            ));
            plots.push(series(
                "波头局部诊断·B端包络",
                &fb.envelope[start..stop],
                fb.dt,
                start,
                vec![c.ib - start],
            ));
        }
        return Ok(Analysis{distance_a_km:c.d,distance_b_km:Some(l-c.d),phase:c.phase,candidate_distances_km:vec![],ambiguous:false,detail:format!("ALG-PRJ-0722 · {}相 · {} · {} · 阈值 {:.2} · SDB {:.2}/{:.2} · 波头 {}/{} · 可信度 {:.0}%",["A","B","C"][c.phase],if c.absolute{"absolute"}else{"relative"},c.branch,c.ratio,fa.sdb,fb.sdb,c.ia,c.ib,fa.reliability.min(fb.reliability)*100.0),series:plots});
    }
    let mut all = Vec::new();
    for f in &pa {
        if let Ok(c) = singles(f, l, v) {
            all.extend(c)
        }
    }
    if all.is_empty() {
        return Err("三相均未找到录波范围内的单端物理候选".into());
    }
    let mut best = 0;
    for i in 1..all.len() {
        let score = |c: &Single| {
            c.score
                + if affected_a.contains(&c.phase) {
                    0.08
                } else {
                    0.0
                }
        };
        let x = &all[i];
        let y = &all[best];
        if (score(x), x.ratio.abs(), std::cmp::Reverse(x.second))
            > (score(y), y.ratio.abs(), std::cmp::Reverse(y.second))
        {
            best = i;
        }
    }
    let c = &all[best];
    let f = pa.iter().find(|f| f.phase == c.phase).unwrap();
    let competing = all
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != best)
        .map(|(_, c)| c.score)
        .fold(f64::NEG_INFINITY, f64::max);
    let margin = if all.len() == 1 {
        1.0
    } else {
        (c.score - competing).max(0.0)
    };
    let ambiguous = (l == 0.0 && all.len() > 1) || margin < 0.08;
    let mut distances: Vec<f64> = Vec::new();
    for item in &all {
        for value in [Some(item.direct), item.remote].into_iter().flatten() {
            if value >= 0.0
                && (l == 0.0 || value <= l)
                && distances.iter().all(|old| (*old - value).abs() > 1e-6)
            {
                distances.push(value)
            }
        }
    }
    let start = c.first.saturating_sub(500);
    let stop = (c.second + 500).min(f.gaussian.len());
    let observable = match c.observable {
        None => "线路长度未知，仅使用直接反射",
        Some(true) => "整线往返可观测",
        Some(false) => "整线往返不可观测",
    };
    Ok(Analysis{distance_a_km:c.direct,distance_b_km:None,phase:c.phase,candidate_distances_km:distances,ambiguous,detail:format!("ALG-PRJ-0722 · {}相 · Δt {:.6} ms · {} · {} · 候选 {} · 分差 {:.3} · {} · 可观测上限 {:.3} km · 波头 {}/{} · 可信度 {:.0}%",["A","B","C"][c.phase],(c.second-c.first) as f64*f.dt,if c.paired{"paired_reflections"}else{"fault_reflection"},observable,all.len(),margin,if ambiguous{"存在歧义"}else{"候选唯一"},c.limit,c.first,c.second,c.score.clamp(0.0,1.0)*100.0),series:vec![series("单端原始波形",&f.raw,a.sample_interval_ms,0,vec![]),series("单端包络与波头",&f.envelope,f.dt,0,vec![c.first,c.second]),series("单端小波细节（卡尺）",&f.gaussian[start..stop],f.dt,start,vec![c.first-start,c.second-start])]})
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::manual::{Config, Recording};
    fn config() -> Config {
        Config {
            line_length_km: 1000.0,
            wave_speed_km_per_ms: 299.79,
            first_wave_sigma: 6.0,
            search_window_us: 1000.0,
            phase: None,
        }
    }
    #[test]
    fn enhanced_rejects_invalid_and_flat_recordings() {
        let mut r = Recording {
            currents: std::array::from_fn(|_| vec![0.0; 512]),
            sample_interval_ms: 0.0002,
            trigger_ms: 0.0,
        };
        assert!(analyze(&r, None, &config()).is_err());
        r.currents[0][200] = f64::NAN;
        assert!(analyze(&r, None, &config()).is_err());
        r.sample_interval_ms = 0.0;
        assert!(analyze(&r, None, &config()).is_err());
    }
    #[test]
    fn enhanced_python_natural_spline_golden() {
        let actual = signal::resample(&[0.0, 1.0, 0.0, 2.0], 1_000_000.0, 5_000_000.0).unwrap();
        assert_eq!(actual.len(), 16);
        assert!((actual[1] - 0.3407999873161316).abs() < 1e-6);
    }
}

#[cfg(test)]
#[path = "enhanced/golden_tests.rs"]
mod golden_tests;
