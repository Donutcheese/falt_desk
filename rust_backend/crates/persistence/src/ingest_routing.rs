//! 采集路由：先在管理库记下接收意图，再按当时的绑定版本写入地区库。

use crate::device_database_bindings;
use crate::{Store, StoreError, StoreResult};
use sqlx::Row;

#[derive(Debug, Clone)]
pub struct RouteDecision {
    pub route_id: String,
    pub database_id: Option<String>,
    pub binding_version: i64,
    pub legacy_management: bool,
    pub pending_reason: Option<String>,
}

pub struct AdmitRequest<'a> {
    pub device_identity: &'a str,
    pub ingress_session: &'a str,
    pub payload_identity: &'a str,
    pub payload_json: &'a str,
}

#[derive(Debug, Clone)]
pub struct OpenRoute {
    pub route_id: String,
    pub payload_json: String,
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339()
}

fn map_decision(row: &sqlx::any::AnyRow) -> StoreResult<RouteDecision> {
    let state: String = row.try_get("state")?;
    let legacy: i64 = row.try_get("legacy_management")?;
    Ok(RouteDecision {
        route_id: row.try_get("route_id")?,
        database_id: row.try_get("database_id")?,
        binding_version: row.try_get("binding_version")?,
        legacy_management: legacy != 0,
        pending_reason: if state == "pending_assignment" {
            row.try_get::<Option<String>, _>("reason")?
                .or_else(|| Some("pending_assignment".into()))
        } else {
            None
        },
    })
}

async fn load_route(store: &Store, device: &str, payload: &str) -> StoreResult<Option<RouteDecision>> {
    let row = sqlx::query(
        "SELECT route_id, database_id, binding_version, state, reason, legacy_management FROM ingest_routes WHERE device_identity = ? AND payload_identity = ?",
    )
    .bind(device)
    .bind(payload)
    .fetch_optional(&store.pool)
    .await?;
    row.as_ref().map(map_decision).transpose()
}

pub async fn admit(store: &Store, request: AdmitRequest<'_>) -> StoreResult<RouteDecision> {
    let device = request.device_identity.trim();
    let payload = request.payload_identity.trim();
    if device.is_empty() || payload.is_empty() {
        return Err(StoreError::Message("设备或载荷标识为空".into()));
    }
    if let Some(existing) = load_route(store, device, payload).await? {
        return Ok(existing);
    }
    let session = request.ingress_session.trim();
    if !session.is_empty() {
        if let Some(sticky) = sticky_session(store, device, session).await? {
            let Some(database_id) = sticky.database_id else {
                return insert_route(
                    store,
                    request,
                    None,
                    sticky.binding_version,
                    false,
                    "pending_assignment",
                    Some("session_unassigned"),
                )
                .await;
            };
            if !region_is_ready(store, &database_id).await? {
                return insert_route(
                    store,
                    request,
                    Some(database_id),
                    sticky.binding_version,
                    false,
                    "pending_retry",
                    Some("target_unavailable"),
                )
                .await;
            }
            return insert_route(
                store,
                request,
                Some(database_id),
                sticky.binding_version,
                false,
                "routed",
                None,
            )
            .await;
        }
    }
    if let Some(active) = crate::runtime_database::selected(store).await? {
        let id = active["database_id"].as_str().ok_or_else(|| StoreError::Message("runtime_state_invalid".into()))?;
        let ready = region_is_ready(store, id).await?;
        return insert_route(store, request, Some(id.to_string()), active["generation"].as_i64().unwrap_or(0), false,
            if ready { "routed" } else { "pending_retry" }, if ready { None } else { Some("target_unavailable") }).await;
    }
    if let Some(binding) = device_database_bindings::active_binding(store, device).await? {
        let ready = region_is_ready(store, &binding.database_id).await?;
        if !ready {
            // 归属在接收时已经确定。目标当时不可用只进入固定目标的重试，不把 database_id 清空。
            return insert_route(
                store,
                request,
                Some(binding.database_id),
                binding.binding_version,
                false,
                "pending_retry",
                Some("target_unavailable"),
            )
            .await;
        }
        return insert_route(
            store,
            request,
            Some(binding.database_id),
            binding.binding_version,
            false,
            "routed",
            None,
        )
        .await;
    }
    route_unbound(store, request).await
}

/// 未绑定设备不按就绪地区数量猜目标。
/// 只有还没有任何地区登记时，才沿用旧的单库；只有「唯一就绪地区就是明确默认地区」时才走默认库。
async fn route_unbound(store: &Store, request: AdmitRequest<'_>) -> StoreResult<RouteDecision> {
    let total = sqlx::query("SELECT COUNT(*) AS n FROM regional_databases")
        .fetch_one(&store.pool)
        .await?;
    let registered: i64 = total.try_get("n")?;
    if registered == 0 {
        return insert_route(store, request, None, 0, true, "routed", Some("compat_default")).await;
    }
    let ready = sqlx::query(
        "SELECT database_id, origin, is_default FROM regional_databases WHERE state = 'ready'",
    )
    .fetch_all(&store.pool)
    .await?;
    if ready.len() == 1 {
        let is_default: i64 = ready[0].try_get("is_default")?;
        if is_default != 0 {
            let database_id: String = ready[0].try_get("database_id")?;
            let origin: String = ready[0].try_get("origin")?;
            return insert_route(
                store,
                request,
                Some(database_id),
                0,
                origin == "registered_existing",
                "routed",
                Some("compat_default"),
            )
            .await;
        }
    }
    insert_route(
        store,
        request,
        None,
        0,
        false,
        "pending_assignment",
        Some("unbound_device"),
    )
    .await
}

struct SessionStick {
    database_id: Option<String>,
    binding_version: i64,
}

async fn sticky_session(store: &Store, device: &str, session: &str) -> StoreResult<Option<SessionStick>> {
    let row = sqlx::query(
        "SELECT database_id, binding_version FROM ingest_routes WHERE device_identity = ? AND ingress_session = ? ORDER BY created_at, route_id LIMIT 1",
    )
    .bind(device)
    .bind(session)
    .fetch_optional(&store.pool)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    Ok(Some(SessionStick {
        database_id: row.try_get("database_id")?,
        binding_version: row.try_get("binding_version")?,
    }))
}

async fn region_is_ready(store: &Store, database_id: &str) -> StoreResult<bool> {
    let row = sqlx::query("SELECT state FROM regional_databases WHERE database_id = ?")
        .bind(database_id)
        .fetch_optional(&store.pool)
        .await?;
    let Some(row) = row else {
        return Ok(false);
    };
    let state: String = row.try_get("state")?;
    Ok(state == "ready")
}

async fn insert_route(
    store: &Store,
    request: AdmitRequest<'_>,
    database_id: Option<String>,
    binding_version: i64,
    legacy: bool,
    state: &str,
    reason: Option<&str>,
) -> StoreResult<RouteDecision> {
    if let Some(id) = database_id.as_deref() {
        let row = sqlx::query("SELECT state FROM regional_databases WHERE database_id = ?")
            .bind(id)
            .fetch_optional(&store.pool)
            .await?;
        if let Some(row) = row {
            let region_state: String = row.try_get("state")?;
            if region_state == "dropping" {
                return Err(StoreError::Message("地区正在物理删除，拒绝新的采集路由".into()));
            }
        }
    }
    let route_id = uuid::Uuid::new_v4().to_string();
    let stamp = now();
    let device = request.device_identity.trim();
    let payload = request.payload_identity.trim();
    let session = {
        let text = request.ingress_session.trim();
        if text.is_empty() { None } else { Some(text) }
    };
    let inserted = sqlx::query(
        "INSERT INTO ingest_routes(route_id, device_identity, ingress_session, payload_identity, database_id, binding_version, state, reason, payload_json, legacy_management, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&route_id)
    .bind(device)
    .bind(session)
    .bind(payload)
    .bind(database_id.as_deref())
    .bind(binding_version)
    .bind(state)
    .bind(reason)
    .bind(request.payload_json)
    .bind(i64::from(legacy))
    .bind(&stamp)
    .bind(&stamp)
    .execute(&store.pool)
    .await;
    if let Err(error) = inserted {
        let text = error.to_string().to_ascii_lowercase();
        if text.contains("unique") || text.contains("duplicate") {
            if let Some(existing) = load_route(store, device, payload).await? {
                return Ok(existing);
            }
        }
        return Err(StoreError::Sql(error));
    }
    Ok(RouteDecision {
        route_id,
        database_id,
        binding_version,
        legacy_management: legacy,
        pending_reason: if state == "pending_assignment" {
            Some(reason.unwrap_or("pending_assignment").to_string())
        } else {
            None
        },
    })
}

pub async fn mark_committed(store: &Store, route_id: &str) -> StoreResult<()> {
    sqlx::query(
        "UPDATE ingest_routes SET state = 'committed', reason = NULL, updated_at = ? WHERE route_id = ? AND state <> 'pending_assignment'",
    )
    .bind(now())
    .bind(route_id)
    .execute(&store.pool)
    .await?;
    Ok(())
}

pub async fn mark_pending_retry(store: &Store, route_id: &str, reason: &str) -> StoreResult<()> {
    sqlx::query(
        "UPDATE ingest_routes SET state = 'pending_retry', reason = ?, updated_at = ? WHERE route_id = ? AND state IN ('routed', 'received', 'pending_retry')",
    )
    .bind(reason)
    .bind(now())
    .bind(route_id)
    .execute(&store.pool)
    .await?;
    Ok(())
}

pub async fn list_routes(store: &Store, state: Option<&str>) -> StoreResult<Vec<serde_json::Value>> {
    let rows = if let Some(state) = state {
        sqlx::query(
            "SELECT route_id, device_identity, ingress_session, payload_identity, database_id, binding_version, state, reason, legacy_management, created_at, updated_at FROM ingest_routes WHERE state = ? ORDER BY created_at, route_id",
        )
        .bind(state)
        .fetch_all(&store.pool)
        .await?
    } else {
        sqlx::query(
            "SELECT route_id, device_identity, ingress_session, payload_identity, database_id, binding_version, state, reason, legacy_management, created_at, updated_at FROM ingest_routes ORDER BY created_at, route_id",
        )
        .fetch_all(&store.pool)
        .await?
    };
    let mut items = Vec::with_capacity(rows.len());
    for row in rows {
        let legacy: i64 = row.try_get("legacy_management")?;
        items.push(serde_json::json!({
            "route_id": row.try_get::<String, _>("route_id")?,
            "device_identity": row.try_get::<String, _>("device_identity")?,
            "ingress_session": row.try_get::<Option<String>, _>("ingress_session")?,
            "payload_identity": row.try_get::<String, _>("payload_identity")?,
            "database_id": row.try_get::<Option<String>, _>("database_id")?,
            "binding_version": row.try_get::<i64, _>("binding_version")?,
            "state": row.try_get::<String, _>("state")?,
            "reason": row.try_get::<Option<String>, _>("reason")?,
            "legacy_management": legacy != 0,
        }));
    }
    Ok(items)
}

pub async fn open_routes(store: &Store) -> StoreResult<Vec<OpenRoute>> {
    let rows = sqlx::query(
        "SELECT route_id, payload_json FROM ingest_routes WHERE state IN ('received', 'routed', 'pending_retry') ORDER BY created_at, route_id",
    )
    .fetch_all(&store.pool)
    .await?;
    let mut items = Vec::with_capacity(rows.len());
    for row in rows {
        items.push(OpenRoute {
            route_id: row.try_get("route_id")?,
            payload_json: row.try_get("payload_json")?,
        });
    }
    Ok(items)
}

pub async fn route_payload(store: &Store, route_id: &str) -> StoreResult<String> {
    let row = sqlx::query("SELECT payload_json FROM ingest_routes WHERE route_id = ?")
        .bind(route_id)
        .fetch_optional(&store.pool)
        .await?;
    let Some(row) = row else {
        return Err(StoreError::Message("路由记录不存在".into()));
    };
    Ok(row.try_get("payload_json")?)
}

/// 待分配记录在设备已经有绑定后重新裁决。已有 database_id 的重试不改归属。
pub async fn reopen_assignment(store: &Store, route_id: &str) -> StoreResult<RouteDecision> {
    let row = sqlx::query(
        "SELECT route_id, device_identity, database_id, binding_version, state, reason, legacy_management FROM ingest_routes WHERE route_id = ?",
    )
    .bind(route_id)
    .fetch_optional(&store.pool)
    .await?;
    let Some(row) = row else {
        return Err(StoreError::Message("路由记录不存在".into()));
    };
    let state: String = row.try_get("state")?;
    let existing_database: Option<String> = row.try_get("database_id")?;
    // 已经记下目标的旧批次不能在改绑或重试时改归属。只有从未确定地区的待分配记录才首次分配。
    if existing_database.is_some() || state != "pending_assignment" {
        return map_decision(&row);
    }
    let device: String = row.try_get("device_identity")?;
    let Some(binding) = device_database_bindings::active_binding(store, &device).await? else {
        return map_decision(&row);
    };
    if !region_is_ready(store, &binding.database_id).await? {
        return map_decision(&row);
    }
    sqlx::query(
        "UPDATE ingest_routes SET database_id = ?, binding_version = ?, state = 'routed', reason = NULL, legacy_management = 0, updated_at = ? WHERE route_id = ? AND state = 'pending_assignment' AND database_id IS NULL",
    )
    .bind(&binding.database_id)
    .bind(binding.binding_version)
    .bind(now())
    .bind(route_id)
    .execute(&store.pool)
    .await?;
    let refreshed = sqlx::query(
        "SELECT route_id, device_identity, database_id, binding_version, state, reason, legacy_management FROM ingest_routes WHERE route_id = ?",
    )
    .bind(route_id)
    .fetch_one(&store.pool)
    .await?;
    map_decision(&refreshed)
}
