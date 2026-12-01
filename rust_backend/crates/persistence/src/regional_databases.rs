//! 地区数据库注册与状态机。
//!
//! 管理库保存登记、任务和授权。物理建库只针对服务端生成的标识；
//! 删除注册不删除物理库，默认地区不能移除，失败后不执行 DROP。

use chrono::Utc;
use domain::Principal;
use serde_json::{json, Value};
use sqlx::Row;

use crate::database_provisioning::{
    self, claim_owner, create_physical_database, database_exists, inspect_structure, migrate_owned,
    read_owner, url_host_port, Purpose, ProvisionFailure,
};
use crate::{read_optional_text, read_text, Store, StoreError, StoreResult};

#[derive(Clone)]
pub struct ProvisionConfig {
    pub server_profile_id: String,
    pub display_name: String,
    pub host_label: String,
    pub port: u16,
    pub init_credential_ref: String,
    pub business_credential_ref: String,
    pub init_url_path: String,
    pub business_url_path: String,
    pub init_url: Option<String>,
    pub business_url: Option<String>,
    /// 显式配置了业务连接文件，但文件不存在、读失败或内容为空。此时不得回落到初始化账号。
    pub business_explicit_invalid: bool,
}

impl ProvisionConfig {
    pub fn unavailable() -> Self {
        Self {
            server_profile_id: "configured-server".into(),
            display_name: "未配置数据库服务器".into(),
            host_label: "未配置".into(),
            port: 0,
            init_credential_ref: "FAULT_PLATFORM_REGIONAL_INIT_URL_FILE".into(),
            business_credential_ref: "FAULT_PLATFORM_REGIONAL_BUSINESS_URL_FILE".into(),
            init_url_path: String::new(),
            business_url_path: String::new(),
            init_url: None,
            business_url: None,
            business_explicit_invalid: false,
        }
    }

    pub fn for_urls(init_url: Option<String>, business_url: Option<String>) -> Self {
        let mut config = Self::unavailable();
        config.display_name = "测试建库服务器".into();
        if let Some(url) = init_url.as_deref() {
            if let Some((host, port)) = url_host_port(url) {
                config.host_label = host;
                config.port = port;
            }
        }
        config.init_url = init_url;
        config.business_url = business_url;
        config
    }

    pub fn from_env() -> Self {
        let mut config = Self::unavailable();
        config.display_name = std::env::var("FAULT_PLATFORM_REGIONAL_SERVER_LABEL")
            .unwrap_or_else(|_| "已登记数据库服务器".into());
        config.init_url_path =
            std::env::var("FAULT_PLATFORM_REGIONAL_INIT_URL_FILE").unwrap_or_default();
        config.business_url_path =
            std::env::var("FAULT_PLATFORM_REGIONAL_BUSINESS_URL_FILE").unwrap_or_default();
        config.reload()
    }

    pub fn reload(mut self) -> Self {
        if !self.init_url_path.is_empty() {
            self.init_url = read_secret_file(&self.init_url_path);
        }
        if !self.business_url_path.is_empty() {
            match read_secret_file(&self.business_url_path) {
                Some(url) => {
                    self.business_url = Some(url);
                    self.business_explicit_invalid = false;
                }
                None => {
                    self.business_url = None;
                    self.business_explicit_invalid = true;
                }
            }
        }
        if let Some(url) = self.init_url.as_deref() {
            if let Some((host, port)) = url_host_port(url) {
                self.host_label = host;
                self.port = port;
            }
        }
        self
    }
}

fn read_secret_file(path: &str) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let line = text.lines().next()?.trim();
    if line.is_empty() {
        None
    } else {
        Some(line.to_string())
    }
}

#[derive(Debug, Clone)]
pub struct CreateRegion {
    pub code: String,
    pub name: String,
    pub purpose: Purpose,
}

#[derive(Debug)]
pub struct Mutation {
    pub replay: bool,
    pub body: Value,
}

#[derive(Debug, thiserror::Error)]
pub enum RegionalError {
    #[error("{message}")]
    Rejected {
        http: &'static str,
        code: &'static str,
        message: String,
    },
    #[error(transparent)]
    Store(#[from] StoreError),
}

impl From<sqlx::Error> for RegionalError {
    fn from(error: sqlx::Error) -> Self {
        Self::Store(StoreError::from(error))
    }
}

impl RegionalError {
    pub fn rejected(http: &'static str, code: &'static str, message: impl Into<String>) -> Self {
        Self::Rejected {
            http,
            code,
            message: message.into(),
        }
    }

    pub fn http_class(&self) -> &'static str {
        match self {
            Self::Rejected { http, .. } => http,
            Self::Store(_) => "store",
        }
    }

    pub fn code(&self) -> &str {
        match self {
            Self::Rejected { code, .. } => code,
            Self::Store(_) => "store",
        }
    }
}

struct RegionRow {
    database_id: String,
    code: String,
    name: String,
    server_profile_id: String,
    database_name: String,
    state: String,
    config_revision: i64,
    is_default: bool,
    origin: String,
    failure_code: Option<String>,
    failure_message: Option<String>,
    schema_revision: Option<String>,
    created_at: String,
    updated_at: String,
}

#[derive(Clone)]
pub struct RegionalDatabaseService {
    store: Store,
    config: ProvisionConfig,
}

impl RegionalDatabaseService {
    pub fn new(store: Store, config: ProvisionConfig) -> Self {
        Self { store, config }
    }

    pub async fn ensure_compat_default(&self) -> Result<Value, RegionalError> {
        self.ensure_profile().await?;
        if let Some(row) = self.default_row().await? {
            return Ok(self.row_json(&row, None));
        }
        let database_name = self.current_database_name().await?;
        let revision = self.store.schema_revision().await.ok();
        let ready = revision.as_deref() == Some(domain::SCHEMA_REVISION);
        let now = now();
        let database_id = uuid::Uuid::new_v4().to_string();
        let inserted = sqlx::query(
            "INSERT INTO regional_databases(database_id, code, name, server_profile_id, database_name, state, config_revision, is_default, origin, failure_code, failure_message, schema_revision, request_hash, idempotency_key, created_at, updated_at) \
             VALUES (?, 'ningxia', '宁夏', ?, ?, ?, 1, 1, 'registered_existing', NULL, NULL, ?, NULL, NULL, ?, ?)",
        )
        .bind(&database_id)
        .bind(&self.config.server_profile_id)
        .bind(&database_name)
        .bind(if ready { "ready" } else { "failed" })
        .bind(revision.as_deref())
        .bind(&now)
        .bind(&now)
        .execute(&self.store.pool)
        .await;
        if let Err(error) = inserted {
            let text = error.to_string().to_ascii_lowercase();
            if text.contains("unique") || text.contains("duplicate") {
                if let Some(row) = self.default_row().await? {
                    return Ok(self.row_json(&row, None));
                }
            }
            return Err(error.into());
        }
        let _ = self.store.append_audit(
            "system",
            "system",
            "database.register_default",
            "regional_database",
            &database_id,
            "success",
            "登记现有库为兼容默认地区，不重建数据",
        ).await;
        self.row_value(&database_id).await
    }

    pub async fn list(&self, principal: &Principal) -> Result<Value, RegionalError> {
        self.ensure_compat_default().await?;
        let rows = if principal.allows("databases.manage") {
            self.all_rows().await?
        } else {
            self.rows_for_subject(&principal.subject).await?
        };
        let items: Vec<Value> = rows.iter().map(|row| self.row_json(row, None)).collect();
        Ok(json!({
            "items": items,
            "total": rows.len(),
            "server_profile": self.profile_json(),
        }))
    }

    pub async fn get(&self, database_id: &str, principal: &Principal) -> Result<Value, RegionalError> {
        self.ensure_visible(database_id, principal).await?;
        self.row_value(database_id).await
    }

    pub async fn create(
        &self,
        request: CreateRegion,
        principal: &Principal,
        idempotency_key: &str,
    ) -> Result<Mutation, RegionalError> {
        self.validate_create(&request, idempotency_key)?;
        self.ensure_compat_default().await?;
        let request_hash = request_fingerprint(&request, &self.config.server_profile_id);
        if let Some(existing) = self.find_idempotency(idempotency_key).await? {
            return self.replay(existing, &request_hash).await;
        }
        let database_id = uuid::Uuid::new_v4().to_string();
        let task_id = uuid::Uuid::new_v4().to_string();
        let database_name = database_provisioning::generate_database_name(request.purpose);
        let now = now();
        let inserted = self
            .insert_region(&NewRegion {
                database_id: &database_id,
                task_id: &task_id,
                request: &request,
                database_name: &database_name,
                request_hash: &request_hash,
                idempotency_key,
                subject: &principal.subject,
                now: &now,
            })
            .await;
        if let Err(error) = inserted {
            return self.map_insert_conflict(error, idempotency_key, &request_hash).await;
        }
        let _ = self.store.append_audit(
            &principal.subject,
            &principal.subject,
            "database.create",
            "regional_database",
            &database_id,
            "accepted",
            &format!("登记地区 {}，物理库 {}", request.code, database_name),
        ).await;
        self.enqueue_drive(database_id.clone(), task_id.clone());
        let body = self.payload(&database_id, &task_id).await?;
        Ok(Mutation { replay: false, body })
    }

    pub async fn patch(
        &self,
        database_id: &str,
        expected_revision: i64,
        name: Option<&str>,
        disabled: Option<bool>,
        principal: &Principal,
    ) -> Result<Value, RegionalError> {
        let row = self.must_row(database_id).await?;
        if row.config_revision != expected_revision {
            return Err(RegionalError::rejected(
                "conflict",
                "revision_conflict",
                "配置版本已变化，拒绝覆盖",
            ));
        }
        if let Some(name) = name {
            if !database_provisioning::validate_display_name(name) {
                return Err(RegionalError::rejected(
                    "invalid",
                    "invalid_name",
                    "地区名称需为 1 到 64 个非控制字符",
                ));
            }
        }
        if disabled == Some(true) && row.is_default {
            return Err(RegionalError::rejected(
                "conflict",
                "default_database",
                "兼容默认地区不能直接停用",
            ));
        }
        let next_state = match disabled {
            Some(true) => Some("disabled"),
            Some(false) if row.state == "disabled" => Some("failed"),
            _ => None,
        };
        let failure_code = if disabled == Some(false) && row.state == "disabled" {
            Some("reenabled_pending_check")
        } else {
            None
        };
        let updated = sqlx::query(
            "UPDATE regional_databases SET name = COALESCE(?, name), state = COALESCE(?, state), failure_code = COALESCE(?, failure_code), failure_message = CASE WHEN ? IS NULL THEN failure_message ELSE ? END, config_revision = config_revision + 1, updated_at = ? WHERE database_id = ? AND config_revision = ?",
        )
        .bind(name)
        .bind(next_state)
        .bind(failure_code)
        .bind(failure_code)
        .bind(failure_code.map(|_| "已重新启用，需重新检查后才能可用"))
        .bind(now())
        .bind(database_id)
        .bind(expected_revision)
        .execute(&self.store.pool)
        .await?;
        if updated.rows_affected() == 0 {
            return Err(RegionalError::rejected(
                "conflict",
                "revision_conflict",
                "配置版本已变化，拒绝覆盖",
            ));
        }
        let _ = self.store.append_audit(
            &principal.subject,
            &principal.subject,
            "database.patch",
            "regional_database",
            database_id,
            "success",
            "更新地区显示信息或停用状态",
        ).await;
        self.row_value(database_id).await
    }

    pub async fn check(&self, database_id: &str) -> Result<Value, RegionalError> {
        let row = self.must_row(database_id).await?;
        if row.origin == "registered_existing" {
            return self.check_registered(&row).await;
        }
        let Some(init_url) = self.config.init_url.clone() else {
            let failure = ProvisionFailure::new("server_profile_unavailable", "未配置建库服务器，不能标记为可用");
            self.fail(&row.database_id, None, "check", &failure).await?;
            return self.check_body(&row.database_id, Vec::new(), false, false, false).await;
        };
        self.finish_checks(&init_url, &row, None, row.state != "disabled", "").await
    }

    pub async fn initialize(
        &self,
        database_id: &str,
        expected_revision: i64,
        principal: &Principal,
    ) -> Result<Value, RegionalError> {
        let row = self.must_row(database_id).await?;
        if row.origin != "provisioned" {
            return Err(RegionalError::rejected(
                "conflict",
                "registered_existing",
                "已登记的现有库不能被初始化流程接管",
            ));
        }
        if row.config_revision != expected_revision {
            return Err(RegionalError::rejected(
                "conflict",
                "revision_conflict",
                "配置版本已变化，拒绝初始化",
            ));
        }
        if row.state == "disabled" {
            return Err(RegionalError::rejected(
                "busy",
                "invalid_state",
                "当前状态不允许初始化",
            ));
        }
        if matches!(row.state.as_str(), "creating" | "initializing") {
            if self.lease_is_active(database_id).await? {
                return Err(RegionalError::rejected(
                    "busy",
                    "database_busy",
                    "创建或初始化仍在进行",
                ));
            }
            self.bind_open_task(database_id).await?;
            let task_id = self.bound_task_id(database_id).await?;
            let Some(token) = self.claim_task(&task_id).await? else {
                return Err(RegionalError::rejected(
                    "busy",
                    "database_busy",
                    "创建或初始化仍在进行",
                ));
            };
            let _ = self.store.append_audit(
                &principal.subject,
                &principal.subject,
                "database.initialize",
                "regional_database",
                database_id,
                "accepted",
                "继续被中断的建库任务",
            ).await;
            return self.clone().drive_claimed(database_id.to_string(), task_id, token).await;
        }
        let Some((task_id, token)) = self.begin_active_task(database_id, expected_revision).await? else {
            return Err(RegionalError::rejected(
                "busy",
                "database_busy",
                "该地区已有活动任务",
            ));
        };
        let _ = self.store.append_audit(
            &principal.subject,
            &principal.subject,
            "database.initialize",
            "regional_database",
            database_id,
            "accepted",
            "继续初始化已登记的物理库",
        ).await;
        self.clone().drive_claimed(database_id.to_string(), task_id, token).await
    }

    pub async fn unregister(&self, database_id: &str, principal: &Principal) -> Result<Value, RegionalError> {
        let row = self.must_row(database_id).await?;
        if row.state == "dropping" {
            return Err(RegionalError::rejected(
                "conflict",
                "drop_busy",
                "物理删除尚未结束，不能移除登记",
            ));
        }
        if row.is_default {
            return Err(RegionalError::rejected(
                "conflict",
                "default_database",
                "兼容默认地区不能移除注册",
            ));
        }
        if matches!(row.state.as_str(), "creating" | "initializing") && self.lease_is_active(database_id).await? {
            return Err(RegionalError::rejected(
                "busy",
                "database_busy",
                "创建或初始化尚未结束，不能移除注册",
            ));
        }
        let mut tx = self.store.pool.begin().await?;
        sqlx::query("DELETE FROM regional_database_grants WHERE database_id = ?")
            .bind(database_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM regional_provision_steps WHERE database_id = ?")
            .bind(database_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM regional_database_tasks WHERE database_id = ?")
            .bind(database_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM regional_databases WHERE database_id = ?")
            .bind(database_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        let _ = self.store.append_audit(
            &principal.subject,
            &principal.subject,
            "database.unregister",
            "regional_database",
            database_id,
            "success",
            &format!("只移除注册，物理库 {} 保留", row.database_name),
        ).await;
        Ok(json!({
            "removed": true,
            "database_id": database_id,
            "database_name": row.database_name,
            "physical_database_retained": true,
        }))
    }

    pub async fn drop_preview(&self, database_id: &str, inflight: usize) -> Result<Value, RegionalError> {
        let row = self.must_row(database_id).await?;
        let report = self.drop_report(&row, inflight).await?;
        Ok(report)
    }

    pub async fn drop_physical<F: FnMut() -> usize>(
        &self,
        database_id: &str,
        database_name: &str,
        config_revision: i64,
        mut inflight: F,
        principal: &Principal,
    ) -> Result<Value, RegionalError> {
        let row = self.must_row(database_id).await?;
        if database_name != row.database_name || config_revision != row.config_revision {
            return Err(RegionalError::rejected(
                "conflict",
                "confirm_mismatch",
                "确认信息与当前地区登记不一致，已拒绝删除",
            ));
        }
        if row.state == "dropping" {
            return Err(RegionalError::rejected(
                "conflict",
                "drop_busy",
                "删除仍由持有租约的执行者进行，或等待过期后的恢复，登记保持不变",
            ));
        }
        if self.config.init_url.is_none() {
            return Err(RegionalError::rejected(
                "conflict",
                "drop_unavailable",
                "当前进程没有物理删除能力，登记保持不变",
            ));
        }
        let report = self.drop_report(&row, inflight()).await?;
        if report["allowed"] != true {
            return Err(RegionalError::rejected(
                "conflict",
                "drop_blocked",
                "物理删除预检查未通过，登记保持不变",
            ));
        }
        let stamp = Utc::now().to_rfc3339();
        let task_id = uuid::Uuid::new_v4().to_string();
        let token = uuid::Uuid::new_v4().simple().to_string();
        let lease_until = drop_lease_until();
        let mut tx = self.store.pool.begin().await?;
        sqlx::query(
            "INSERT INTO regional_database_tasks(task_id, database_id, kind, state, idempotency_key, step, detail_code, detail_message, lease_until, lease_token, created_at, updated_at) VALUES (?, ?, 'physical_drop', 'running', NULL, 'armed', NULL, ?, ?, ?, ?, ?)",
        )
        .bind(&task_id)
        .bind(database_id)
        .bind(&row.state)
        .bind(&lease_until)
        .bind(&token)
        .bind(&stamp)
        .bind(&stamp)
        .execute(&mut *tx)
        .await?;
        let armed = sqlx::query(
            "UPDATE regional_databases SET state = 'dropping', active_task_id = ?, updated_at = ? WHERE database_id = ? AND config_revision = ? AND state IN ('ready', 'failed') AND active_task_id IS NULL",
        )
        .bind(&task_id)
        .bind(&stamp)
        .bind(database_id)
        .bind(config_revision)
        .execute(&mut *tx)
        .await?;
        if armed.rows_affected() != 1 {
            tx.rollback().await?;
            return Err(RegionalError::rejected(
                "conflict",
                "drop_busy",
                "没能独占该地区，删除未开始，登记保持不变",
            ));
        }
        tx.commit().await?;
        if self.renew_drop(database_id, &token).await.is_err() {
            return Err(RegionalError::rejected(
                "conflict",
                "drop_lost",
                "删除租约已失效，本执行者不能继续",
            ));
        }
        let armed_row = self.must_row(database_id).await?;
        let again = match self.drop_report(&armed_row, inflight()).await {
            Ok(report) => report,
            Err(error) => {
                let _ = self.abort_drop(database_id, &token).await;
                return Err(error);
            }
        };
        if again["allowed"] != true {
            self.abort_drop(database_id, &token).await?;
            return Err(RegionalError::rejected(
                "conflict",
                "drop_blocked",
                "独占之后依赖仍在，已退出删除状态并保留登记",
            ));
        }
        if self.renew_drop(database_id, &token).await.is_err() {
            return Err(RegionalError::rejected(
                "conflict",
                "drop_lost",
                "删除租约已失效，本执行者不能发起物理删除",
            ));
        }
        if let Err(error) = database_provisioning::drop_physical_database(
            self.config.init_url.as_deref().unwrap_or(""),
            &armed_row.database_name,
        )
        .await
        {
            let missing = error.message.contains("Unknown database") || error.message.contains("doesn't exist");
            if !missing {
                let _ = self.abort_drop(database_id, &token).await;
                return Err(RegionalError::rejected("invalid", error.code, error.message));
            }
        }
        if self.renew_drop(database_id, &token).await.is_err() {
            return Err(RegionalError::rejected(
                "conflict",
                "drop_lost",
                "删除租约已失效，本执行者不能注销登记",
            ));
        }
        self.mark_drop_step(database_id, &token, "dropped").await?;
        self.finish_owned_drop(database_id, &token, principal).await?;
        Ok(json!({
            "removed": true,
            "physical_database_dropped": true,
            "database_id": database_id,
            "database_name": armed_row.database_name,
            "unregister_only": false,
        }))
    }

    async fn renew_drop(&self, database_id: &str, token: &str) -> Result<(), RegionalError> {
        let stamp = Utc::now().to_rfc3339();
        let updated = sqlx::query(
            "UPDATE regional_database_tasks SET lease_until = ?, updated_at = ? WHERE database_id = ? AND kind = 'physical_drop' AND state = 'running' AND lease_token = ?",
        )
        .bind(drop_lease_until())
        .bind(&stamp)
        .bind(database_id)
        .bind(token)
        .execute(&self.store.pool)
        .await?;
        if updated.rows_affected() != 1 {
            return Err(RegionalError::rejected(
                "conflict",
                "drop_lost",
                "删除租约已失效",
            ));
        }
        Ok(())
    }

    async fn abort_drop(&self, database_id: &str, token: &str) -> Result<(), RegionalError> {
        let prior = self.prior_drop_state_for_token(database_id, token).await?;
        let Some(prior) = prior else {
            return Err(RegionalError::rejected(
                "conflict",
                "drop_lost",
                "删除租约已失效，不能退出删除状态",
            ));
        };
        self.restore_drop_state(database_id, &prior, Some(token)).await
    }

    async fn prior_drop_state_for_token(&self, database_id: &str, token: &str) -> Result<Option<String>, RegionalError> {
        let row = sqlx::query(
            "SELECT detail_message FROM regional_database_tasks WHERE database_id = ? AND kind = 'physical_drop' AND state = 'running' AND lease_token = ?",
        )
        .bind(database_id)
        .bind(token)
        .fetch_optional(&self.store.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let prior = read_optional_text(&row, "detail_message")?;
        Ok(Some(match prior.as_deref() {
            Some("ready") => "ready".to_string(),
            _ => "failed".to_string(),
        }))
    }

    async fn restore_drop_state(&self, database_id: &str, prior: &str, token: Option<&str>) -> Result<(), RegionalError> {
        let prior = if prior == "ready" { "ready" } else { "failed" };
        let stamp = Utc::now().to_rfc3339();
        if let Some(token) = token {
            let cancelled = sqlx::query(
                "UPDATE regional_database_tasks SET state = 'cancelled', updated_at = ? WHERE database_id = ? AND kind = 'physical_drop' AND state = 'running' AND lease_token = ?",
            )
            .bind(&stamp)
            .bind(database_id)
            .bind(token)
            .execute(&self.store.pool)
            .await?;
            if cancelled.rows_affected() != 1 {
                return Err(RegionalError::rejected("conflict", "drop_lost", "删除租约已失效，不能改登记状态"));
            }
        }
        sqlx::query(
            "UPDATE regional_databases SET state = ?, active_task_id = NULL, failure_code = CASE WHEN ? = 'failed' AND failure_code IS NULL THEN 'drop_interrupted' ELSE failure_code END, updated_at = ? WHERE database_id = ? AND state = 'dropping'",
        )
        .bind(prior)
        .bind(prior)
        .bind(&stamp)
        .bind(database_id)
        .execute(&self.store.pool)
        .await?;
        Ok(())
    }

    async fn release_drop_claim(&self, task_id: &str, token: &str, observed_lease: Option<&str>) -> Result<(), RegionalError> {
        sqlx::query(
            "UPDATE regional_database_tasks SET lease_token = NULL, lease_until = ?, updated_at = ? WHERE task_id = ? AND kind = 'physical_drop' AND state = 'running' AND lease_token = ?",
        )
        .bind(observed_lease)
        .bind(Utc::now().to_rfc3339())
        .bind(task_id)
        .bind(token)
        .execute(&self.store.pool)
        .await?;
        Ok(())
    }

    async fn finish_owned_drop(&self, database_id: &str, token: &str, principal: &Principal) -> Result<(), RegionalError> {
        let row = self.must_row(database_id).await?;
        let stamp = Utc::now().to_rfc3339();
        let mut tx = self.store.pool.begin().await?;
        let owned = sqlx::query(
            "UPDATE regional_database_tasks SET state = 'cancelled', updated_at = ? WHERE database_id = ? AND kind = 'physical_drop' AND state = 'running' AND lease_token = ?",
        )
        .bind(&stamp)
        .bind(database_id)
        .bind(token)
        .execute(&mut *tx)
        .await?;
        if owned.rows_affected() != 1 {
            tx.rollback().await?;
            return Err(RegionalError::rejected(
                "conflict",
                "drop_lost",
                "删除租约已失效，本执行者不能注销登记",
            ));
        }
        sqlx::query("DELETE FROM regional_database_grants WHERE database_id = ?")
            .bind(database_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM regional_provision_steps WHERE database_id = ?")
            .bind(database_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM regional_database_tasks WHERE database_id = ?")
            .bind(database_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM regional_databases WHERE database_id = ?")
            .bind(database_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        let _ = self.store.append_audit(
            &principal.subject,
            &principal.subject,
            "database.unregister",
            "regional_database",
            database_id,
            "success",
            &format!("物理库 {} 已删除，登记一并移除", row.database_name),
        ).await;
        Ok(())
    }

    async fn mark_drop_step(&self, database_id: &str, token: &str, step: &str) -> Result<(), RegionalError> {
        let stamp = Utc::now().to_rfc3339();
        let updated = sqlx::query(
            "UPDATE regional_database_tasks SET step = ?, updated_at = ? WHERE database_id = ? AND kind = 'physical_drop' AND state = 'running' AND lease_token = ?",
        )
        .bind(step)
        .bind(&stamp)
        .bind(database_id)
        .bind(token)
        .execute(&self.store.pool)
        .await?;
        if updated.rows_affected() != 1 {
            return Err(RegionalError::rejected("conflict", "drop_lost", "删除租约已失效，不能推进阶段"));
        }
        Ok(())
    }

    pub async fn reconcile_dropping(&self) -> Result<usize, RegionalError> {
        let rows = sqlx::query("SELECT database_id FROM regional_databases WHERE state = 'dropping'")
            .fetch_all(&self.store.pool)
            .await?;
        let mut reconciled = 0usize;
        let now = Utc::now().to_rfc3339();
        for row in rows {
            let database_id = read_text(&row, "database_id")?;
            let task = sqlx::query(
                "SELECT task_id, lease_until FROM regional_database_tasks WHERE database_id = ? AND kind = 'physical_drop' AND state = 'running' ORDER BY updated_at DESC LIMIT 1",
            )
            .bind(&database_id)
            .fetch_optional(&self.store.pool)
            .await?;
            let Some(task) = task else {
                self.restore_drop_state(&database_id, "failed", None).await?;
                reconciled += 1;
                continue;
            };
            let lease_until: Option<String> = task.try_get("lease_until")?;
            if physical_drop_lease_active(lease_until.as_deref(), Utc::now()) {
                continue;
            }
            let task_id: String = task.try_get("task_id")?;
            let token = uuid::Uuid::new_v4().simple().to_string();
            let claimed = sqlx::query(
                "UPDATE regional_database_tasks SET lease_token = ?, lease_until = ?, updated_at = ? WHERE task_id = ? AND kind = 'physical_drop' AND state = 'running' AND ((lease_until IS NULL AND ? IS NULL) OR lease_until = ?)",
            )
            .bind(&token)
            .bind(drop_lease_until())
            .bind(&now)
            .bind(&task_id)
            .bind(&lease_until)
            .bind(&lease_until)
            .execute(&self.store.pool)
            .await?;
            if claimed.rows_affected() != 1 {
                continue;
            }
            let current = self.must_row(&database_id).await?;
            let exists = match self.config.init_url.as_deref() {
                Some(url) => match database_provisioning::database_exists(url, &current.database_name).await {
                    Ok(exists) => exists,
                    Err(_) => {
                        let _ = self.release_drop_claim(&task_id, &token, lease_until.as_deref()).await;
                        continue;
                    }
                },
                None => true,
            };
            if exists {
                self.abort_drop(&database_id, &token).await?;
            } else {
                self.finish_owned_drop(&database_id, &token, &crate::legacy_principal("system")).await?;
            }
            reconciled += 1;
        }
        Ok(reconciled)
    }

    async fn drop_report(&self, row: &RegionRow, inflight: usize) -> Result<Value, RegionalError> {
        let blockers = self.drop_blockers(row, inflight).await?;
        let backup = self.backup_facts(&row.database_id, &row.database_name).await?;
        Ok(json!({
            "action": "physical_drop_preview",
            "unregister_only": false,
            "database_id": row.database_id,
            "database_name": row.database_name,
            "config_revision": row.config_revision,
            "allowed": blockers.is_empty(),
            "blockers": blockers,
            "backup": backup,
            "backup_covers_regional_registration": false,
        }))
    }

    async fn backup_facts(&self, database_id: &str, database_name: &str) -> Result<Value, RegionalError> {
        let row = sqlx::query("SELECT id, created_at, note, path, digest FROM backups ORDER BY created_at DESC LIMIT 1")
            .fetch_optional(&self.store.pool)
            .await?;
        let latest = match row {
            Some(row) => json!({
                "id": read_text(&row, "id")?,
                "created_at": read_text(&row, "created_at")?,
                "note": read_text(&row, "note")?,
                "path": read_text(&row, "path")?,
                "digest_present": !read_text(&row, "digest")?.is_empty(),
            }),
            None => Value::Null,
        };
        let _ = database_id;
        Ok(json!({
            "allowlist": crate::maintenance::BACKUP_ALLOWLIST,
            "covers_regional_registration": false,
            "covers_database": false,
            "latest": latest,
            "recovery_point": if database_name.starts_with("fl_test_") {
                "disposable_acceptance_database"
            } else {
                "capability_missing"
            },
        }))
    }

    async fn drop_blockers(&self, row: &RegionRow, inflight: usize) -> Result<Vec<Value>, RegionalError> {
        let mut blockers = Vec::new();
        if row.is_default || row.origin == "registered_existing" {
            blockers.push(json!({"code": "default_database", "message": "默认地区和已有生产登记不能物理删除"}));
        }
        if row.database_name == "cepri_data" || row.database_name == "cepri_test"
            || !database_provisioning::is_generated_database_name(&row.database_name)
        {
            blockers.push(json!({"code": "protected_database", "message": "该库名不在可删除的平台生成库范围内"}));
        }
        if self.config.init_url.is_none() {
            blockers.push(json!({"code": "drop_unavailable", "message": "没有物理删除能力，不会移除登记"}));
        }
        if matches!(row.state.as_str(), "creating" | "initializing") {
            blockers.push(json!({"code": "database_busy", "message": "创建或初始化尚未结束"}));
        }
        if inflight > 0 {
            blockers.push(json!({"code": "inflight_lease", "message": "仍有业务连接借出，不能删除"}));
        }
        let task = sqlx::query("SELECT active_task_id FROM regional_databases WHERE database_id = ?")
            .bind(&row.database_id)
            .fetch_optional(&self.store.pool)
            .await?;
        if let Some(task) = task {
            let active: Option<String> = task.try_get("active_task_id")?;
            if active.as_deref().is_some_and(|value| !value.is_empty()) {
                blockers.push(json!({"code": "active_task", "message": "仍有在途建库或初始化任务"}));
            }
        }
        let bindings = self.count_rows(
            "SELECT COUNT(*) AS n FROM device_database_bindings WHERE database_id = ? AND state = 'active'",
            &row.database_id,
        ).await?;
        if bindings > 0 {
            blockers.push(json!({"code": "active_binding", "message": "仍有设备绑定到该地区，采集不能跟着删除"}));
        }
        let routes = self.count_rows(
            "SELECT COUNT(*) AS n FROM ingest_routes WHERE database_id = ? AND state <> 'committed'",
            &row.database_id,
        ).await?;
        if routes > 0 {
            blockers.push(json!({"code": "open_route", "message": "仍有指向该地区的采集路由，旧载荷不能随着绑定退休一起删掉"}));
        }
        if let Some(url) = self.config.init_url.as_deref() {
            if database_provisioning::is_generated_database_name(&row.database_name) {
                match database_provisioning::count_open_jobs(url, &row.database_name).await {
                    Ok(jobs) if jobs > 0 => blockers.push(json!({"code": "open_job", "message": "地区库仍有排队或执行中的任务"})),
                    Ok(_) => {}
                    Err(error) => blockers.push(json!({"code": error.code, "message": error.message})),
                }
            }
        }
        if row.database_name.starts_with("fl_region_") {
            let facts = self.backup_facts(&row.database_id, &row.database_name).await?;
            if facts["covers_database"] != true {
                blockers.push(json!({"code": "no_recovery_point", "message": "正式地区库没有通过摘要和清单核对的可读备份，当前备份能力不能覆盖地区库"}));
            }
        }
        Ok(blockers)
    }

    async fn count_rows(&self, sql: &str, database_id: &str) -> Result<i64, RegionalError> {
        let row = sqlx::query(sql).bind(database_id).fetch_one(&self.store.pool).await?;
        Ok(row.try_get("n")?)
    }
}

impl RegionalDatabaseService {
    fn validate_create(&self, request: &CreateRegion, idempotency_key: &str) -> Result<(), RegionalError> {
        if !database_provisioning::validate_idempotency_key(idempotency_key) {
            return Err(RegionalError::rejected(
                "invalid",
                "invalid_idempotency_key",
                "幂等键需为 1 到 128 位字母、数字、点、下划线或短横线",
            ));
        }
        if !database_provisioning::validate_region_code(&request.code) {
            return Err(RegionalError::rejected(
                "invalid",
                "invalid_code",
                "地区编号需以小写字母开头，只含小写字母、数字、下划线和短横线",
            ));
        }
        if !database_provisioning::validate_display_name(&request.name) {
            return Err(RegionalError::rejected(
                "invalid",
                "invalid_name",
                "地区名称需为 1 到 64 个非控制字符",
            ));
        }
        Ok(())
    }

    async fn replay(&self, existing: (String, Option<String>), request_hash: &str) -> Result<Mutation, RegionalError> {
        let (database_id, stored_hash) = existing;
        if stored_hash.as_deref() != Some(request_hash) {
            return Err(RegionalError::rejected(
                "conflict",
                "idempotency_conflict",
                "同一个幂等键不能改绑到另一组地区参数",
            ));
        }
        let body = self.resume_if_expired(&database_id).await?;
        Ok(Mutation { replay: true, body })
    }

    async fn map_insert_conflict(
        &self,
        error: RegionalError,
        idempotency_key: &str,
        request_hash: &str,
    ) -> Result<Mutation, RegionalError> {
        let RegionalError::Store(store_error) = error else {
            return Err(error);
        };
        let text = store_error.to_string();
        let lower = text.to_ascii_lowercase();
        if !(lower.contains("unique") || lower.contains("duplicate")) {
            return Err(RegionalError::Store(store_error));
        }
        if text.contains("idempotency") {
            if let Some(existing) = self.find_idempotency(idempotency_key).await? {
                return self.replay(existing, request_hash).await;
            }
        }
        Err(RegionalError::rejected(
            "conflict",
            "code_conflict",
            "地区编号已存在，拒绝再建一个库",
        ))
    }

    async fn run_provision(&self, database_id: &str, task_id: &str, token: &str) -> Result<Value, RegionalError> {
        if !self.still_owner(task_id, token).await? {
            return self.payload(database_id, task_id).await;
        }
        let row = self.must_row(database_id).await?;
        let Some(init_url) = self.config.init_url.clone() else {
            let pause = check_pause_ms();
            if pause > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(pause)).await;
            }
            let failure = ProvisionFailure::new("server_profile_unavailable", "未配置建库服务器，不能标记为可用");
            self.close_owned(database_id, task_id, token, "create_database", &failure).await?;
            return self.payload(database_id, task_id).await;
        };
        let exists = match database_exists(&init_url, &row.database_name).await {
            Ok(exists) => exists,
            Err(error) => {
                self.close_owned(database_id, task_id, token, "create_database", &error).await?;
                return self.payload(database_id, task_id).await;
            }
        };
        if exists {
            if !self.can_resume(&init_url, &row).await? {
                let failure = ProvisionFailure::new("unowned_database", "目标库不是本服务创建的，拒绝接管");
                self.close_owned(database_id, task_id, token, "claim_owner", &failure).await?;
                return self.payload(database_id, task_id).await;
            }
        } else if let Err(error) = create_physical_database(&init_url, &row.database_name).await {
            self.close_owned(database_id, task_id, token, "create_database", &error).await?;
            return self.payload(database_id, task_id).await;
        } else {
            self.step_if_owner(database_id, task_id, token, "create_database", "succeeded", "已创建空库").await?;
        }
        self.continue_initialize(&init_url, database_id, task_id, token).await
    }

    async fn continue_initialize(
        &self,
        init_url: &str,
        database_id: &str,
        task_id: &str,
        token: &str,
    ) -> Result<Value, RegionalError> {
        let row = self.must_row(database_id).await?;
        if !self.mark_initializing(database_id, task_id, token).await? {
            self.finish_if_disabled(database_id, task_id, token, "initialize").await?;
            return self.payload(database_id, task_id).await;
        }
        if let Err(error) = claim_owner(init_url, &row.database_name, database_id).await {
            self.close_owned(database_id, task_id, token, "claim_owner", &error).await?;
            return self.payload(database_id, task_id).await;
        }
        self.step_if_owner(database_id, task_id, token, "claim_owner", "succeeded", "已写入归属").await?;
        if let Err(error) = migrate_owned(init_url, &row.database_name).await {
            self.close_owned(database_id, task_id, token, "migrate", &error).await?;
            return self.payload(database_id, task_id).await;
        }
        self.step_if_owner(database_id, task_id, token, "migrate", "succeeded", "结构初始化已执行").await?;
        self.finish_checks(init_url, &row, Some(task_id), true, token).await
    }

    async fn finish_checks(
        &self,
        init_url: &str,
        row: &RegionRow,
        task_id: Option<&str>,
        allow_ready: bool,
        token: &str,
    ) -> Result<Value, RegionalError> {
        if !token.is_empty()
            && !self
                .still_owner(task_id.unwrap_or(""), token)
                .await
                .unwrap_or(false)
        {
            return self.payload(&row.database_id, task_id.unwrap_or("")).await;
        }
        if !token.is_empty() {
            let _ = sqlx::query(
                "UPDATE regional_database_tasks SET step = 'check', updated_at = ? WHERE task_id = ? AND lease_token = ? AND state = 'running'",
            )
            .bind(now())
            .bind(task_id.unwrap_or(""))
            .bind(token)
            .execute(&self.store.pool)
            .await;
        }
        let pause = check_pause_ms();
        if pause > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(pause)).await;
        }
        let init_target = database_provisioning::rewrite_database(init_url, &row.database_name)
            .map_err(provision_to_error)?;
        let inspection = match inspect_structure(&init_target, &row.database_id).await {
            Ok(inspection) => inspection,
            Err(error) => {
                if token.is_empty() {
                    self.fail(&row.database_id, None, "check", &error).await?;
                } else {
                    let _ = self
                        .close_owned(&row.database_id, task_id.unwrap_or(""), token, "check", &error)
                        .await?;
                }
                return self.check_body(&row.database_id, Vec::new(), false, false, false).await;
            }
        };
        let runtime = self.assess_runtime(init_url, &row.database_name).await;
        let current = self.must_row(&row.database_id).await?;
        let structure_ready = inspection.revision_ok && inspection.missing_views.is_empty() && inspection.owner_ok;
        let runtime_ready = runtime.verified;
        let mut checks = vec![
            check_item("schema_revision", inspection.revision_ok, "结构版本需与当前程序一致"),
            check_item("views", inspection.missing_views.is_empty(), "必要视图必须能查询，并带上契约列"),
            check_item("owner", inspection.owner_ok, "物理库归属必须等于登记 ID"),
            check_item("read_write", runtime.write_ok, "运行连接的有界写入必须读回，且清理成功"),
            check_item("runtime_access", runtime.verified, runtime.detail),
        ];
        let ready = allow_ready && structure_ready && runtime_ready && current.state != "disabled";
        let applied = if !token.is_empty() {
            if ready {
                self.commit_terminal(TerminalCommit {
                    database_id: &row.database_id,
                    task_id: task_id.unwrap_or(""),
                    token,
                    region_state: "ready",
                    failure_code: None,
                    failure_message: None,
                    schema_revision: inspection.schema_revision.as_deref(),
                    task_state: "succeeded",
                    step: "check",
                    step_message: None,
                })
                .await?
            } else if current.state != "disabled" {
                let failure = if !structure_ready {
                    ProvisionFailure::new("structure_incomplete", "结构、视图或归属检查未通过，不能标记为可用")
                } else {
                    ProvisionFailure::new(runtime.code, runtime.detail)
                };
                self.commit_terminal(TerminalCommit {
                    database_id: &row.database_id,
                    task_id: task_id.unwrap_or(""),
                    token,
                    region_state: "failed",
                    failure_code: Some(failure.code),
                    failure_message: Some(failure.message),
                    schema_revision: None,
                    task_state: "failed",
                    step: "check",
                    step_message: Some(failure.message),
                })
                .await?
            } else {
                self.finish_if_disabled(&row.database_id, task_id.unwrap_or(""), token, "check").await?
            }
        } else if ready {
            self.set_state(&row.database_id, "ready", None, None).await?;
            true
        } else if current.state != "disabled" {
            let failure = if !structure_ready {
                ProvisionFailure::new("structure_incomplete", "结构、视图或归属检查未通过，不能标记为可用")
            } else {
                ProvisionFailure::new(runtime.code, runtime.detail)
            };
            self.fail(&row.database_id, None, "check", &failure).await?;
            false
        } else {
            false
        };
        let current = self.must_row(&row.database_id).await?;
        let ready_now = applied && current.state == "ready";
        checks.push(check_item("structure_ready", structure_ready, "初始化连接确认库结构可用"));
        checks.push(check_item("runtime_ready", runtime_ready, "实际运行连接能够查询必要对象并完成有界写入"));
        checks.push(check_item("business_ready", runtime_ready, "与 runtime_ready 相同，表示运行连接可用"));
        checks.push(check_item("ready", ready_now, "结构可用且运行连接可用，并且仍持有任务所有权"));
        self.check_body(&row.database_id, checks, ready_now, structure_ready, runtime_ready && ready_now).await
    }

    async fn check_registered(&self, row: &RegionRow) -> Result<Value, RegionalError> {
        let revision = self.store.schema_revision().await.ok();
        let revision_ok = revision.as_deref() == Some(domain::SCHEMA_REVISION);
        let missing = self.local_unusable_views().await.unwrap_or_else(|_| vec!["unavailable".into()]);
        let structure_ready = revision_ok && missing.is_empty();
        let checks = vec![
            check_item("schema_revision", revision_ok, "只读核对当前管理库版本"),
            check_item("views", missing.is_empty(), "只读执行兼容视图查询"),
            check_item("read_write", true, "现有库检查不写入业务数据"),
            check_item("runtime_access", structure_ready, "现有库的运行连接就是当前管理库"),
        ];
        if structure_ready {
            self.set_state(&row.database_id, "ready", None, None).await?;
        } else {
            let failure = ProvisionFailure::new("structure_incomplete", "现有库结构检查未通过");
            self.fail(&row.database_id, None, "check", &failure).await?;
        }
        self.check_body(&row.database_id, checks, structure_ready, structure_ready, structure_ready).await
    }

    async fn can_resume(&self, init_url: &str, row: &RegionRow) -> Result<bool, RegionalError> {
        match read_owner(init_url, &row.database_name).await.map_err(provision_to_error)? {
            Some(owner) => Ok(owner == row.database_id),
            None => {
                let created = self.step_succeeded(&row.database_id, "create_database").await?;
                if !created {
                    return Ok(false);
                }
                let tables = database_provisioning::count_base_tables(init_url, &row.database_name)
                    .await
                    .map_err(provision_to_error)?;
                Ok(tables == 0)
            }
        }
    }
}

struct BusinessAssessment {
    verified: bool,
    write_ok: bool,
    code: &'static str,
    detail: &'static str,
}

struct TerminalCommit<'a> {
    database_id: &'a str,
    task_id: &'a str,
    token: &'a str,
    region_state: &'a str,
    failure_code: Option<&'a str>,
    failure_message: Option<&'a str>,
    schema_revision: Option<&'a str>,
    task_state: &'a str,
    step: &'a str,
    step_message: Option<&'a str>,
}

impl RegionalDatabaseService {
    fn enqueue_drive(&self, database_id: String, task_id: String) {
        let service = self.clone();
        tokio::spawn(async move {
            let Ok(Some(token)) = service.claim_task(&task_id).await else {
                return;
            };
            if service.drive_claimed(database_id, task_id, token).await.is_err() {
                // drive_claimed 在仍持有租约时已经写入失败终态。
            }
        });
    }

    pub fn spawn_recovery_loop(self) {
        tokio::spawn(async move {
            loop {
                let _ = self.recover_interrupted().await;
                tokio::time::sleep(scan_interval()).await;
            }
        });
    }

    pub async fn recover_interrupted(&self) -> Result<usize, RegionalError> {
        let rows = sqlx::query(
            "SELECT database_id FROM regional_databases WHERE origin = 'provisioned' AND state IN ('creating', 'initializing')",
        )
        .fetch_all(&self.store.pool)
        .await?;
        let mut resumed = self.reconcile_dropping().await?;
        for row in rows {
            let database_id = read_text(&row, "database_id")?;
            if self.lease_is_active(&database_id).await? {
                continue;
            }
            let _ = self.resume_if_expired(&database_id).await?;
            resumed += 1;
        }
        Ok(resumed)
    }

    pub async fn wait_settled(&self, database_id: &str) -> Result<Value, RegionalError> {
        for _ in 0..400 {
            let row = self.must_row(database_id).await?;
            if matches!(row.state.as_str(), "ready" | "failed" | "disabled") {
                return self.row_value(database_id).await;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        Err(RegionalError::rejected(
            "invalid",
            "task_timeout",
            "建库任务没有在限期内结束",
        ))
    }

    async fn resume_if_expired(&self, database_id: &str) -> Result<Value, RegionalError> {
        let row = self.must_row(database_id).await?;
        if !matches!(row.state.as_str(), "creating" | "initializing") || self.lease_is_active(database_id).await? {
            return self.row_value(database_id).await;
        }
        self.bind_open_task(database_id).await?;
        let task_id = self.bound_task_id(database_id).await?;
        let Some(token) = self.claim_task(&task_id).await? else {
            return self.row_value(database_id).await;
        };
        self.clone().drive_claimed(database_id.to_string(), task_id, token).await
    }

    async fn claim_task(&self, task_id: &str) -> Result<Option<String>, RegionalError> {
        let token = uuid::Uuid::new_v4().simple().to_string();
        let now_ms = chrono::Utc::now().timestamp_millis();
        let lease = (now_ms + configured_lease_ms()).to_string();
        let updated = sqlx::query(
            "UPDATE regional_database_tasks SET state = 'running', lease_token = ?, lease_until = ?, updated_at = ? WHERE task_id = ? AND state IN ('queued', 'running') AND (lease_until IS NULL OR lease_until < ?) AND task_id = (SELECT active_task_id FROM regional_databases WHERE database_id = regional_database_tasks.database_id)",
        )
        .bind(&token)
        .bind(&lease)
        .bind(now())
        .bind(task_id)
        .bind(now_ms.to_string())
        .execute(&self.store.pool)
        .await?;
        if updated.rows_affected() == 1 {
            Ok(Some(token))
        } else {
            Ok(None)
        }
    }

    async fn drive_claimed(
        &self,
        database_id: String,
        task_id: String,
        token: String,
    ) -> Result<Value, RegionalError> {
        let renew = self.start_renew(task_id.clone(), token.clone());
        let pause = drive_pause_ms();
        if pause > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(pause)).await;
        }
        let result = if !self.still_owner(&task_id, &token).await? {
            self.payload(&database_id, &task_id).await
        } else {
            match self.run_provision(&database_id, &task_id, &token).await {
                Ok(value) => {
                    if !self.still_owner(&task_id, &token).await.unwrap_or(false) {
                        self.payload(&database_id, &task_id).await
                    } else {
                        Ok(value)
                    }
                }
                Err(error) => {
                    if self.still_owner(&task_id, &token).await.unwrap_or(false) {
                        let _ = self.close_owned(&database_id, &task_id, &token, "drive", &ProvisionFailure::new("provision_failed", "建库任务没有正常结束")).await;
                    }
                    return Err(error);
                }
            }
        };
        renew.stop();
        result
    }

    fn start_renew(&self, task_id: String, token: String) -> RenewGuard {
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = stop.clone();
        let service = self.clone();
        let handle = tokio::spawn(async move {
            let wait = std::time::Duration::from_millis((configured_lease_ms() / 3).max(100) as u64);
            while !flag.load(std::sync::atomic::Ordering::Relaxed) {
                tokio::time::sleep(wait).await;
                if flag.load(std::sync::atomic::Ordering::Relaxed) {
                    break;
                }
                if !service.renew_lease(&task_id, &token).await.unwrap_or(false) {
                    break;
                }
            }
        });
        RenewGuard { stop, handle }
    }

    async fn renew_lease(&self, task_id: &str, token: &str) -> Result<bool, RegionalError> {
        let lease = (chrono::Utc::now().timestamp_millis() + configured_lease_ms()).to_string();
        let updated = sqlx::query(
            "UPDATE regional_database_tasks SET lease_until = ?, updated_at = ? WHERE task_id = ? AND lease_token = ? AND state = 'running'",
        )
        .bind(lease)
        .bind(now())
        .bind(task_id)
        .bind(token)
        .execute(&self.store.pool)
        .await?;
        Ok(updated.rows_affected() == 1)
    }

    async fn still_owner(&self, task_id: &str, token: &str) -> Result<bool, RegionalError> {
        let row = sqlx::query("SELECT lease_token FROM regional_database_tasks WHERE task_id = ?")
            .bind(task_id)
            .fetch_optional(&self.store.pool)
            .await?;
        let Some(row) = row else {
            return Ok(false);
        };
        Ok(read_optional_text(&row, "lease_token")?.as_deref() == Some(token))
    }

    async fn lease_is_active(&self, database_id: &str) -> Result<bool, RegionalError> {
        let row = sqlx::query(
            "SELECT lease_until FROM regional_database_tasks WHERE database_id = ? AND state = 'running' ORDER BY updated_at DESC",
        )
        .bind(database_id)
        .fetch_optional(&self.store.pool)
        .await?;
        let Some(row) = row else {
            return Ok(false);
        };
        let lease = read_optional_text(&row, "lease_until")?;
        let now_ms = chrono::Utc::now().timestamp_millis();
        Ok(lease.and_then(|value| value.parse::<i64>().ok()).unwrap_or(0) > now_ms)
    }

    async fn bind_open_task(&self, database_id: &str) -> Result<(), RegionalError> {
        let row = sqlx::query(
            "SELECT task_id FROM regional_database_tasks WHERE database_id = ? AND state IN ('queued', 'running') ORDER BY created_at DESC, task_id DESC",
        )
        .bind(database_id)
        .fetch_optional(&self.store.pool)
        .await?;
        let Some(row) = row else {
            return Ok(());
        };
        let task_id = read_text(&row, "task_id")?;
        sqlx::query(
            "UPDATE regional_databases SET active_task_id = ? WHERE database_id = ? AND active_task_id IS NULL AND state IN ('creating', 'initializing')",
        )
        .bind(task_id)
        .bind(database_id)
        .execute(&self.store.pool)
        .await?;
        Ok(())
    }

    async fn bound_task_id(&self, database_id: &str) -> Result<String, RegionalError> {
        let row = sqlx::query("SELECT active_task_id FROM regional_databases WHERE database_id = ?")
            .bind(database_id)
            .fetch_optional(&self.store.pool)
            .await?;
        if let Some(row) = row {
            if let Some(task_id) = read_optional_text(&row, "active_task_id")? {
                return Ok(task_id);
            }
        }
        self.latest_task_id(database_id).await
    }

    async fn latest_task_id(&self, database_id: &str) -> Result<String, RegionalError> {
        let row = sqlx::query(
            "SELECT task_id FROM regional_database_tasks WHERE database_id = ? ORDER BY created_at DESC, task_id DESC",
        )
        .bind(database_id)
        .fetch_optional(&self.store.pool)
        .await?;
        match row {
            Some(row) => Ok(read_text(&row, "task_id")?),
            None => Err(RegionalError::rejected("not_found", "not_found", "地区数据库没有创建任务")),
        }
    }

    async fn begin_active_task(
        &self,
        database_id: &str,
        expected_revision: i64,
    ) -> Result<Option<(String, String)>, RegionalError> {
        let task_id = uuid::Uuid::new_v4().to_string();
        let token = uuid::Uuid::new_v4().simple().to_string();
        let now_ms = chrono::Utc::now().timestamp_millis();
        let lease = (now_ms + configured_lease_ms()).to_string();
        let stamp = now();
        let mut tx = self.store.pool.begin().await?;
        let updated = sqlx::query(
            "UPDATE regional_databases SET active_task_id = ?, state = 'initializing', updated_at = ? WHERE database_id = ? AND config_revision = ? AND active_task_id IS NULL AND state IN ('ready', 'failed')",
        )
        .bind(&task_id)
        .bind(&stamp)
        .bind(database_id)
        .bind(expected_revision)
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() != 1 {
            tx.rollback().await?;
            return Ok(None);
        }
        sqlx::query(
            "INSERT INTO regional_database_tasks(task_id, database_id, kind, state, idempotency_key, step, detail_code, detail_message, lease_until, lease_token, created_at, updated_at) VALUES (?, ?, 'initialize', 'running', NULL, 'initialize', NULL, NULL, ?, ?, ?, ?)",
        )
        .bind(&task_id)
        .bind(database_id)
        .bind(&lease)
        .bind(&token)
        .bind(&stamp)
        .bind(&stamp)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Some((task_id, token)))
    }

    async fn commit_terminal(&self, commit: TerminalCommit<'_>) -> Result<bool, RegionalError> {
        let stamp = now();
        let mut tx = self.store.pool.begin().await?;
        let task_updated = sqlx::query(
            "UPDATE regional_database_tasks SET state = ?, step = ?, detail_code = ?, detail_message = ?, lease_until = NULL, updated_at = ? WHERE task_id = ? AND lease_token = ? AND state = 'running'",
        )
        .bind(commit.task_state)
        .bind(commit.step)
        .bind(commit.failure_code)
        .bind(commit.failure_message)
        .bind(&stamp)
        .bind(commit.task_id)
        .bind(commit.token)
        .execute(&mut *tx)
        .await?;
        if task_updated.rows_affected() != 1 {
            tx.rollback().await?;
            return Ok(false);
        }
        let region_updated = sqlx::query(
            "UPDATE regional_databases SET state = ?, failure_code = ?, failure_message = ?, schema_revision = COALESCE(?, schema_revision), active_task_id = NULL, updated_at = ? WHERE database_id = ? AND active_task_id = ? AND state <> 'disabled'",
        )
        .bind(commit.region_state)
        .bind(commit.failure_code)
        .bind(commit.failure_message)
        .bind(commit.schema_revision)
        .bind(&stamp)
        .bind(commit.database_id)
        .bind(commit.task_id)
        .execute(&mut *tx)
        .await?;
        if region_updated.rows_affected() != 1 {
            let cleared = sqlx::query(
                "UPDATE regional_databases SET active_task_id = NULL, updated_at = ? WHERE database_id = ? AND active_task_id = ? AND state = 'disabled'",
            )
            .bind(&stamp)
            .bind(commit.database_id)
            .bind(commit.task_id)
            .execute(&mut *tx)
            .await?;
            if cleared.rows_affected() != 1 {
                tx.rollback().await?;
                return Ok(false);
            }
            tx.commit().await?;
            return Ok(false);
        }
        if let Some(message) = commit.step_message {
            sqlx::query(
                "INSERT INTO regional_provision_steps(database_id, task_id, step, status, message, created_at) VALUES (?, ?, ?, ?, ?, ?)",
            )
            .bind(commit.database_id)
            .bind(commit.task_id)
            .bind(commit.step)
            .bind(commit.task_state)
            .bind(message)
            .bind(&stamp)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(true)
    }

    async fn finish_if_disabled(
        &self,
        database_id: &str,
        task_id: &str,
        token: &str,
        step: &str,
    ) -> Result<bool, RegionalError> {
        if self.must_row(database_id).await?.state != "disabled" {
            return Ok(false);
        }
        let failure = ProvisionFailure::new(
            "disabled_during_task",
            "用户已停用，结束当前任务并保留停用状态",
        );
        self.close_owned(database_id, task_id, token, step, &failure).await
    }

    async fn close_owned(
        &self,
        database_id: &str,
        task_id: &str,
        token: &str,
        step: &str,
        failure: &ProvisionFailure,
    ) -> Result<bool, RegionalError> {
        self.commit_terminal(TerminalCommit {
            database_id,
            task_id,
            token,
            region_state: "failed",
            failure_code: Some(failure.code),
            failure_message: Some(failure.message),
            schema_revision: None,
            task_state: "failed",
            step,
            step_message: Some(failure.message),
        })
        .await
    }

    async fn assess_runtime(&self, init_url: &str, database_name: &str) -> BusinessAssessment {
        if self.config.business_explicit_invalid {
            return BusinessAssessment {
                verified: false,
                write_ok: false,
                code: "runtime_unavailable",
                detail: "已显式配置的运行连接无效，不回落到初始化账号",
            };
        }
        let runtime = self.config.business_url.clone().unwrap_or_else(|| init_url.to_string());
        let url = match database_provisioning::rewrite_database(&runtime, database_name) {
            Ok(url) => url,
            Err(_) => {
                return BusinessAssessment {
                    verified: false,
                    write_ok: false,
                    code: "runtime_unavailable",
                    detail: "运行连接无效",
                }
            }
        };
        match database_provisioning::verify_runtime_access(&url).await {
            Ok(access) if access.ok => BusinessAssessment {
                verified: true,
                write_ok: true,
                code: "ok",
                detail: "运行连接可以查询必要表和视图，并完成有界写入",
            },
            Ok(access) => BusinessAssessment {
                verified: false,
                write_ok: access.write_ok && access.cleanup_ok,
                code: "runtime_insufficient",
                detail: "运行连接不能查询或写入必要业务对象",
            },
            Err(_) => BusinessAssessment {
                verified: false,
                write_ok: false,
                code: "runtime_unavailable",
                detail: "运行连接不可用",
            },
        }
    }
}

pub async fn ensure_task_lease(store: &Store) -> StoreResult<()> {
    if !store.table_has_column("regional_database_tasks", "task_id").await? {
        return Ok(());
    }
    if !store.table_has_column("regional_database_tasks", "lease_until").await? {
        let statement = if store.mariadb {
            "ALTER TABLE regional_database_tasks ADD COLUMN lease_until VARCHAR(40) NULL"
        } else {
            "ALTER TABLE regional_database_tasks ADD COLUMN lease_until TEXT"
        };
        sqlx::raw_sql(statement).execute(&store.pool).await?;
    }
    if !store.table_has_column("regional_database_tasks", "lease_token").await? {
        let statement = if store.mariadb {
            "ALTER TABLE regional_database_tasks ADD COLUMN lease_token VARCHAR(64) NULL"
        } else {
            "ALTER TABLE regional_database_tasks ADD COLUMN lease_token TEXT"
        };
        sqlx::raw_sql(statement).execute(&store.pool).await?;
    }
    if store.table_has_column("regional_databases", "database_id").await?
        && !store.table_has_column("regional_databases", "active_task_id").await?
    {
        let statement = if store.mariadb {
            "ALTER TABLE regional_databases ADD COLUMN active_task_id VARCHAR(191) NULL"
        } else {
            "ALTER TABLE regional_databases ADD COLUMN active_task_id TEXT"
        };
        sqlx::raw_sql(statement).execute(&store.pool).await?;
    }
    Ok(())
}

struct RenewGuard {
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    handle: tokio::task::JoinHandle<()>,
}

impl RenewGuard {
    fn stop(self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        self.handle.abort();
    }
}

pub const DEFAULT_LEASE_MS: i64 = 120_000;

pub fn configured_lease_ms() -> i64 {
    std::env::var("FAULT_PLATFORM_REGIONAL_LEASE_MS")
        .ok()
        .and_then(|value| value.trim().parse::<i64>().ok())
        .filter(|value| (500..=DEFAULT_LEASE_MS).contains(value))
        .unwrap_or(DEFAULT_LEASE_MS)
}

fn drive_pause_ms() -> u64 {
    bounded_pause_ms("FAULT_PLATFORM_REGIONAL_DRIVE_PAUSE_MS")
}

fn check_pause_ms() -> u64 {
    bounded_pause_ms("FAULT_PLATFORM_REGIONAL_CHECK_PAUSE_MS")
}

fn bounded_pause_ms(name: &str) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|value| *value <= 30_000)
        .unwrap_or(0)
}

fn scan_interval() -> std::time::Duration {
    let lease = configured_lease_ms();
    let millis = (lease / 4).clamp(200, 5_000) as u64;
    std::time::Duration::from_millis(millis)
}

impl RegionalDatabaseService {
    async fn local_unusable_views(&self) -> StoreResult<Vec<String>> {
        let mut missing = Vec::new();
        for table in crate::docx_views::DOCX_TABLES {
            let statement = if self.store.mariadb {
                format!("SELECT * FROM `{}` LIMIT 1", table.view)
            } else {
                format!("SELECT * FROM \"{}\" LIMIT 1", table.view)
            };
            if sqlx::query(&statement).fetch_optional(&self.store.pool).await.is_err() {
                missing.push(table.view.to_string());
            }
        }
        Ok(missing)
    }
}

impl RegionalDatabaseService {
    async fn ensure_profile(&self) -> Result<(), RegionalError> {
        let now = now();
        let sql = if self.store.mariadb {
            "INSERT INTO server_profiles(server_profile_id, code, display_name, host_label, port, init_credential_ref, business_credential_ref, enabled, created_at, updated_at) VALUES (?, 'default', ?, ?, ?, ?, ?, 1, ?, ?) ON DUPLICATE KEY UPDATE display_name = VALUES(display_name), host_label = VALUES(host_label), port = VALUES(port), init_credential_ref = VALUES(init_credential_ref), business_credential_ref = VALUES(business_credential_ref), updated_at = VALUES(updated_at)"
        } else {
            "INSERT INTO server_profiles(server_profile_id, code, display_name, host_label, port, init_credential_ref, business_credential_ref, enabled, created_at, updated_at) VALUES (?, 'default', ?, ?, ?, ?, ?, 1, ?, ?) ON CONFLICT(server_profile_id) DO UPDATE SET display_name = excluded.display_name, host_label = excluded.host_label, port = excluded.port, init_credential_ref = excluded.init_credential_ref, business_credential_ref = excluded.business_credential_ref, updated_at = excluded.updated_at"
        };
        sqlx::query(sql)
            .bind(&self.config.server_profile_id)
            .bind(&self.config.display_name)
            .bind(&self.config.host_label)
            .bind(i64::from(self.config.port))
            .bind(&self.config.init_credential_ref)
            .bind(&self.config.business_credential_ref)
            .bind(&now)
            .bind(&now)
            .execute(&self.store.pool)
            .await?;
        Ok(())
    }

    async fn current_database_name(&self) -> Result<String, RegionalError> {
        if !self.store.mariadb {
            return Ok("sqlite_default".into());
        }
        let name: String = sqlx::query("SELECT DATABASE() AS name")
            .fetch_one(&self.store.pool)
            .await?
            .try_get("name")?;
        if database_provisioning::is_safe_identifier(&name) {
            Ok(name)
        } else {
            Err(RegionalError::rejected(
                "invalid",
                "identifier_rejected",
                "当前库名不是受控标识，拒绝登记",
            ))
        }
    }
}

struct NewRegion<'a> {
    database_id: &'a str,
    task_id: &'a str,
    request: &'a CreateRegion,
    database_name: &'a str,
    request_hash: &'a str,
    idempotency_key: &'a str,
    subject: &'a str,
    now: &'a str,
}

impl RegionalDatabaseService {
    async fn insert_region(&self, region: &NewRegion<'_>) -> Result<(), RegionalError> {
        let mut tx = self.store.pool.begin().await?;
        sqlx::query(
            "INSERT INTO regional_databases(database_id, code, name, server_profile_id, database_name, state, config_revision, is_default, origin, failure_code, failure_message, schema_revision, request_hash, idempotency_key, active_task_id, created_at, updated_at) VALUES (?, ?, ?, ?, ?, 'creating', 1, 0, 'provisioned', NULL, NULL, NULL, ?, ?, ?, ?, ?)",
        )
        .bind(region.database_id)
        .bind(&region.request.code)
        .bind(&region.request.name)
        .bind(&self.config.server_profile_id)
        .bind(region.database_name)
        .bind(region.request_hash)
        .bind(region.idempotency_key)
        .bind(region.task_id)
        .bind(region.now)
        .bind(region.now)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO regional_database_tasks(task_id, database_id, kind, state, idempotency_key, step, detail_code, detail_message, lease_until, created_at, updated_at) VALUES (?, ?, 'create', 'queued', ?, 'create_database', NULL, NULL, NULL, ?, ?)",
        )
        .bind(region.task_id)
        .bind(region.database_id)
        .bind(region.idempotency_key)
        .bind(region.now)
        .bind(region.now)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO regional_database_grants(database_id, subject, access, created_at) VALUES (?, ?, 'manage', ?)",
        )
        .bind(region.database_id)
        .bind(region.subject)
        .bind(region.now)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn mark_initializing(&self, database_id: &str, task_id: &str, token: &str) -> Result<bool, RegionalError> {
        let updated = sqlx::query(
            "UPDATE regional_databases SET state = 'initializing', failure_code = NULL, failure_message = NULL, updated_at = ? WHERE database_id = ? AND active_task_id = ? AND state <> 'disabled' AND EXISTS (SELECT 1 FROM regional_database_tasks WHERE task_id = ? AND lease_token = ? AND state = 'running')",
        )
        .bind(now())
        .bind(database_id)
        .bind(task_id)
        .bind(task_id)
        .bind(token)
        .execute(&self.store.pool)
        .await?;
        Ok(updated.rows_affected() == 1)
    }

    async fn fail(
        &self,
        database_id: &str,
        task_id: Option<&str>,
        step: &str,
        failure: &ProvisionFailure,
    ) -> Result<(), RegionalError> {
        self.set_state(database_id, "failed", Some(failure.code), Some(failure.message)).await?;
        if let Some(task_id) = task_id {
            self.set_task(task_id, "failed", step, Some(failure.code), Some(failure.message)).await?;
            self.step(database_id, task_id, step, "failed", failure.message).await?;
        }
        Ok(())
    }

    async fn set_state(
        &self,
        database_id: &str,
        state: &str,
        failure_code: Option<&str>,
        failure_message: Option<&str>,
    ) -> Result<(), RegionalError> {
        sqlx::query(
            "UPDATE regional_databases SET state = ?, failure_code = ?, failure_message = ?, updated_at = ? WHERE database_id = ? AND state <> 'disabled'",
        )
        .bind(state)
        .bind(failure_code)
        .bind(failure_message)
        .bind(now())
        .bind(database_id)
        .execute(&self.store.pool)
        .await?;
        Ok(())
    }

    async fn set_task(
        &self,
        task_id: &str,
        state: &str,
        step: &str,
        detail_code: Option<&str>,
        detail_message: Option<&str>,
    ) -> Result<(), RegionalError> {
        sqlx::query(
            "UPDATE regional_database_tasks SET state = ?, step = ?, detail_code = ?, detail_message = ?, lease_until = NULL, updated_at = ? WHERE task_id = ?",
        )
        .bind(state)
        .bind(step)
        .bind(detail_code)
        .bind(detail_message)
        .bind(now())
        .bind(task_id)
        .execute(&self.store.pool)
        .await?;
        Ok(())
    }

    async fn step_if_owner(
        &self,
        database_id: &str,
        task_id: &str,
        token: &str,
        step: &str,
        status: &str,
        message: &str,
    ) -> Result<(), RegionalError> {
        sqlx::query(
            "INSERT INTO regional_provision_steps(database_id, task_id, step, status, message, created_at) SELECT ?, ?, ?, ?, ?, ? WHERE EXISTS (SELECT 1 FROM regional_database_tasks WHERE task_id = ? AND lease_token = ? AND state = 'running')",
        )
        .bind(database_id)
        .bind(task_id)
        .bind(step)
        .bind(status)
        .bind(message)
        .bind(now())
        .bind(task_id)
        .bind(token)
        .execute(&self.store.pool)
        .await?;
        Ok(())
    }

    async fn step(
        &self,
        database_id: &str,
        task_id: &str,
        step: &str,
        status: &str,
        message: &str,
    ) -> Result<(), RegionalError> {
        sqlx::query(
            "INSERT INTO regional_provision_steps(database_id, task_id, step, status, message, created_at) VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(database_id)
        .bind(task_id)
        .bind(step)
        .bind(status)
        .bind(message)
        .bind(now())
        .execute(&self.store.pool)
        .await?;
        Ok(())
    }

    async fn step_succeeded(&self, database_id: &str, step: &str) -> Result<bool, RegionalError> {
        let count: i64 = sqlx::query(
            "SELECT COUNT(*) AS n FROM regional_provision_steps WHERE database_id = ? AND step = ? AND status = 'succeeded'",
        )
        .bind(database_id)
        .bind(step)
        .fetch_one(&self.store.pool)
        .await?
        .try_get("n")?;
        Ok(count > 0)
    }
}

impl RegionalDatabaseService {
    async fn ensure_visible(&self, database_id: &str, principal: &Principal) -> Result<(), RegionalError> {
        let row = self.must_row(database_id).await?;
        if principal.allows("databases.manage") {
            return Ok(());
        }
        let count: i64 = sqlx::query(
            "SELECT COUNT(*) AS n FROM regional_database_grants WHERE database_id = ? AND subject = ?",
        )
        .bind(&row.database_id)
        .bind(&principal.subject)
        .fetch_one(&self.store.pool)
        .await?
        .try_get("n")?;
        if count > 0 {
            Ok(())
        } else {
            Err(RegionalError::rejected("not_found", "not_found", "地区数据库不存在"))
        }
    }

    async fn default_row(&self) -> Result<Option<RegionRow>, RegionalError> {
        let row = sqlx::query("SELECT * FROM regional_databases WHERE is_default = 1")
            .fetch_optional(&self.store.pool)
            .await?;
        row.map(|row| map_row(&row)).transpose().map_err(RegionalError::Store)
    }

    async fn all_rows(&self) -> Result<Vec<RegionRow>, RegionalError> {
        let rows = sqlx::query("SELECT * FROM regional_databases ORDER BY created_at, database_id")
            .fetch_all(&self.store.pool)
            .await?;
        rows.iter().map(map_row).collect::<StoreResult<_>>().map_err(RegionalError::Store)
    }

    async fn rows_for_subject(&self, subject: &str) -> Result<Vec<RegionRow>, RegionalError> {
        let rows = sqlx::query(
            "SELECT d.* FROM regional_databases d INNER JOIN regional_database_grants g ON g.database_id = d.database_id WHERE g.subject = ? ORDER BY d.created_at, d.database_id",
        )
        .bind(subject)
        .fetch_all(&self.store.pool)
        .await?;
        rows.iter().map(map_row).collect::<StoreResult<_>>().map_err(RegionalError::Store)
    }

    async fn must_row(&self, database_id: &str) -> Result<RegionRow, RegionalError> {
        let row = sqlx::query("SELECT * FROM regional_databases WHERE database_id = ?")
            .bind(database_id)
            .fetch_optional(&self.store.pool)
            .await?;
        match row {
            Some(row) => map_row(&row).map_err(RegionalError::Store),
            None => Err(RegionalError::rejected("not_found", "not_found", "地区数据库不存在")),
        }
    }

    async fn find_idempotency(&self, key: &str) -> Result<Option<(String, Option<String>)>, RegionalError> {
        let row = sqlx::query(
            "SELECT database_id, request_hash FROM regional_databases WHERE idempotency_key = ?",
        )
        .bind(key)
        .fetch_optional(&self.store.pool)
        .await?;
        match row {
            None => Ok(None),
            Some(row) => Ok(Some((
                read_text(&row, "database_id")?,
                read_optional_text(&row, "request_hash")?,
            ))),
        }
    }

    async fn row_value(&self, database_id: &str) -> Result<Value, RegionalError> {
        let row = self.must_row(database_id).await?;
        let task = self.latest_task(database_id).await?;
        Ok(json!({
            "database": self.row_json(&row, task.as_ref()),
            "task": task,
            "server_profile": self.profile_json(),
        }))
    }

    async fn payload(&self, database_id: &str, task_id: &str) -> Result<Value, RegionalError> {
        let row = self.must_row(database_id).await?;
        let task = self.task_value(task_id).await?;
        let steps = self.steps(database_id).await?;
        Ok(json!({
            "database": self.row_json(&row, task.as_ref()),
            "task": task,
            "steps": steps,
            "server_profile": self.profile_json(),
        }))
    }

    async fn check_body(
        &self,
        database_id: &str,
        checks: Vec<Value>,
        ready: bool,
        structure_ready: bool,
        business_ready: bool,
    ) -> Result<Value, RegionalError> {
        let mut body = self.row_value(database_id).await?;
        if let Some(object) = body.as_object_mut() {
            object.insert("checks".into(), Value::Array(checks));
            object.insert("ready".into(), Value::Bool(ready));
            object.insert("structure_ready".into(), Value::Bool(structure_ready));
            object.insert("runtime_ready".into(), Value::Bool(business_ready));
            object.insert("business_ready".into(), Value::Bool(business_ready));
        }
        Ok(body)
    }

    fn row_json(&self, row: &RegionRow, task: Option<&Value>) -> Value {
        json!({
            "database_id": row.database_id,
            "code": row.code,
            "name": row.name,
            "server_profile_id": row.server_profile_id,
            "database_name": row.database_name,
            "state": row.state,
            "config_revision": row.config_revision,
            "is_default": row.is_default,
            "origin": row.origin,
            "failure_code": row.failure_code,
            "failure_message": row.failure_message,
            "schema_revision": row.schema_revision,
            "created_at": row.created_at,
            "updated_at": row.updated_at,
            "task_id": task.and_then(|item| item.get("task_id")).cloned(),
            "task_state": task.and_then(|item| item.get("state")).cloned(),
        })
    }

    fn profile_json(&self) -> Value {
        json!({
            "server_profile_id": self.config.server_profile_id,
            "display_name": self.config.display_name,
            "host_label": self.config.host_label,
            "port": self.config.port,
            "init_credential_ref": self.config.init_credential_ref,
            "business_credential_ref": self.config.business_credential_ref,
            "runtime_source": if self.config.business_explicit_invalid {
                "invalid"
            } else if self.config.business_url.is_some() {
                "configured"
            } else {
                "init"
            },
        })
    }

    async fn latest_task(&self, database_id: &str) -> Result<Option<Value>, RegionalError> {
        let row = sqlx::query(
            "SELECT task_id FROM regional_database_tasks WHERE database_id = ? ORDER BY created_at DESC, task_id DESC",
        )
        .bind(database_id)
        .fetch_optional(&self.store.pool)
        .await?;
        match row {
            Some(row) => {
                let task_id = read_text(&row, "task_id")?;
                self.task_value(&task_id).await
            }
            None => Ok(None),
        }
    }

    async fn task_value(&self, task_id: &str) -> Result<Option<Value>, RegionalError> {
        let row = sqlx::query("SELECT * FROM regional_database_tasks WHERE task_id = ?")
            .bind(task_id)
            .fetch_optional(&self.store.pool)
            .await?;
        match row {
            None => Ok(None),
            Some(row) => Ok(Some(json!({
                "task_id": read_text(&row, "task_id")?,
                "database_id": read_text(&row, "database_id")?,
                "kind": read_text(&row, "kind")?,
                "state": read_text(&row, "state")?,
                "step": read_optional_text(&row, "step")?,
                "detail_code": read_optional_text(&row, "detail_code")?,
                "detail_message": read_optional_text(&row, "detail_message")?,
            }))),
        }
    }

    async fn steps(&self, database_id: &str) -> Result<Vec<Value>, RegionalError> {
        let rows = sqlx::query(
            "SELECT step, status, message FROM regional_provision_steps WHERE database_id = ? ORDER BY step_id",
        )
        .bind(database_id)
        .fetch_all(&self.store.pool)
        .await?;
        let mut items = Vec::with_capacity(rows.len());
        for row in rows {
            items.push(json!({
                "step": read_text(&row, "step")?,
                "status": read_text(&row, "status")?,
                "message": read_optional_text(&row, "message")?,
            }));
        }
        Ok(items)
    }
}

fn map_row(row: &sqlx::any::AnyRow) -> StoreResult<RegionRow> {
    let is_default: i64 = row.try_get("is_default")?;
    Ok(RegionRow {
        database_id: read_text(row, "database_id")?,
        code: read_text(row, "code")?,
        name: read_text(row, "name")?,
        server_profile_id: read_text(row, "server_profile_id")?,
        database_name: read_text(row, "database_name")?,
        state: read_text(row, "state")?,
        config_revision: row.try_get("config_revision")?,
        is_default: is_default != 0,
        origin: read_text(row, "origin")?,
        failure_code: read_optional_text(row, "failure_code")?,
        failure_message: read_optional_text(row, "failure_message")?,
        schema_revision: read_optional_text(row, "schema_revision")?,
        created_at: read_text(row, "created_at")?,
        updated_at: read_text(row, "updated_at")?,
    })
}

fn request_fingerprint(request: &CreateRegion, server_profile_id: &str) -> String {
    let text = format!(
        "{}\n{}\n{}\n{}",
        request.code,
        request.name,
        request.purpose.as_str(),
        server_profile_id
    );
    crate::sha256_hex(text.as_bytes())
}

pub async fn copy_parameter_tables(
    source: &Store,
    target: &Store,
    tables: &[String],
    actor: &str,
) -> Result<Value, RegionalError> {
    const ORDER: &[&str] = &["device_communications", "trunks", "branches", "device_settings"];
    let mut selected = tables.to_vec();
    selected.sort_by_key(|table| ORDER.iter().position(|item| item == table).unwrap_or(99));
    let mut loaded = Vec::new();
    for table in &selected {
        let rows = load_parameter_rows(source, table).await?;
        loaded.push((table.clone(), rows));
    }
    let mut lookup_tables = selected.clone();
    if selected.iter().any(|table| table == "device_settings") && !lookup_tables.iter().any(|table| table == "device_communications") {
        lookup_tables.push("device_communications".to_string());
    }
    if selected.iter().any(|table| table == "branches") && !lookup_tables.iter().any(|table| table == "trunks") {
        lookup_tables.push("trunks".to_string());
    }
    let mut target_keys = std::collections::BTreeMap::<String, std::collections::BTreeSet<String>>::new();
    for table in &lookup_tables {
        let rows = load_parameter_rows(target, table).await?;
        target_keys.insert(table.clone(), rows.into_iter().map(|(key, _)| key).collect());
    }
    for (table, rows) in &loaded {
        let occupied = target_keys.get(table).expect("已读取目标键");
        for (key, _) in rows {
            if occupied.contains(key) {
                return Err(RegionalError::rejected(
                    "conflict",
                    "copy_conflict",
                    format!("目标地区的 {table} 已有 {key}，未写入任何表"),
                ));
            }
        }
    }
    let copied_devices = loaded
        .iter()
        .find(|(table, _)| table == "device_communications")
        .map(|(_, rows)| rows.iter().map(|(key, _)| key.clone()).collect::<std::collections::BTreeSet<_>>())
        .unwrap_or_default();
    let copied_trunks = loaded
        .iter()
        .find(|(table, _)| table == "trunks")
        .map(|(_, rows)| rows.iter().map(|(key, _)| key.clone()).collect::<std::collections::BTreeSet<_>>())
        .unwrap_or_default();
    if let Some((_, settings)) = loaded.iter().find(|(table, _)| table == "device_settings") {
        let existing = target_keys.get("device_communications");
        for (key, _) in settings {
            let in_target = existing.is_some_and(|keys| keys.contains(key));
            if !in_target && !copied_devices.contains(key) {
                return Err(RegionalError::rejected(
                    "invalid",
                    "copy_dependency",
                    format!("定值 {key} 在目标地区没有对应装置，也没有和装置通信参数一起复制"),
                ));
            }
        }
    }
    if let Some((_, branches)) = loaded.iter().find(|(table, _)| table == "branches") {
        let existing = target_keys.get("trunks");
        for (_, record) in branches {
            if let Some(trunk) = record.get("trunk_id").and_then(Value::as_str) {
                let in_target = existing.is_some_and(|keys| keys.contains(trunk));
                if !in_target && !copied_trunks.contains(trunk) {
                    return Err(RegionalError::rejected(
                        "invalid",
                        "copy_dependency",
                        format!("支线引用的干线 {trunk} 不在目标地区，也没有一起复制"),
                    ));
                }
            }
        }
    }
    let mut batch = Vec::new();
    for (table, rows) in &loaded {
        for (key, record) in rows {
            batch.push((table.clone(), key.clone(), record.clone()));
        }
    }
    let copied = target.insert_generic_batch(&batch, actor).await.map_err(|error| {
        if error.to_string().contains("copy_conflict") {
            RegionalError::rejected("conflict", "copy_conflict", "复制期间目标已有同标识参数，事务已回滚")
        } else {
            RegionalError::Store(error)
        }
    })?;
    Ok(json!({ "copied": copied, "tables": selected }))
}

async fn load_parameter_rows(
    store: &Store,
    table: &str,
) -> Result<Vec<(String, Value)>, RegionalError> {
    let primary = match table {
        "device_communications" | "device_settings" => "device_id",
        "trunks" => "trunk_id",
        "branches" => "branch_id",
        _ => {
            return Err(RegionalError::rejected("invalid", "copy_scope", "表不在可复制范围"));
        }
    };
    let mut rows = Vec::new();
    let mut offset = 0_i64;
    loop {
        let page = store.list_generic_keyed(table, offset, 500).await?;
        let count = page.len() as i64;
        for (record_key, record) in page {
            let key = match record.get(primary).and_then(Value::as_str) {
                Some(value) if value == record_key => record_key,
                Some(_) => {
                    return Err(RegionalError::rejected(
                        "invalid",
                        "copy_key_mismatch",
                        format!("{table} 的 {primary} 与记录键不一致"),
                    ));
                }
                None => record_key,
            };
            let mut record = record;
            if let Some(object) = record.as_object_mut() {
                object.insert(primary.to_string(), Value::String(key.clone()));
            }
            rows.push((key, record));
        }
        if count < 500 {
            break;
        }
        offset += count;
        if offset > 100_000 {
            return Err(RegionalError::rejected("invalid", "copy_too_large", "参数超过 100000 条，已停止"));
        }
    }
    Ok(rows)
}

fn drop_lease_until() -> String {
    (Utc::now() + chrono::Duration::seconds(30)).to_rfc3339()
}

fn physical_drop_lease_active(lease_until: Option<&str>, now: chrono::DateTime<Utc>) -> bool {
    let Some(value) = lease_until else {
        return false;
    };
    chrono::DateTime::parse_from_rfc3339(value)
        .map(|until| until.with_timezone(&Utc) > now)
        .unwrap_or(false)
}

fn provision_to_error(failure: ProvisionFailure) -> RegionalError {
    RegionalError::rejected("invalid", failure.code, failure.message)
}

fn check_item(name: &str, ok: bool, detail: &str) -> Value {
    json!({"name": name, "ok": ok, "detail": detail})
}

fn now() -> String {
    Utc::now().to_rfc3339()
}
