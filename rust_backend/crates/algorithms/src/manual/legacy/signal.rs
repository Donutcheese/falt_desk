//! BdWTF3、PCHIP 和离散 Hilbert；不依赖 Python 或外部进程。
pub(super) fn wavelet(x: &[f64]) -> (Vec<f64>, Vec<f64>) {
    let n = x.len();
    let mut q = [0.0; 14];
    q[0] = 1.0;
    q[1] = 1.0;
    for m in 2..=12 {
        for j in (0..=m - 2).rev() {
            q[j + 1] = (q[j + 1] + q[j]) / 2.0;
        }
        q[0] /= 2.0;
        q[m] = q[0];
    }
    let mut g = [0.0; 15];
    for k in 0..15 {
        if k <= 12 {
            g[k] += q[k];
        }
        if (2..=14).contains(&k) {
            g[k] -= q[k - 2];
        }
    }
    let mut w = vec![0.0; n];
    let mut y = vec![0.0; n];
    for i in 0..n {
        for k in 0..15 {
            let z = x[(i + n + k - 7) % n];
            w[i] += g[k] * z;
            if (1..=13).contains(&k) {
                y[i] += q[k - 1] * z;
            }
        }
        y[i] /= 2.0;
    }
    (w, y)
}
pub(super) fn trim(w: &mut [f64]) {
    let n = w.len();
    for i in 0..150.min(n) {
        w[i] = 0.0;
        w[n - 1 - i] = 0.0;
    }
}
pub(super) fn extrema(w: &[f64], five: bool) -> Vec<f64> {
    let mut out = vec![0.0; w.len()];
    let guard = if five { 2 } else { 1 };
    for i in guard..w.len().saturating_sub(guard) {
        let yes = if five {
            w[i - 2].abs() < w[i - 1].abs()
                && w[i - 1].abs() < w[i].abs()
                && w[i].abs() > w[i + 1].abs()
                && w[i + 1].abs() > w[i + 2].abs()
        } else {
            (w[i] > w[i - 1] && w[i] > w[i + 1]) || (w[i] < w[i - 1] && w[i] < w[i + 1])
        };
        if yes {
            out[i] = w[i];
        }
    }
    out
}
pub(super) fn resample(x: &[f64]) -> Vec<f64> {
    if x.len() != 16384 {
        return x.to_vec();
    }
    let n = x.len();
    let mut d = vec![0.0; n];
    let h: Vec<_> = x.windows(2).map(|w| w[1] - w[0]).collect();
    for i in 1..n - 1 {
        if h[i - 1] * h[i] > 0.0 {
            d[i] = 2.0 / (1.0 / h[i - 1] + 1.0 / h[i]);
        }
    }
    let edge = |a: f64, b: f64| {
        let v = (3.0 * a - b) / 2.0;
        if v.signum() != a.signum() {
            0.0
        } else if a.signum() != b.signum() && v.abs() > 3.0 * a.abs() {
            3.0 * a
        } else {
            v
        }
    };
    d[0] = edge(h[0], h[1]);
    d[n - 1] = edge(h[n - 2], h[n - 3]);
    (0..n * 5)
        .map(|k| {
            let t = k as f64 * (n - 1) as f64 / (n * 5 - 1) as f64;
            let i = (t.floor() as usize).min(n - 2);
            let u = t - i as f64;
            let u2 = u * u;
            let u3 = u2 * u;
            (2.0 * u3 - 3.0 * u2 + 1.0) * x[i]
                + (u3 - 2.0 * u2 + u) * d[i]
                + (-2.0 * u3 + 3.0 * u2) * x[i + 1]
                + (u3 - u2) * d[i + 1]
        })
        .collect()
}
type C = (f64, f64);
fn mul(a: C, b: C) -> C {
    (a.0 * b.0 - a.1 * b.1, a.0 * b.1 + a.1 * b.0)
}
fn phase(t: f64) -> C {
    (t.cos(), t.sin())
}
fn fft(x: &mut [C], inv: bool) {
    let n = x.len();
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            x.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        let root = phase(if inv { 2.0 } else { -2.0 } * std::f64::consts::PI / len as f64);
        for start in (0..n).step_by(len) {
            let mut w = (1.0, 0.0);
            for k in 0..len / 2 {
                let a = x[start + k];
                let b = mul(w, x[start + k + len / 2]);
                x[start + k] = (a.0 + b.0, a.1 + b.1);
                x[start + k + len / 2] = (a.0 - b.0, a.1 - b.1);
                w = mul(w, root);
            }
        }
        len *= 2;
    }
    if inv {
        for z in x {
            z.0 /= n as f64;
            z.1 /= n as f64;
        }
    }
}
fn transform(x: &[C], inv: bool) -> Vec<C> {
    let n = x.len();
    if n.is_power_of_two() {
        let mut r = x.to_vec();
        fft(&mut r, inv);
        return r;
    }
    let m = (2 * n - 1).next_power_of_two();
    let mut a = vec![(0.0, 0.0); m];
    let mut b = a.clone();
    let sign = if inv { 1.0 } else { -1.0 };
    for k in 0..n {
        let t = sign * std::f64::consts::PI * ((k as u64 * k as u64) % (2 * n) as u64) as f64
            / n as f64;
        a[k] = mul(x[k], phase(t));
        b[k] = phase(-t);
        if k > 0 {
            b[m - k] = b[k];
        }
    }
    fft(&mut a, false);
    fft(&mut b, false);
    for k in 0..m {
        a[k] = mul(a[k], b[k]);
    }
    fft(&mut a, true);
    (0..n)
        .map(|k| {
            let t = sign * std::f64::consts::PI * ((k as u64 * k as u64) % (2 * n) as u64) as f64
                / n as f64;
            let z = mul(a[k], phase(t));
            if inv {
                (z.0 / n as f64, z.1 / n as f64)
            } else {
                z
            }
        })
        .collect()
}
pub(super) fn envelope(x: &[f64]) -> Vec<f64> {
    let n = x.len();
    let mut z = transform(&x.iter().map(|v| (*v, 0.0)).collect::<Vec<_>>(), false);
    for (i, v) in z.iter_mut().enumerate() {
        let h = if i == 0 || (n % 2 == 0 && i == n / 2) {
            1.0
        } else if i <= (n - 1) / 2 {
            2.0
        } else {
            0.0
        };
        v.0 *= h;
        v.1 *= h;
    }
    let env: Vec<_> = transform(&z, true).iter().map(|z| z.0.hypot(z.1)).collect();
    let mut cs = vec![0.0; n + 1];
    for i in 0..n {
        cs[i + 1] = cs[i] + env[i];
    }
    (0..n)
        .map(|i| {
            let l = i.saturating_sub(7);
            let r = (i + 8).min(n);
            (cs[r] - cs[l]) / (r - l) as f64
        })
        .collect()
}
