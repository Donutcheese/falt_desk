use super::*;
#[test]
fn legacy_pchip_python_golden() {
    let x: Vec<f64> = (0..16384).map(|i| ((i * 37) % 101) as f64 - 50.0).collect();
    let y = signal::resample(&x);
    assert_eq!(y.len(), 81920);
    for (i, expected) in [
        (0, -50.0),
        (1, -42.6003613325358),
        (7, 5.348661252799985),
        (5000, -15.557126858953097),
        (81918, 4.952620325402949),
        (81919, 19.999999999999993),
    ] {
        assert!(
            (y[i] - expected).abs() < 1e-7,
            "索引{i}: {} != {expected}",
            y[i]
        );
    }
}
fn cfg() -> Config {
    Config {
        line_length_km: 1000.0,
        wave_speed_km_per_ms: 299.79,
        first_wave_sigma: 5.0,
        search_window_us: 500.0,
        phase: None,
    }
}
fn actual(name: &str) -> Recording {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../..");
    let text = std::fs::read_to_string(root.join("matlab").join(name)).unwrap();
    let v = text
        .lines()
        .map(|s| s.split(',').nth(3).unwrap().parse::<f64>().unwrap())
        .collect::<Vec<_>>();
    Recording {
        currents: [v.clone(), v.clone(), v],
        sample_interval_ms: 0.0016,
        trigger_ms: 0.0,
    }
}
#[test]
fn legacy_actual_python_golden() {
    let a = actual("M1346.dat");
    let b = actual("M2346.dat");
    let single = analyze(&a, None, &cfg()).unwrap();
    assert!((single.distance_a_km - 6.955127999998702).abs() < 1e-9);
    assert_eq!(single.series[2].markers, vec![48379, 48408]);
    assert_eq!(single.series[4].markers, vec![48379, 48408], "包络默认卡尺必须定位本次测距波头");
    let probes = [
        (5000, -1.5478515625, -8.776611328125, 8.74112365187951),
        (6000, -0.37841796875, -7.905517578125, 8.364305104921126),
        (10000, 1.73681640625, -8.382568359375, 9.019270839420885),
        (15000, -1.55322265625, -8.9892578125, 9.141634298876548),
    ];
    for (i, w, y, e) in probes {
        assert!((single.series[2].values[i] - w).abs() < 1e-10);
        assert!((single.series[3].values[i] - y).abs() < 1e-10);
        assert!((single.series[4].values[i] - e).abs() < 1e-7);
    }
    assert!((single.series[5].values[48408] - 0.5770189790271336).abs() < 1e-7);
    assert_eq!(
        &single.series[5].markers[..6],
        &[48408, 48406, 48405, 48407, 48409, 48404]
    );
    let double = analyze(&a, Some(&b), &cfg()).unwrap();
    assert!((double.distance_a_km - 502.15848799999924).abs() < 1e-8);
    assert_eq!(double.series[1].markers, vec![48379]);
    assert_eq!(double.series[5].markers, vec![48388]);
    let swapped = analyze(&b, Some(&a), &cfg()).unwrap();
    assert!((double.distance_a_km + swapped.distance_a_km - 1000.0).abs() < 1e-8);
    assert!(single.ambiguous);
    assert!(!single.candidate_distances_km.is_empty());
}
#[test]
fn legacy_reject_no_wave() {
    let a = Recording {
        currents: std::array::from_fn(|_| vec![0.0; 8000]),
        sample_interval_ms: 0.001,
        trigger_ms: 0.0,
    };
    assert!(analyze(&a, None, &cfg()).is_err());
    assert!(analyze(&a, Some(&a), &cfg()).is_err());
}
#[test]
fn legacy_reject_invalid() {
    let a = actual("M1346.dat");
    for v in [0.0, -1.0, f64::NAN] {
        let mut c = cfg();
        c.wave_speed_km_per_ms = v;
        assert!(analyze(&a, None, &c).is_err());
    }
}
#[test]
fn legacy_hilbert_constant() {
    let x = vec![3.0; 1001];
    let e = signal::envelope(&x);
    assert!(e.iter().all(|x| (x - 3.0).abs() < 1e-9));
}
fn pulse(index: usize) -> Recording {
    let mut x = vec![0.0; 8000];
    for (i, v) in x.iter_mut().enumerate() {
        *v = (-((i as f64 - index as f64) / 3.0).powi(2)).exp();
    }
    Recording {
        currents: [x.clone(), x.clone(), x],
        sample_interval_ms: 0.001,
        trigger_ms: 0.0,
    }
}
#[test]
fn legacy_physical_boundaries() {
    let mut a = pulse(5500);
    let mut b = pulse(5700);
    a.sample_interval_ms = 1.0 / 1024.0;
    b.sample_interval_ms = a.sample_interval_ms;
    let mut c = cfg();
    c.wave_speed_km_per_ms = 128.0;
    c.line_length_km = 25.0;
    let forward = analyze(&a, Some(&b), &c).unwrap();
    let reverse = analyze(&b, Some(&a), &c).unwrap();
    assert!((forward.distance_a_km - 25.0).abs() < 1e-9);
    assert!(reverse.distance_a_km.abs() < 1e-9);
    c.line_length_km = 1.0;
    assert!(analyze(&a, Some(&b), &c).is_err());
}
