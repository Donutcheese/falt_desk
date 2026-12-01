//! 迁移只读源库，以验证过的备份写入空 SQLite 目标；不删除源表或备份。
use crate::{read_text, sha256_hex, Store, StoreError, StoreResult, SCHEMA};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::any::{AnyPoolOptions, AnyTypeInfoKind};
use sqlx::{Column, Executor, Row, ValueRef};
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

pub const BACKUP_ALLOWLIST: &[&str] = &[
    "meta",
    "users",
    "sessions",
    "audit_logs",
    "fault_records",
    "generic_records",
    "waves",
    "alarms",
    "notifications",
    "topology_versions",
    "events",
    "jobs",
    "backups",
];

const TABLES: &[&str] = BACKUP_ALLOWLIST;

#[derive(Debug, Clone)]
pub struct MigrationError {
    code: &'static str,
    rule: Option<&'static str>,
}
impl MigrationError {
    fn new(code: &'static str) -> Self {
        Self { code, rule: None }
    }
    fn invalid(rule: &'static str) -> Self {
        Self {
            code: "migration_invalid",
            rule: Some(rule),
        }
    }
    pub fn code(&self) -> &'static str {
        self.code
    }
    pub fn rule(&self) -> Option<&'static str> {
        self.rule
    }
}
impl From<StoreError> for MigrationError {
    fn from(_: StoreError) -> Self {
        Self::new("store")
    }
}
impl From<sqlx::Error> for MigrationError {
    fn from(_: sqlx::Error) -> Self {
        Self::new("store")
    }
}
impl From<std::io::Error> for MigrationError {
    fn from(_: std::io::Error) -> Self {
        Self::new("store")
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Table {
    name: String,
    columns: Vec<String>,
    rows: Vec<Vec<Value>>,
}
#[derive(Clone, Serialize, Deserialize)]
struct Dataset {
    schema_revision: String,
    tables: Vec<Table>,
}
impl Dataset {
    // 完整备份保留全部任务；漂移检查仅排除本次维护的控制记录。
    fn business_tables(&self) -> Vec<Table> {
        self.tables
            .iter()
            .filter(|table| table.name != "backups")
            .cloned()
            .map(|mut table| {
                if table.name == "jobs" {
                    table.rows.retain(|row| {
                        !matches!(
                            row.get(1).and_then(Value::as_str),
                            Some("backup" | "migration")
                        )
                    });
                }
                table
            })
            .collect()
    }
    fn digest(&self) -> String {
        sha256_hex(
            &serde_json::to_vec(&(self.schema_revision.as_str(), self.business_tables()))
                .expect("可序列化快照"),
        )
    }
}
struct Preview {
    subject: String,
    token: String,
    digest: String,
}
#[derive(Default)]
pub(crate) struct MaintenanceState {
    previews: BTreeMap<String, Preview>,
}

async fn dataset(pool: &sqlx::AnyPool) -> StoreResult<Dataset> {
    let mut tx = pool.begin().await?;
    let mut tables = Vec::new();
    let mut size = 0;
    for &name in TABLES {
        let query = format!("SELECT * FROM `{name}` LIMIT 100001");
        let description = (&mut *tx).describe(&query).await?;
        let columns = description
            .columns()
            .iter()
            .map(|column| column.name().to_owned())
            .collect();
        let records = sqlx::query(&query).fetch_all(&mut *tx).await?;
        if records.len() > 100000 {
            return Err(StoreError::Message(
                "维护快照超过十万行限制，请使用数据库原生备份工具".into(),
            ));
        }
        let mut rows = Vec::new();
        for row in records {
            let mut values = Vec::new();
            for (i, column) in row.columns().iter().enumerate() {
                let raw = row.try_get_raw(i)?;
                let value = if raw.is_null() {
                    Value::Null
                } else {
                    match column.type_info().kind() {
                        AnyTypeInfoKind::SmallInt
                        | AnyTypeInfoKind::Integer
                        | AnyTypeInfoKind::BigInt => json!(row.try_get::<i64, _>(i)?),
                        AnyTypeInfoKind::Real | AnyTypeInfoKind::Double => {
                            json!(row.try_get::<f64, _>(i)?)
                        }
                        AnyTypeInfoKind::Text | AnyTypeInfoKind::Blob => {
                            json!(read_text(&row, column.name())?)
                        }
                        _ => return Err(StoreError::Message("不支持的维护快照字段类型".into())),
                    }
                };
                values.push(value);
            }
            size += serde_json::to_vec(&values).unwrap().len();
            if size > 128 * 1024 * 1024 {
                return Err(StoreError::Message("维护快照超过 128 MiB 限制".into()));
            }
            rows.push(values);
        }
        rows.sort_by_cached_key(|row| serde_json::to_string(row).unwrap());
        tables.push(Table {
            name: name.into(),
            columns,
            rows,
        });
    }
    tx.commit().await?;
    let meta = &tables[0];
    let revision = meta
        .rows
        .iter()
        .find(|row| row.first() == Some(&json!("schema_revision")))
        .and_then(|row| row.get(1))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    Ok(Dataset {
        schema_revision: revision,
        tables,
    })
}

fn sqlite_url(path: &Path) -> StoreResult<String> {
    let filename = path
        .to_str()
        .ok_or_else(|| StoreError::Message("路径编码无效".into()))?;
    let encoded: String = filename
        .as_bytes()
        .iter()
        .map(|byte| format!("%{byte:02X}"))
        .collect();
    Ok(format!("sqlite://{encoded}?mode=rw"))
}

fn resolve_target(root: &Path, target: Option<&str>) -> Result<PathBuf, MigrationError> {
    let value = target
        .filter(|text| !text.trim().is_empty())
        .ok_or_else(|| MigrationError::invalid("required"))?;
    let lower = value.to_ascii_lowercase();
    if lower.contains("://")
        || lower.contains("password=")
        || lower.contains("token=")
        || (lower.contains('@') && lower.contains(':'))
    {
        return Err(MigrationError::invalid("credentials_in_target"));
    }
    let path = Path::new(value);
    if path.components().any(|part| part == Component::ParentDir) {
        return Err(MigrationError::invalid("path_traversal"));
    }
    let root = root.canonicalize()?;
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        root.join(path)
    };
    // 检查每一级 reparse point，包含 Windows junction。
    for ancestor in path.ancestors() {
        if let Ok(metadata) = std::fs::symlink_metadata(ancestor) {
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                if metadata.file_attributes() & 0x400 != 0 {
                    return Err(MigrationError::invalid("symlink"));
                }
            }
            if metadata.file_type().is_symlink() {
                return Err(MigrationError::invalid("symlink"));
            }
        }
    }
    let parent = path
        .parent()
        .ok_or_else(|| MigrationError::invalid("outside_data_dir"))?;
    let parent = parent
        .canonicalize()
        .map_err(|_| MigrationError::invalid("target_not_found"))?;
    if !parent.starts_with(&root) {
        return Err(MigrationError::invalid("outside_data_dir"));
    }
    let path = parent.join(
        path.file_name()
            .ok_or_else(|| MigrationError::invalid("target_not_found"))?,
    );
    if path.is_dir() {
        Ok(path.join("migration.sqlite"))
    } else {
        Ok(path)
    }
}

impl Store {
    pub async fn preview_migration(&self, subject: &str) -> Result<Value, MigrationError> {
        let mut state = self.maintenance.lock().await;
        let snapshot = dataset(&self.pool).await?;
        let preview_id = uuid::Uuid::new_v4().to_string();
        let token = uuid::Uuid::new_v4().to_string();
        if state.previews.len() >= 64 {
            state.previews.clear();
        }
        state.previews.insert(
            preview_id.clone(),
            Preview {
                subject: subject.into(),
                token: token.clone(),
                digest: snapshot.digest(),
            },
        );
        Ok(
            json!({"preview_id":preview_id,"source_catalog":if self.mariadb {"mariadb:configured"} else {"sqlite:configured"},
            "schema_revision":snapshot.schema_revision,"snapshot_token":token,"requires_backup":true,"conflicts":[],
            "table_row_counts":snapshot.business_tables().iter().map(|table|json!({"table_name":table.name,"row_count":table.rows.len()})).collect::<Vec<_>>() }),
        )
    }

    pub async fn logical_backup(&self, directory: &Path) -> StoreResult<(String, String)> {
        let snapshot = dataset(&self.pool).await?;
        std::fs::create_dir_all(directory)?;
        let id = uuid::Uuid::new_v4().to_string();
        let path = directory.join(format!("{id}.json"));
        let bytes = serde_json::to_vec(&snapshot)
            .map_err(|error| StoreError::Message(error.to_string()))?;
        std::fs::write(&path, &bytes)?;
        let digest = sha256_hex(&bytes);
        sqlx::query("INSERT INTO backups(id,path,digest,created_at,note) VALUES(?,?,?,?,?)")
            .bind(&id)
            .bind(path.to_string_lossy().as_ref())
            .bind(&digest)
            .bind(chrono::Utc::now().to_rfc3339())
            .bind("一致性逻辑备份")
            .execute(&self.pool)
            .await?;
        Ok((id, digest))
    }

    pub async fn execute_migration(
        &self,
        subject: &str,
        body: &Value,
        key: &str,
        root: &Path,
    ) -> Result<String, MigrationError> {
        if key.is_empty()
            || key.len() > 128
            || !key.bytes().all(|byte| (0x21..=0x7e).contains(&byte))
        {
            return Err(MigrationError::new("idempotency_invalid"));
        }
        let target = resolve_target(root, body.get("target").and_then(Value::as_str))?;
        let key = format!(
            "migration:{}",
            sha256_hex(format!("{subject}:{key}").as_bytes())
        );
        let request = json!({"preview_id":body["preview_id"],"backup_id":body["backup_id"],
            "snapshot_token":body["snapshot_token"],"target":sha256_hex(target.to_string_lossy().as_bytes())});
        if body
            .get("confirmation")
            .is_some_and(|value| value.as_str() != Some("确认执行旧表迁移"))
        {
            return Err(MigrationError::new("confirmation_invalid"));
        }
        let state = self.maintenance.lock().await;
        if let Some(row) =
            sqlx::query("SELECT job_id,request_json FROM jobs WHERE idempotency_key=?")
                .bind(&key)
                .fetch_optional(&self.pool)
                .await?
        {
            if serde_json::from_str::<Value>(&read_text(&row, "request_json")?)
                .ok()
                .as_ref()
                != Some(&request)
            {
                return Err(MigrationError::new("idempotency_conflict"));
            }
            return Ok(read_text(&row, "job_id")?);
        }
        let supplied = Path::new(body["target"].as_str().unwrap_or(""));
        let supplied = if supplied.is_absolute() {
            supplied.to_path_buf()
        } else {
            root.join(supplied)
        };
        if supplied.is_dir()
            && std::fs::read_dir(target.parent().expect("目录目标具有父目录"))?
                .next()
                .is_some()
        {
            return Err(MigrationError::new("migration_target_not_empty"));
        }
        let preview_id = body["preview_id"].as_str().unwrap_or("");
        let preview = state
            .previews
            .get(preview_id)
            .filter(|preview| {
                preview.subject == subject
                    && Some(preview.token.as_str()) == body["snapshot_token"].as_str()
            })
            .ok_or_else(|| MigrationError::new("migration_preview_stale"))?;
        if dataset(&self.pool).await?.digest() != preview.digest {
            return Err(MigrationError::new("migration_preview_stale"));
        }
        let backup_id = body["backup_id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or_else(|| MigrationError::new("backup_required"))?;
        let backup = sqlx::query("SELECT path,digest FROM backups WHERE id=?")
            .bind(backup_id)
            .fetch_optional(&self.pool)
            .await?
            .ok_or_else(|| MigrationError::new("backup_mismatch"))?;
        let backup_path = PathBuf::from(read_text(&backup, "path")?);
        let bytes = std::fs::read(&backup_path)?;
        if sha256_hex(&bytes) != read_text(&backup, "digest")? {
            return Err(MigrationError::new("backup_mismatch"));
        }
        let snapshot = if backup_path.extension().and_then(|s| s.to_str()) == Some("json") {
            serde_json::from_slice::<Dataset>(&bytes)
                .map_err(|_| MigrationError::new("backup_mismatch"))?
        } else {
            let pool = AnyPoolOptions::new()
                .max_connections(1)
                .connect(&sqlite_url(&backup_path)?)
                .await?;
            let result = dataset(&pool).await?;
            pool.close().await;
            result
        };
        if snapshot.digest() != preview.digest {
            return Err(MigrationError::new("backup_mismatch"));
        }
        if target.exists() && std::fs::metadata(&target)?.len() > 0 {
            let pool = AnyPoolOptions::new()
                .max_connections(1)
                .connect(&sqlite_url(&target)?)
                .await
                .map_err(|_| MigrationError::new("migration_target_not_empty"))?;
            let count:i64=sqlx::query("SELECT COUNT(*) AS n FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'").fetch_one(&pool).await?.try_get("n")?;
            pool.close().await;
            if count > 0 {
                return Err(MigrationError::new("migration_target_not_empty"));
            }
        }
        if !target.exists() {
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&target)?;
        }
        let job = self
            .create_job("migration", &request, Some(&key), None, "queued")
            .await?;
        let store = self.clone();
        let job_id = job.clone();
        let actor = subject.to_owned();
        tokio::spawn(async move {
            let result = restore_dataset(&target, &snapshot).await;
            let (status, payload) = match result {
                Ok(()) => (
                    "succeeded",
                    json!({"target_digest":request["target"],"table_count":snapshot.tables.len()}),
                ),
                Err(_) => (
                    "failed",
                    json!({"code":"migration_failed","message":"迁移失败，目标未完成提交"}),
                ),
            };
            let _ = sqlx::query("UPDATE jobs SET status=?,result_json=? WHERE job_id=?")
                .bind(status)
                .bind(payload.to_string())
                .bind(&job_id)
                .execute(&store.pool)
                .await;
            let _ = store
                .publish_entity_event(
                    "job.changed",
                    &job_id,
                    &json!({"job_id": job_id.clone(), "status": status, "result": payload}),
                )
                .await;
            let _ = store
                .append_audit(
                    &actor,
                    &actor,
                    "migration.execute",
                    "migration",
                    &job_id,
                    status,
                    "目标仅记录摘要",
                )
                .await;
        });
        Ok(job)
    }

    pub async fn cleanup_migration(
        &self,
        subject: &str,
        preview_id: Option<&str>,
    ) -> Result<usize, MigrationError> {
        let mut state = self.maintenance.lock().await;
        let before = state.previews.len();
        state.previews.retain(|id, preview| {
            preview.subject != subject || preview_id.is_some_and(|selected| selected != id)
        });
        Ok(before - state.previews.len())
    }

    pub async fn list_backups(&self) -> StoreResult<Value> {
        let rows =
            sqlx::query("SELECT id,digest,created_at,path FROM backups ORDER BY created_at DESC")
                .fetch_all(&self.pool)
                .await?;
        let mut records = Vec::new();
        for row in rows {
            records.push(json!({"id":read_text(&row,"id")?,"digest":read_text(&row,"digest")?,"created_at":read_text(&row,"created_at")?,
            "size_bytes":std::fs::metadata(read_text(&row,"path")?).ok().map(|metadata|metadata.len())}));
        }
        Ok(json!({"records":records,"total":records.len(),"offset":0,"limit":records.len()}))
    }

    /// 备份保留策略：只保留最新 `keep` 份备份，更旧的备份连同磁盘文件一起删除。
    ///
    /// docx 段 242「数据库定期自动备份」：定期备份必须有保留上限，否则备份目录会被逐日撑满。
    pub async fn prune_backups(&self, keep: i64) -> StoreResult<Value> {
        let keep = keep.clamp(1, 365);
        let rows = sqlx::query(
            "SELECT id,path,digest,created_at FROM backups ORDER BY created_at DESC, id DESC",
        )
        .fetch_all(&self.pool)
        .await?;
        let scanned = rows.len();
        let mut retained = 0i64;
        let mut items = Vec::new();
        for (index, row) in rows.into_iter().enumerate() {
            let id: String = read_text(&row, "id")?;
            let path: String = read_text(&row, "path")?;
            let created_at: String = read_text(&row, "created_at")?;
            let digest: String = read_text(&row, "digest")?;
            if index < keep as usize {
                retained += 1;
                continue;
            }
            let file_removed = if path.is_empty() {
                false
            } else {
                std::fs::remove_file(&path).is_ok()
            };
            sqlx::query("DELETE FROM backups WHERE id = ?")
                .bind(&id)
                .execute(&self.pool)
                .await?;
            items.push(json!({
                "id": id,
                "path": path,
                "digest": digest,
                "created_at": created_at,
                "file_removed": file_removed,
            }));
        }
        Ok(json!({
            "keep": keep,
            "scanned": scanned,
            "retained": retained,
            "removed": items.len(),
            "items": items,
            "caliber": "按 created_at 倒序保留最新 keep 份备份，超出部分删除备份记录与磁盘文件；keep 取值 1–365。",
        }))
    }

    /// 校验一份备份：重读磁盘文件重算 sha256，与登记时的 digest 比对。
    ///
    /// docx 段 242：定期备份只有通过校验才算「可用于恢复」，避免拿到被截断或覆盖的文件。
    pub async fn verify_backup(&self, backup_id: &str) -> StoreResult<Option<Value>> {
        let row = sqlx::query("SELECT id,path,digest,created_at FROM backups WHERE id = ?")
            .bind(backup_id)
            .fetch_optional(&self.pool)
            .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let id: String = read_text(&row, "id")?;
        let path: String = read_text(&row, "path")?;
        let expected: String = read_text(&row, "digest")?;
        let created_at: String = read_text(&row, "created_at")?;
        let bytes = std::fs::read(&path).ok();
        let (exists, actual, size_bytes) = match &bytes {
            Some(bytes) => (true, Some(sha256_hex(bytes)), Some(bytes.len() as i64)),
            None => (false, None, None),
        };
        let ok = actual.as_deref() == Some(expected.as_str());
        let reason = if !exists {
            Some("missing")
        } else if !ok {
            Some("digest_mismatch")
        } else {
            None
        };
        Ok(Some(json!({
            "id": id,
            "path": path,
            "created_at": created_at,
            "exists": exists,
            "size_bytes": size_bytes,
            "digest_expected": expected,
            "digest_actual": actual,
            "ok": ok,
            "reason": reason,
            "checked_at": chrono::Utc::now().to_rfc3339(),
        })))
    }

    /// 最近的备份任务（含定时任务），按创建时间倒序。
    ///
    /// 定时备份的「上次运行结果」直接读任务记录，不另建状态表。
    pub async fn latest_backup_jobs(&self, limit: i64) -> StoreResult<Value> {
        let limit = limit.clamp(1, 50);
        let rows = sqlx::query(
            "SELECT job_id,status,request_json,result_json,created_at FROM jobs WHERE kind = 'backup' ORDER BY created_at DESC LIMIT ?",
        )
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        let mut records = Vec::new();
        for row in rows {
            let request: String = read_text(&row, "request_json")?;
            let result: Option<String> = row
                .try_get::<Option<String>, _>("result_json")
                .ok()
                .flatten();
            records.push(json!({
                "job_id": read_text(&row, "job_id")?,
                "status": read_text(&row, "status")?,
                "created_at": read_text(&row, "created_at")?,
                "request": serde_json::from_str::<Value>(&request).unwrap_or(Value::Null),
                "result": result
                    .as_deref()
                    .and_then(|text| serde_json::from_str::<Value>(text).ok()),
            }));
        }
        Ok(json!({"records": records, "total": records.len(), "limit": limit}))
    }

    pub async fn finish_maintenance_job(
        &self,
        id: &str,
        status: &str,
        result: &Value,
    ) -> StoreResult<()> {
        sqlx::query("UPDATE jobs SET status=?,result_json=? WHERE job_id=?")
            .bind(status)
            .bind(result.to_string())
            .bind(id)
            .execute(&self.pool)
            .await?;
        if let Err(error) = self
            .publish_entity_event(
                "job.changed",
                id,
                &json!({"job_id": id, "status": status, "result": result}),
            )
            .await
        {
            tracing::warn!(target: "persistence.events", %error, "job.changed 事件发布失败");
        }
        Ok(())
    }
}

async fn restore_dataset(target: &Path, data: &Dataset) -> StoreResult<()> {
    let pool = AnyPoolOptions::new()
        .max_connections(1)
        .connect(&sqlite_url(target)?)
        .await?;
    let mut tx = pool.begin().await?;
    let count: i64 = sqlx::query(
        "SELECT COUNT(*) AS n FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'",
    )
    .fetch_one(&mut *tx)
    .await?
    .try_get("n")?;
    if count > 0 {
        return Err(StoreError::Message("目标非空".into()));
    }
    for statement in SCHEMA
        .split(';')
        .map(str::trim)
        .filter(|sql| !sql.is_empty())
    {
        sqlx::query(statement).execute(&mut *tx).await?;
    }
    for table in &data.tables {
        if !TABLES.contains(&table.name.as_str())
            || table.columns.iter().any(|column| {
                !column
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
            })
        {
            return Err(StoreError::Message("备份字段非法".into()));
        }
        let columns = table
            .columns
            .iter()
            .map(|column| format!("`{column}`"))
            .collect::<Vec<_>>()
            .join(",");
        let placeholders = vec!["?"; table.columns.len()].join(",");
        let sql = format!(
            "INSERT INTO `{}` ({columns}) VALUES ({placeholders})",
            table.name
        );
        for row in &table.rows {
            let mut query = sqlx::query(&sql);
            for value in row {
                query = match value {
                    Value::Null => query.bind(Option::<String>::None),
                    Value::String(value) => query.bind(value),
                    Value::Number(value) if value.is_i64() => query.bind(value.as_i64().unwrap()),
                    Value::Number(value) => query.bind(value.as_f64().unwrap()),
                    _ => return Err(StoreError::Message("备份值非法".into())),
                };
            }
            query.execute(&mut *tx).await?;
        }
    }
    tx.commit().await?;
    pool.close().await;
    Ok(())
}


/// 备份恢复演练：把一份备份（逻辑 JSON 或 SQLite 快照）物化成独立的空 SQLite 副本，
/// 再回读各表行数与备份内的期望值比对，返回可核对的 JSON 报告。
///
/// 只读备份、只写目标副本；不碰运行库，也不覆盖已有文件。
pub async fn drill_restore(backup: &Path, target: &Path) -> StoreResult<Value> {
    // 演练是被 CLI 直接调用的：`sqlx::any` 的驱动必须先装好，否则连不上任何库。
    sqlx::any::install_default_drivers();
    let bytes = std::fs::read(backup)?;
    if bytes.is_empty() {
        return Err(StoreError::Message("备份文件是空的".into()));
    }
    let snapshot = if backup.extension().and_then(|part| part.to_str()) == Some("json") {
        serde_json::from_slice::<Dataset>(&bytes)
            .map_err(|error| StoreError::Message(format!("备份不是合法的逻辑快照：{error}")))?
    } else {
        let pool = AnyPoolOptions::new()
            .max_connections(1)
            .connect(&sqlite_url(backup)?)
            .await?;
        let loaded = dataset(&pool).await;
        pool.close().await;
        loaded?
    };
    if snapshot.tables.is_empty() {
        return Err(StoreError::Message("备份里没有任何表".into()));
    }
    if target.exists() {
        return Err(StoreError::Message(
            "目标已存在，演练只写新文件（先删掉旧副本再跑）".into(),
        ));
    }
    if let Some(parent) = target.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    // `restore_dataset` 用 `mode=rw` 连目标库：必须先落一个空文件，否则 SQLite 报「打不开数据库文件」。
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(target)?;
    restore_dataset(target, &snapshot).await?;

    let pool = AnyPoolOptions::new()
        .max_connections(1)
        .connect(&sqlite_url(target)?)
        .await?;
    let mut tables = Vec::new();
    let mut expected_rows = 0usize;
    let mut restored_rows = 0usize;
    let mut mismatches = Vec::new();
    for &name in TABLES {
        let expected = snapshot
            .tables
            .iter()
            .find(|table| table.name == name)
            .map(|table| table.rows.len())
            .unwrap_or(0);
        let restored: i64 = sqlx::query(&format!("SELECT COUNT(*) AS n FROM `{name}`"))
            .fetch_one(&pool)
            .await?
            .try_get("n")?;
        let restored = restored.max(0) as usize;
        expected_rows += expected;
        restored_rows += restored;
        if restored != expected {
            mismatches.push(name.to_owned());
        }
        tables.push(json!({
            "table": name,
            "expected": expected,
            "restored": restored,
            "ok": restored == expected,
        }));
    }
    pool.close().await;

    Ok(json!({
        "ok": mismatches.is_empty(),
        "backup": backup.display().to_string(),
        "target": target.display().to_string(),
        "schema_revision": snapshot.schema_revision,
        "tables": tables,
        "expected_rows": expected_rows,
        "restored_rows": restored_rows,
        "mismatches": mismatches,
        "caliber": "演练副本只用于核对行数：备份只读、目标只写新文件、恢复过程不写运行库。",
    }))
}
