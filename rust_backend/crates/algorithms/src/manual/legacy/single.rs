use super::{series, signal, Analysis, Config, Recording};
fn mean(x: &[f64]) -> f64 {
    x.iter().sum::<f64>() / x.len() as f64
}
fn std(x: &[f64]) -> f64 {
    let m = mean(x);
    (x.iter().map(|v| (v - m).powi(2)).sum::<f64>() / x.len() as f64).sqrt()
}
fn maxabs(x: &[f64]) -> f64 {
    x.iter().map(|v| v.abs()).fold(0.0, f64::max)
}
fn corr(a: &[f64], b: &[f64]) -> f64 {
    let n = a.len().min(b.len());
    let a = &a[..n];
    let b = &b[..n];
    let ma = mean(a);
    let mb = mean(b);
    let sa = std(a);
    let sb = std(b);
    if sa <= 1e-12 || sb <= 1e-12 {
        return 0.0;
    }
    (a.iter()
        .zip(b)
        .map(|(x, y)| (x - ma) * (y - mb))
        .sum::<f64>()
        / (n as f64 * sa * sb))
        .abs()
        .min(1.0)
}
fn nearest(k: usize, peaks: &[usize]) -> Option<usize> {
    let j = peaks
        .partition_point(|v| *v < k)
        .min(peaks.len().saturating_sub(1));
    if peaks.is_empty() {
        None
    } else {
        let prev = j.saturating_sub(1);
        Some(if peaks[j].abs_diff(k) <= peaks[prev].abs_diff(k) {
            peaks[j]
        } else {
            peaks[prev]
        })
    }
}
fn decay(k: usize, i: usize) -> f64 {
    let d = k.abs_diff(i);
    if d <= 30 {
        1.0
    } else {
        (1.0 - (d - 30) as f64 / 30.0).max(0.0)
    }
}
pub(super) fn analyze(r: &Recording, c: &Config, p: usize) -> Result<Analysis, String> {
    let raw = &r.currents[p];
    if raw.len() < 300 {
        return Err("单端样点不足".into());
    }
    let x = signal::resample(raw);
    let dt = r.sample_interval_ms / if raw.len() == 16384 { 5.0 } else { 1.0 };
    let fs = 1000.0 / dt;
    let n = x.len();
    let (mut w, y) = signal::wavelet(&x);
    signal::trim(&mut w);
    let loc = signal::extrema(&w, false);
    if n <= 5005 {
        return Err("单端首波搜索区没有足够样点".into());
    }
    let mut imax = 5000;
    for i in 5000..n {
        if loc[i].abs() > loc[imax].abs() {
            imax = i;
        }
    }
    let initial = if loc[imax].abs() > 1e-9 {
        (5000..=imax).find(|&i| loc[i].abs() > 0.5 * loc[imax].abs())
    } else {
        None
    };
    let initial = initial
        .or_else(|| {
            let mut i = 5000;
            for j in 5000..n - 1 {
                if (y[j + 1] - y[j]).abs() > (y[i + 1] - y[i]).abs() {
                    i = j;
                }
            }
            if (y[i + 1] - y[i]).abs() > 1e-12 {
                Some(i)
            } else {
                None
            }
        })
        .ok_or("未检测到有效单端首波头")?;
    let env = signal::envelope(&y);
    let e0 = initial.saturating_sub(30);
    let e1 = (initial + 31).min(n);
    let mut ep = e0;
    for i in e0..e1 {
        if env[i] > env[ep] {
            ep = i;
        }
    }
    let left = ep.saturating_sub(20);
    let right = (ep + 20).min(n - 1);
    let template = &y[left..=right];
    let tl = template.len();
    if tl < 10 {
        return Err("首波模板过短".into());
    }
    let wt = &w[initial.saturating_sub(30)..(initial + 31).min(n)];
    let initial_y = maxabs(&y[initial.saturating_sub(10)..(initial + 11).min(n)]);
    let post0 = (initial + 20).min(n - 1);
    let post1 = (post0 + 100).min(n);
    let post = if post1 > post0 + 1 {
        y[post0..post1].iter().map(|v| v.abs()).sum::<f64>() / (post1 - post0) as f64
    } else {
        initial_y
    };
    let y_high = (initial_y - post).abs() / (initial_y + 1e-12) > 0.5;
    let max_distance = c.line_length_km * 1000.0;
    let min_distance = if max_distance <= 1000.0 {
        (max_distance * 0.1).min(max_distance - 1.0).max(0.0)
    } else {
        1000.0
    };
    let v = (c.wave_speed_km_per_ms * 1e6).max(1.0);
    let round = |x: f64| x.round_ties_even() as usize;
    let start = (initial + round(2.0 * min_distance / v * fs)).max(initial + 20);
    let end = (n - tl - 1)
        .min(round(
            (initial as f64 / fs + 0.0005_f64.max(2.0 * max_distance / v)) * fs,
        ))
        .min(initial + round(2.0 * max_distance / v * fs));
    if end < start + tl - 1 || end <= start {
        return Err("线路范围内没有足够单端反射波搜索区".into());
    }
    let mut emax = Vec::new();
    let mut emin = Vec::new();
    for i in 1..n - 1 {
        if env[i] > env[i - 1] && env[i] > env[i + 1] {
            emax.push(i);
        }
        if env[i] < env[i - 1] && env[i] < env[i + 1] {
            emin.push(i);
        }
    }
    // Python 先拼接极大值、极小值；统计顺序也保持一致。
    let ein: Vec<_> = emax
        .iter()
        .chain(&emin)
        .copied()
        .filter(|i| *i >= start && *i <= end)
        .collect();
    if ein.is_empty() {
        return Err("搜索区内没有包络极值".into());
    }
    let eamps: Vec<_> = ein.iter().map(|&i| env[i]).collect();
    let env_max = eamps.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let env_mean = mean(&env[start..end]);
    let yl = signal::extrema(&y, false);
    let yp: Vec<_> = yl
        .iter()
        .enumerate()
        .filter(|(_, v)| **v != 0.0)
        .map(|(i, _)| i)
        .collect();
    let wp: Vec<_> = loc
        .iter()
        .enumerate()
        .filter(|(_, v)| **v != 0.0)
        .map(|(i, _)| i)
        .collect();
    let win: Vec<_> = wp
        .iter()
        .copied()
        .filter(|i| *i >= start && *i <= end)
        .collect();
    let mut by_amp = win.clone();
    by_amp.sort_by(|&a, &b| w[b].abs().total_cmp(&w[a].abs()).then(b.cmp(&a)));
    let mut primary = if by_amp.is_empty() {
        (start..=end).collect::<Vec<_>>()
    } else {
        by_amp.iter().take(6).copied().collect()
    };
    primary.sort_unstable();
    let mut positions = if by_amp.is_empty() {
        primary.clone()
    } else {
        by_amp.iter().take(20).copied().collect()
    };
    positions.sort_unstable();
    let ew = if std(&eamps) / (mean(&eamps) + 1e-12) < 0.3 {
        0.3
    } else {
        0.4
    };
    let remain = 1.0 - ew - 0.1;
    let yin: Vec<_> = yp
        .iter()
        .copied()
        .filter(|i| *i >= start && *i <= end)
        .collect();
    let mut ys = false;
    let mut ws = false;
    if !yin.is_empty() && !win.is_empty() {
        let amps: Vec<_> = yin.iter().map(|&i| y[i].abs()).collect();
        let my = maxabs(&amps);
        let disp = std(&amps) / (mean(&amps) + 1e-12);
        let mw = win.iter().map(|&i| w[i].abs()).fold(0.0, f64::max);
        if !y_high || disp < 0.3 || mw > 1.2 * my {
            ws = true;
        } else if disp >= 0.3 && my > 0.7 * initial_y {
            ys = true;
        }
    }
    let (yw, ww) = if ys {
        (remain * 0.7, remain * 0.3)
    } else if ws {
        (remain * 0.3, remain * 0.7)
    } else {
        (remain * 0.5, remain * 0.5)
    };
    let initial_w = maxabs(&w[initial.saturating_sub(10)..(initial + 11).min(n)]);
    let mut epeaks = emax.clone();
    epeaks.extend(&emin);
    epeaks.sort_unstable();
    let mut scores = std::collections::BTreeMap::<usize, f64>::new();
    let mut best = None;
    let mut best_score = -1.0;
    for pos in positions {
        if pos + tl > n {
            continue;
        }
        let cs = corr(template, &y[pos..pos + tl]);
        let is_primary = primary.binary_search(&pos).is_ok();
        for k in pos..=(pos + tl - 1).min(end) {
            if k <= initial {
                continue;
            }
            let es = nearest(k, &epeaks)
                .map(|i| {
                    let score = if emax.binary_search(&i).is_ok() {
                        env[i] / (env_max + 1e-12)
                    } else {
                        (env_mean - env[i]) / (env_mean + 1e-12)
                    };
                    score.clamp(0.0, 1.0) * decay(k, i)
                })
                .unwrap_or(0.0);
            let yscore = nearest(k, &yp)
                .map(|i| (y[i].abs() / (initial_y + 1e-12)).clamp(0.0, 1.0) * decay(k, i))
                .unwrap_or(0.0);
            let amp = (w[k].abs() / (initial_w + 1e-12)).clamp(0.0, 1.0);
            let l0 = start.max(k.saturating_sub(20));
            let l1 = end.min(k + 20);
            let lmax = (maxabs(&w[l0..=l1]) / (initial_w + 1e-12)).min(1.0);
            let s0 = start.max(k.saturating_sub(30));
            let s1 = end.min(k + 30);
            let len = wt.len().min(s1 - s0 + 1);
            let sim = if len > 5 {
                corr(&wt[..len], &w[s0..s0 + len])
            } else {
                0.0
            };
            let penalty = (1.0 - 0.15 * (k - initial) as f64 / (end - initial) as f64).max(0.8);
            let score =
                (ew * es + yw * yscore + 0.1 * cs + ww * (0.4 * amp + 0.3 * lmax + 0.3 * sim))
                    * penalty;
            scores
                .entry(k)
                .and_modify(|s| *s = s.max(score))
                .or_insert(score);
            if is_primary && score > best_score {
                best_score = score;
                best = Some(k);
            }
        }
    }
    let second = best.ok_or("未找到有效单端反射波")?.max(initial + 20);
    let distance = c.wave_speed_km_per_ms * (second - initial) as f64 * dt / 2.0;
    let mut ranked: Vec<_> = scores.into_iter().collect();
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    ranked.truncate(64);
    let mut candidates: Vec<f64> = Vec::new();
    for &(k, _) in &ranked {
        let d = c.wave_speed_km_per_ms * (k - initial) as f64 * dt / 2.0;
        for v in [d, c.line_length_km - d] {
            if (0.0..=c.line_length_km).contains(&v)
                && candidates.iter().all(|old| (v - old).abs() > 1e-6)
            {
                candidates.push(v);
            }
        }
    }
    let marks = vec![initial, second];
    let mut out = vec![
        series("原始电流", raw.clone(), vec![], r.sample_interval_ms),
        series("PCHIP重采样电流", x, marks.clone(), dt),
        series("B样条小波", w, marks.clone(), dt),
        series("小波重构信号", y, marks.clone(), dt),
    ];
    // 卡尺标记表示本次测距所用的两处波头，不能用故障前的包络极值替代。
    out.push(series("Hilbert平滑包络", env, marks.clone(), dt));
    let mut score_seq = vec![0.0; n];
    for &(i, s) in &ranked {
        score_seq[i] = s;
    }
    out.push(series(
        "反射候选评分",
        score_seq,
        ranked.iter().map(|v| v.0).collect(),
        dt,
    ));
    Ok(Analysis{distance_a_km:distance,distance_b_km:Some(c.line_length_km-distance),phase:p,candidate_distances_km:candidates,ambiguous:true,detail:format!("旧Python单端波峰法；首波头={initial}，反射波头={second}，搜索区={start}..{end}；主解释=fault_reflection，对端反射解释={} km",c.line_length_km-distance),series:out})
}
