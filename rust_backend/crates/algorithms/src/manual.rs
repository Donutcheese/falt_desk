//! 手动测距共用数据模型。算法只消费样点与物理参数，不依赖数据库或界面。

pub mod legacy;
pub mod enhanced;

#[derive(Debug, Clone)]
pub struct Recording {
    pub currents: [Vec<f64>; 3],
    pub sample_interval_ms: f64,
    pub trigger_ms: f64,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub line_length_km: f64,
    pub wave_speed_km_per_ms: f64,
    pub first_wave_sigma: f64,
    pub search_window_us: f64,
    pub phase: Option<usize>,
}

#[derive(Debug, Clone)]
pub struct Series {
    pub name: String,
    pub values: Vec<f64>,
    pub markers: Vec<usize>,
    pub sample_interval_ms: f64,
    pub start_index: usize,
}

#[derive(Debug, Clone)]
pub struct Analysis {
    pub distance_a_km: f64,
    pub distance_b_km: Option<f64>,
    pub phase: usize,
    pub candidate_distances_km: Vec<f64>,
    pub ambiguous: bool,
    pub detail: String,
    pub series: Vec<Series>,
}
