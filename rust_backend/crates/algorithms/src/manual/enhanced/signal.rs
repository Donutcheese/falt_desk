//! 与 alg_prj_0722.signal 相同的 float32 信号路径；累计、FFT、公式使用 float64。
use rustfft::{num_complex::Complex, FftPlanner};
pub(super) fn f32v(x: f64) -> f64 {
    (x as f32) as f64
}
pub(super) fn median(x: &[f64]) -> f64 {
    if x.is_empty() {
        return 0.0;
    }
    let mut a = x.to_vec();
    a.sort_by(f64::total_cmp);
    if a.len() % 2 == 0 {
        (a[a.len() / 2 - 1] + a[a.len() / 2]) / 2.0
    } else {
        a[a.len() / 2]
    }
}
pub(super) fn max_abs(x: &[f64]) -> f64 {
    x.iter().map(|v| v.abs()).fold(0.0, f64::max)
}
pub(super) fn argmax_abs(x: &[f64]) -> usize {
    let mut b = 0;
    for i in 1..x.len() {
        if x[i].abs() > x[b].abs() {
            b = i
        }
    }
    b
}
pub(super) fn resample(x: &[f64], fi: f64, fo: f64) -> Result<Vec<f64>, String> {
    if x.len() < 2 || !fi.is_finite() || !fo.is_finite() || fi <= 0.0 || fo <= 0.0 {
        return Err("重采样参数无效".into());
    }
    let n = x.len();
    if (fi - fo).abs() <= fo * 1e-12 {
        return Ok(x.iter().map(|v| f32v(*v)).collect());
    }
    let output_count = (((n - 1) as f64 / fi) * fo).floor() + 1.0;
    if !output_count.is_finite() || output_count > 2_621_440.0 {
        return Err("重采样点数超过2621440，拒绝过量分配".into());
    }
    let count = output_count as usize;
    let mut second = vec![0.0; n];
    if n > 2 {
        let m = n - 2;
        let mut d = vec![4.0; m];
        let mut rhs: Vec<f64> = (1..n - 1)
            .map(|i| 6.0 * (x[i + 1] - 2.0 * x[i] + x[i - 1]))
            .collect();
        for i in 1..m {
            let f = 1.0 / d[i - 1];
            d[i] -= f;
            rhs[i] -= f * rhs[i - 1];
        }
        second[n - 2] = rhs[m - 1] / d[m - 1];
        for j in (0..m - 1).rev() {
            second[j + 1] = (rhs[j] - second[j + 2]) / d[j];
        }
    }
    Ok((0..count)
        .map(|i| {
            let p = i as f64 * (fi / fo);
            let j = (p as usize).min(n - 2);
            let b = p - j as f64;
            let a = 1.0 - b;
            f32v(
                a * x[j]
                    + b * x[j + 1]
                    + ((a * a * a - a) * second[j] + (b * b * b - b) * second[j + 1]) / 6.0,
            )
        })
        .collect())
}
fn extreme_filter(x: &[f64], maximum: bool) -> Vec<f64> {
    (0..x.len())
        .map(|i| {
            x[i.saturating_sub(2)..(i + 3).min(x.len())]
                .iter()
                .copied()
                .reduce(|a, b| if maximum { a.max(b) } else { a.min(b) })
                .unwrap()
        })
        .collect()
}
pub(super) fn morphology(x: &[f64]) -> Vec<f64> {
    extreme_filter(
        &extreme_filter(&extreme_filter(&extreme_filter(x, false), true), true),
        false,
    )
}
pub(super) fn gaussian(x: &[f64]) -> Vec<f64> {
    let mut k = Vec::new();
    for j in -20i32..=20 {
        let order = (j as f32) * 0.2f32;
        k.push(((-(order * order) / 2.0f32).exp() * order / 0.49f32.sqrt()) as f64);
    }
    (0..x.len())
        .map(|i| {
            let mut sum = 0.0;
            for (j, &c) in k.iter().enumerate() {
                let s = (i as isize - (j as isize - 20)).unsigned_abs();
                if s >= x.len() {
                    return 0.0;
                }
                sum += c * x[s];
            }
            f32v(sum)
        })
        .collect()
}
pub(super) fn guard(x: &mut [f64]) {
    if x.len() > 300 {
        let n = x.len();
        x[..150].fill(0.0);
        x[n - 150..].fill(0.0);
    }
}
pub(super) fn extrema(x: &[f64], single: bool) -> Vec<f64> {
    let mut o = vec![0.0; x.len()];
    let g = if single { 3 } else { 2 };
    if x.len() <= 2 * g {
        return o;
    }
    for i in g..x.len() - g {
        let a = x[i].abs();
        let near = if single { 1.0 } else { 0.0 };
        let far = if single { 0.5 } else { 0.0 };
        if a > x[i - 1].abs() + near
            && a > x[i + 1].abs() + near
            && a > x[i - 2].abs() + far
            && a > x[i + 2].abs() + far
        {
            o[i] = x[i];
        }
    }
    o
}
fn backward(x: &[f64], w: usize) -> Vec<f64> {
    let mut p = vec![0.0; x.len() + 1];
    for i in 0..x.len() {
        p[i + 1] = p[i] + x[i];
    }
    (0..x.len())
        .map(|i| {
            let e = i + 1;
            let s = e.saturating_sub(w);
            f32v((p[e] - p[s]) / (e - s) as f64)
        })
        .collect()
}
pub(super) fn envelope(x: &[f64]) -> Vec<f64> {
    let w = (x.len() / 12000).max(3).min(x.len());
    let a: Vec<f64> = x.iter().map(|v| v.abs()).collect();
    let mut b = backward(&a, w);
    b.reverse();
    let mut c = backward(&b, w);
    c.reverse();
    c
}
pub(super) fn teager(x: &[f64]) -> Vec<f64> {
    let mut o = vec![0.0; x.len()];
    for i in 1..x.len() - 1 {
        let a = (x[i] as f32) * (x[i] as f32);
        let b = (x[i - 1] as f32) * (x[i + 1] as f32);
        o[i] = ((a - b).max(0.0)) as f64;
    }
    o
}
pub(super) fn aic(x: &[f64], coarse: usize) -> usize {
    let s = coarse.saturating_sub(500);
    let e = (coarse + 500).min(x.len() - 1);
    let w = &x[s..=e];
    let n = w.len();
    let m = ((e - s) / 5).clamp(2, 50);
    if n < 2 * m {
        return coarse;
    }
    let mut p = vec![0.0; n + 1];
    let mut q = vec![0.0; n + 1];
    for i in 0..n {
        p[i + 1] = p[i] + w[i];
        q[i + 1] = q[i] + w[i] * w[i];
    }
    let mut best = f64::INFINITY;
    let mut idx = coarse;
    for k in m..=n - m {
        let a = k as f64;
        let b = (n - k) as f64;
        let v1 = ((q[k] - p[k] * p[k] / a) / a).max(1e-12);
        let d = p[n] - p[k];
        let v2 = ((q[n] - q[k] - d * d / b) / b).max(1e-12);
        let score = a * v1.ln() + b * v2.ln();
        if score < best {
            best = score;
            idx = s + k - 1;
        }
    }
    idx
}
pub(super) fn low_frequency(x: &[f64], fs: f64) -> Option<usize> {
    // 先在浮点域验证10ms拟合窗，避免usize饱和转换后加法溢出或切片越界。
    if !fs.is_finite() || fs <= 0.0 || x.len() < 3 {
        return None;
    }
    let window_count = (fs * 0.01 + 0.5).floor();
    if !window_count.is_finite() || window_count < 1.0 || window_count > (x.len() - 2) as f64 {
        return None;
    }
    let n = window_count as usize;
    let mut a = 0.0;
    let mut b = 0.0;
    for (i, &v) in x[..n].iter().enumerate() {
        let t = std::f64::consts::TAU * 50.0 * i as f64 / fs;
        a += v * t.cos();
        b += v * t.sin();
    }
    a *= 2.0 / n as f64;
    b *= 2.0 / n as f64;
    let threshold = 0.2 * a.hypot(b).max(f64::EPSILON);
    let mut previous = false;
    for (i, &v) in x.iter().enumerate().skip(n) {
        let t = std::f64::consts::TAU * 50.0 * i as f64 / fs;
        let over = (v - a * t.cos() - b * t.sin()).abs() >= threshold;
        if over && previous {
            return Some(i - 1);
        }
        previous = over;
    }
    None
}
fn fft(x: &[f64], n: usize) -> Vec<Complex<f64>> {
    let mut a = vec![Complex::new(0.0, 0.0); n];
    for (z, &v) in a.iter_mut().zip(x) {
        z.re = v;
    }
    FftPlanner::new().plan_fft_forward(n).process(&mut a);
    a
}
fn inverse(mut a: Vec<Complex<f64>>) -> Vec<f64> {
    let n = a.len();
    FftPlanner::new().plan_fft_inverse(n).process(&mut a);
    a.iter().map(|v| v.re / n as f64).collect()
}
pub(super) fn wiener(x: &[f64], r: &[f64]) -> Vec<f64> {
    let n = x.len().min(r.len());
    if n < 4 {
        return x[..n].to_vec();
    }
    let f = n.next_power_of_two();
    let sx = fft(&x[..n], f);
    let sr = fft(&r[..n], f);
    let cross: Vec<_> = sx.iter().zip(&sr).map(|(a, b)| a * b.conj()).collect();
    let mut den = 0.0;
    let mut num = 0.0;
    for (i, c) in cross.iter().enumerate() {
        let m = c.norm();
        if m >= 1e-6 {
            let om = std::f64::consts::TAU * i as f64 / f as f64;
            den += m * m * om * om;
            num += m * m * c.arg() * om;
        }
    }
    let delay = if den < 1e-6 { 0.0 } else { -num / den };
    let power: Vec<f64> = sr.iter().map(|v| v.norm_sqr()).collect();
    let compensated: Vec<f64> = cross
        .iter()
        .enumerate()
        .map(|(i, c)| {
            (c * Complex::from_polar(1.0, std::f64::consts::TAU * i as f64 / f as f64 * delay)).re
        })
        .collect();
    let smooth = |v: &[f64]| -> Vec<f64> {
        if f <= 32 {
            return v.to_vec();
        }
        (0..f)
            .map(|i| v[i.saturating_sub(3)..(i + 4).min(f)].iter().sum::<f64>() / 7.0)
            .collect()
    };
    let p = smooth(&power);
    let c = smooth(&compensated);
    let beta = (0.01 * p[0]).max(1e-6);
    let out: Vec<_> = sx
        .iter()
        .enumerate()
        .map(|(i, z)| z * (c[i].max(0.0) / (p[i] + beta)).clamp(0.0, 1.0))
        .collect();
    inverse(out)[..n].iter().map(|v| f32v(*v)).collect()
}
pub(super) fn nlms(x: &[f64], r: &[f64]) -> Vec<f64> {
    let n = x.len().min(r.len());
    let taps = 48.min(n);
    let mut weights = vec![0.0; taps];
    let mut out = vec![0.0; n];
    for i in 0..n {
        let mut est = 0.0;
        let mut power = 0.0;
        for j in 0..taps {
            if i >= j {
                est += weights[j] * r[i - j];
                power += r[i - j] * r[i - j];
            }
        }
        let error = x[i] - est;
        let gain = 0.3 * error / (power + 1e-8);
        for j in 0..taps {
            if i >= j {
                weights[j] += gain * r[i - j];
            }
        }
        out[i] = f32v(error);
    }
    out
}
pub(super) fn gcc(a: &[f64], b: &[f64]) -> f64 {
    let n = (a.len() + b.len()).next_power_of_two();
    let sa = fft(a, n);
    let sb = fft(b, n);
    let c: Vec<_> = sa
        .iter()
        .zip(&sb)
        .map(|(a, b)| {
            let cross = b * a.conj();
            cross
                / (a.norm_sqr() * b.norm_sqr())
                    .max(f64::EPSILON)
                    .sqrt()
                    .max(f64::EPSILON)
        })
        .collect();
    let raw = inverse(c);
    let corr: Vec<_> = (0..=n).map(|i| raw[(i + n / 2) % n]).collect();
    let p = argmax_abs(&corr);
    let mut delta = 0.0;
    if p > 0 && p < corr.len() - 1 {
        let a = corr[p - 1].abs();
        let b = corr[p].abs();
        let c = corr[p + 1].abs();
        let d = a - 2.0 * b + c;
        if d.abs() > f64::EPSILON {
            delta = 0.5 * (a - c) / d;
        }
    }
    p as f64 - n as f64 / 2.0 + delta
}
pub(super) fn zncc(a: &[f64], b: &[f64], lag: usize) -> isize {
    let n = a.len().min(b.len());
    let ma = a[..n].iter().sum::<f64>() / n as f64;
    let mb = b[..n].iter().sum::<f64>() / n as f64;
    let norm = (a[..n].iter().map(|v| (v - ma).powi(2)).sum::<f64>()
        * b[..n].iter().map(|v| (v - mb).powi(2)).sum::<f64>())
    .sqrt();
    if norm <= f64::EPSILON {
        return 0;
    }
    let mut best = f64::NEG_INFINITY;
    let mut result = 0;
    for l in -(lag as isize)..=lag as isize {
        let mut c = 0.0;
        for (i, &v) in a[..n].iter().enumerate() {
            let j = i as isize + l;
            if j >= 0 && (j as usize) < n {
                c += (v - ma) * (b[j as usize] - mb);
            }
        }
        if c > best {
            best = c;
            result = l;
        }
    }
    result
}
pub(super) fn correlation(a: &[f64], b: &[f64]) -> f64 {
    let n = a.len().min(b.len());
    if n < 5 {
        return 0.0;
    }
    let ma = a[..n].iter().sum::<f64>() / n as f64;
    let mb = b[..n].iter().sum::<f64>() / n as f64;
    let mut dot = 0.0;
    let mut va = 0.0;
    let mut vb = 0.0;
    for i in 0..n {
        let x = a[i] - ma;
        let y = b[i] - mb;
        dot += x * y;
        va += x * x;
        vb += y * y;
    }
    if (va / n as f64).sqrt() <= 1e-12 || (vb / n as f64).sqrt() <= 1e-12 {
        0.0
    } else {
        (dot / (va * vb).sqrt()).abs()
    }
}
pub(super) fn bdwtf3(x: &[f64]) -> (Vec<f64>, Vec<f64>) {
    let mut qs = [0.0; 14];
    qs[0] = 1.0;
    qs[1] = 1.0;
    for i in 1..12 {
        for j in (0..i).rev() {
            qs[j + 1] = (qs[j + 1] + qs[j]) / 2.0;
        }
        qs[0] /= 2.0;
        qs[i + 1] = qs[0];
    }
    let mut g = [0.0; 15];
    for (i, v) in g.iter_mut().enumerate() {
        if i <= 12 {
            *v += qs[i];
        }
        if i >= 2 && i - 2 <= 12 {
            *v -= qs[i - 2];
        }
    }
    let n = x.len();
    let mut d = vec![0.0; n];
    let mut a = vec![0.0; n];
    for i in 0..n {
        for k in 0..15 {
            let b = i as isize + k as isize - 7;
            let s = if b < 0 {
                n as isize + b - 1
            } else if b >= n as isize {
                b - n as isize
            } else {
                b
            } as usize;
            a[i] += g[k] * x[s];
            if (1..=13).contains(&k) {
                d[i] += qs[k - 1] * x[s];
            }
        }
        d[i] = f32v(d[i] * 0.5);
        a[i] = f32v(a[i]);
    }
    (d, a)
}
