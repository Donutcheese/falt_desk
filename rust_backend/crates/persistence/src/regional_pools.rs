//! 按 `database_id` 持有有界业务连接池。管理库与地区库的职责在这里分开。

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Instant;

use std::sync::Mutex;

use crate::database_provisioning;
use crate::{ProvisionConfig, Store, StoreResult};
use sqlx::Row;

#[derive(Clone)]
pub struct RegionalPoolRegistry {
    inner: Arc<Mutex<PoolInner>>,
    management: Store,
    init_url: Option<String>,
    max_pools: usize,
    connections_per_pool: u32,
}

struct PoolInner {
    entries: HashMap<String, PoolEntry>,
}

struct PoolEntry {
    revision: i64,
    /// `None` 表示槽位已预留、连接尚未打开。预留期间占用名额，避免并发首次打开冲破上限。
    store: Option<Store>,
    used: Instant,
    inflight: Arc<AtomicUsize>,
}

/// 一次借出的业务库。最后一个持有者释放后，池才允许回收该条目。
pub struct StoreLease {
    pub store: Store,
    inflight: Option<Arc<AtomicUsize>>,
}

impl Drop for StoreLease {
    fn drop(&mut self) {
        if let Some(inflight) = &self.inflight {
            inflight.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

impl std::ops::Deref for StoreLease {
    type Target = Store;

    fn deref(&self) -> &Self::Target {
        &self.store
    }
}

#[derive(Clone)]
pub struct PoolTarget {
    pub database_id: String,
    pub config_revision: i64,
    pub database_name: String,
    pub use_management: bool,
}

struct OpenReservation {
    inner: Arc<Mutex<PoolInner>>,
    database_id: String,
    inflight: Arc<AtomicUsize>,
    armed: bool,
}

impl Drop for OpenReservation {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let mut guard = lock_pools(&self.inner);
        let remove = guard.entries.get(&self.database_id).is_some_and(|entry| {
            entry.store.is_none() && Arc::ptr_eq(&entry.inflight, &self.inflight)
        });
        if remove {
            guard.entries.remove(&self.database_id);
        }
    }
}

fn lock_pools(inner: &Mutex<PoolInner>) -> std::sync::MutexGuard<'_, PoolInner> {
    inner.lock().unwrap_or_else(|poison| poison.into_inner())
}

impl RegionalPoolRegistry {
    pub fn new(management: Store, config: ProvisionConfig) -> Self {
        let max_pools = std::env::var("FAULT_PLATFORM_REGIONAL_MAX_POOLS")
            .ok()
            .and_then(|value| value.parse::<usize>().ok())
            .filter(|value| (1..=32).contains(value))
            .unwrap_or(8);
        let connections_per_pool = std::env::var("FAULT_PLATFORM_REGIONAL_POOL_CONNECTIONS")
            .ok()
            .and_then(|value| value.parse::<u32>().ok())
            .filter(|value| (1..=16).contains(value))
            .unwrap_or(4);
        Self::with_limits(management, config, max_pools, connections_per_pool)
    }

    pub fn with_limits(
        management: Store,
        config: ProvisionConfig,
        max_pools: usize,
        connections_per_pool: u32,
    ) -> Self {
        Self {
            inner: Arc::new(Mutex::new(PoolInner {
                entries: HashMap::new(),
            })),
            management,
            init_url: config.init_url,
            max_pools: max_pools.clamp(1, 32),
            connections_per_pool: connections_per_pool.clamp(1, 16),
        }
    }

    pub fn management(&self) -> Store {
        self.management.clone()
    }

    pub fn inflight_of(&self, database_id: &str) -> usize {
        let guard = lock_pools(&self.inner);
        guard
            .entries
            .get(database_id)
            .map(|entry| entry.inflight.load(Ordering::Acquire))
            .unwrap_or(0)
    }

    pub fn management_lease(&self) -> StoreLease {
        StoreLease {
            store: self.management.clone(),
            inflight: None,
        }
    }

    pub async fn checkout(&self, target: PoolTarget) -> Result<StoreLease, String> {
        if target.use_management {
            return Ok(self.management_lease());
        }
        let mut reservation = {
            let mut guard = lock_pools(&self.inner);
            if let Some(entry) = guard.entries.get_mut(&target.database_id) {
                if entry.store.is_none() {
                    return Err("地区连接正在建立，不能并发重复打开".into());
                }
                if entry.revision != target.config_revision {
                    if entry.inflight.load(Ordering::Acquire) > 0 {
                        return Err("地区配置已变化，在途连接尚未释放，拒绝沿用旧池".into());
                    }
                    guard.entries.remove(&target.database_id);
                } else {
                    entry.used = Instant::now();
                    entry.inflight.fetch_add(1, Ordering::AcqRel);
                    let store = entry
                        .store
                        .clone()
                        .ok_or_else(|| "地区连接尚未打开".to_string())?;
                    return Ok(StoreLease {
                        store,
                        inflight: Some(entry.inflight.clone()),
                    });
                }
            }
            self.evict_idle(&mut guard);
            if guard.entries.len() >= self.max_pools {
                return Err("地区连接池已满，且现有连接仍在使用".into());
            }
            let inflight = Arc::new(AtomicUsize::new(1));
            guard.entries.insert(
                target.database_id.clone(),
                PoolEntry {
                    revision: target.config_revision,
                    store: None,
                    used: Instant::now(),
                    inflight: inflight.clone(),
                },
            );
            OpenReservation {
                inner: self.inner.clone(),
                database_id: target.database_id.clone(),
                inflight,
                armed: true,
            }
        };
        tokio::task::yield_now().await;
        match self.open(&target).await {
            Ok(store) => {
                let mut guard = lock_pools(&self.inner);
                if let Some(entry) = guard.entries.get_mut(&target.database_id) {
                    if entry.store.is_none() && entry.revision == target.config_revision {
                        entry.store = Some(store.clone());
                        entry.used = Instant::now();
                        reservation.armed = false;
                        return Ok(StoreLease {
                            store,
                            inflight: Some(reservation.inflight.clone()),
                        });
                    }
                }
                Err("地区连接池预留已失效".into())
            }
            Err(error) => Err(error),
        }
    }

    fn evict_idle(&self, guard: &mut PoolInner) {
        if guard.entries.len() < self.max_pools {
            return;
        }
        let victim = guard
            .entries
            .iter()
            .filter(|(_, entry)| entry.inflight.load(Ordering::Acquire) == 0)
            .min_by_key(|(_, entry)| entry.used)
            .map(|(id, _)| id.clone());
        if let Some(id) = victim {
            guard.entries.remove(&id);
        }
    }

    async fn open(&self, target: &PoolTarget) -> Result<Store, String> {
        let name = target.database_name.as_str();
        if let Some(init_url) = self.init_url.as_deref() {
            if database_provisioning::is_safe_identifier(name) {
                let url = database_provisioning::rewrite_database(init_url, name)
                    .map_err(|error| error.message.to_string())?;
                return Store::connect_mariadb_with_limit(&url, false, self.connections_per_pool)
                    .await
                    .map_err(|error| error.to_string());
            }
        }
        if name.contains('\\') || name.contains('/') || name.ends_with(".sqlite") {
            return Store::connect(std::path::Path::new(name))
                .await
                .map_err(|error| error.to_string());
        }
        Err("地区库名不能在缺少服务器配置时当作 SQLite 文件打开".into())
    }
}

pub struct RegionRef {
    pub target: PoolTarget,
    pub state: String,
}

pub async fn read_region(store: &Store, database_id: &str) -> StoreResult<Option<RegionRef>> {
    let row = sqlx::query(
        "SELECT database_id, database_name, state, config_revision, origin FROM regional_databases WHERE database_id = ?",
    )
    .bind(database_id)
    .fetch_optional(&store.pool)
    .await?;
    map_region(row)
}

pub async fn read_default_region(store: &Store) -> StoreResult<Option<RegionRef>> {
    let row = sqlx::query(
        "SELECT database_id, database_name, state, config_revision, origin FROM regional_databases WHERE is_default = 1",
    )
    .fetch_optional(&store.pool)
    .await?;
    map_region(row)
}

pub async fn list_ready_regions(store: &Store) -> StoreResult<Vec<RegionRef>> {
    let rows = sqlx::query(
        "SELECT database_id, database_name, state, config_revision, origin FROM regional_databases WHERE state = 'ready' ORDER BY database_id",
    )
    .fetch_all(&store.pool)
    .await?;
    let mut regions = Vec::with_capacity(rows.len());
    for row in rows {
        if let Some(region) = map_region(Some(row))? {
            regions.push(region);
        }
    }
    Ok(regions)
}

pub async fn count_ready_regions(store: &Store) -> StoreResult<i64> {
    let row = sqlx::query("SELECT COUNT(*) AS n FROM regional_databases WHERE state = 'ready'")
        .fetch_one(&store.pool)
        .await?;
    Ok(row.try_get("n")?)
}

fn map_region(row: Option<sqlx::any::AnyRow>) -> StoreResult<Option<RegionRef>> {
    let Some(row) = row else {
        return Ok(None);
    };
    let origin: String = row.try_get("origin")?;
    let state: String = row.try_get("state")?;
    Ok(Some(RegionRef {
        state,
        target: PoolTarget {
            database_id: row.try_get("database_id")?,
            database_name: row.try_get("database_name")?,
            config_revision: row.try_get("config_revision")?,
            use_management: origin == "registered_existing",
        },
    }))
}
