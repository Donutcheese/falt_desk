//! 本地录波手动测距与显式归档。
use algorithms::manual::{Analysis, Config};
use axum::{extract::State, http::{HeaderMap, StatusCode}, response::{IntoResponse, Response}, Json};
use serde::Deserialize;
use serde_json::json;
use std::time::Instant;
use crate::{AppState, require_v2, v2};

mod files;
mod recalculate;
pub use recalculate::recalculate;
static CALCULATIONS: std::sync::LazyLock<std::sync::Arc<tokio::sync::Semaphore>> = std::sync::LazyLock::new(|| std::sync::Arc::new(tokio::sync::Semaphore::new(2)));

#[derive(Debug, Deserialize)]
pub struct RecordingFile { pub name: String, pub data_hex: String, pub cfg: Option<String> }

#[derive(Debug, Deserialize)]
pub struct AnalyzeBody {
    #[serde(default = "default_protocol")]
    protocol: String,
    algorithm: String, mode: String, format: String,
    file_a: RecordingFile, file_b: Option<RecordingFile>,
    line_length_km: f64, wave_speed_km_per_ms: f64,
    search_window_us: f64, first_wave_sigma: f64,
    sampling_interval_ms: Option<f64>, phase: String,
}

#[derive(Debug, Deserialize)]
pub struct ArchiveBody {
    #[serde(flatten)]
    analysis: AnalyzeBody,
    archive: ArchiveBinding,
}

#[derive(Debug, Deserialize)]
struct ArchiveBinding {
    branch_id: String,
    line_name: String,
    m_station: String,
    n_station: String,
    request_id: uuid::Uuid,
}

fn default_protocol() -> String { "gbt35721".into() }

fn validate(body: &AnalyzeBody) -> Result<(), String> {
    if !["gbt35721", "distributedLowPotential"].contains(&body.protocol.as_str()) { return Err("未知接入协议".into()); }
    if !["single", "double"].contains(&body.mode.as_str()) { return Err("未知测距方式".into()); }
    if !["legacy", "enhanced"].contains(&body.algorithm.as_str()) { return Err("未知算法版本".into()); }
    if !["all", "comtrade"].contains(&body.format.as_str()) { return Err("未知录波格式".into()); }
    let unknown_length = body.algorithm == "enhanced" && body.mode == "single" && body.line_length_km == 0.0;
    if !unknown_length && (!body.line_length_km.is_finite() || body.line_length_km <= 0.0) { return Err("线路全长必须为正数；增强单端可填 0 表示未知".into()); }
    for (value, name) in [(body.wave_speed_km_per_ms,"行波速度"), (body.search_window_us,"时间窗"), (body.first_wave_sigma,"首波头阈值")] {
        if !value.is_finite() || value <= 0.0 { return Err(format!("{name}必须为大于零的有限数值")); }
    }
    if body.wave_speed_km_per_ms > 299.792458 { return Err("行波速度不能超过光速".into()); }
    if body.search_window_us > 1_000_000.0 { return Err("时间窗不能超过 1000000 μs".into()); }
    if body.sampling_interval_ms.is_some_and(|value| !value.is_finite() || value <= 0.0) { return Err("采样间隔无效".into()); }
    if body.mode == "double" && body.file_b.is_none() { return Err("双端测距缺少 B 端文件".into()); }
    if body.algorithm == "legacy" && !["A","B","C"].contains(&body.phase.as_str()) { return Err("波峰法需要选择 A、B 或 C 相".into()); }
    for file in std::iter::once(&body.file_a).chain(body.file_b.iter()) {
        if file.name.trim().is_empty() || file.name.len() > 2048 { return Err("录波文件名无效".into()); }
        if file.data_hex.len() > 24 * 1024 * 1024 || file.cfg.as_ref().is_some_and(|cfg| cfg.len() > 1024 * 1024) { return Err("单个录波文件不能超过 12 MB，CFG 不能超过 1 MB".into()); }
    }
    Ok(())
}

fn calculate(body: AnalyzeBody) -> Result<(Analysis, Vec<String>, String, Option<String>), String> {
    validate(&body)?;
    let (mut a, mut warnings, seconds_a, phase_labels) = files::decode(&body.file_a, &body.format, body.sampling_interval_ms, body.algorithm == "enhanced", &body.protocol)?;
    let occurred_at = (seconds_a != 0).then(|| seconds_a.checked_mul(1000)?.checked_add(a.trigger_ms.round() as i64))
        .flatten().and_then(chrono::DateTime::from_timestamp_millis).map(|time| time.to_rfc3339());
    let mut b = if body.mode == "double" {
        let file = body.file_b.as_ref().ok_or("缺少 B 端文件")?;
        let (mut recording, notes, seconds_b, b_labels) = files::decode(file, &body.format, body.sampling_interval_ms, body.algorithm == "enhanced", &body.protocol)?;
        if b_labels != phase_labels { return Err("两端通道相别定义不同，不能作为同相录波进行测距".into()); }
        if seconds_a == 0 || seconds_b == 0 { return Err("双端测距需要两份录波具有有效的完整时钟".into()); }
        let difference = seconds_b.checked_sub(seconds_a).ok_or("录波时钟差溢出")?;
        if difference.abs() > 86400 { return Err("两端录波时间相差超过一天，请核对是否为同一故障".into()); }
        recording.trigger_ms = difference as f64 * 1000.0 + recording.trigger_ms - a.trigger_ms;
        warnings.extend(notes.into_iter().map(|note| format!("B 端：{note}")));
        Some(recording)
    } else { None };
    a.trigger_ms = 0.0;
    // 两端归一到同一整秒基准，避免大绝对时间戳的浮点相减损失微秒精度。
    if let Some(other) = b.as_mut() { if !other.trigger_ms.is_finite() { return Err("两端录波时间差无效".into()); } }
    let cfg = Config { line_length_km: body.line_length_km, wave_speed_km_per_ms: body.wave_speed_km_per_ms, first_wave_sigma: body.first_wave_sigma, search_window_us: body.search_window_us, phase: match body.phase.as_str() { "A" => Some(0), "B" => Some(1), "C" => Some(2), _ => None } };
    let mut output = if body.algorithm == "legacy" { algorithms::manual::legacy::analyze(&a, b.as_ref(), &cfg) } else { algorithms::manual::enhanced::analyze(&a, b.as_ref(), &cfg) }?;
    if !output.distance_a_km.is_finite() || output.distance_a_km < 0.0 || (cfg.line_length_km > 0.0 && output.distance_a_km > cfg.line_length_km) || output.distance_b_km.is_some_and(|distance| !distance.is_finite() || distance < 0.0 || distance > cfg.line_length_km) { return Err("算法结果超出线路范围，请复核波头和线路长度".into()); }
    if output.series.iter().any(|series| series.values.iter().any(|value| !value.is_finite())) { return Err("算法返回了非有限波形样点".into()); }
    let phase_label = phase_labels.get(output.phase).cloned().ok_or("算法返回了无效相别")?;
    if phase_label.contains("单通道") { output.detail = output.detail.replace(&format!("{}相", ["A","B","C"][output.phase]), "未标相单通道"); }
    Ok((output, warnings, phase_label, occurred_at))
}

pub async fn analyze(State(state): State<AppState>, headers: HeaderMap, Json(body): Json<AnalyzeBody>) -> Response {
    run(state, headers, body, None).await
}

pub async fn archive_result(State(state): State<AppState>, headers: HeaderMap, Json(body): Json<ArchiveBody>) -> Response {
    run(state, headers, body.analysis, Some(body.archive)).await
}

async fn run(state: AppState, headers: HeaderMap, body: AnalyzeBody, binding: Option<ArchiveBinding>) -> Response {
    if let Err(response) = require_v2(&state, &headers, "location.write").await { return response; }
    if let Err(message) = validate(&body) { return v2(StatusCode::UNPROCESSABLE_ENTITY, "invalid_manual_location", &message); }
    let archive = if let Some(binding) = binding {
        if let Err(response) = require_v2(&state, &headers, "faults.review").await { return response; }
        let store = match crate::scoped_business(&state, &headers, None).await { Ok(store) => store, Err(response) => return response };
        let branch = match store.get_generic("branches", binding.branch_id.trim()).await {
            Ok(Some((branch, _))) => branch,
            Ok(None) => return v2(StatusCode::UNPROCESSABLE_ENTITY, "manual_branch_missing", "当前数据库找不到该线路"),
            Err(error) => return crate::store_response(error, true),
        };
        let stored_str = |field: &str| branch[field].as_str().map(str::trim).filter(|v| !v.is_empty());
        let matches_or_unregistered = |field: &str, input: &str| {
            let trimmed = input.trim();
            if trimmed.is_empty() {
                return false;
            }
            match stored_str(field) {
                Some(stored) => stored == trimmed,
                None => true,
            }
        };
        let length = branch["length_km"].as_f64().or_else(|| branch["length_km"].as_str()?.trim().parse().ok());
        if !matches_or_unregistered("name", &binding.line_name) || !matches_or_unregistered("m_station", &binding.m_station) ||
            !matches_or_unregistered("n_station", &binding.n_station) || binding.m_station.trim() == binding.n_station.trim() ||
            !length.is_some_and(|length| length.is_finite() && length > 0.0 && (length - body.line_length_km).abs() < 0.000001) {
            return v2(StatusCode::UNPROCESSABLE_ENTITY, "manual_branch_mismatch", "线路名称、全长或 M/N 场站与当前数据库不匹配");
        }
        Some((store, binding, body.file_a.name.clone(), body.file_b.as_ref().map(|file| file.name.clone())))
    } else { None };
    let permit = match CALCULATIONS.clone().try_acquire_owned() { Ok(permit) => permit, Err(_) => return v2(StatusCode::SERVICE_UNAVAILABLE,"manual_location_busy","已有两个测距任务运行，请稍后重试") };
    let algorithm = body.algorithm.clone(); let mode = body.mode.clone(); let protocol = body.protocol.clone();
    let started = Instant::now();
    let outcome = tokio::task::spawn_blocking(move || { let _permit = permit; calculate(body) }).await;
    match outcome {
        Ok(Ok((output, warnings, phase_label, occurred_at))) => {
            let phase = if phase_label.contains("单通道") { "unknown" } else { ["A","B","C"].get(output.phase).copied().unwrap_or("—") };
            if let Some((store, binding, file_m, file_n)) = archive {
                let Some(occurred_at) = occurred_at else { return v2(StatusCode::UNPROCESSABLE_ENTITY, "manual_timestamp_missing", "录波缺少有效时间，无法入库"); };
                let record_id = format!("manual-{}", binding.request_id);
                let fault = domain::FaultRecord {
                    record_id: record_id.clone(), occurred_at, line: binding.line_name.trim().into(),
                    line_id: Some(binding.branch_id.trim().into()), fault_type: "手动测距".into(),
                    distance_km: Some(output.distance_a_km), distance_a_km: Some(output.distance_a_km),
                    distance_b_km: output.distance_b_km, confidence: None, status: "pending".into(),
                    wave_file_ids: json!([]), review_revision: 0,
                    review_note: format!("手动测距 · {algorithm} · {phase_label} · M端 {}：{file_m} · N端 {}：{} · {}", binding.m_station.trim(), binding.n_station.trim(), file_n.as_deref().unwrap_or("无录波"), output.detail),
                };
                return match store.insert_fault(&fault).await {
                    Ok(()) => Json(json!({"record_id": record_id})).into_response(),
                    Err(error) => match store.get_fault(&record_id).await {
                        Ok(Some(existing)) if existing.line_id == fault.line_id && existing.occurred_at == fault.occurred_at &&
                            existing.distance_a_km == fault.distance_a_km && existing.distance_b_km == fault.distance_b_km =>
                            Json(json!({"record_id": record_id})).into_response(),
                        _ => crate::store_response(error, true),
                    },
                };
            }
            let series: Vec<_> = output.series.into_iter().map(|series| json!({"name":series.name,"values":series.values,"markers":series.markers,"sample_interval_ms":series.sample_interval_ms,"start_index":series.start_index})).collect();
            Json(json!({"analysis_id":uuid::Uuid::new_v4(),"algorithm":algorithm,"mode":mode,"protocol":protocol,"phase":phase,"phase_label":phase_label,"distance_a_km":output.distance_a_km,"distance_b_km":output.distance_b_km,"candidate_distances_km":output.candidate_distances_km,"ambiguous":output.ambiguous,"detail":output.detail,"series":series,"warnings":warnings,"elapsed_ms":started.elapsed().as_secs_f64()*1000.0})).into_response()
        }
        Ok(Err(message)) => v2(StatusCode::UNPROCESSABLE_ENTITY,"manual_location_failed",&message),
        Err(error) => { tracing::error!(%error,"手动测距工作线程失败"); v2(StatusCode::INTERNAL_SERVER_ERROR,"manual_location_failed","测距计算失败，请核对录波文件后重试") }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn body() -> AnalyzeBody { serde_json::from_value(json!({"algorithm":"legacy","mode":"single","format":"all","file_a":{"name":"a.all","data_hex":"00"},"line_length_km":100.0,"wave_speed_km_per_ms":299.790,"search_window_us":4000.0,"first_wave_sigma":5.0,"phase":"A"})).unwrap() }
    #[test] fn manual_settings_reject_invalid_physics_and_missing_endpoint() {
        let mut input=body(); assert!(validate(&input).is_ok());
        input.mode="double".into(); assert!(validate(&input).unwrap_err().contains("B 端"));
        input.mode="single".into(); input.wave_speed_km_per_ms=300.0; assert!(validate(&input).is_err());
        input.wave_speed_km_per_ms=299.790; input.line_length_km=f64::NAN; assert!(validate(&input).is_err());
        input.algorithm="enhanced".into(); input.line_length_km=0.0; assert!(validate(&input).is_ok());
        input.algorithm="legacy".into(); assert!(validate(&input).is_err());
        input.line_length_km=100.0; input.protocol="distributedLowPotential".into(); assert!(validate(&input).is_ok());
        input.protocol="invented".into(); assert!(validate(&input).is_err());
    }
}
