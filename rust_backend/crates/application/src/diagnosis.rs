//! 双端故障定位执行体（docx 817 §3.3 / §4.3）。
//!
//! 一次诊断 = 参数校验 → 取两侧波形与样点 → 波头到达时刻 → 双端测距 → 结果入库 → 任务与审计留痕。
//! 失败也要留任务记录与审计，绝不把失败伪装成成功或零值。

use domain::FaultRecord;
use persistence::{Store, StoreError};
use serde::Serialize;
use serde_json::{json, Value};
use thiserror::Error;
use uuid::Uuid;

use crate::arrival::{estimate_arrival, format_ms, ArrivalClock, ArrivalError};

/// 契约里的波速上限（`contracts/openapi-v2.yaml` `wave_speed_max_km_per_ms`）。
pub const WAVE_SPEED_MAX_KM_PER_MS: f64 = 299.792_458;

#[derive(Debug, Clone)]
pub struct DoubleEndRequest {
    pub line_id: String,
    pub line_name: String,
    pub line_length_km: f64,
    pub wave_speed_km_per_ms: f64,
    /// A 端波形 ID。
    pub endpoint_a_wave: String,
    /// B 端波形 ID。
    pub endpoint_b_wave: String,
    pub fault_type: Option<String>,
    pub occurred_at: Option<String>,
    /// 触发者（登录主体或 `system`），写入审计。
    pub requested_by: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DiagnosisStatus {
    Succeeded,
    Failed,
}

impl DiagnosisStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
        }
    }
}

#[derive(Debug, Clone)]
pub struct DiagnosisOutcome {
    pub job_id: String,
    pub status: DiagnosisStatus,
    pub record_id: Option<String>,
    pub distance_from_a_km: Option<f64>,
    pub distance_from_b_km: Option<f64>,
    pub confidence: Option<f64>,
    /// 失败原因（成功时为 None）。
    pub reason: Option<String>,
    /// 计算证据：到达时刻、波头索引、时标来源、公式与参数，便于复核与复盘。
    pub evidence: Value,
}

#[derive(Debug, Error)]
pub enum DiagnosisError {
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    Store(#[from] StoreError),
}

/// 执行一次双端定位。参数/数据问题返回 `status=failed` 的任务结果（不是进程错误），
/// 只有数据库故障才返回 `Err`。
pub async fn run_double_end(
    store: &Store,
    request: DoubleEndRequest,
) -> Result<DiagnosisOutcome, DiagnosisError> {
    let job_request = json!({
        "mode": "double",
        "algorithm_id": "double_end_by_times",
        "line_id": request.line_id,
        "line_name": request.line_name,
        "line_length_km": request.line_length_km,
        "wave_speed_km_per_ms": request.wave_speed_km_per_ms,
        "input_wave_ids": [request.endpoint_a_wave, request.endpoint_b_wave],
        "fault_type": request.fault_type,
        "occurred_at": request.occurred_at,
    });

    match evaluate(store, &request).await {
        Ok(success) => {
            let record_id = Uuid::new_v4().to_string();
            store
                .insert_fault(&FaultRecord {
                    record_id: record_id.clone(),
                    occurred_at: success.occurred_at.clone(),
                    line: request.line_name.clone(),
                    line_id: Some(request.line_id.clone()),
                    fault_type: success.fault_type.clone(),
                    distance_km: Some(success.distance_from_a_km),
                    distance_a_km: Some(success.distance_from_a_km),
                    distance_b_km: Some(success.distance_from_b_km),
                    confidence: Some(success.confidence),
                    status: "pending".into(),
                    wave_file_ids: json!([request.endpoint_a_wave, request.endpoint_b_wave]),
                    review_note: String::new(),
                    review_revision: 0,
                })
                .await?;
            let result = success.evidence.clone();
            let job_id = store
                .create_job(
                    "location",
                    &job_request,
                    None,
                    Some(&result),
                    DiagnosisStatus::Succeeded.as_str(),
                )
                .await?;
            store
                .append_audit(
                    &request.requested_by,
                    &request.requested_by,
                    "location.run",
                    "fault_record",
                    &record_id,
                    "success",
                    &format!(
                        "双端定位 {} → 距 A 端 {:.3} km / 距 B 端 {:.3} km（置信度 {:.2}）",
                        request.line_id, success.distance_from_a_km, success.distance_from_b_km, success.confidence
                    ),
                )
                .await?;
            Ok(DiagnosisOutcome {
                job_id,
                status: DiagnosisStatus::Succeeded,
                record_id: Some(record_id),
                distance_from_a_km: Some(success.distance_from_a_km),
                distance_from_b_km: Some(success.distance_from_b_km),
                confidence: Some(success.confidence),
                reason: None,
                evidence: success.evidence,
            })
        }
        Err(reason) => {
            let result = json!({"error": reason.clone(), "mode": "double"});
            let job_id = store
                .create_job(
                    "location",
                    &job_request,
                    None,
                    Some(&result),
                    DiagnosisStatus::Failed.as_str(),
                )
                .await?;
            store
                .append_audit(
                    &request.requested_by,
                    &request.requested_by,
                    "location.run",
                    "line",
                    &request.line_id,
                    "failure",
                    &format!("双端定位未完成：{reason}"),
                )
                .await?;
            Ok(DiagnosisOutcome {
                job_id,
                status: DiagnosisStatus::Failed,
                record_id: None,
                distance_from_a_km: None,
                distance_from_b_km: None,
                confidence: None,
                reason: Some(reason),
                evidence: result,
            })
        }
    }
}

struct Success {
    distance_from_a_km: f64,
    distance_from_b_km: f64,
    confidence: f64,
    occurred_at: String,
    fault_type: String,
    evidence: Value,
}

async fn evaluate(store: &Store, request: &DoubleEndRequest) -> Result<Success, String> {
    if !request.line_length_km.is_finite() || request.line_length_km <= 0.0 {
        return Err(format!("线路长度无效：{} km", request.line_length_km));
    }
    if !request.wave_speed_km_per_ms.is_finite()
        || request.wave_speed_km_per_ms <= 0.0
        || request.wave_speed_km_per_ms > WAVE_SPEED_MAX_KM_PER_MS
    {
        return Err(format!(
            "波速无效：{} km/ms（应大于 0 且不超过 {WAVE_SPEED_MAX_KM_PER_MS}）",
            request.wave_speed_km_per_ms
        ));
    }
    if request.endpoint_a_wave == request.endpoint_b_wave {
        return Err("A/B 端使用了同一份波形".into());
    }

    let wave_a = store
        .get_wave(&request.endpoint_a_wave)
        .await
        .map_err(|error| format!("读取 A 端波形失败：{error}"))?
        .ok_or_else(|| format!("A 端波形不存在：{}", request.endpoint_a_wave))?;
    let wave_b = store
        .get_wave(&request.endpoint_b_wave)
        .await
        .map_err(|error| format!("读取 B 端波形失败：{error}"))?
        .ok_or_else(|| format!("B 端波形不存在：{}", request.endpoint_b_wave))?;
    if wave_a.device_id == wave_b.device_id {
        return Err(format!(
            "A/B 端波形来自同一装置 {}，双端测距要求两侧装置",
            wave_a.device_id
        ));
    }

    // docx 817 §4.3 数据修正：环境参数（波速）与设备误差（幅值增益/零漂）。
    let line_correction = store
        .get_correction("line", &request.line_id)
        .await
        .map_err(|error| format!("读取线路修正配置失败：{error}"))?;
    let device_correction_a = store
        .get_correction("device", &wave_a.device_id)
        .await
        .map_err(|error| format!("读取 A 端装置修正配置失败：{error}"))?;
    let device_correction_b = store
        .get_correction("device", &wave_b.device_id)
        .await
        .map_err(|error| format!("读取 B 端装置修正配置失败：{error}"))?;
    let (wave_speed_effective, line_correction_applied) =
        apply_line_correction(request.wave_speed_km_per_ms, line_correction.as_ref());

    let samples_a = store
        .wave_samples(&request.endpoint_a_wave)
        .await
        .map_err(|error| format!("读取 A 端样点失败：{error}"))?
        .ok_or_else(|| format!("A 端波形样点缺失：{}", request.endpoint_a_wave))?;
    let samples_b = store
        .wave_samples(&request.endpoint_b_wave)
        .await
        .map_err(|error| format!("读取 B 端样点失败：{error}"))?
        .ok_or_else(|| format!("B 端波形样点缺失：{}", request.endpoint_b_wave))?;

    let (samples_a_corrected, device_correction_a_applied) =
        apply_device_correction(&samples_a, device_correction_a.as_ref());
    let (samples_b_corrected, device_correction_b_applied) =
        apply_device_correction(&samples_b, device_correction_b.as_ref());

    let arrival_a = estimate_arrival(&wave_a, &samples_a_corrected)
        .map_err(describe_arrival("A", &wave_a.wave_id))?;
    let arrival_b = estimate_arrival(&wave_b, &samples_b_corrected)
        .map_err(describe_arrival("B", &wave_b.wave_id))?;

    if arrival_a.clock != ArrivalClock::GpsSynchronized
        && arrival_b.clock != ArrivalClock::GpsSynchronized
    {
        // 两侧都只有接收时间，连相对量级都不可复核：拒绝而不是编一个距离。
        return Err(format!(
            "两侧都没有 GPS 时标，无法建立双端时间基准（A={}，B={}）",
            arrival_a.clock.as_str(),
            arrival_b.clock.as_str()
        ));
    }
    // 契约 `double_without_gps_valid: compute_and_mark_unsynchronized`：
    // 单侧缺有效 GPS 不拒绝，照常按公式计算，但结果必须标记为未同步并降低置信度。
    let time_sync = if arrival_a.clock == ArrivalClock::GpsSynchronized
        && arrival_b.clock == ArrivalClock::GpsSynchronized
    {
        "synchronized"
    } else {
        "unsynchronized"
    };

    let t_a_ms = arrival_a.arrival_ms();
    let t_b_ms = arrival_b.arrival_ms();
    // 算法只用时间差，但绝对时标约 1.79e12 ms，直接相减会丢亚毫秒精度（ULP≈0.000244 ms）。
    // 先平移到较早的一端，结果不变且能保住小数位。
    let origin_ms = t_a_ms.min(t_b_ms);
    let located = algorithms::double_end_by_times(
        request.line_length_km,
        wave_speed_effective,
        t_a_ms - origin_ms,
        t_b_ms - origin_ms,
    )?;

    // 置信度是质量扣分，不是概率：波头贴首样点说明窗口可能被截断，采样率来源不明说明换算不可复核，
    // 单侧缺 GPS 说明两侧时间基准可能漂移。
    let mut confidence = 0.95_f64;
    if arrival_a.head_index == 0 || arrival_b.head_index == 0 {
        confidence -= 0.15;
    }
    if wave_a.sample_rate_source == "unknown" || wave_b.sample_rate_source == "unknown" {
        confidence -= 0.10;
    }
    if time_sync == "unsynchronized" {
        confidence -= 0.25;
    }
    let confidence = (confidence.max(0.30) * 100.0).round() / 100.0;

    let occurred_at = request
        .occurred_at
        .clone()
        .unwrap_or_else(|| format_ms(t_a_ms.min(t_b_ms)));
    let fault_type = request
        .fault_type
        .clone()
        .unwrap_or_else(|| "未判定".into());

    let evidence = json!({
        "mode": "double",
        "algorithm_id": "double_end_by_times",
        "formula": "distance_from_a = (L + v * (t_b - t_a)) / 2",
        "line_id": request.line_id,
        "line_length_km": request.line_length_km,
        "wave_speed_km_per_ms": request.wave_speed_km_per_ms,
        "wave_speed_effective_km_per_ms": wave_speed_effective,
        "corrections": {
            "line": line_correction_applied,
            "endpoint_a": device_correction_a_applied,
            "endpoint_b": device_correction_b_applied,
        },
        "endpoint_a": {"wave_id": wave_a.wave_id, "device_id": wave_a.device_id, "arrival_ms": t_a_ms, "head_index": arrival_a.head_index, "offset_ms": arrival_a.offset_ms, "clock": arrival_a.clock.as_str(), "clock_text": arrival_a.clock_text, "sample_rate_hz": wave_a.sample_rate_hz, "sample_rate_source": wave_a.sample_rate_source},
        "endpoint_b": {"wave_id": wave_b.wave_id, "device_id": wave_b.device_id, "arrival_ms": t_b_ms, "head_index": arrival_b.head_index, "offset_ms": arrival_b.offset_ms, "clock": arrival_b.clock.as_str(), "clock_text": arrival_b.clock_text, "sample_rate_hz": wave_b.sample_rate_hz, "sample_rate_source": wave_b.sample_rate_source},
        "delta_ms": t_b_ms - t_a_ms,
        "time_sync": time_sync,
        "distance_from_a_km": located.distance_from_a_km,
        "distance_from_b_km": located.distance_from_b_km,
        "confidence": confidence,
        "occurred_at": occurred_at,
        "unit": "km",
    });

    Ok(Success {
        distance_from_a_km: located.distance_from_a_km,
        distance_from_b_km: located.distance_from_b_km,
        confidence,
        occurred_at,
        fault_type,
        evidence,
    })
}

fn describe_arrival<'a>(
    endpoint: &'a str,
    wave_id: &'a str,
) -> impl Fn(ArrivalError) -> String + 'a {
    move |error| match error {
        ArrivalError::IntegrityNotComplete(integrity) => {
            format!("{endpoint} 端波形 {wave_id} 完整性为 {integrity}，不能参与测距")
        }
        ArrivalError::MissingSampleRate => {
            format!("{endpoint} 端波形 {wave_id} 缺少采样率，无法换算波头时刻")
        }
        ArrivalError::SampleCountMismatch { expected, actual } => {
            format!("{endpoint} 端波形 {wave_id} 样点数不一致：元数据 {expected}，实际 {actual}")
        }
        ArrivalError::NoWavehead => format!("{endpoint} 端波形 {wave_id} 未检测到波头"),
        ArrivalError::ClockUnparsable { .. } => {
            format!("{endpoint} 端波形 {wave_id} 时标无法解析")
        }
    }
}

/// 环境参数修正：显式系数优先，其次用温度线性模型（0.02%/℃，以 20℃ 为基准）。
/// 返回（生效波速, 生效明细）。
fn apply_line_correction(
    requested: f64,
    correction: Option<&Value>,
) -> (f64, Option<Value>) {
    let Some(record) = correction else {
        return (requested, None);
    };
    let explicit = record.get("wave_speed_factor").and_then(Value::as_f64);
    let temperature = record.get("temperature_c").and_then(Value::as_f64);
    let factor = match (explicit, temperature) {
        (Some(factor), _) => factor,
        (None, Some(temp)) => 1.0 + 0.0002 * (temp - 20.0),
        (None, None) => 1.0,
    };
    if !factor.is_finite() || factor <= 0.0 {
        return (requested, None);
    }
    (
        requested * factor,
        Some(json!({
            "scope": "line",
            "target_id": record.get("target_id").cloned().unwrap_or(Value::Null),
            "temperature_c": temperature,
            "wave_speed_factor": factor,
            "factor_source": if explicit.is_some() { "explicit" } else { "temperature_model" },
            "wave_speed_requested_km_per_ms": requested,
            "wave_speed_applied_km_per_ms": requested * factor,
            "source": record.get("source").cloned().unwrap_or(Value::Null),
        })),
    )
}

/// 设备误差修正：幅值增益与零漂按整数码值样点生效（四舍五入），保持时间轴不变。
fn apply_device_correction(samples: &[i32], correction: Option<&Value>) -> (Vec<i32>, Option<Value>) {
    let Some(record) = correction else {
        return (samples.to_vec(), None);
    };
    let gain = record.get("amplitude_gain").and_then(Value::as_f64);
    let offset = record.get("amplitude_offset").and_then(Value::as_f64);
    let gain = gain.filter(|value| value.is_finite() && *value > 0.0).unwrap_or(1.0);
    let offset = offset.filter(|value| value.is_finite()).unwrap_or(0.0);
    if (gain - 1.0).abs() < f64::EPSILON && offset == 0.0 {
        return (samples.to_vec(), None);
    }
    let corrected = samples
        .iter()
        .map(|value| ((*value as f64) * gain + offset).round() as i32)
        .collect();
    (
        corrected,
        Some(json!({
            "scope": "device",
            "target_id": record.get("target_id").cloned().unwrap_or(Value::Null),
            "amplitude_gain": gain,
            "amplitude_offset": offset,
            "source": record.get("source").cloned().unwrap_or(Value::Null),
        })),
    )
}
