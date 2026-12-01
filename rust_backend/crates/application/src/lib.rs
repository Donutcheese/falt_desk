//! 组合层：把「已入库波形 + 参数 + 算法」串成 docx 817 §3.3 的故障定位诊断执行体。
//!
//! 边界：本 crate 只做编排与业务规则，不碰 SQL、不碰 HTTP、不实现协议解析；
//! 算法在 `algorithms`，存储在 `persistence`，对外入口由 `api` 暴露。

pub mod arrival;
pub mod compute;
pub mod confirm;
pub mod diagnosis;
pub mod fault_type;
pub mod single_end;
pub mod towers;

pub use arrival::{
    estimate_arrival, format_ms, parse_clock_ms, ArrivalClock, ArrivalError, ArrivalEstimate,
};
pub use confirm::{
    confirm_single_end, ConfirmError, ConfirmSingleEndRequest, Confirmation, CANDIDATE_MODELS,
};
pub use diagnosis::{
    run_double_end, DiagnosisError, DiagnosisOutcome, DiagnosisStatus, DoubleEndRequest,
    WAVE_SPEED_MAX_KM_PER_MS,
};
pub use towers::{locate_span, validate_towers, SpanLocation, TowerIssue, TowerPoint};
pub use compute::{decide as decide_compute_line, summarize as summarize_compute_batch, LineDecision, LineInput, PAUSED as COMPUTE_PAUSED, READY as COMPUTE_READY, REASON_INSUFFICIENT_WAVES, REASON_MISSING_LENGTH, REASON_MISSING_PARAMS, REASON_MISSING_SPEED, REASON_NO_PACKET};
pub use fault_type::{
    caller_classification, classify_by_rules, classify_samples, extract_features, with_rated_current,
    Classification, WaveFeatures, LABEL_FLASHOVER, LABEL_GROUND, LABEL_OPEN, LABEL_OVERLOAD,
    LABEL_SHORT, LABEL_UNKNOWN, SOURCE_CALLER, SOURCE_RULES, SOURCE_UNCLASSIFIED,
};
pub use single_end::{
    run_single_end, SingleEndCandidate, SingleEndOutcome, SingleEndRequest,
    DEFAULT_MIN_SEPARATION_MS, DEFAULT_SECOND_HEAD_RATIO,
};

/// 保留既有探针：组合层依赖就绪即为 true。
pub fn ready() -> bool {
    true
}
