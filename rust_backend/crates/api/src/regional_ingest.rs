//! 设备绑定与待处理路由的管理接口。采集归属不读取浏览器当前地区。

use std::time::Duration;

use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::json;

use persistence::device_database_bindings::DeviceBinding;
use persistence::ingest_routing;

use crate::AppState;

#[derive(Deserialize)]
pub struct BindingBody {
    device_identity: String,
    database_id: String,
}

#[derive(Deserialize)]
pub struct RouteQuery {
    state: Option<String>,
}

pub async fn list_bindings(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(response) = crate::require_v2(&state, &headers, "databases.read").await {
        return response;
    }
    match persistence::device_database_bindings::list_bindings(&state.store).await {
        Ok(items) => Json(json!({"items": items.iter().map(binding_json).collect::<Vec<_>>()})).into_response(),
        Err(error) => crate::store_response(error, true),
    }
}

pub async fn put_binding(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<BindingBody>,
) -> Response {
    if let Err(response) = crate::require_v2(&state, &headers, "databases.manage").await {
        return response;
    }
    if let Err(response) = crate::database_context::reject_context_conflict(
        &headers,
        None,
        Some(body.database_id.as_str()),
    ) {
        return response;
    }
    match persistence::device_database_bindings::bind_device(
        &state.store,
        &body.device_identity,
        &body.database_id,
    )
    .await
    {
        Ok(binding) => Json(binding_json(&binding)).into_response(),
        Err(error) => crate::store_response(error, true),
    }
}

pub async fn list_routes(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<RouteQuery>,
) -> Response {
    if let Err(response) = crate::require_v2(&state, &headers, "databases.read").await {
        return response;
    }
    match ingest_routing::list_routes(&state.store, query.state.as_deref()).await {
        Ok(items) => Json(json!({"items": items})).into_response(),
        Err(error) => crate::store_response(error, true),
    }
}

pub async fn retry_route(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(route_id): Path<String>,
) -> Response {
    if let Err(response) = crate::require_v2(&state, &headers, "databases.manage").await {
        return response;
    }
    let decision = match ingest_routing::reopen_assignment(&state.store, &route_id).await {
        Ok(decision) => decision,
        Err(error) => return crate::store_response(error, true),
    };
    if decision.pending_reason.is_some() {
        return Json(json!({
            "route_id": decision.route_id,
            "state": "pending_assignment",
            "reason": decision.pending_reason,
            "database_id": decision.database_id,
        }))
        .into_response();
    }
    let payload = match ingest_routing::route_payload(&state.store, &route_id).await {
        Ok(payload) => payload,
        Err(error) => return crate::store_response(error, true),
    };
    let Ok(body) = serde_json::from_str(&payload) else {
        return crate::v2(
            axum::http::StatusCode::UNPROCESSABLE_ENTITY,
            "payload_unreadable",
            "路由载荷无法重放",
        );
    };
    let outcome = super::ingest_one_wave(&state, "", body, std::time::Instant::now()).await;
    Json(json!({
        "route_id": route_id,
        "database_id": decision.database_id,
        "outcome": outcome_name(&outcome),
    }))
    .into_response()
}

pub fn spawn_route_recovery(state: AppState) {
    tokio::spawn(async move {
        loop {
            if let Err(error) = replay_open(&state).await {
                tracing::warn!(%error, "采集路由恢复扫描失败");
            }
            tokio::time::sleep(Duration::from_millis(1000)).await;
        }
    });
}

async fn replay_open(state: &AppState) -> persistence::StoreResult<()> {
    let routes = ingest_routing::open_routes(&state.store).await?;
    for route in routes {
        let Ok(payload) = serde_json::from_str(&route.payload_json) else {
            let _ = ingest_routing::mark_pending_retry(
                &state.store,
                &route.route_id,
                "payload_unreadable",
            )
            .await;
            continue;
        };
        let _ = super::ingest_one_wave(state, "", payload, std::time::Instant::now()).await;
    }
    Ok(())
}

fn binding_json(binding: &DeviceBinding) -> serde_json::Value {
    json!({
        "binding_id": binding.binding_id,
        "device_identity": binding.device_identity,
        "database_id": binding.database_id,
        "binding_version": binding.binding_version,
        "state": binding.state,
    })
}

pub struct DevicePlan {
    pub route_id: String,
    pub database_id: Option<String>,
    pub legacy_management: bool,
    pub pending_reason: Option<String>,
    pub unavailable: bool,
}

/// 工况和通讯事件的归属与波形相同：接收时按设备绑定定地区，不看浏览器当前地区。
pub async fn plan_device_write(
    state: &AppState,
    device_id: &str,
    payload_identity: &str,
    payload_json: &str,
) -> Result<DevicePlan, persistence::StoreError> {
    let decision = ingest_routing::admit(
        &state.store,
        ingest_routing::AdmitRequest {
            device_identity: device_id,
            ingress_session: "",
            payload_identity,
            payload_json,
        },
    )
    .await?;
    if decision.pending_reason.is_some() || (decision.database_id.is_none() && !decision.legacy_management) {
        return Ok(DevicePlan {
            route_id: decision.route_id,
            database_id: None,
            legacy_management: false,
            pending_reason: decision.pending_reason.or(Some("unbound_device".into())),
            unavailable: false,
        });
    }
    if decision.legacy_management {
        return Ok(DevicePlan {
            route_id: decision.route_id,
            database_id: decision.database_id,
            legacy_management: true,
            pending_reason: None,
            unavailable: false,
        });
    }
    let database_id = decision.database_id.clone().unwrap_or_default();
    let ready = match persistence::regional_pools::read_region(&state.store, &database_id).await? {
        Some(region) if region.state == "ready" => true,
        _ => false,
    };
    if !ready {
        let _ = ingest_routing::mark_pending_retry(&state.store, &decision.route_id, "target_unavailable").await;
        return Ok(DevicePlan {
            route_id: decision.route_id,
            database_id: Some(database_id),
            legacy_management: false,
            pending_reason: None,
            unavailable: true,
        });
    }
    Ok(DevicePlan {
        route_id: decision.route_id,
        database_id: Some(database_id),
        legacy_management: false,
        pending_reason: None,
        unavailable: false,
    })
}

fn outcome_name(outcome: &super::WaveIngestOutcome) -> &'static str {
    match outcome {
        super::WaveIngestOutcome::Created(_) => "created",
        super::WaveIngestOutcome::Quarantined(_) => "quarantined",
        super::WaveIngestOutcome::Pending(_) => "pending",
        super::WaveIngestOutcome::Retryable(_) => "retryable",
        super::WaveIngestOutcome::Failed(_) => "failed",
    }
}
