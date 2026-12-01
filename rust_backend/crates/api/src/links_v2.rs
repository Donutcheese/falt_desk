//! V2 links/commands HTTP 路由，经 18444 控制面调用 ingest。

use std::collections::BTreeMap;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use crate::links_openapi::{self, phase_from_query};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::ingest_control::{map_control_error, IngestControlError};
use crate::{principal_has_exact_permission, require_v2, v2, AppState};

#[derive(Debug, Deserialize)]
pub struct LinkListQuery {
    pub offset: Option<i64>,
    pub limit: Option<i64>,
    pub phase: Option<String>,
    pub transport: Option<String>,
}

pub async fn list_links(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<LinkListQuery>,
) -> Response {
    if let Err(response) = require_v2(&state, &headers, "links.read").await {
        return response;
    }
    let offset = query.offset.unwrap_or(0).max(0);
    let limit = query.limit.unwrap_or(100).clamp(1, 1000);
    if let Some(phase) = query.phase.as_deref() {
        if phase_from_query(phase).is_none() {
            return v2(
                StatusCode::UNPROCESSABLE_ENTITY,
                "link_list_invalid",
                "phase 筛选无法识别",
            );
        }
    }
    if let Some(transport) = query.transport.as_deref() {
        if transport != "serial" && transport != "tcp" {
            return v2(
                StatusCode::UNPROCESSABLE_ENTITY,
                "link_list_invalid",
                "transport 筛选无法识别",
            );
        }
    }
    let client = match &state.ingest_control {
        Some(client) => client,
        None => {
            return v2(
                StatusCode::SERVICE_UNAVAILABLE,
                "link_unavailable",
                "ingest 控制面未配置",
            )
        }
    };
    let result = match tokio::task::spawn_blocking({
        let client = client.clone();
        move || client.call("list_links", json!({}))
    })
    .await
    {
        Ok(Ok(value)) => value,
        Ok(Err(error)) => return control_error(error),
        Err(_) => {
            return v2(
                StatusCode::SERVICE_UNAVAILABLE,
                "link_unavailable",
                "ingest 控制调用失败",
            )
        }
    };
    let raw_records = result
        .get("links")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut records = match normalize_link_records(raw_records) {
        Ok(items) => items,
        Err(()) => {
            return v2(
                StatusCode::SERVICE_UNAVAILABLE,
                "service_degraded",
                "链路视图时间字段不完整或无效",
            );
        }
    };
    if let Some(phase) = query.phase.as_deref() {
        records.retain(|item| item.get("phase").and_then(Value::as_str) == Some(phase));
    }
    if let Some(transport) = query.transport.as_deref() {
        records.retain(|item| {
            item.pointer("/config/transport")
                .and_then(Value::as_str)
                == Some(transport)
        });
    }
    records.sort_by(|left, right| {
        let left_at = left.get("configured_at").and_then(Value::as_str).unwrap_or("");
        let left_id = left.get("link_id").and_then(Value::as_str).unwrap_or("");
        let right_at = right.get("configured_at").and_then(Value::as_str).unwrap_or("");
        let right_id = right.get("link_id").and_then(Value::as_str).unwrap_or("");
        left_at
            .cmp(right_at)
            .then_with(|| left_id.cmp(right_id))
    });
    let total = records.len() as i64;
    // docx 段 78：终端数上限由采集端按 FAULT_PLATFORM_MAX_LINKS 决定，这里只透传。
    let max_links = result.get("max_links").and_then(Value::as_u64);
    let slice = records
        .into_iter()
        .skip(offset as usize)
        .take(limit as usize)
        .collect::<Vec<_>>();
    Json(json!({
        "records": slice,
        "total": total,
        "offset": offset,
        "limit": limit,
        "max_links": max_links,
    }))
    .into_response()
}

pub async fn create_link(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if let Err(response) = require_v2(&state, &headers, "links.manage").await {
        return response;
    }
    let Some(object) = body.as_object() else {
        return v2(StatusCode::UNPROCESSABLE_ENTITY, "link_invalid", "请求体必须是对象");
    };
    if let Err(message) = links_openapi::validate_link_config_openapi(object) {
        return v2(StatusCode::UNPROCESSABLE_ENTITY, "link_invalid", message);
    }
    let client = match &state.ingest_control {
        Some(client) => client,
        None => {
            return v2(
                StatusCode::SERVICE_UNAVAILABLE,
                "link_unavailable",
                "ingest 控制面未配置",
            )
        }
    };
    let payload = body.clone();
    let result = match tokio::task::spawn_blocking({
        let client = client.clone();
        move || client.call("create", payload)
    })
    .await
    {
        Ok(Ok(value)) => value,
        Ok(Err(error)) => return control_error(error),
        Err(_) => {
            return v2(
                StatusCode::SERVICE_UNAVAILABLE,
                "link_unavailable",
                "ingest 控制调用失败",
            )
        }
    };
    let link_id = result
        .get("link_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let phase = result.get("phase").and_then(Value::as_str).unwrap_or("configured");
    let config = result.get("config").cloned().unwrap_or(Value::Null);
    (
        StatusCode::CREATED,
        Json(json!({"link_id": link_id, "phase": phase, "config": config})),
    )
        .into_response()
}

/// 打开链路：只驱动采集端控制面（`open`），不写本平台数据库。
///
/// 新建链路只登记配置（阶段 configured），传输要显式打开；打开是异步的，
/// 响应里的阶段可能是 opening，之后要靠 GET 看是否走到 transport_open。
pub async fn open_link(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(link_id): Path<String>,
) -> Response {
    if let Err(response) = require_v2(&state, &headers, "links.manage").await {
        return response;
    }
    call_link_id(&state, "open", link_id).await
}

pub async fn get_link(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(link_id): Path<String>,
) -> Response {
    if let Err(response) = require_v2(&state, &headers, "links.read").await {
        return response;
    }
    call_link_id(&state, "get_link", link_id).await
}

pub async fn close_link(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(link_id): Path<String>,
) -> Response {
    if let Err(response) = require_v2(&state, &headers, "links.manage").await {
        return response;
    }
    call_link_id(&state, "close", link_id).await
}

pub async fn list_link_ports(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(response) = require_v2(&state, &headers, "links.read").await {
        return response;
    }
    let client = match &state.ingest_control {
        Some(client) => client,
        None => {
            return v2(
                StatusCode::SERVICE_UNAVAILABLE,
                "link_unavailable",
                "ingest 控制面未配置",
            )
        }
    };
    let result = match tokio::task::spawn_blocking({
        let client = client.clone();
        move || client.call("list_link_ports", json!({}))
    })
    .await
    {
        Ok(Ok(value)) => value,
        Ok(Err(error)) => return control_error(error),
        Err(_) => {
            return v2(
                StatusCode::SERVICE_UNAVAILABLE,
                "link_unavailable",
                "ingest 控制调用失败",
            )
        }
    };
    Json(json!({
        "ports": result.get("ports").cloned().unwrap_or(Value::Array(vec![])),
    }))
    .into_response()
}

pub async fn submit_link_command(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(link_id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let principal = match require_v2(&state, &headers, "links.commands.submit").await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let kind = body.get("kind").and_then(Value::as_str).unwrap_or("");
    if kind == "debug_frame" && !principal_has_exact_permission(&principal, "links.commands.debug_frame") {
        return v2(StatusCode::FORBIDDEN, "forbidden", "权限不足");
    }
    if kind == "param_set" {
        if let Err(response) = require_v2(&state, &headers, "parameters.write").await {
            return response;
        }
    }
    if kind == "reset" {
        if let Err(response) = require_v2(&state, &headers, "devices.reset").await {
            return response;
        }
    }
    let idempotency_key = headers
        .get("idempotency-key")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let Some(idempotency_key) = idempotency_key else {
        return v2(
            StatusCode::UNPROCESSABLE_ENTITY,
            "idempotency_required",
            "必须提供 Idempotency-Key 头",
        );
    };
    let mut params = BTreeMap::new();
    params.insert("link_id".into(), json!(link_id));
    params.insert("idempotency_key".into(), json!(idempotency_key));
    params.insert("command".into(), body);
    params.insert("principal".into(), json!(principal.subject));
    let client = match &state.ingest_control {
        Some(client) => client,
        None => {
            return v2(
                StatusCode::SERVICE_UNAVAILABLE,
                "link_unavailable",
                "ingest 控制面未配置",
            )
        }
    };
    let result = match tokio::task::spawn_blocking({
        let client = client.clone();
        move || client.call("submit", Value::Object(params.into_iter().collect()))
    })
    .await
    {
        Ok(Ok(value)) => value,
        Ok(Err(error)) => return control_error(error),
        Err(_) => {
            return v2(
                StatusCode::SERVICE_UNAVAILABLE,
                "link_unavailable",
                "ingest 控制调用失败",
            )
        }
    };
    receipt_json_response(result, StatusCode::ACCEPTED)
}

pub async fn get_command(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(command_id): Path<String>,
) -> Response {
    if let Err(response) = require_v2(&state, &headers, "links.read").await {
        return response;
    }
    let client = match &state.ingest_control {
        Some(client) => client,
        None => {
            return v2(
                StatusCode::SERVICE_UNAVAILABLE,
                "link_unavailable",
                "ingest 控制面未配置",
            )
        }
    };
    let result = match tokio::task::spawn_blocking({
        let client = client.clone();
        move || client.call("get_command", json!({"command_id": command_id}))
    })
    .await
    {
        Ok(Ok(value)) => value,
        Ok(Err(error)) => return control_error(error),
        Err(_) => {
            return v2(
                StatusCode::SERVICE_UNAVAILABLE,
                "link_unavailable",
                "ingest 控制调用失败",
            )
        }
    };
    receipt_json_response(result, StatusCode::OK)
}

pub async fn cancel_command(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(command_id): Path<String>,
) -> Response {
    if let Err(response) = require_v2(&state, &headers, "links.commands.submit").await {
        return response;
    }
    let client = match &state.ingest_control {
        Some(client) => client,
        None => {
            return v2(
                StatusCode::SERVICE_UNAVAILABLE,
                "link_unavailable",
                "ingest 控制面未配置",
            )
        }
    };
    let result = match tokio::task::spawn_blocking({
        let client = client.clone();
        move || client.call("cancel", json!({"command_id": command_id}))
    })
    .await
    {
        Ok(Ok(value)) => value,
        Ok(Err(error)) => return control_error(error),
        Err(_) => {
            return v2(
                StatusCode::SERVICE_UNAVAILABLE,
                "link_unavailable",
                "ingest 控制调用失败",
            )
        }
    };
    receipt_json_response(result, StatusCode::OK)
}

async fn call_link_id(state: &AppState, method: &str, link_id: String) -> Response {
    let client = match &state.ingest_control {
        Some(client) => client,
        None => {
            return v2(
                StatusCode::SERVICE_UNAVAILABLE,
                "link_unavailable",
                "ingest 控制面未配置",
            )
        }
    };
    let result = match tokio::task::spawn_blocking({
        let client = client.clone();
        let method = method.to_string();
        move || client.call(&method, json!({"link_id": link_id}))
    })
    .await
    {
        Ok(Ok(value)) => value,
        Ok(Err(error)) => return control_error(error),
        Err(_) => {
            return v2(
                StatusCode::SERVICE_UNAVAILABLE,
                "link_unavailable",
                "ingest 控制调用失败",
            )
        }
    };
    link_json_response(result)
}

const RECEIPT_KINDS: &[&str] = &["manual", "param_read", "param_set", "reset", "debug_frame"];
const RECEIPT_STATUSES: &[&str] = &["queued", "sent", "succeeded", "failed", "timed_out", "cancelled"];

fn receipt_json_response(value: Value, status: StatusCode) -> Response {
    match normalize_receipt(value) {
        Ok(normalized) => (status, Json(normalized)).into_response(),
        Err(()) => v2(
            StatusCode::SERVICE_UNAVAILABLE,
            "service_degraded",
            "命令收据字段不完整或无效",
        ),
    }
}

fn normalize_receipt(value: Value) -> Result<Value, ()> {
    let obj = value.as_object().ok_or(())?;
    let kind = obj
        .get("kind")
        .and_then(Value::as_str)
        .filter(|item| RECEIPT_KINDS.contains(item))
        .ok_or(())?;
    let status = obj
        .get("status")
        .and_then(Value::as_str)
        .filter(|item| RECEIPT_STATUSES.contains(item))
        .ok_or(())?;
    if !obj.contains_key("command_id")
        || !obj.contains_key("link_id")
        || !obj.contains_key("device_id")
        || !obj.contains_key("reason")
        || !obj.contains_key("confirmation")
    {
        return Err(());
    }
    let confirmation = normalize_confirmation(obj.get("confirmation").ok_or(())?)?;
    Ok(json!({
        "command_id": obj.get("command_id").cloned().ok_or(())?,
        "link_id": obj.get("link_id").cloned().ok_or(())?,
        "device_id": obj.get("device_id").cloned().ok_or(())?,
        "kind": kind,
        "status": status,
        "reason": obj.get("reason").cloned().ok_or(())?,
        "created_at": oas_http_datetime(obj, "created_at", true)?,
        "sent_at": oas_http_datetime(obj, "sent_at", false)?,
        "finished_at": oas_http_datetime(obj, "finished_at", false)?,
        "confirmation": confirmation,
    }))
}

fn link_json_response(value: Value) -> Response {
    match normalize_link_view(value) {
        Ok(normalized) => Json(normalized).into_response(),
        Err(()) => v2(
            StatusCode::SERVICE_UNAVAILABLE,
            "service_degraded",
            "链路视图时间字段不完整或无效",
        ),
    }
}

fn normalize_link_records(records: Vec<Value>) -> Result<Vec<Value>, ()> {
    records.into_iter().map(normalize_link_view).collect()
}

fn normalize_link_view(value: Value) -> Result<Value, ()> {
    let obj = value.as_object().ok_or(())?;
    Ok(json!({
        "link_id": obj.get("link_id").cloned().ok_or(())?,
        "config": obj.get("config").cloned().ok_or(())?,
        "phase": obj.get("phase").cloned().ok_or(())?,
        "device_online": obj.get("device_online").cloned().ok_or(())?,
        "device_online_evidence": obj.get("device_online_evidence").cloned().ok_or(())?,
        "protocol_confirmed": obj.get("protocol_confirmed").cloned().ok_or(())?,
        "protocol_evidence": obj.get("protocol_evidence").cloned().ok_or(())?,
        "reconnect": obj.get("reconnect").cloned().ok_or(())?,
        "last_error": obj.get("last_error").cloned().ok_or(())?,
        "configured_at": oas_http_datetime(obj, "configured_at", true)?,
        "phase_changed_at": oas_http_datetime(obj, "phase_changed_at", false)?,
        "last_error_at": oas_http_datetime(obj, "last_error_at", false)?,
        "close_accepted_at": oas_http_datetime(obj, "close_accepted_at", false)?,
        "transport_closed_at": oas_http_datetime(obj, "transport_closed_at", false)?,
        "resources_released_at": oas_http_datetime(obj, "resources_released_at", false)?,
        "generation": optional_generation(obj, "generation")?,
        "evidence_generation": optional_generation(obj, "evidence_generation")?,
        "close_outcome": optional_close_outcome(obj, "close_outcome")?,
        "observed_device_raw_hex": optional_device_raw_hex(obj, "observed_device_raw_hex")?,
    }))
}

/// 链路代次：采集端每次打开传输推进一次，缺省或明确 null 都按「没有这一事实」输出 null。
/// 负数与非整数一律拒绝，避免把内部计数器的异常值当成正常代次透出。
fn optional_generation(obj: &serde_json::Map<String, Value>, name: &str) -> Result<Value, ()> {
    match obj.get(name) {
        None | Some(Value::Null) => Ok(Value::Null),
        Some(Value::Number(number)) => number.as_u64().map(|value| json!(value)).ok_or(()),
        Some(_) => Err(()),
    }
}

/// 关闭裁决只认采集端确实会给出的三种结论；其它字符串说明契约与实现走偏了，直接报错。
fn optional_close_outcome(obj: &serde_json::Map<String, Value>, name: &str) -> Result<Value, ()> {
    match obj.get(name) {
        None | Some(Value::Null) => Ok(Value::Null),
        Some(Value::String(text))
            if matches!(
                text.as_str(),
                "accepted" | "already_closing" | "already_disconnected"
            ) =>
        {
            Ok(Value::String(text.clone()))
        }
        Some(_) => Err(()),
    }
}

/// 装置地址原始字节固定 17 字节、大写十六进制；长度或字符不对说明采集端视图有问题。
fn optional_device_raw_hex(obj: &serde_json::Map<String, Value>, name: &str) -> Result<Value, ()> {
    match obj.get(name) {
        None | Some(Value::Null) => Ok(Value::Null),
        Some(Value::String(text)) if is_upper_hex_34(text) => Ok(Value::String(text.clone())),
        Some(_) => Err(()),
    }
}

fn is_upper_hex_34(text: &str) -> bool {
    text.len() == 34
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'A'..=b'F').contains(&byte))
}

/// N-43：HTTP 只输出 OAS 时间字段名；内部 `*_ms` 仅作 ingest 输入，序列化为 RFC3339 UTC 字符串。
fn oas_http_datetime(obj: &serde_json::Map<String, Value>, name: &str, required: bool) -> Result<Value, ()> {
    let ms_key = format!("{name}_ms");
    let has_ms = obj.contains_key(&ms_key);
    // 运行模式控制面的链路视图对同一时刻会同时给出 OAS 字符串与内部毫秒值（两者同源），
    // 单链路模式的视图只给毫秒。HTTP 以 OAS 字符串为准：带毫秒不是冲突，不能因此判
    // 整视图无效 —— 否则刚关闭的链路 GET 会回 503，把一个合法视图拒掉。
    if let Some(Value::String(text)) = obj.get(name) {
        if !text.is_empty() {
            return Ok(Value::String(text.clone()));
        }
    }
    // 顺序很关键：ingest 只给内部 `*_ms`（毫秒）时，可选字段也要先尝试换算，
    // 不能因为 `name` 缺键就直接返回 null —— 否则 `sent_at`/`finished_at`/链路阶段时间
    // 会永远显示为 null，即使控制面已经给出真实毫秒值。
    if has_ms {
        let converted = optional_time_field(obj.get(&ms_key));
        return if required && converted.is_null() {
            Err(())
        } else {
            Ok(converted)
        };
    }
    if required {
        Err(())
    } else {
        Ok(Value::Null)
    }
}

fn normalize_confirmation(value: &Value) -> Result<Value, ()> {
    if value.is_null() {
        return Ok(Value::Null);
    }
    let object = value.as_object().ok_or(())?;
    let command_id = required_confirmation_id(object, "command_id")?;
    let link_id = required_confirmation_id(object, "link_id")?;
    let device_id = object
        .get("device_id")
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .ok_or(())?;
    let observed_at = if let Some(text) = object.get("observed_at").and_then(Value::as_str) {
        if text.is_empty() || object.contains_key("observed_at_ms") {
            return Err(());
        }
        text.to_string()
    } else {
        let observed_ms = object
            .get("observed_at_ms")
            .and_then(Value::as_i64)
            .filter(|ms| *ms > 0)
            .ok_or(())?;
        links_openapi::ms_to_rfc3339(observed_ms)
    };
    Ok(json!({
        "command_id": command_id,
        "link_id": link_id,
        "device_id": device_id,
        "observed_at": observed_at,
    }))
}

fn required_confirmation_id(object: &serde_json::Map<String, Value>, key: &str) -> Result<Value, ()> {
    object
        .get(key)
        .filter(|value| value.as_str().is_some_and(|text| !text.is_empty()))
        .cloned()
        .ok_or(())
}

fn optional_time_field(value: Option<&Value>) -> Value {
    match value {
        Some(Value::Null) => Value::Null,
        Some(Value::Number(number)) => number
            .as_i64()
            .filter(|ms| *ms > 0)
            .map(links_openapi::ms_to_rfc3339)
            .map_or(Value::Null, |text| Value::String(text)),
        Some(Value::String(text)) if !text.is_empty() => Value::String(text.clone()),
        _ => Value::Null,
    }
}

fn control_error(error: IngestControlError) -> Response {
    let (status, code, message) = map_control_error(error);
    v2(status, code, &message)
}

#[cfg(test)]
mod oas_datetime_tests {
    use super::*;
    use serde_json::json;

    fn object(value: Value) -> serde_json::Map<String, Value> {
        value.as_object().expect("测试用对象").clone()
    }

    #[test]
    fn 可选时间字段会从毫秒换算而不是直接置空() {
        // 回归：ingest 只给 `sent_at_ms` 时，`sent_at` 必须换算成 RFC3339，不能是 null。
        let obj = object(json!({ "sent_at_ms": 1_700_000_000_000_i64 }));
        let converted = oas_http_datetime(&obj, "sent_at", false).expect("可选字段换算成功");
        assert_eq!(converted, json!(links_openapi::ms_to_rfc3339(1_700_000_000_000)));
    }

    #[test]
    fn 必填时间字段仍然从毫秒换算() {
        let obj = object(json!({ "created_at_ms": 1_700_000_000_000_i64 }));
        let converted = oas_http_datetime(&obj, "created_at", true).expect("必填字段换算成功");
        assert_eq!(converted, json!(links_openapi::ms_to_rfc3339(1_700_000_000_000)));
    }

    #[test]
    fn 已是字符串的时间字段原样输出() {
        let obj = object(json!({ "finished_at": "2026-10-20T02:39:36Z" }));
        assert_eq!(
            oas_http_datetime(&obj, "finished_at", false).unwrap(),
            json!("2026-10-20T02:39:36Z")
        );
    }

    #[test]
    fn 毫秒为零或负数按缺失处理() {
        let obj = object(json!({ "sent_at_ms": 0_i64 }));
        assert!(oas_http_datetime(&obj, "sent_at", false).unwrap().is_null());
        assert!(oas_http_datetime(&obj, "sent_at", true).is_err());
    }

    #[test]
    fn 同时给出字符串与非空毫秒时以字符串为准() {
        // 运行模式控制面同源给出两种形态；HTTP 只承诺 OAS 字符串，附带毫秒不构成冲突。
        let obj = object(json!({
            "sent_at": "2026-10-20T02:39:36Z",
            "sent_at_ms": 1_700_000_000_000_i64
        }));
        assert_eq!(
            oas_http_datetime(&obj, "sent_at", false).unwrap(),
            json!("2026-10-20T02:39:36Z")
        );
        // 必填字段同理：字符串就是答案，不再退回毫秒。
        assert_eq!(
            oas_http_datetime(&obj, "sent_at", true).unwrap(),
            json!("2026-10-20T02:39:36Z")
        );
    }

    #[test]
    fn 完全缺失时可选字段为null必填字段报错() {
        let obj = object(json!({}));
        assert!(oas_http_datetime(&obj, "sent_at", false).unwrap().is_null());
        assert!(oas_http_datetime(&obj, "created_at", true).is_err());
    }

    fn full_view_extra(extra: Value) -> Value {
        let mut base = json!({
            "link_id": "link-0001",
            "config": { "transport": "tcp" },
            "phase": "configured",
            "device_online": null,
            "device_online_evidence": null,
            "protocol_confirmed": null,
            "protocol_evidence": null,
            "reconnect": null,
            "last_error": null,
            "configured_at_ms": 1_700_000_000_000_i64,
            "phase_changed_at": null,
            "last_error_at": null,
            "close_accepted_at": null,
            "transport_closed_at": null,
            "resources_released_at": null,
        });
        let object = base.as_object_mut().expect("测试基座是对象");
        for (key, value) in extra.as_object().expect("补丁是对象") {
            object.insert(key.clone(), value.clone());
        }
        base
    }

    #[test]
    fn 链路代次两种缺省形态都输出null() {
        let view = full_view_extra(json!({}));
        let normalized = normalize_link_view(view).expect("缺省代次不算错误");
        assert!(normalized["generation"].is_null());
        assert!(normalized["evidence_generation"].is_null());
        let explicit = full_view_extra(json!({ "generation": null, "evidence_generation": null }));
        let normalized = normalize_link_view(explicit).expect("显式 null 允许");
        assert!(normalized["generation"].is_null());
    }

    #[test]
    fn 链路代次接受非负整数并拒绝负数与非整数() {
        let view = full_view_extra(json!({ "generation": 7, "evidence_generation": 0 }));
        let normalized = normalize_link_view(view).expect("非负整数允许");
        assert_eq!(normalized["generation"], json!(7));
        assert_eq!(normalized["evidence_generation"], json!(0));
        for bad in [json!(-1), json!(1.5), json!("3")] {
            let view = full_view_extra(json!({ "generation": bad.clone() }));
            assert!(normalize_link_view(view).is_err(), "代次 {bad} 应被拒绝");
        }
    }

    #[test]
    fn 关闭裁决只认三种结论() {
        for accepted in ["accepted", "already_closing", "already_disconnected"] {
            let view = full_view_extra(json!({ "close_outcome": accepted }));
            let normalized = normalize_link_view(view).expect("合法裁决允许");
            assert_eq!(normalized["close_outcome"], json!(accepted));
        }
        for bad in [json!("closed"), json!(""), json!(1), json!(true)] {
            let view = full_view_extra(json!({ "close_outcome": bad.clone() }));
            assert!(normalize_link_view(view).is_err(), "裁决 {bad} 应被拒绝");
        }
    }

    #[test]
    fn 装置原始字节只认34位大写十六进制() {
        let good = "000102030405060708090A0B0C0D0E0F10";
        let view = full_view_extra(json!({ "observed_device_raw_hex": good }));
        let normalized = normalize_link_view(view).expect("17 字节大写 hex 允许");
        assert_eq!(normalized["observed_device_raw_hex"], json!(good));
        let lower = "000102030405060708090a0b0c0d0e0f10";
        for bad in [json!(lower), json!("0001"), json!(""), json!(17)] {
            let view = full_view_extra(json!({ "observed_device_raw_hex": bad.clone() }));
            assert!(normalize_link_view(view).is_err(), "原始字节 {bad} 应被拒绝");
        }
        let view = full_view_extra(json!({}));
        let normalized = normalize_link_view(view).expect("缺省原始字节不算错误");
        assert!(normalized["observed_device_raw_hex"].is_null());
    }

    #[test]
    fn 正常视图只输出契约字段且四个新键都在() {
        let view = full_view_extra(json!({
            "generation": 2,
            "evidence_generation": 2,
            "close_outcome": "accepted",
            "observed_device_raw_hex": "000102030405060708090A0B0C0D0E0F10",
            "unknown_internal_key": "只在控制面里"
        }));
        let normalized = normalize_link_view(view).expect("完整视图规范成功");
        let object = normalized.as_object().expect("规范化结果是对象");
        assert_eq!(object.len(), 19, "只输出契约里的 19 个字段");
        assert!(!object.contains_key("unknown_internal_key"));
        assert_eq!(normalized["generation"], json!(2));
        assert_eq!(normalized["close_outcome"], json!("accepted"));
    }
}
