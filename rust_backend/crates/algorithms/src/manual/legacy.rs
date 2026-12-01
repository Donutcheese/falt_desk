//! 离线 Python 波峰法的原生实现；参数与索引保留对应 Python 源码约定。
use super::{Analysis, Config, Recording, Series};
mod signal;
mod single;
#[cfg(test)]
mod tests;

pub fn analyze(a: &Recording, b: Option<&Recording>, cfg: &Config) -> Result<Analysis, String> {
    let phase = cfg.phase.unwrap_or(0);
    if phase > 2
        || !cfg.line_length_km.is_finite()
        || cfg.line_length_km <= 0.0
        || !cfg.wave_speed_km_per_ms.is_finite()
        || cfg.wave_speed_km_per_ms <= 0.0
    {
        return Err("相别、线路长度或波速无效".into());
    }
    for r in std::iter::once(a).chain(b) {
        if !r.sample_interval_ms.is_finite()
            || r.sample_interval_ms <= 0.0
            || !r.trigger_ms.is_finite()
            || r.currents[phase].iter().any(|x| !x.is_finite())
        {
            return Err("采样间隔、触发时刻或电流样点无效".into());
        }
    }
    match b {
        Some(b) => double(a, b, cfg, phase),
        None => single::analyze(a, cfg, phase),
    }
}

fn series(name: &str, values: Vec<f64>, markers: Vec<usize>, dt: f64) -> Series {
    Series {
        name: name.into(),
        values,
        markers,
        sample_interval_ms: dt,
        start_index: 0,
    }
}

#[derive(Clone)]
struct Pair {
    key: (usize, usize, f64, usize, usize, f64),
    strong_key: (f64, i32, i32, f64),
    ia: usize,
    ib: usize,
    d: f64,
    ratio: f64,
    margin: f64,
    score: f64,
    rank_sum: usize,
    mode: usize,
}

fn double(a: &Recording, b: &Recording, c: &Config, p: usize) -> Result<Analysis, String> {
    let n = a.currents[p].len().min(b.currents[p].len());
    if n < 5005 {
        return Err("双端波峰法至少需要5005个有效样点".into());
    }
    if (a.sample_interval_ms - b.sample_interval_ms).abs() > 1e-12 {
        return Err("旧双端算法要求两端采样间隔相同".into());
    }
    let (mut wa, ya) = signal::wavelet(&a.currents[p][..n]);
    let (mut wb, yb) = signal::wavelet(&b.currents[p][..n]);
    signal::trim(&mut wa);
    signal::trim(&mut wb);
    let la = signal::extrema(&wa, true);
    let mut lb = signal::extrema(&wb, true);
    let peak = |v: &[f64]| {
        let mut m: f64 = 0.0;
        for &x in &v[4999..] {
            if x.abs() > m.abs() {
                m = x;
            }
        }
        m
    };
    let ma = peak(&la);
    let mb = peak(&lb);
    let flipped = ma * mb < 0.0;
    if flipped {
        for x in &mut wb {
            *x = -*x;
        }
        for x in &mut lb {
            *x = -*x;
        }
    }
    let ma = ma.abs();
    let mb = mb.abs();
    let mut best: Option<Pair> = None;
    let mut strong: Option<Pair> = None;
    if ma > 0.0 && mb > 0.0 {
        for (order, ratio) in [0.5, 0.35, 0.2, 0.1, 0.05, 0.02].into_iter().enumerate() {
            let heads = |v: &[f64], m: f64| {
                v.iter()
                    .enumerate()
                    .skip(4999)
                    .filter(|(_, x)| x.abs() > ratio * m)
                    .take(2000)
                    .map(|(i, x)| (i, (x.abs() / m).min(1.0)))
                    .collect::<Vec<_>>()
            };
            let ha = heads(&la, ma);
            let hb = heads(&lb, mb);
            for mode in 0..2 {
                for (ra, &(ia, aa)) in ha.iter().enumerate() {
                    for (rb, &(ib, ab)) in hb.iter().enumerate() {
                        let dt = ((ib as f64 + 1.0) * b.sample_interval_ms
                            - (ia as f64 + 1.0) * a.sample_interval_ms)
                            + if mode == 1 {
                                b.trigger_ms - a.trigger_ms
                            } else {
                                0.0
                            };
                        let d = (c.line_length_km + c.wave_speed_km_per_ms * dt) / 2.0;
                        if !(0.0..=c.line_length_km).contains(&d) {
                            continue;
                        }
                        let margin = d.min(c.line_length_km - d) / c.line_length_km.max(1e-9);
                        let score = 5.0 * ratio + 3.0 * aa.min(ab) + aa + ab + 0.25 * margin
                            - 0.004 * (ra + rb) as f64
                            - 0.02 * order as f64
                            - if mode == 1 { 0.03 } else { 0.0 };
                        let q = Pair {
                            key: (ra + rb, ra.max(rb), margin, order, mode, -aa.min(ab)),
                            strong_key: (score, -(order as i32), -((ra + rb) as i32), margin),
                            ia,
                            ib,
                            d,
                            ratio,
                            margin,
                            score,
                            rank_sum: ra + rb,
                            mode,
                        };
                        if best.as_ref().is_none_or(|v| q.key < v.key) {
                            best = Some(q.clone());
                        }
                        if strong.as_ref().is_none_or(|v| q.strong_key > v.strong_key) {
                            strong = Some(q);
                        }
                    }
                }
            }
        }
    }
    let mut q = best.ok_or("未找到线路范围内的有效双端波头对")?;
    if let Some(s) = strong {
        let opposite = (q.d < c.line_length_km / 2.0 && s.d > c.line_length_km / 2.0)
            || (s.d < c.line_length_km / 2.0 && q.d > c.line_length_km / 2.0);
        if q.ratio <= 0.2
            && q.margin > 0.1
            && s.score > q.score + 1.0
            && !(opposite && (s.d - q.d).abs() > 0.45 * c.line_length_km && s.margin > 0.1)
            && !(opposite
                && s.d < 0.05 * c.line_length_km
                && q.d > 0.5 * c.line_length_km
                && s.rank_sum > 3)
        {
            q = s;
        }
    }
    let mut out = Vec::new();
    for (name, raw, w, y, l, i, r) in [
        ("A", &a.currents[p][..n], wa, ya, la, q.ia, a),
        ("B", &b.currents[p][..n], wb, yb, lb, q.ib, b),
    ] {
        out.push(series(
            &format!("{name}端原始电流"),
            raw.to_vec(),
            vec![i],
            r.sample_interval_ms,
        ));
        out.push(series(
            &format!("{name}端B样条小波"),
            w,
            vec![i],
            r.sample_interval_ms,
        ));
        out.push(series(
            &format!("{name}端重构信号"),
            y,
            vec![i],
            r.sample_interval_ms,
        ));
        out.push(series(
            &format!("{name}端局部模极大值"),
            l,
            vec![i],
            r.sample_interval_ms,
        ));
    }
    Ok(Analysis {distance_a_km:q.d,distance_b_km:Some(c.line_length_km-q.d),phase:p,candidate_distances_km:vec![q.d],ambiguous:false,
        detail:format!("旧Python双端BdWTF3波峰法；A波头={}，B波头={}，时基={}，阈值比例={}，B极性翻转={flipped}",q.ia,q.ib,if q.mode==0{"relative"}else{"absolute"},q.ratio),series:out})
}
