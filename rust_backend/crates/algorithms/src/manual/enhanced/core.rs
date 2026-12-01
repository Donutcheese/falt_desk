use super::signal::*;
use crate::manual::Recording;
#[derive(Clone)]
pub(super) struct Features {
    pub phase: usize,
    pub raw: Vec<f64>,
    pub filtered: Vec<f64>,
    pub gaussian: Vec<f64>,
    pub bd: Vec<f64>,
    pub envelope: Vec<f64>,
    pub teo_env: Vec<f64>,
    pub coarse: usize,
    pub low: Option<usize>,
    pub dt: f64,
    pub peak: f64,
    pub sdb: f64,
    pub reliability: f64,
}
pub(super) fn process(r: &Recording, phase: usize) -> Result<Features, String> {
    let count = r.currents[phase].len();
    let output_count = if r.sample_interval_ms > 0.0002 {
        ((count.saturating_sub(1)) as f64 * r.sample_interval_ms / 0.0002).floor() + 1.0
    } else {
        count as f64
    };
    if !output_count.is_finite() || output_count > 2_621_440.0 {
        return Err("增强算法处理点数超过2621440上限，请核对实际采样率与录波长度".into());
    }
    let raw: Vec<f64> = r.currents[phase].iter().map(|v| f32v(*v)).collect();
    if raw.len() < 512 {
        return Err("波形点数不足512".into());
    }
    if raw.iter().any(|v| !v.is_finite()) {
        return Err("波形包含NaN或Inf".into());
    }
    let fs = 1000.0 / r.sample_interval_ms;
    if !fs.is_finite() || fs <= 0.0 {
        return Err("采样频率不是正有限值".into());
    }
    let work = if fs < 5e6 {
        resample(&raw, fs, 5e6)?
    } else {
        raw.clone()
    };
    let filtered = morphology(&work);
    let mut gaussian = gaussian(&filtered);
    let (_, mut bd) = bdwtf3(&filtered);
    guard(&mut gaussian);
    guard(&mut bd);
    let mut ext = extrema(&gaussian, false);
    guard(&mut ext);
    if max_abs(&ext) <= 0.0 {
        ext = extrema(&bd, false);
        guard(&mut ext);
    }
    let coarse = argmax_abs(&ext);
    if max_abs(&ext) <= 0.0 {
        return Err("未检测到有效波头".into());
    }
    let left = coarse.saturating_sub(20).max(2);
    let right = (coarse + 21).min(gaussian.len() - 2);
    let peak_signal = max_abs(&gaussian[left..right]);
    let noise_right = coarse.saturating_sub(40).max(3);
    let noise_left = noise_right.saturating_sub(3000).max(2);
    let mut noise = &gaussian[noise_left..noise_right];
    if noise.len() < 5 {
        noise = &gaussian[2..coarse.min(gaussian.len() / 3).max(3)];
    }
    let ns: Vec<f64> = noise.iter().map(|v| v.abs()).collect();
    let mut peaks = Vec::new();
    if ns.len() >= 5 {
        for i in 2..ns.len() - 2 {
            if ns[i] > ns[i - 1] && ns[i] > ns[i - 2] && ns[i] > ns[i + 1] && ns[i] > ns[i + 2] {
                peaks.push(ns[i]);
            }
        }
    }
    let level = if peaks.is_empty() {
        ns.iter().sum::<f64>() / ns.len().max(1) as f64
    } else {
        peaks.iter().sum::<f64>() / peaks.len() as f64
    };
    let sdb = peak_signal / level.max(1e-9);
    let peak = gaussian[coarse].abs();
    let base = gaussian[..64.max(gaussian.len() / 6)]
        .iter()
        .map(|v| v.abs())
        .collect::<Vec<_>>();
    let amplitude = (peak / (median(&base) + 1e-9)).ln_1p() / 10.0;
    let reliability =
        (0.45 * amplitude + 0.55 * sdb.max(0.0).ln_1p() / 101.0f64.ln()).clamp(0.0, 1.0);
    let envelope = envelope(&gaussian);
    let teo_env = super::signal::envelope(&teager(&filtered));
    let low = low_frequency(&filtered, fs.max(5e6));
    Ok(Features {
        phase,
        raw,
        filtered,
        gaussian,
        bd,
        envelope,
        teo_env,
        coarse,
        low,
        dt: 1000.0 / fs.max(5e6),
        peak,
        sdb,
        reliability,
    })
}
pub(super) fn fault_phase(a: [f64; 3]) -> Vec<usize> {
    let [a, b, c] = a;
    let mut p = vec![];
    if a >= b + 0.7 * c || ((0.7 * b + c) != 0.0 && a > b && a > c) {
        p = vec![0]
    }
    if b >= a + 0.7 * c || ((0.7 * a + c) != 0.0 && b > a && b > c) {
        p = vec![1]
    }
    if c >= a + 0.7 * b || ((0.7 * a + b) != 0.0 && c > a && c > b) {
        p = vec![2]
    }
    if b >= 0.85 * a && a >= 0.85 * b && a >= c && b >= c {
        p = vec![0, 1]
    }
    if b >= 0.85 * c && c >= 0.85 * b && c >= a && b >= a {
        p = vec![1, 2]
    }
    if a >= 0.85 * c && c >= 0.85 * a && c >= b && a >= b {
        p = vec![0, 2]
    }
    if 0.7 * (b + c) > a && 0.7 * (a + c) > b && 0.7 * (a + b) > c {
        p = vec![0, 1, 2]
    }
    p
}
pub(super) fn distance(l: f64, v: f64, ta: f64, tb: f64) -> Option<f64> {
    let d = (l + v * (tb - ta)) / 2.0;
    if (0.0..=l).contains(&d) {
        Some(d)
    } else {
        None
    }
}
#[derive(Clone, Debug)]
pub(super) struct Pair {
    pub phase: usize,
    pub ia: usize,
    pub ib: usize,
    pub d: f64,
    pub absolute: bool,
    pub ratio: f64,
    pub score: f64,
    pub branch: &'static str,
}
fn indices(f: &Features, ratio: f64) -> Vec<usize> {
    let mut x = extrema(&f.gaussian, false);
    if max_abs(&x) <= 0.0 {
        x = extrema(&f.bd, false)
    }
    guard(&mut x);
    let peak = max_abs(&x);
    let mut fixed = vec![f.coarse];
    if let Some(i) = f.low {
        if i >= 150 && i < x.len() - 150 {
            fixed.push(i)
        }
    }
    if peak > 0.0 {
        let all: Vec<usize> = (0..x.len())
            .filter(|&i| x[i].abs() >= peak * ratio)
            .collect();
        fixed.extend(all.iter().take(24).copied());
        let mut strongest = all;
        strongest.sort_by(|&a, &b| x[a].abs().total_cmp(&x[b].abs()).then(a.cmp(&b)));
        fixed.extend(strongest.iter().rev().take(24).copied());
    }
    fixed.sort_unstable();
    fixed.dedup();
    fixed
}
fn teo(f: &Features, c: usize, r: usize) -> usize {
    let s = c.saturating_sub(r).max(2);
    let e = (c + r).min(f.teo_env.len() - 2);
    if e <= s || e - s < 5 {
        return c;
    }
    let x = &f.teo_env[s..e];
    let baseline = median(&x[..3.max(x.len() / 3)]);
    let threshold = baseline + 0.08 * (x.iter().copied().fold(0.0, f64::max) - baseline).max(0.0);
    x.iter().position(|v| *v >= threshold).map_or(c, |i| s + i)
}
fn refine(a: &Features, b: &Features, ia: usize, ib: usize, branch: &str) -> (usize, usize) {
    if branch == "high_sdb" {
        return (
            if a.sdb < 15.0 {
                aic(&a.gaussian, ia)
            } else {
                ia
            },
            if b.sdb < 15.0 {
                aic(&b.gaussian, ib)
            } else {
                ib
            },
        );
    }
    if branch == "medium_sdb_teo" {
        return (teo(a, ia, 120), teo(b, ib, 120));
    }
    let r = if branch == "low_sdb_gcc" { 300 } else { 200 };
    let sa = ia.saturating_sub(r);
    let sb = ib.saturating_sub(r);
    let n = (ia + r)
        .min(a.filtered.len())
        .saturating_sub(sa)
        .min((ib + r).min(b.filtered.len()).saturating_sub(sb));
    if n < 64 {
        return (aic(&a.gaussian, ia), aic(&b.gaussian, ib));
    }
    let mut wa = a.filtered[sa..sa + n].to_vec();
    let mut wb = b.filtered[sb..sb + n].to_vec();
    let shift = if branch == "low_sdb_gcc" {
        wa = nlms(&wiener(&wa, &wb), &wb);
        wb = nlms(&wiener(&wb, &wa), &wa);
        gcc(&wa, &wb).round_ties_even() as isize
    } else {
        zncc(&wa, &wb, 80.min(n / 4))
    };
    let refined = ib as isize + shift;
    if refined < 0 || refined >= b.filtered.len() as isize {
        return (teo(a, ia, 40), ib);
    }
    (teo(a, ia, 40), teo(b, refined as usize, 40))
}
pub(super) fn pair(a: &Features, b: &Features, l: f64, v: f64, header: f64) -> Option<Pair> {
    let branch = if a.sdb > 7.0 && b.sdb > 7.0 {
        "high_sdb"
    } else if a.sdb < 7.0 && b.sdb < 7.0 {
        if a.sdb.min(b.sdb) <= 5.0 {
            "low_sdb_gcc"
        } else {
            "medium_sdb_teo"
        }
    } else {
        "mixed_sdb_aic_ncc"
    };
    let mut best: Option<Pair> = None;
    for ratio in [0.5, 0.35, 0.2, 0.1, 0.05, 0.02] {
        let av = indices(a, ratio);
        let bv = indices(b, ratio);
        for (ra, &ia) in av.iter().enumerate() {
            for (rb, &ib) in bv.iter().enumerate() {
                for absolute in [false, true] {
                    let extra = if absolute { header } else { 0.0 };
                    if let Some(d) = distance(l, v, ia as f64 * a.dt, ib as f64 * b.dt + extra) {
                        let aa = a.gaussian[ia].abs() + 1e-12;
                        let ab = b.gaussian[ib].abs() + 1e-12;
                        let score = 2.0 * aa.min(ab) / aa.max(ab)
                            + 0.8 * d.min(l - d) / l.max(1e-9)
                            + 0.35 * (a.reliability + b.reliability)
                            - 0.012 * (ra + rb) as f64
                            - if absolute { 0.03 } else { 0.0 }
                            + 0.05 * ratio;
                        if best.as_ref().is_none_or(|o| score > o.score) {
                            best = Some(Pair {
                                phase: a.phase,
                                ia,
                                ib,
                                d,
                                absolute,
                                ratio,
                                score,
                                branch,
                            });
                        }
                    }
                }
            }
        }
    }
    let mut best = best?;
    let (ia, ib) = refine(a, b, best.ia, best.ib, branch);
    if let Some(d) = distance(
        l,
        v,
        ia as f64 * a.dt,
        ib as f64 * b.dt + if best.absolute { header } else { 0.0 },
    ) {
        best.ia = ia;
        best.ib = ib;
        best.d = d;
    }
    Some(best)
}
#[derive(Clone, Debug)]
pub(super) struct Single {
    pub phase: usize,
    pub first: usize,
    pub second: usize,
    pub direct: f64,
    pub remote: Option<f64>,
    pub ratio: f64,
    pub score: f64,
    pub paired: bool,
    pub observable: Option<bool>,
    pub limit: f64,
}
fn confirmations(x: &[f64], indices: &[usize]) -> Vec<f64> {
    let r: Vec<f64> = indices
        .iter()
        .map(|&i| max_abs(&x[i.saturating_sub(4)..(i + 5).min(x.len())]))
        .collect();
    let scale = max_abs(&r);
    r.iter()
        .map(|v| {
            if scale <= 1e-12 || !scale.is_finite() {
                0.0
            } else {
                (v / scale).clamp(0.0, 1.0)
            }
        })
        .collect()
}
pub(super) fn singles(f: &Features, length: f64, v: f64) -> Result<Vec<Single>, String> {
    let e = extrema(&f.gaussian, true);
    let mut first = f.coarse.clamp(3, e.len() - 4);
    if e[first].abs() < 1.0 {
        let s = first.saturating_sub(100).max(3);
        let end = (first + 101).min(e.len() - 3);
        let local = &e[s..end];
        if max_abs(local) < 1.0 {
            return Err("初始波头附近无有效C++极值".into());
        }
        first = s + argmax_abs(local);
    }
    let remaining = e.len() - 1 - first;
    if remaining <= 6 {
        return Ok(vec![]);
    }
    let rt = if length > 0.0 {
        Some(((2.0 * length / v) / f.dt).round_ties_even().max(1.0) as usize)
    } else {
        None
    };
    let min_delta = 6.max(((2.0 / v) / f.dt).ceil() as usize);
    let max_delta = rt.unwrap_or(remaining).min(remaining);
    if max_delta < min_delta {
        return Ok(vec![]);
    }
    let indices: Vec<usize> = (first + min_delta..=first + max_delta)
        .filter(|&i| {
            let ratio = (e[i] / e[first]).abs();
            (0.08..2.0).contains(&ratio)
        })
        .collect();
    let bd = confirmations(&f.bd, &indices);
    let te = confirmations(&f.teo_env, &indices);
    let observable = rt.map(|r| r <= remaining);
    let limit = if length > 0.0 {
        length.min(v * remaining as f64 * f.dt / 2.0)
    } else {
        v * remaining as f64 * f.dt / 2.0
    };
    let width = ((0.6 / v) / f.dt).round_ties_even().max(1.0) as isize;
    let negative: Vec<usize> = indices
        .iter()
        .copied()
        .filter(|&i| e[i] / e[first] < 0.0)
        .map(|i| i - first)
        .collect();
    let mut out = Vec::new();
    for (j, &second) in indices.iter().enumerate() {
        let delta = second - first;
        let direct = v * delta as f64 * f.dt / 2.0;
        if direct <= 0.0 || direct > limit + 1e-9 {
            continue;
        }
        let ratio = e[second] / e[first];
        let paired = observable == Some(true)
            && ratio > 0.0
            && negative
                .iter()
                .any(|&n| ((delta + n) as isize - rt.unwrap() as isize).abs() <= width);
        let corr = correlation(
            &f.gaussian[first.saturating_sub(30)..(first + 31).min(e.len())],
            &f.gaussian[second.saturating_sub(30)..(second + 31).min(e.len())],
        );
        let score = 0.30 * ratio.abs().min(2.0) / 2.0
            + 0.15 * corr
            + 0.15 * f.reliability.clamp(0.0, 1.0)
            + 0.10 * (f.sdb.max(0.0).ln_1p() / 101.0f64.ln()).clamp(0.0, 1.0)
            + 0.10 * bd[j]
            + 0.10 * te[j]
            + if paired { 0.25 } else { 0.0 };
        out.push(Single {
            phase: f.phase,
            first,
            second,
            direct,
            remote: if length > 0.0 {
                Some(length - direct)
            } else {
                None
            },
            ratio,
            score,
            paired,
            observable,
            limit,
        });
    }
    out.sort_by(|a, b| b.score.total_cmp(&a.score).then(a.second.cmp(&b.second)));
    out.truncate(64);
    Ok(out)
}
