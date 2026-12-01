//! 单通道运行库选择。只改变新批次，已保存的采集路由保持原归属。
use crate::{Store, StoreError, StoreResult};
use serde_json::{json, Value};
use sqlx::Row;

const TABLE: &str = "runtime_database";
const KEY: &str = "active";

pub async fn selected(store: &Store) -> StoreResult<Option<Value>> {
    Ok(store.get_generic(TABLE, KEY).await?.map(|(body, _)| body))
}

pub async fn verify_runtime(store: &Store) -> StoreResult<()> {
    if store.mariadb {
        for table in crate::docx_views::DOCX_TABLES {
            if !crate::database_provisioning::view_is_usable(&store.pool,table).await.map_err(|e| StoreError::Message(e.message.into()))? {
                return Err(StoreError::Message(format!("目标视图不可用：{}",table.view)));
            }
        }
        for table in crate::database_provisioning::REQUIRED_BASE_TABLES {
            if !crate::database_provisioning::base_table_is_readable(&store.pool,table).await.map_err(|e| StoreError::Message(e.message.into()))? {
                return Err(StoreError::Message(format!("目标业务表不可用：{table}")));
            }
        }
    }
    store.list_waves(0, 1).await?;
    store.list_generic("field_line_calc", 0, 1).await?;
    let mut tx = store.pool.begin().await?;
    sqlx::query("INSERT INTO meta(`key`,value) VALUES (?,?)")
        .bind(format!("runtime-switch-{}",uuid::Uuid::new_v4())).bind("probe").execute(&mut *tx).await?;
    tx.rollback().await?;
    Ok(())
}

pub async fn activate(store: &Store, database_id: &str, expected_generation: i64, config_revision: i64, actor: &str) -> StoreResult<Value> {
    let mut tx = store.pool.begin().await?;
    let region = sqlx::query("SELECT state, config_revision FROM regional_databases WHERE database_id = ?")
        .bind(database_id).fetch_optional(&mut *tx).await?;
    let Some(region) = region else { return Err(StoreError::Message("unknown_database".into())); };
    if region.try_get::<String, _>("state")? != "ready" || region.try_get::<i64, _>("config_revision")? != config_revision {
        return Err(StoreError::Message("database_unavailable".into()));
    }
    let old = sqlx::query("SELECT body FROM generic_records WHERE table_id = ? AND record_key = ?")
        .bind(TABLE).bind(KEY).fetch_optional(&mut *tx).await?;
    let raw = old.map(|row| row.try_get::<String, _>("body")).transpose()?;
    let generation = match raw.as_deref() {
        Some(raw) => serde_json::from_str::<Value>(raw).map_err(|_| StoreError::Message("runtime_state_invalid".into()))?["generation"].as_i64().ok_or_else(|| StoreError::Message("runtime_state_invalid".into()))?,
        None => 0,
    };
    if generation != expected_generation { return Err(StoreError::Message("switch_conflict".into())); }
    let value = json!({"database_id":database_id,"generation":generation+1,"config_revision":config_revision,"actor":actor,"updated_at":chrono::Utc::now().to_rfc3339()});
    let changed = if let Some(raw) = raw {
        sqlx::query("UPDATE generic_records SET body = ? WHERE table_id = ? AND record_key = ? AND body = ?")
            .bind(value.to_string()).bind(TABLE).bind(KEY).bind(raw).execute(&mut *tx).await?.rows_affected()
    } else {
        sqlx::query("INSERT INTO generic_records(table_id,record_key,body) VALUES (?,?,?)")
            .bind(TABLE).bind(KEY).bind(value.to_string()).execute(&mut *tx).await?.rows_affected()
    };
    if changed != 1 { return Err(StoreError::Message("switch_conflict".into())); }
    tx.commit().await?;
    Ok(value)
}
