use super::*;
use serde_json::Value;
fn vec(v: &Value) -> Vec<f64> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_f64().unwrap())
        .collect()
}
fn recording(v: &Value) -> Recording {
    Recording {
        currents: std::array::from_fn(|p| vec(&v["currents"][p])),
        sample_interval_ms: v["dt"].as_f64().unwrap(),
        trigger_ms: v["trigger"].as_f64().unwrap(),
    }
}
fn close(a: &[f64], b: &[f64], atol: f64, rtol: f64, label: &str) {
    assert_eq!(a.len(), b.len(), "{label}");
    for (i, (&x, &y)) in a.iter().zip(b).enumerate() {
        assert!(
            (x - y).abs() <= atol + rtol * y.abs(),
            "{label}[{i}] Rust={x} Python={y}"
        );
    }
}
#[test]
fn enhanced_python_signal_goldens() {
    let g: Value = serde_json::from_str(include_str!("golden.json")).unwrap();
    let p = &g["primitive"];
    let x = vec(&p["x"]);
    let r = vec(&p["reference"]);
    close(
        &signal::gaussian(&x),
        &vec(&p["gaussian"]),
        2e-6,
        2e-6,
        "高斯",
    );
    let w = signal::wiener(&x, &r);
    close(&w, &vec(&p["wiener"]), 1e-6, 1e-6, "Wiener");
    let n = signal::nlms(&w, &r);
    close(&n, &vec(&p["nlms"]), 1e-6, 1e-6, "NLMS");
    assert!((signal::gcc(&n, &r) - p["gcc"].as_f64().unwrap()).abs() < 1e-6);
    assert_eq!(
        signal::zncc(&x, &r, 80),
        p["zncc"].as_i64().unwrap() as isize
    );
    close(
        &signal::resample(&[0.0, 1.0, 0.0, 2.0], 1e6, 5e6).unwrap(),
        &vec(&p["spline"]),
        1e-7,
        1e-7,
        "样条",
    );
}
#[test]
fn enhanced_python_end_to_end_goldens() {
    let g: Value = serde_json::from_str(include_str!("golden.json")).unwrap();
    for c in g["cases"].as_array().unwrap() {
        let a = recording(&c["a"]);
        let b = if c["b"].is_null() {
            None
        } else {
            Some(recording(&c["b"]))
        };
        let cfg = Config {
            line_length_km: c["length"].as_f64().unwrap(),
            wave_speed_km_per_ms: 299.79,
            first_wave_sigma: 6.0,
            search_window_us: 1000.0,
            phase: None,
        };
        let r = analyze(&a, b.as_ref(), &cfg).unwrap();
        let e = &c["expected"];
        assert_eq!(
            r.phase,
            e["phase"].as_u64().unwrap() as usize,
            "{} {}",
            c["name"],
            r.detail
        );
        assert!(
            (r.distance_a_km - e["distance"].as_f64().unwrap()).abs() < 1e-7,
            "{} {} Python={}",
            c["name"],
            r.detail,
            e
        );
        assert_eq!(r.ambiguous, e["ambiguous"].as_bool().unwrap());
        assert!(r
            .detail
            .contains(e["branch"].as_str().unwrap().trim_start_matches("single_")));
        assert_eq!(
            r.series[if b.is_some() { 2 } else { 1 }].markers[0],
            e["first"].as_u64().unwrap() as usize
        );
        if b.is_none() {
            assert_eq!(
                r.series[1].markers[1],
                e["second"].as_u64().unwrap() as usize
            );
            close(
                &r.candidate_distances_km,
                &vec(&e["candidates"]),
                1e-7,
                0.0,
                "候选距离",
            );
        }
    }
}
#[test]
fn enhanced_distance_boundaries_and_endpoint_order() {
    assert_eq!(core::distance(100.0, 100.0, 0.0, 0.0), Some(50.0));
    assert_eq!(core::distance(100.0, 100.0, 1.0, 0.0), Some(0.0));
    assert_eq!(core::distance(100.0, 100.0, 0.0, 1.0), Some(100.0));
    assert_eq!(core::distance(100.0, 100.0, 0.0, 1.001), None);
    assert_eq!(core::distance(100.0, 100.0, 1.001, 0.0), None);
    assert_eq!(
        core::distance(100.0, 100.0, 0.0, 0.2).unwrap()
            + core::distance(100.0, 100.0, 0.2, 0.0).unwrap(),
        100.0
    );
}

#[test]
fn enhanced_single_polarity_observability_and_unknown_length() {
    let mut detail = vec![0.0; 1000];
    detail[100] = 100.0;
    detail[300] = 70.0;
    detail[700] = -60.0;
    let f = core::Features {
        phase: 0,
        raw: detail.clone(),
        filtered: detail.clone(),
        gaussian: detail.clone(),
        bd: detail.clone(),
        envelope: detail.clone(),
        teo_env: detail.iter().map(|v| v.abs()).collect(),
        coarse: 100,
        low: None,
        dt: 0.001,
        peak: 100.0,
        sdb: 20.0,
        reliability: 0.8,
    };
    let known = core::singles(&f, 120.0, 300.0).unwrap();
    assert_eq!(known[0].second, 300);
    assert!(known[0].paired);
    assert_eq!(known[0].observable, Some(true));
    assert_eq!(known[0].direct, 30.0);
    assert_eq!(known[0].remote, Some(90.0));
    let unknown = core::singles(&f, 0.0, 300.0).unwrap();
    assert!(unknown
        .iter()
        .all(|c| !c.paired && c.remote.is_none() && c.observable.is_none()));
    let short = core::singles(&f, 1000.0, 300.0).unwrap();
    assert!(short
        .iter()
        .all(|c| !c.paired && c.observable == Some(false) && c.direct <= c.limit));
    assert!(core::singles(&f, 1.0, 300.0).unwrap().is_empty());
}

#[test]
fn enhanced_python_all_sdb_refinement_branches() {
    let g: Value = serde_json::from_str(include_str!("golden.json")).unwrap();
    let c = &g["cases"][4];
    let a = recording(&c["a"]);
    let b = recording(&c["b"]);
    let fa = core::process(&a, 0).unwrap();
    let fb = core::process(&b, 0).unwrap();
    for v in g["branches"].as_array().unwrap() {
        let mut a = fa.clone();
        let mut b = fb.clone();
        a.sdb = v["sa"].as_f64().unwrap();
        b.sdb = v["sb"].as_f64().unwrap();
        let c = core::pair(&a, &b, 1000.0, 299.79, 0.0).unwrap();
        assert_eq!(c.branch, v["branch"].as_str().unwrap());
        assert_eq!(c.ia, v["ia"].as_u64().unwrap() as usize, "{} A", c.branch);
        assert_eq!(c.ib, v["ib"].as_u64().unwrap() as usize, "{} B", c.branch);
        assert!((c.d - v["d"].as_f64().unwrap()).abs() < 1e-8);
    }
}

#[test]
fn enhanced_python_cpp_signal_primitives() {
    let g: Value = serde_json::from_str(include_str!("golden.json")).unwrap();
    let p = &g["primitive"];
    let x = vec(&p["x"]);
    let (detail, approximation) = signal::bdwtf3(&x);
    close(&detail, &vec(&p["bd"]), 1e-7, 1e-7, "BdWTF3细节");
    close(&approximation, &vec(&p["ba"]), 1e-7, 1e-7, "BdWTF3高频");
    close(
        &signal::morphology(&x),
        &vec(&p["morphology"]),
        0.0,
        0.0,
        "形态学",
    );
    close(
        &signal::teager(&x),
        &vec(&p["teager"]),
        1e-14,
        0.0,
        "Teager",
    );
    close(
        &signal::envelope(&x),
        &vec(&p["envelope"]),
        1e-14,
        0.0,
        "包络",
    );
    assert!(signal::resample(&x, 1e-300, 5e6).is_err());
    assert!(signal::resample(&x, f64::NAN, 5e6).is_err());
}

#[test]
fn enhanced_resource_boundaries_reject_before_resampling() {
    let r = Recording {
        currents: std::array::from_fn(|_| vec![1.0; 512]),
        sample_interval_ms: 1000.0,
        trigger_ms: 0.0,
    };
    let cfg = Config {
        line_length_km: 1000.0,
        wave_speed_km_per_ms: 299.79,
        first_wave_sigma: 6.0,
        search_window_us: 1000.0,
        phase: None,
    };
    assert!(analyze(&r, None, &cfg).unwrap_err().contains("2621440"));
    let mut invalid = r.clone();
    invalid.sample_interval_ms = f64::MAX;
    assert!(analyze(&invalid, None, &cfg).is_err());
    invalid.sample_interval_ms = f64::MIN_POSITIVE;
    assert!(analyze(&invalid, None, &cfg).is_err());
}

#[test]
fn enhanced_tiny_positive_interval_does_not_panic() {
    let values: Vec<f64> = (0..512)
        .map(|i| 1000.0 * (-((i as f64 - 250.0) / 7.0).powi(2)).exp())
        .collect();
    let r = Recording {
        currents: std::array::from_fn(|_| values.clone()),
        sample_interval_ms: 1e-20,
        trigger_ms: 0.0,
    };
    let cfg = Config {
        line_length_km: 0.0,
        wave_speed_km_per_ms: 299.79,
        first_wave_sigma: 6.0,
        search_window_us: 1000.0,
        phase: None,
    };
    let result = std::panic::catch_unwind(|| analyze(&r, None, &cfg));
    assert!(result.is_ok(), "极小正有限采样间隔不得导致溢出或切片panic");
    assert_eq!(signal::low_frequency(&values, 1e23), None);
}
