//! 波形入库之后的现场后续：按地区策略写 COMTRADE，并用已有双端测距处理行波电流。
//!
//! 隐患电流和工频电流只归档，不套用同一套双端公式。关闭自动保存也不停止计算。

use std::fs;
use std::path::Path;

use application::{classify_samples, parse_clock_ms, run_double_end, DoubleEndRequest, LABEL_UNKNOWN, SOURCE_RULES};
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use domain::WaveMetadata;
use persistence::{Store, WaveQuery};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::auth;
use crate::comtrade;
use crate::AppState;

const POLICY_TABLE: &str = "field_comtrade_policy";
const POLICY_KEY: &str = "current";
const LINE_TABLE: &str = "field_line_calc";
const DEVICE_TABLE: &str = "device_communications";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportPolicy {
    pub enabled: bool,
    pub destination: String,
    pub kinds: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportDecision {
    SkipDisabled,
    SkipEmpty,
    SkipKind,
    Export,
}

pub fn export_decision(policy: &ExportPolicy, wave_kind: &str) -> ExportDecision {
    if !policy.enabled {
        return ExportDecision::SkipDisabled;
    }
    if policy.kinds.is_empty() {
        return ExportDecision::SkipEmpty;
    }
    if policy.kinds.iter().any(|kind| kind == wave_kind) {
        ExportDecision::Export
    } else {
        ExportDecision::SkipKind
    }
}

#[derive(Debug, Clone)]
pub struct WaveEnd {
    pub wave_id: String,
    pub device_id: String,
    pub line_id: String,
    pub endpoint: String,
    pub clock_ms: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PairChoice {
    Ready { endpoint_a: String, endpoint_b: String },
    Waiting(&'static str),
}

pub fn choose_pair(current: &WaveEnd, others: &[WaveEnd], window_ms: f64) -> PairChoice {
    if current.endpoint != "A" && current.endpoint != "B" {
        return PairChoice::Waiting("missing_endpoint");
    }
    if current.line_id.is_empty() {
        return PairChoice::Waiting("missing_line");
    }
    let Some(current_clock) = current.clock_ms else {
        return PairChoice::Waiting("invalid_clock");
    };
    if !window_ms.is_finite() || window_ms <= 0.0 {
        return PairChoice::Waiting("missing_window");
    }
    let opposite = if current.endpoint == "A" { "B" } else { "A" };
    let mut matches: Vec<(f64, &WaveEnd)> = others
        .iter()
        .filter(|item| {
            item.wave_id != current.wave_id
                && item.device_id != current.device_id
                && item.line_id == current.line_id
                && item.endpoint == opposite
                && item.clock_ms.is_some()
        })
        .filter_map(|item| {
            let clock = item.clock_ms?;
            let delta = (clock - current_clock).abs();
            (delta <= window_ms).then_some((delta, item))
        })
        .collect();
    if matches.is_empty() {
        return PairChoice::Waiting("waiting_peer");
    }
    matches.sort_by(|left, right| left.0.partial_cmp(&right.0).unwrap_or(std::cmp::Ordering::Equal));
    if matches.len() > 1 && (matches[0].0 - matches[1].0).abs() < f64::EPSILON {
        return PairChoice::Waiting("ambiguous_peer");
    }
    let peer = matches[0].1;
    let (endpoint_a, endpoint_b) = if current.endpoint == "A" {
        (current.wave_id.clone(), peer.wave_id.clone())
    } else {
        (peer.wave_id.clone(), current.wave_id.clone())
    };
    PairChoice::Ready { endpoint_a, endpoint_b }
}

pub fn publish_comtrade_files(
    destination: &str,
    database_id: &str,
    wave: &WaveMetadata,
    samples: &[i32],
) -> Result<Value, String> {
    let root = Path::new(destination);
    if !root.is_absolute() {
        return Err("保存目录必须是后台电脑上的绝对路径".into());
    }
    let built = comtrade::build(wave, samples, None).map_err(|error| error.message())?;
    let kind = match wave.wave_kind.as_str() {
        "traveling_wave_current" => "行波电流",
        "hazard_current" => "隐患电流",
        "power_frequency_current" => "工频电流",
        _ => "其他录波",
    };
    let dir = root.join(database_id).join(kind).join(&built.file_base);
    fs::create_dir_all(&dir).map_err(|error| format!("保存目录不可写：{error}"))?;
    let cfg_path = dir.join(format!("{}.cfg", built.file_base));
    let dat_path = dir.join(format!("{}.dat", built.file_base));
    if cfg_path.is_file() && dat_path.is_file() {
        let cfg = fs::read_to_string(&cfg_path).map_err(|error| format!("回读 cfg 失败：{error}"))?;
        let dat = fs::read_to_string(&dat_path).map_err(|error| format!("回读 dat 失败：{error}"))?;
        if cfg == built.cfg && dat == built.dat {
            return Ok(json!({
                "state": "already_published",
                "cfg": cfg_path.display().to_string(),
                "dat": dat_path.display().to_string(),
                "sample_rate_hz": built.sample_rate_hz,
                "sample_count": built.sample_count,
                "unit": "RAW",
            }));
        }
        return Err("同名 COMTRADE 已存在但内容不同，没有覆盖".into());
    }
    let cfg_partial = dir.join(format!("{}.cfg.partial", wave.wave_id));
    let dat_partial = dir.join(format!("{}.dat.partial", wave.wave_id));
    fs::write(&cfg_partial, built.cfg.as_bytes()).map_err(|error| format!("写 cfg 失败：{error}"))?;
    if let Err(error) = fs::write(&dat_partial, built.dat.as_bytes()) {
        let _ = fs::remove_file(&cfg_partial);
        return Err(format!("写 dat 失败：{error}"));
    }
    let cfg_back = fs::read_to_string(&cfg_partial).map_err(|error| format!("回读临时 cfg 失败：{error}"))?;
    let dat_back = fs::read_to_string(&dat_partial).map_err(|error| format!("回读临时 dat 失败：{error}"))?;
    if cfg_back != built.cfg || dat_back != built.dat {
        let _ = fs::remove_file(&cfg_partial);
        let _ = fs::remove_file(&dat_partial);
        return Err("回读与刚写出的内容不一致，没有发布".into());
    }
    fs::rename(&cfg_partial, &cfg_path).map_err(|error| format!("发布 cfg 失败：{error}"))?;
    if let Err(error) = fs::rename(&dat_partial, &dat_path) {
        let _ = fs::remove_file(&cfg_path);
        let _ = fs::remove_file(&dat_partial);
        return Err(format!("发布 dat 失败：{error}"));
    }
    Ok(json!({
        "state": "published",
        "cfg": cfg_path.display().to_string(),
        "dat": dat_path.display().to_string(),
        "sample_rate_hz": built.sample_rate_hz,
        "sample_count": built.sample_count,
        "start_at": built.start_at,
        "unit": "RAW",
        "ratio_applied": false,
    }))
}

pub fn spawn_followup(state: AppState) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(15)).await;
            let Ok(regions) = persistence::regional_pools::list_ready_regions(&state.store).await else {
                continue;
            };
            for region in regions {
                if let Err(error) = sweep_region(&state, &region.target.database_id).await {
                    tracing::warn!(database_id = %region.target.database_id, %error, "现场后续扫描没有完成");
                }
            }
        }
    });
}

async fn sweep_region(state: &AppState, database_id: &str) -> Result<(), String> {
    let Some(region) = persistence::regional_pools::read_region(&state.store, database_id)
        .await
        .map_err(|error| error.to_string())?
    else {
        return Ok(());
    };
    if region.state != "ready" {
        return Ok(());
    }
    let lease = state.pools.checkout(region.target).await?;
    let page = lease
        .list_waves_filtered(&WaveQuery {
            integrity: Some("complete".into()),
            limit: 30,
            ..WaveQuery::default()
        })
        .await
        .map_err(|error| error.to_string())?;
    for wave in page.records {
        let _ = follow_on_store(&lease, database_id, &wave.wave_id).await;
    }
    Ok(())
}

pub async fn follow_regional_wave(state: &AppState, database_id: &str, wave_id: &str) -> Result<(), String> {
    let Some(region) = persistence::regional_pools::read_region(&state.store, database_id)
        .await
        .map_err(|error| error.to_string())?
    else {
        return Err("地区不存在".into());
    };
    if region.state != "ready" {
        return Err("地区还不可用".into());
    }
    let lease = state.pools.checkout(region.target).await?;
    follow_on_store(&lease, database_id, wave_id).await
}

pub async fn follow_on_store(store: &Store, database_id: &str, wave_id: &str) -> Result<(), String> {
    let Some(wave) = store.get_wave(wave_id).await.map_err(|error| error.to_string())? else {
        return Err("波形不存在".into());
    };
    if wave.integrity != "complete" {
        let _ = record_job(store, &format!("field-wait:{database_id}:{wave_id}:incomplete"), "field_wait", &json!({"wave_id": wave_id}), "failed", &json!({"reason": "incomplete"})).await;
        return Ok(());
    }
    let policy = load_policy(store).await?;
    match export_decision(&policy, &wave.wave_kind) {
        ExportDecision::Export => {
            let samples = store.wave_samples(wave_id).await.map_err(|error| error.to_string())?.unwrap_or_default();
            let key = format!("field-comtrade:{database_id}:{wave_id}:{}", policy.destination);
            let request = json!({"database_id": database_id, "wave_id": wave_id, "destination": policy.destination});
            if let Some(job_id) = claim_job(store, &key, "field_comtrade", &request).await? {
                match publish_comtrade_files(&policy.destination, database_id, &wave, &samples) {
                    Ok(result) => {
                        let _ = store.finish_job(&job_id, "succeeded", Some(&result), None).await;
                    }
                    Err(error) => {
                        let _ = store.finish_job(&job_id, "failed", Some(&json!({"reason": error})), Some(&error)).await;
                    }
                }
            }
        }
        other => {
            let reason = match other {
                ExportDecision::SkipDisabled => "disabled",
                ExportDecision::SkipEmpty => "empty_selection",
                ExportDecision::SkipKind => "kind_not_selected",
                ExportDecision::Export => "export",
            };
            let _ = record_job(
                store,
                &format!("field-comtrade-skip:{database_id}:{wave_id}:{reason}"),
                "field_comtrade",
                &json!({"wave_id": wave_id, "reason": reason}),
                "succeeded",
                &json!({"state": "skipped", "reason": reason}),
            ).await;
        }
    }
    if wave.wave_kind != "traveling_wave_current" {
        let _ = record_job(
            store,
            &format!("field-aux:{database_id}:{wave_id}"),
            "field_observation",
            &json!({"wave_id": wave_id, "wave_kind": wave.wave_kind}),
            "succeeded",
            &json!({"role": "auxiliary", "ranging": false}),
        ).await;
        return Ok(());
    }
    diagnose_traveling_wave(store, database_id, &wave).await
}

async fn diagnose_traveling_wave(store: &Store, database_id: &str, wave: &WaveMetadata) -> Result<(), String> {
    let devices = store.all_generic(DEVICE_TABLE).await.map_err(|error| error.to_string())?;
    let Some(current_device) = devices.iter().find(|item| item.get("device_id").and_then(|value| value.as_str()) == Some(wave.device_id.as_str())) else {
        let _ = record_job(store, &format!("field-wait:{database_id}:{}:device", wave.wave_id), "field_wait", &json!({"wave_id": wave.wave_id}), "failed", &json!({"reason": "missing_device"})).await;
        return Ok(());
    };
    let line_id = text_field(current_device, "line_id");
    let endpoint = text_field(current_device, "endpoint");
    let current = WaveEnd {
        wave_id: wave.wave_id.clone(),
        device_id: wave.device_id.clone(),
        line_id: line_id.clone(),
        endpoint,
        clock_ms: wave.clock_text.as_deref().and_then(parse_clock_ms),
    };
    let line = store.get_generic(LINE_TABLE, &line_id).await.map_err(|error| error.to_string())?;
    let (length, speed, window, line_name) = match line {
        Some((body, _)) => (
            body.get("line_length_km").and_then(|value| value.as_f64()).unwrap_or(f64::NAN),
            body.get("wave_speed_km_per_ms").and_then(|value| value.as_f64()).unwrap_or(f64::NAN),
            body.get("window_ms").and_then(|value| value.as_f64()).unwrap_or(f64::NAN),
            text_field(&body, "line_name"),
        ),
        None => (f64::NAN, f64::NAN, f64::NAN, String::new()),
    };
    let phase = text_field(current_device, "phase");
    let peers = peer_waves(store, &devices, &line_id, &phase).await?;
    match choose_pair(&current, &peers, window) {
        PairChoice::Waiting(reason) => {
            let _ = record_job(store, &format!("field-wait:{database_id}:{}:{reason}", wave.wave_id), "field_wait", &json!({"wave_id": wave.wave_id, "reason": reason}), "succeeded", &json!({"reason": reason})).await;
            Ok(())
        }
        PairChoice::Ready { endpoint_a, endpoint_b } => {
            if !length.is_finite() || length <= 0.0 || !speed.is_finite() || speed <= 0.0 {
                let _ = record_job(store, &format!("field-double:{database_id}:{endpoint_a}:{endpoint_b}:params"), "field_diagnosis", &json!({"endpoint_a": endpoint_a, "endpoint_b": endpoint_b}), "failed", &json!({"reason": "missing_line_parameters"})).await;
                return Ok(());
            }
            let key = format!("field-double:{database_id}:{endpoint_a}:{endpoint_b}");
            let request = json!({"database_id": database_id, "endpoint_a": endpoint_a, "endpoint_b": endpoint_b, "line_id": line_id});
            let Some(job_id) = claim_job(store, &key, "field_diagnosis", &request).await? else {
                return Ok(());
            };
            let samples = store.wave_samples(&endpoint_a).await.map_err(|error| error.to_string())?.unwrap_or_default();
            let classification = classify_samples(&samples, None);
            let fault_type = (classification.source == SOURCE_RULES && classification.label != LABEL_UNKNOWN).then_some(classification.label);
            let shown_line = if line_name.is_empty() { line_id.clone() } else { line_name.clone() };
            let outcome = run_double_end(store, DoubleEndRequest {
                line_id: line_id.clone(),
                line_name: shown_line.clone(),
                line_length_km: length,
                wave_speed_km_per_ms: speed,
                endpoint_a_wave: endpoint_a,
                endpoint_b_wave: endpoint_b,
                fault_type: fault_type.clone(),
                occurred_at: wave.clock_text.clone(),
                requested_by: "system".into(),
            }).await.map_err(|error| error.to_string())?;
            let result = json!({
                "status": outcome.status.as_str(),
                "record_id": outcome.record_id,
                "distance_from_a_km": outcome.distance_from_a_km,
                "reason": outcome.reason,
                "location_job_id": outcome.job_id,
                "fault_type": fault_type,
            });
            let terminal = if outcome.status == application::DiagnosisStatus::Succeeded { "succeeded" } else { "failed" };
            let _ = store.finish_job(&job_id, terminal, Some(&result), outcome.reason.as_deref()).await;
            if outcome.status == application::DiagnosisStatus::Succeeded {
                if let Some(record_id) = outcome.record_id.clone() {
                    let _ = store.publish_entity_event("fault.changed", &record_id, &json!({
                        "database_id": database_id,
                        "record_id": record_id,
                        "line_id": line_id,
                        "line_name": shown_line,
                        "device_id": wave.device_id,
                        "occurred_at": wave.clock_text,
                        "fault_type": fault_type,
                        "distance_from_a_km": outcome.distance_from_a_km,
                        "status": "pending",
                        "demonstrated": false,
                    })).await;
                }
            }
            Ok(())
        }
    }
}

async fn peer_waves(store: &Store, devices: &[Value], line_id: &str, phase: &str) -> Result<Vec<WaveEnd>, String> {
    let page = store.list_waves_filtered(&WaveQuery {
        wave_kind: Some("traveling_wave_current".into()),
        integrity: Some("complete".into()),
        limit: 200,
        ..WaveQuery::default()
    }).await.map_err(|error| error.to_string())?;
    let mut peers = Vec::new();
    for wave in page.records {
        let Some(device) = devices.iter().find(|item| item.get("device_id").and_then(|value| value.as_str()) == Some(wave.device_id.as_str())) else {
            continue;
        };
        // 新台账按同相配对。旧台账仅允许双方都未配置相位时沿用原流程。
        if text_field(device, "line_id") != line_id || text_field(device, "phase") != phase {
            continue;
        }
        peers.push(WaveEnd {
            wave_id: wave.wave_id,
            device_id: wave.device_id,
            line_id: line_id.to_string(),
            endpoint: text_field(device, "endpoint"),
            clock_ms: wave.clock_text.as_deref().and_then(parse_clock_ms),
        });
    }
    Ok(peers)
}

async fn load_policy(store: &Store) -> Result<ExportPolicy, String> {
    let Some((body, _)) = store.get_generic(POLICY_TABLE, POLICY_KEY).await.map_err(|error| error.to_string())? else {
        return Ok(ExportPolicy { enabled: false, destination: String::new(), kinds: Vec::new() });
    };
    Ok(parse_policy(&body))
}

pub fn parse_policy(body: &Value) -> ExportPolicy {
    let kinds = body.get("kinds").and_then(|value| value.as_array()).map(|items| {
        items.iter().filter_map(|item| item.as_str().map(str::to_string)).collect()
    }).unwrap_or_default();
    ExportPolicy {
        enabled: body.get("enabled").and_then(|value| value.as_bool()).unwrap_or(false),
        destination: body.get("destination").and_then(|value| value.as_str()).unwrap_or("").to_string(),
        kinds,
    }
}

fn text_field(body: &Value, key: &str) -> String {
    body.get(key).and_then(|value| value.as_str()).unwrap_or("").trim().to_string()
}

async fn claim_job(store: &Store, key: &str, kind: &str, request: &Value) -> Result<Option<String>, String> {
    let job_id = store.create_job(kind, request, Some(key), None, "queued").await.map_err(|error| error.to_string())?;
    let Some(job) = store.get_job(&job_id).await.map_err(|error| error.to_string())? else {
        return Ok(None);
    };
    let status = job.get("status").and_then(|value| value.as_str()).unwrap_or("");
    if status == "succeeded" || status == "failed" || status == "running" {
        return Ok(None);
    }
    if store.mark_job_running(&job_id).await.map_err(|error| error.to_string())? {
        Ok(Some(job_id))
    } else {
        Ok(None)
    }
}

async fn record_job(store: &Store, key: &str, kind: &str, request: &Value, status: &str, result: &Value) -> Result<(), String> {
    if let Some(job_id) = claim_job(store, key, kind, request).await? {
        let _ = store.finish_job(&job_id, status, Some(result), result.get("reason").and_then(|value| value.as_str())).await;
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
pub struct PolicyBody {
    pub enabled: bool,
    pub destination: String,
    pub kinds: Vec<String>,
    pub line_id: String,
    pub line_name: String,
    pub line_length_km: f64,
    pub wave_speed_km_per_ms: f64,
    pub window_ms: f64,
}

/// 故障记录页只修改自动保存策略，不隐式覆盖线路测距参数。
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolicyPatchBody {
    pub enabled: bool,
    pub destination: String,
    pub kinds: Vec<String>,
}

pub async fn patch_policy(State(state): State<AppState>, headers: HeaderMap, Json(body): Json<PolicyPatchBody>) -> axum::response::Response {
    if let Err(response) = auth::require_v2(&state, &headers, "parameters.write").await { return response; }
    let store = match crate::scoped_business(&state, &headers, None).await { Ok(store) => store, Err(response) => return response };
    let destination = body.destination.trim();
    if body.enabled && !body.kinds.is_empty() && !Path::new(destination).is_absolute() {
        return crate::v2(StatusCode::UNPROCESSABLE_ENTITY, "invalid_destination", "保存目录必须是后台电脑上的绝对路径");
    }
    if body.kinds.iter().any(|kind| !matches!(kind.as_str(), "traveling_wave_current" | "hazard_current" | "power_frequency_current")) {
        return crate::v2(StatusCode::UNPROCESSABLE_ENTITY, "invalid_kind", "请选择行波电流、隐患电流或工频电流");
    }
    let mut kinds = body.kinds; kinds.sort(); kinds.dedup();
    let policy = json!({"enabled":body.enabled,"destination":destination,"kinds":kinds});
    match store.upsert_generic(POLICY_TABLE, POLICY_KEY, &policy).await {
        Ok(_) => Json(json!({"policy":policy})).into_response(),
        Err(error) => crate::store_response(error, true),
    }
}

pub async fn get_policy(State(state): State<AppState>, headers: HeaderMap) -> axum::response::Response {
    let store = match crate::scoped_business(&state, &headers, None).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    if let Err(response) = auth::require_v2(&state, &headers, "parameters.read").await {
        return response;
    }
    let policy = match load_policy(&store).await {
        Ok(policy) => policy,
        Err(error) => return crate::v2(StatusCode::UNPROCESSABLE_ENTITY, "store", &error),
    };
    let lines = match store.list_generic(LINE_TABLE, 0, 1000).await {
        Ok(lines) => lines,
        Err(error) => return crate::store_response(error, true),
    };
    Json(json!({
        "enabled": policy.enabled,
        "destination": policy.destination,
        "kinds": policy.kinds,
        "lines": lines.records,
        "lines_total": lines.total,
        "caliber": "空勾选表示不导出。比例系数留在波形记录里，COMTRADE 按现有导出口径写原始整数，a=1、b=0、单位 RAW，不在文件里再乘一次。",
    })).into_response()
}

pub async fn put_policy(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<PolicyBody>,
) -> axum::response::Response {
    let store = match crate::scoped_business(&state, &headers, None).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    if let Err(response) = auth::require_v2(&state, &headers, "parameters.write").await {
        return response;
    }
    if body.enabled && !body.kinds.is_empty() && !Path::new(&body.destination).is_absolute() {
        return crate::v2(StatusCode::UNPROCESSABLE_ENTITY, "invalid_destination", "保存目录必须是后台电脑上的绝对路径");
    }
    if body.line_id.trim().is_empty() || !body.line_length_km.is_finite() || body.line_length_km <= 0.0 || !body.wave_speed_km_per_ms.is_finite() || body.wave_speed_km_per_ms <= 0.0 || !body.window_ms.is_finite() || body.window_ms <= 0.0 {
        return crate::v2(StatusCode::UNPROCESSABLE_ENTITY, "invalid_line", "线路、长度、波速和组包时间窗都要填写，长度和波速必须大于 0");
    }
    let policy = json!({"enabled": body.enabled, "destination": body.destination, "kinds": body.kinds});
    if let Err(error) = store.upsert_generic(POLICY_TABLE, POLICY_KEY, &policy).await {
        return crate::store_response(error, true);
    }
    let line = json!({
        "line_id": body.line_id,
        "line_name": body.line_name,
        "line_length_km": body.line_length_km,
        "wave_speed_km_per_ms": body.wave_speed_km_per_ms,
        "window_ms": body.window_ms,
    });
    if let Err(error) = store.upsert_generic(LINE_TABLE, body.line_id.trim(), &line).await {
        return crate::store_response(error, true);
    }
    let saved = match store.get_generic(POLICY_TABLE, POLICY_KEY).await {
        Ok(saved) => saved,
        Err(error) => return crate::store_response(error, true),
    };
    Json(json!({"policy": saved.as_ref().map(|(value, _)| value.clone()), "line": line})).into_response()
}

#[derive(Debug, Deserialize)]
pub struct LinkStartBody {
    pub directory: String,
    pub ecs_host: String,
    pub ecs_port: u16,
}

pub async fn get_link(State(state): State<AppState>, headers: HeaderMap) -> axum::response::Response {
    if let Err(response) = auth::require_v2(&state, &headers, "ops.manage").await {
        return response;
    }
    let mut status = crate::field_link::status();
    status["managed"] = crate::ops_frp::snapshot().await;
    Json(status).into_response()
}

pub async fn start_link(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<LinkStartBody>,
) -> axum::response::Response {
    if let Err(response) = auth::require_v2(&state, &headers, "ops.manage").await {
        return response;
    }
    let managed = crate::ops_frp::snapshot().await;
    if managed["service"]["state"] != "stopped" && managed["service"]["state"] != "not_installed" {
        return crate::v2(StatusCode::CONFLICT, "frp_managed", "系统 FRP 服务已运行或状态未确认，不能启动重复隧道。请在进程管理中维护系统服务。");
    }
    match crate::field_link::start(&body.directory, &body.ecs_host, body.ecs_port) {
        Ok(value) => Json(value).into_response(),
        Err(error) => crate::v2(StatusCode::UNPROCESSABLE_ENTITY, "frp_start_failed", &error),
    }
}

pub async fn stop_link(State(state): State<AppState>, headers: HeaderMap) -> axum::response::Response {
    if let Err(response) = auth::require_v2(&state, &headers, "ops.manage").await {
        return response;
    }
    Json(crate::field_link::stop()).into_response()
}

pub async fn inspect_link(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<LinkStartBody>,
) -> axum::response::Response {
    if let Err(response) = auth::require_v2(&state, &headers, "ops.manage").await {
        return response;
    }
    match crate::field_link::inspect(&body.directory) {
        Ok(value) => Json(value).into_response(),
        Err(error) => crate::v2(StatusCode::UNPROCESSABLE_ENTITY, "frp_inspect_failed", &error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn end(id: &str, device: &str, line: &str, endpoint: &str, clock: Option<f64>) -> WaveEnd {
        WaveEnd {
            wave_id: id.into(),
            device_id: device.into(),
            line_id: line.into(),
            endpoint: endpoint.into(),
            clock_ms: clock,
        }
    }

    #[test]
    fn empty_selection_does_not_become_all_kinds() {
        let policy = ExportPolicy { enabled: true, destination: r"D:\waves".into(), kinds: Vec::new() };
        assert_eq!(export_decision(&policy, "traveling_wave_current"), ExportDecision::SkipEmpty);
        assert_eq!(export_decision(&policy, "hazard_current"), ExportDecision::SkipEmpty);
    }

    #[test]
    fn pair_keeps_endpoint_order_and_rejects_same_end() {
        let current = end("a", "dev-a", "line-1", "A", Some(1_000.0));
        let peers = vec![
            end("b", "dev-b", "line-1", "B", Some(1_010.0)),
            end("c", "dev-c", "line-2", "B", Some(1_001.0)),
            end("d", "dev-a", "line-1", "B", Some(1_001.0)),
        ];
        match choose_pair(&current, &peers, 50.0) {
            PairChoice::Ready { endpoint_a, endpoint_b } => {
                assert_eq!(endpoint_a, "a");
                assert_eq!(endpoint_b, "b");
            }
            PairChoice::Waiting(reason) => panic!("应配上对端，实际 {reason}"),
        }
        let late = end("late", "dev-b", "line-1", "A", None);
        assert_eq!(choose_pair(&late, &peers, 50.0), PairChoice::Waiting("invalid_clock"));
    }

    #[test]
    fn comtrade_readback_keeps_raw_sample_and_rejects_relative_dir() {
        let wave = WaveMetadata {
            wave_id: "wave-field".into(),
            device_id: "dev-a".into(),
            packet_type: 1,
            wave_kind: "traveling_wave_current".into(),
            profile: "test".into(),
            encoding: "i16_be_single".into(),
            channel_count: 1,
            sample_count: 4,
            sample_rate_hz: Some(1_000_000.0),
            sample_rate_source: "frame".into(),
            ratio_u32: Some(1000),
            gps_valid: true,
            clock_text: Some("2026-10-19T11:00:01Z".into()),
            integrity: "complete".into(),
            pack_status: None,
            raw_digest: "digest".into(),
            received_at: "2026-10-19T11:00:01Z".into(),
        };
        let samples = vec![0, 12_000, 0, 0];
        let relative = publish_comtrade_files("relative-dir", "db-1", &wave, &samples);
        assert!(relative.is_err());
        let root = std::env::temp_dir().join(format!("field-comtrade-{}", uuid::Uuid::new_v4()));
        let published = publish_comtrade_files(&root.display().to_string(), "db-1", &wave, &samples).expect("发布");
        assert_eq!(published["state"], "published");
        assert_eq!(published["ratio_applied"], false);
        let dat_path = std::path::PathBuf::from(published["dat"].as_str().unwrap());
        assert_eq!(dat_path.file_name().unwrap(), "dev-a_20261019110001000.dat");
        assert_eq!(dat_path.parent().unwrap().file_name().unwrap(), "dev-a_20261019110001000");
        let dat = fs::read_to_string(dat_path).expect("回读");
        assert!(dat.contains("12000"));
        let again = publish_comtrade_files(&root.display().to_string(), "db-1", &wave, &samples).expect("重复");
        assert_eq!(again["state"], "already_published");
        let mut other = wave.clone();
        other.wave_kind = "power_frequency_current".into();
        let other_files = publish_comtrade_files(&root.display().to_string(), "db-1", &other, &[1,2,3,4]).unwrap();
        assert_ne!(published["dat"], other_files["dat"]);
        assert!(publish_comtrade_files(&root.display().to_string(), "db-1", &wave, &[5,6,7,8]).is_err());
        let _ = fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn known_pair_is_calculated_once_and_auxiliary_wave_is_not_ranged() {
        let dir = std::env::temp_dir().join(format!("field-flow-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let store = Store::connect(&dir.join("region.sqlite")).await.unwrap();
        let destination = dir.join("out");
        store.upsert_generic(POLICY_TABLE, POLICY_KEY, &json!({
            "enabled": true,
            "destination": destination.display().to_string(),
            "kinds": ["traveling_wave_current", "hazard_current", "power_frequency_current"],
        })).await.unwrap();
        store.upsert_generic(LINE_TABLE, "line-1", &json!({
            "line_id": "line-1",
            "line_name": "甲线",
            "line_length_km": 100.0,
            "wave_speed_km_per_ms": 0.3,
            "window_ms": 5000.0,
        })).await.unwrap();
        store.upsert_generic(DEVICE_TABLE, "dev-a", &json!({"device_id": "dev-a", "line_id": "line-1", "line_name": "甲线", "endpoint": "A", "phase": "A"})).await.unwrap();
        store.upsert_generic(DEVICE_TABLE, "dev-b", &json!({"device_id": "dev-b", "line_id": "line-1", "line_name": "甲线", "endpoint": "B", "phase": "B"})).await.unwrap();
        let mut samples = vec![0i32; 1000];
        samples[10] = 12_000;
        for (id, device, clock) in [("wave-a", "dev-a", "2026-10-19T11:00:01.000Z"), ("wave-b", "dev-b", "2026-10-19T11:00:01.001Z")] {
            store.register_wave(&WaveMetadata {
                wave_id: id.into(),
                device_id: device.into(),
                packet_type: 1,
                wave_kind: "traveling_wave_current".into(),
                profile: "test".into(),
                encoding: "i16_be_single".into(),
                channel_count: 1,
                sample_count: 1000,
                sample_rate_hz: Some(1_000_000.0),
                sample_rate_source: "frame".into(),
                ratio_u32: Some(1000),
                gps_valid: true,
                clock_text: Some(clock.into()),
                integrity: "complete".into(),
                pack_status: None,
                raw_digest: format!("digest-{id}"),
                received_at: "2026-10-19T11:00:02Z".into(),
            }, &samples, &format!("idem-{id}")).await.unwrap();
        }
        follow_on_store(&store, "db-field", "wave-a").await.unwrap();
        follow_on_store(&store, "db-field", "wave-b").await.unwrap();
        let mismatched = store.list_faults(None, None, None, None, None, None, 0, 20).await.unwrap();
        assert_eq!(mismatched.total, 0);
        store.upsert_generic(DEVICE_TABLE, "dev-b", &json!({"device_id": "dev-b", "line_id": "line-1", "line_name": "甲线", "endpoint": "B", "phase": "A"})).await.unwrap();
        follow_on_store(&store, "db-field", "wave-a").await.unwrap();
        follow_on_store(&store, "db-field", "wave-b").await.unwrap();
        let faults = store.list_faults(None, None, None, None, None, None, 0, 20).await.unwrap();
        assert_eq!(faults.total, 1);
        let distance = faults.records[0].distance_km.expect("有距离");
        assert!(distance > 0.0 && distance < 100.0);
        let base = destination.join("db-field").join("行波电流").join("dev-a_20261019110001000");
        assert!(base.join("dev-a_20261019110001000.cfg").is_file());
        assert!(base.join("dev-a_20261019110001000.dat").is_file());
        store.register_wave(&WaveMetadata {
            wave_id: "wave-pf".into(),
            device_id: "dev-a".into(),
            packet_type: 3,
            wave_kind: "power_frequency_current".into(),
            profile: "test".into(),
            encoding: "i16_be_single".into(),
            channel_count: 1,
            sample_count: 4,
            sample_rate_hz: Some(4_000.0),
            sample_rate_source: "frame".into(),
            ratio_u32: None,
            gps_valid: true,
            clock_text: Some("2026-10-19T11:00:01Z".into()),
            integrity: "complete".into(),
            pack_status: None,
            raw_digest: "digest-pf".into(),
            received_at: "2026-10-19T11:00:02Z".into(),
        }, &[0, 1, 0, -1], "idem-pf").await.unwrap();
        follow_on_store(&store, "db-field", "wave-pf").await.unwrap();
        let after = store.list_faults(None, None, None, None, None, None, 0, 20).await.unwrap();
        assert_eq!(after.total, 1);
        assert!(destination.join("db-field").join("工频电流").join("dev-a_20261019110001000").join("dev-a_20261019110001000.dat").is_file());
        let _ = fs::remove_dir_all(&dir);
    }
}
