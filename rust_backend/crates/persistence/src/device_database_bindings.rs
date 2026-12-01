//! 设备到地区的唯一有效绑定。改绑只影响新批次，不改已经接收的路由。

use crate::{Store, StoreError, StoreResult};
use sqlx::Row;

#[derive(Debug, Clone)]
pub struct DeviceBinding {
    pub binding_id: String,
    pub device_identity: String,
    pub database_id: String,
    pub binding_version: i64,
    pub state: String,
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339()
}

fn map_binding(row: &sqlx::any::AnyRow) -> StoreResult<DeviceBinding> {
    Ok(DeviceBinding {
        binding_id: row.try_get("binding_id")?,
        device_identity: row.try_get("device_identity")?,
        database_id: row.try_get("database_id")?,
        binding_version: row.try_get("binding_version")?,
        state: row.try_get("state")?,
    })
}

pub async fn active_binding(store: &Store, device_identity: &str) -> StoreResult<Option<DeviceBinding>> {
    let row = sqlx::query(
        "SELECT binding_id, device_identity, database_id, binding_version, state FROM device_database_bindings WHERE device_identity = ? AND state = 'active'",
    )
    .bind(device_identity)
    .fetch_optional(&store.pool)
    .await?;
    row.as_ref().map(map_binding).transpose()
}

pub async fn list_bindings(store: &Store) -> StoreResult<Vec<DeviceBinding>> {
    let rows = sqlx::query(
        "SELECT binding_id, device_identity, database_id, binding_version, state FROM device_database_bindings ORDER BY device_identity, binding_version",
    )
    .fetch_all(&store.pool)
    .await?;
    rows.iter().map(map_binding).collect()
}

pub async fn bind_device(
    store: &Store,
    device_identity: &str,
    database_id: &str,
) -> StoreResult<DeviceBinding> {
    let device_identity = device_identity.trim();
    if device_identity.is_empty() || device_identity.len() > 128 || device_identity.chars().any(|ch| ch.is_control()) {
        return Err(StoreError::Message("设备标识无效".into()));
    }
    let exists: i64 = sqlx::query("SELECT COUNT(*) AS n FROM regional_databases WHERE database_id = ?")
        .bind(database_id)
        .fetch_one(&store.pool)
        .await?
        .try_get("n")?;
    if exists != 1 {
        return Err(StoreError::Message("目标地区不存在".into()));
    }
    let region_state: String = sqlx::query("SELECT state FROM regional_databases WHERE database_id = ?")
        .bind(database_id)
        .fetch_one(&store.pool)
        .await?
        .try_get("state")?;
    if region_state == "dropping" {
        return Err(StoreError::Message("地区正在物理删除，拒绝新的设备绑定".into()));
    }
    let stamp = now();
    let mut tx = store.pool.begin().await?;
    let current = sqlx::query(
        "SELECT binding_id, binding_version, database_id FROM device_database_bindings WHERE device_identity = ? AND state = 'active'",
    )
    .bind(device_identity)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(current) = current {
        let current_database: String = current.try_get("database_id")?;
        if current_database == database_id {
            let binding_id: String = current.try_get("binding_id")?;
            let binding_version: i64 = current.try_get("binding_version")?;
            tx.commit().await?;
            return Ok(DeviceBinding {
                binding_id,
                device_identity: device_identity.to_string(),
                database_id: database_id.to_string(),
                binding_version,
                state: "active".into(),
            });
        }
        let binding_id: String = current.try_get("binding_id")?;
        sqlx::query(
            "UPDATE device_database_bindings SET state = 'retired', active_identity = NULL, updated_at = ? WHERE binding_id = ?",
        )
        .bind(&stamp)
        .bind(binding_id)
        .execute(&mut *tx)
        .await?;
    }
    let version = sqlx::query(
        "SELECT COALESCE(MAX(binding_version), 0) AS version FROM device_database_bindings WHERE device_identity = ?",
    )
    .bind(device_identity)
    .fetch_one(&mut *tx)
    .await?
    .try_get::<i64, _>("version")?
        + 1;
    let binding_id = uuid::Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO device_database_bindings(binding_id, device_identity, database_id, binding_version, state, active_identity, created_at, updated_at) VALUES (?, ?, ?, ?, 'active', ?, ?, ?)",
    )
    .bind(&binding_id)
    .bind(device_identity)
    .bind(database_id)
    .bind(version)
    .bind(device_identity)
    .bind(&stamp)
    .bind(&stamp)
    .execute(&mut *tx)
    .await
    .map_err(|error| {
        let text = error.to_string().to_ascii_lowercase();
        if text.contains("unique") || text.contains("duplicate") {
            StoreError::Message("同一设备不能同时归属两个地区".into())
        } else {
            StoreError::Sql(error)
        }
    })?;
    tx.commit().await?;
    Ok(DeviceBinding {
        binding_id,
        device_identity: device_identity.to_string(),
        database_id: database_id.to_string(),
        binding_version: version,
        state: "active".into(),
    })
}
