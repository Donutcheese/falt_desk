//! 单端测距诊断：一份录波里取两个到达波头，给出「故障点反射」与「对端反射」两个候选。
//!
//! docx 4.3 要求自动诊断；单端只测一个端，物理上无法区分两种反射路径，因此这里
//! **不写故障记录**，只留任务与审计，把两个候选交给人工复核决定。
//! 这样可以避免把二义性结果当成确定距离入库（`fault_records` 的 `distance_km` 是单值）。

use algorithms::single_end_candidates;
use algorithms::wavehead_index;
use persistence::Store;
use serde_json::{json, Value};

use crate::arrival::estimate_arrival;
use crate::diagnosis::{DiagnosisError, WAVE_SPEED_MAX_KM_PER_MS};

/// 第二个波头的能量门限（相对首波头能量）。能量≈幅度平方，0.10 约等于幅度的 0.32。
pub const DEFAULT_SECOND_HEAD_RATIO: f32 = 0.10;
/// 两个波头的最小间隔，默认 0.5 ms：挡住同一波头的分裂与振铃。
pub const DEFAULT_MIN_SEPARATION_MS: f64 = 0.5;

/// 单端测距请求。
#[derive(Debug, Clone)]
pub struct SingleEndRequest {
    pub line_id: String,
    pub line_name: Option<String>,
    pub line_length_km: f64,
    pub wave_speed_km_per_ms: f64,
    /// 参与计算的波形（只接受一份）。
    pub wave: String,
    pub fault_type: Option<String>,
    pub occurred_at: Option<String>,
    pub requested_by: String,
    /// 第二个波头的相对能量门限，缺省用 [`DEFAULT_SECOND_HEAD_RATIO`]。
    pub second_head_ratio: Option<f32>,
    /// 两个波头的最小间隔（毫秒），缺省用 [`DEFAULT_MIN_SEPARATION_MS`]。
    pub min_separation_ms: Option<f64>,
}

/// 单端候选：两种反射模型各给一个距离。
#[derive(Debug, Clone, PartialEq)]
pub struct SingleEndCandidate {
    /// `direct_fault_reflection` 或 `remote_end_reflection`。
    pub model: &'static str,
    pub distance_from_a_km: f64,
    pub distance_from_b_km: f64,
}

/// 单端诊断结果。
#[derive(Debug, Clone)]
pub struct SingleEndOutcome {
    pub job_id: String,
    pub status: &'static str,
    pub candidates: Vec<SingleEndCandidate>,
    pub reason: Option<String>,
    pub evidence: Value,
}

/// 跑一次单端诊断：成功写 `job(location, succeeded)` + 审计；失败写 `job(location, failed)` + 审计。
///
/// 不写 `fault_records`：单端天然二义，需要人工复核后才确认距离。
pub async fn run_single_end(
    store: &Store,
    request: SingleEndRequest,
) -> Result<SingleEndOutcome, DiagnosisError> {
    let evaluated = evaluate(store, &request).await;
    let request_json = json!({
        "mode": "single",
        "algorithm_id": "single_end_fault_locate",
        "line_id": request.line_id,
        "line_name": request.line_name,
        "line_length_km": request.line_length_km,
        "wave_speed_km_per_ms": request.wave_speed_km_per_ms,
        "input_wave_ids": [request.wave],
        "fault_type": request.fault_type,
    });
    match evaluated {
        Ok(evaluated) => {
            let result = json!({
                "mode": "single",
                "algorithm_id": "single_end_fault_locate",
                "candidates": evaluated
                    .candidates
                    .iter()
                    .map(|candidate| json!({
                        "model": candidate.model,
                        "distance_from_a_km": candidate.distance_from_a_km,
                        "distance_from_b_km": candidate.distance_from_b_km,
                    }))
                    .collect::<Vec<_>>(),
                "ambiguous": true,
                "review_required": true,
                "evidence": evaluated.evidence,
                "unit": "km",
            });
            let job_id = store
                .create_job("location", &request_json, None, Some(&result), "succeeded")
                .await?;
            store
                .append_audit(
                    &request.requested_by,
                    "diagnosis",
                    "location.run.single",
                    "job",
                    &job_id,
                    "success",
                    "单端测距完成，保留两个候选待复核",
                )
                .await?;
            Ok(SingleEndOutcome {
                job_id,
                status: "succeeded",
                candidates: evaluated.candidates,
                reason: None,
                evidence: result["evidence"].clone(),
            })
        }
        Err(reason) => {
            let result = json!({"mode": "single", "error": reason, "distance_km": null});
            let job_id = store
                .create_job("location", &request_json, None, Some(&result), "failed")
                .await?;
            store
                .append_audit(
                    &request.requested_by,
                    "diagnosis",
                    "location.run.single",
                    "job",
                    &job_id,
                    "failure",
                    &reason,
                )
                .await?;
            Ok(SingleEndOutcome {
                job_id,
                status: "failed",
                candidates: Vec::new(),
                reason: Some(reason),
                evidence: json!({}),
            })
        }
    }
}

struct Evaluated {
    candidates: Vec<SingleEndCandidate>,
    evidence: Value,
}

async fn evaluate(store: &Store, request: &SingleEndRequest) -> Result<Evaluated, String> {
    if !request.line_length_km.is_finite() || request.line_length_km <= 0.0 {
        return Err("线路长度无效".into());
    }
    if !request.wave_speed_km_per_ms.is_finite()
        || request.wave_speed_km_per_ms <= 0.0
        || request.wave_speed_km_per_ms > WAVE_SPEED_MAX_KM_PER_MS
    {
        return Err("波速无效".into());
    }
    let wave = store
        .get_wave(&request.wave)
        .await
        .map_err(|error| format!("读取波形失败: {error}"))?
        .ok_or_else(|| format!("波形不存在: {}", request.wave))?;
    let samples = store
        .wave_samples(&request.wave)
        .await
        .map_err(|error| format!("读取波形样点失败: {error}"))?
        .ok_or_else(|| format!("波形样点缺失: {}", request.wave))?;
    // 到达时刻的错误文案由 arrival 模块统一给出，这里不重复维护一份映射。
    let arrival = estimate_arrival(&wave, &samples).map_err(|error| error.to_string())?;
    let rate_hz = wave.sample_rate_hz.ok_or_else(|| "波形缺少采样率".to_string())?;
    if rate_hz <= 0.0 {
        return Err("波形采样率无效".to_string());
    }
    let ratio = request.second_head_ratio.unwrap_or(DEFAULT_SECOND_HEAD_RATIO);
    let separation_ms = request.min_separation_ms.unwrap_or(DEFAULT_MIN_SEPARATION_MS);
    if !separation_ms.is_finite() || separation_ms <= 0.0 {
        return Err("波头间隔门限无效".into());
    }
    let separation = ((separation_ms / 1000.0) * rate_hz).round().max(1.0) as usize;
    let floats = samples.iter().map(|&value| value as f32).collect::<Vec<_>>();
    // 复用与双端一致的波头定义（Teager 能量主峰），避免两套实现给出不同首波头。
    let first = wavehead_index(&floats).ok_or_else(|| "未找到第一个到达波头".to_string())?;
    if first != arrival.head_index {
        // 理论上一致；不一致说明两处实现漂移，宁可失败也不静默换口径。
        return Err("波头索引口径不一致".to_string());
    }
    let second = algorithms::next_wavehead(&floats, first, separation, ratio).ok_or_else(|| {
        format!("未找到第二个到达波头（门限 {ratio:.2}，最小间隔 {separation_ms:.3} ms）")
    })?;
    // 绝对时标是 Unix 毫秒（约 1.79e12），直接相减会丢掉亚毫秒精度（ULP≈0.0004 ms）。
    // 先按样点差算 Δ，再叠加到首波头上，避免灾难性抵消。
    let delta_ms = ((second as f64) - (first as f64)) / rate_hz * 1000.0;
    let t1_ms = arrival.arrival_ms();
    let t2_ms = t1_ms + delta_ms;
    // 算法只用到时间差，但绝对时标是 Unix 毫秒（约 1.79e12），
    // 直接传进去会在减法里丢亚毫秒精度（ULP≈0.000244 ms）。这里先把首波头归零再算。
    let candidates = single_end_candidates(request.line_length_km, request.wave_speed_km_per_ms, 0.0, delta_ms)
        .map_err(|error| format!("单端测距失败: {error}"))?;
    let evidence = json!({
        "mode": "single",
        "algorithm_id": "single_end_fault_locate",
        "line_id": request.line_id,
        "line_length_km": request.line_length_km,
        "wave_speed_km_per_ms": request.wave_speed_km_per_ms,
        "clock": arrival.clock.as_str(),
        "wave": {
            "wave_id": wave.wave_id,
            "device_id": wave.device_id,
            "sample_rate_hz": rate_hz,
            "sample_rate_source": wave.sample_rate_source,
            "clock": arrival.clock.as_str(),
            "clock_text": arrival.clock_text,
        },
        "first_head": {
            "index": first,
            "offset_ms": arrival.offset_ms,
            "arrival_ms": t1_ms,
        },
        "second_head": {
            "index": second,
            "offset_ms": ((second as f64 / rate_hz) * 1000.0),
            "arrival_ms": t2_ms,
        },
        "delta_ms": delta_ms.abs(),
        "second_head_ratio": ratio,
        "min_separation_ms": separation_ms,
        "detector": "teager_energy_first_local_max_above_ratio",
        "unit": "km",
    });
    Ok(Evaluated {
        candidates: vec![
            SingleEndCandidate {
                model: "direct_fault_reflection",
                distance_from_a_km: candidates.direct_km,
                distance_from_b_km: request.line_length_km - candidates.direct_km,
            },
            SingleEndCandidate {
                model: "remote_end_reflection",
                distance_from_a_km: candidates.remote_km,
                distance_from_b_km: request.line_length_km - candidates.remote_km,
            },
        ],
        evidence,
    })
}
