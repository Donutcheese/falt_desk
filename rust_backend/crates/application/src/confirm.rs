//! 单端候选「复核后转正」：把人工选定的候选写成故障记录。
//!
//! 为什么单独一步：单端测距天然给出两个候选（故障点反射 / 对端反射），
//! 自动执行体不写 `fault_records`，只有人明确选了模型才落一条 `status=confirmed` 的记录。
//! 这一步同时更新任务结果（`confirmed_record_id`）并发 `job.changed`，让其它端能刷新。

use chrono::Utc;
use domain::FaultRecord;
use persistence::Store;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::arrival::format_ms;

/// 允许确认的候选模型（与契约 `LocationCandidate.model` 一致）。
pub const CANDIDATE_MODELS: [&str; 2] = ["direct_fault_reflection", "remote_end_reflection"];

/// 单端候选确认请求。
#[derive(Debug, Clone)]
pub struct ConfirmSingleEndRequest {
    pub job_id: String,
    /// 候选模型：`direct_fault_reflection` 或 `remote_end_reflection`。
    pub candidate: String,
    pub fault_type: Option<String>,
    pub occurred_at: Option<String>,
    pub note: Option<String>,
    pub requested_by: String,
}

/// 确认结果。
#[derive(Debug, Clone)]
pub struct Confirmation {
    pub record_id: String,
    pub job_id: String,
    pub candidate: String,
    pub line_id: String,
    pub distance_from_a_km: f64,
    pub distance_from_b_km: f64,
    pub occurred_at: String,
}

/// 确认失败的原因：区分「找不到」与「状态/参数不允许」，便于接口给出 404 / 422。
#[derive(Debug, thiserror::Error)]
pub enum ConfirmError {
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    Store(#[from] persistence::StoreError),
}

/// 把单端任务里的一个候选确认为故障记录。
pub async fn confirm_single_end(
    store: &Store,
    request: ConfirmSingleEndRequest,
) -> Result<Confirmation, ConfirmError> {
    let job = store
        .get_job(&request.job_id)
        .await?
        .ok_or_else(|| ConfirmError::NotFound(format!("任务不存在: {}", request.job_id)))?;
    if job["kind"].as_str() != Some("location") {
        return Err(ConfirmError::Invalid("该任务不是定位任务".into()));
    }
    if job["status"].as_str() != Some("succeeded") {
        return Err(ConfirmError::Invalid("只有成功的任务才能确认候选".into()));
    }
    let mut result = job["result"].clone();
    if result["mode"].as_str() != Some("single") {
        return Err(ConfirmError::Invalid("只有单端任务需要确认候选".into()));
    }
    if !result["confirmed_record_id"].is_null() {
        return Err(ConfirmError::Invalid("该任务已经确认过，不能重复确认".into()));
    }
    let candidate = result["candidates"]
        .as_array()
        .and_then(|items| {
            items.iter().find(|item| item["model"].as_str() == Some(request.candidate.as_str()))
        })
        .cloned()
        .ok_or_else(|| {
            ConfirmError::Invalid(format!(
                "候选模型无效: {}（只接受 {}）",
                request.candidate,
                CANDIDATE_MODELS.join(" / ")
            ))
        })?;
    let distance_from_a_km = candidate["distance_from_a_km"]
        .as_f64()
        .ok_or_else(|| ConfirmError::Invalid("候选缺少距离".into()))?;
    let distance_from_b_km = candidate["distance_from_b_km"]
        .as_f64()
        .ok_or_else(|| ConfirmError::Invalid("候选缺少对端距离".into()))?;

    let job_request = &job["request"];
    let line_id = job_request["line_id"]
        .as_str()
        .ok_or_else(|| ConfirmError::Invalid("任务缺少线路 ID".into()))?
        .to_string();
    let line_name = job_request["line_name"]
        .as_str()
        .filter(|value| !value.is_empty())
        .unwrap_or(line_id.as_str())
        .to_string();
    let wave_id = job_request["input_wave_ids"]
        .as_array()
        .and_then(|items| items.first())
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let fault_type = request
        .fault_type
        .or_else(|| job_request["fault_type"].as_str().map(str::to_string))
        .unwrap_or_else(|| "未判定".into());
    let occurred_at = match request.occurred_at {
        Some(value) => value,
        None => {
            let arrival_ms = result["evidence"]["first_head"]["arrival_ms"].as_f64();
            arrival_ms.map(format_ms).unwrap_or_else(|| Utc::now().to_rfc3339())
        }
    };

    // 人工已明确选择模型，所以直接落 confirmed；复核意见里保留任务、候选与原始候选列表，
    // 事后能追到「是谁在什么依据下把二义性结果转正的」。
    let record_id = Uuid::new_v4().to_string();
    let mut review_note = format!(
        "单端候选复核确认：任务 {job_id}，模型 {model}，另一候选未采纳",
        job_id = request.job_id,
        model = request.candidate
    );
    if let Some(note) = request.note.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
        review_note.push_str("；备注：");
        review_note.push_str(note);
    }
    store
        .insert_fault(&FaultRecord {
            record_id: record_id.clone(),
            occurred_at: occurred_at.clone(),
            line: line_name,
            line_id: Some(line_id.clone()),
            fault_type,
            distance_km: Some(distance_from_a_km),
            distance_a_km: Some(distance_from_a_km),
            distance_b_km: Some(distance_from_b_km),
            // 单端候选没有自动置信度评分，取保守中值，避免给复核人虚假的确定感。
            confidence: Some(0.5),
            status: "confirmed".into(),
            wave_file_ids: json!([wave_id]),
            review_note,
            review_revision: 1,
        })
        .await?;

    result["confirmed_record_id"] = json!(record_id);
    result["confirmed_candidate"] = json!(request.candidate);
    result["confirmed_at"] = json!(Utc::now().to_rfc3339());
    store.set_job_result(&request.job_id, &result).await?;
    store
        .publish_entity_event(
            "job.changed",
            &request.job_id,
            &json!({
                "job_id": request.job_id,
                "kind": "location",
                "status": "succeeded",
                "confirmed_record_id": record_id,
            }),
        )
        .await?;
    store
        .append_audit(
            &request.requested_by,
            &request.requested_by,
            "diagnosis.confirm.single",
            "fault_record",
            &record_id,
            "success",
            &format!(
                "确认单端候选 {candidate}：距 A 端 {distance_from_a_km:.3} km（任务 {job_id}）",
                candidate = request.candidate,
                job_id = request.job_id
            ),
        )
        .await?;

    Ok(Confirmation {
        record_id,
        job_id: request.job_id,
        candidate: request.candidate,
        line_id,
        distance_from_a_km,
        distance_from_b_km,
        occurred_at,
    })
}
