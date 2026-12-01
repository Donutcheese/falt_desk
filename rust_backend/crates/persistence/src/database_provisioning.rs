//! 受控的 MariaDB 物理建库。
//!
//! 数据库名只接受服务端生成的 `fl_test_` / `fl_region_` 标识，显示名称永不进入 DDL。
//! `DROP DATABASE` 只接受本平台生成的 `fl_test_` / `fl_region_` 名称。

use std::collections::HashSet;
use std::time::Duration;

use sqlx::any::AnyPoolOptions;
use sqlx::{AnyPool, Row};

use crate::{read_text, Store, StoreError};

pub const REGIONAL_OWNER_KEY: &str = "regional_owner";

pub const META_DDL: &str = "CREATE TABLE IF NOT EXISTS meta (`key` VARCHAR(191) PRIMARY KEY, value LONGTEXT NOT NULL) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    Acceptance,
    Production,
}

impl Purpose {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "acceptance" => Some(Self::Acceptance),
            "production" => Some(Self::Production),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Acceptance => "acceptance",
            Self::Production => "production",
        }
    }

    pub fn prefix(self) -> &'static str {
        match self {
            Self::Acceptance => "fl_test_",
            Self::Production => "fl_region_",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProvisionFailure {
    pub code: &'static str,
    pub message: &'static str,
}

impl ProvisionFailure {
    pub const fn new(code: &'static str, message: &'static str) -> Self {
        Self { code, message }
    }
}

pub fn generate_database_name(purpose: Purpose) -> String {
    let token = uuid::Uuid::new_v4().simple().to_string();
    format!("{}{}", purpose.prefix(), &token[..20])
}

pub fn is_generated_database_name(name: &str) -> bool {
    let rest = name
        .strip_prefix("fl_test_")
        .or_else(|| name.strip_prefix("fl_region_"));
    match rest {
        Some(rest) => {
            (8..=40).contains(&rest.len())
                && rest
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        }
        None => false,
    }
}

pub fn is_safe_identifier(name: &str) -> bool {
    let mut chars = name.bytes();
    matches!(chars.next(), Some(byte) if byte.is_ascii_lowercase())
        && (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}

pub fn validate_region_code(code: &str) -> bool {
    let mut chars = code.bytes();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_lowercase()
        && (2..=32).contains(&code.len())
        && code.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_' || byte == b'-'
        })
}

pub fn validate_display_name(name: &str) -> bool {
    let count = name.chars().count();
    (1..=64).contains(&count) && name.chars().all(|ch| !ch.is_control())
}

pub fn validate_idempotency_key(key: &str) -> bool {
    (1..=128).contains(&key.len())
        && key.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-' || byte == b'.'
        })
}

pub fn classify_database_error(raw: &str) -> ProvisionFailure {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("access denied")
        || lower.contains("command denied")
        || lower.contains("1044")
        || lower.contains("1045")
    {
        return ProvisionFailure::new("provision_forbidden", "初始化账号没有建库或初始化权限");
    }
    if lower.contains("unknown database") {
        return ProvisionFailure::new("database_missing", "目标数据库不存在");
    }
    if lower.contains("duplicate") || lower.contains("unique constraint") {
        return ProvisionFailure::new("constraint_conflict", "地区编号或数据库标识冲突");
    }
    if lower.contains("connection refused") || lower.contains("can't connect") || lower.contains("timed out")
    {
        return ProvisionFailure::new("server_unreachable", "数据库服务器不可达");
    }
    ProvisionFailure::new("provision_failed", "数据库操作失败")
}

fn failure_from_sql(error: sqlx::Error) -> ProvisionFailure {
    classify_database_error(&error.to_string())
}

fn failure_from_store(error: StoreError) -> ProvisionFailure {
    classify_database_error(&error.to_string())
}

pub fn rewrite_database(url: &str, database: &str) -> Result<String, ProvisionFailure> {
    if !is_safe_identifier(database) && database != "mysql" {
        return Err(ProvisionFailure::new(
            "identifier_rejected",
            "数据库标识不在允许的字符集内",
        ));
    }
    let Some((scheme, rest)) = url.split_once("://") else {
        return Err(ProvisionFailure::new("server_profile_unavailable", "建库服务器配置无效"));
    };
    if scheme != "mysql" && scheme != "mariadb" {
        return Err(ProvisionFailure::new("server_profile_unavailable", "建库服务器配置无效"));
    }
    let (before_query, query) = match rest.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (rest, None),
    };
    let Some(at) = before_query.rfind('@') else {
        return Err(ProvisionFailure::new("server_profile_unavailable", "建库服务器配置无效"));
    };
    let after_at = &before_query[at + 1..];
    let Some(slash) = after_at.find('/') else {
        return Err(ProvisionFailure::new("server_profile_unavailable", "建库服务器配置无效"));
    };
    let host = &after_at[..slash];
    if host.is_empty() {
        return Err(ProvisionFailure::new("server_profile_unavailable", "建库服务器配置无效"));
    }
    let mut rewritten = format!(
        "{scheme}://{}{host}/{database}",
        &before_query[..=at]
    );
    if let Some(query) = query {
        rewritten.push('?');
        rewritten.push_str(query);
    }
    Ok(rewritten)
}

pub fn url_host_port(url: &str) -> Option<(String, u16)> {
    let (_, rest) = url.split_once("://")?;
    let (before_query, _) = match rest.split_once('?') {
        Some((path, _)) => (path, ()),
        None => (rest, ()),
    };
    let at = before_query.rfind('@')?;
    let after_at = &before_query[at + 1..];
    let hostport = after_at.split('/').next().unwrap_or("");
    if hostport.is_empty() {
        return None;
    }
    if let Some((host, port)) = hostport.rsplit_once(':') {
        let port = port.parse::<u16>().ok()?;
        if host.is_empty() {
            return None;
        }
        Some((host.to_string(), port))
    } else {
        Some((hostport.to_string(), 3306))
    }
}

pub async fn open_server_pool(url: &str) -> Result<AnyPool, ProvisionFailure> {
    if !(url.starts_with("mysql://") || url.starts_with("mariadb://")) {
        return Err(ProvisionFailure::new(
            "server_profile_unavailable",
            "建库服务器配置无效",
        ));
    }
    sqlx::any::install_default_drivers();
    let normalized = url.replacen("mariadb://", "mysql://", 1);
    AnyPoolOptions::new()
        .max_connections(2)
        .acquire_timeout(Duration::from_secs(8))
        .after_connect(|connection, _| {
            Box::pin(async move {
                sqlx::query("SET time_zone = '+00:00'")
                    .execute(&mut *connection)
                    .await?;
                sqlx::query("SET NAMES utf8mb4 COLLATE utf8mb4_unicode_ci")
                    .execute(&mut *connection)
                    .await?;
                Ok(())
            })
        })
        .connect(&normalized)
        .await
        .map_err(failure_from_sql)
}

pub async fn database_exists(init_url: &str, database_name: &str) -> Result<bool, ProvisionFailure> {
    if !is_safe_identifier(database_name) {
        return Err(ProvisionFailure::new(
            "identifier_rejected",
            "数据库标识不在允许的字符集内",
        ));
    }
    let admin = rewrite_database(init_url, "mysql")?;
    let pool = open_server_pool(&admin).await?;
    let count: i64 = sqlx::query(
        "SELECT COUNT(*) AS n FROM information_schema.schemata WHERE schema_name = ?",
    )
    .bind(database_name)
    .fetch_one(&pool)
    .await
    .map_err(failure_from_sql)?
    .try_get("n")
    .map_err(failure_from_sql)?;
    Ok(count > 0)
}

pub async fn list_schema_names(init_url: &str) -> Result<Vec<String>, ProvisionFailure> {
    let admin = rewrite_database(init_url, "mysql")?;
    let pool = open_server_pool(&admin).await?;
    let rows = sqlx::query(
        "SELECT schema_name AS name FROM information_schema.schemata ORDER BY schema_name",
    )
    .fetch_all(&pool)
    .await
    .map_err(failure_from_sql)?;
    let mut names = Vec::with_capacity(rows.len());
    for row in rows {
        names.push(read_text(&row, "name").map_err(failure_from_sql)?);
    }
    Ok(names)
}

pub async fn count_base_tables(init_url: &str, database_name: &str) -> Result<i64, ProvisionFailure> {
    if !is_safe_identifier(database_name) {
        return Err(ProvisionFailure::new(
            "identifier_rejected",
            "数据库标识不在允许的字符集内",
        ));
    }
    let admin = rewrite_database(init_url, "mysql")?;
    let pool = open_server_pool(&admin).await?;
    let count: i64 = sqlx::query(
        "SELECT COUNT(*) AS n FROM information_schema.tables WHERE table_schema = ? AND table_type = 'BASE TABLE'",
    )
    .bind(database_name)
    .fetch_one(&pool)
    .await
    .map_err(failure_from_sql)?
    .try_get("n")
    .map_err(failure_from_sql)?;
    Ok(count)
}

pub async fn create_physical_database(
    init_url: &str,
    database_name: &str,
) -> Result<(), ProvisionFailure> {
    if !is_generated_database_name(database_name) {
        return Err(ProvisionFailure::new(
            "identifier_rejected",
            "拒绝创建未受控的数据库标识",
        ));
    }
    if database_exists(init_url, database_name).await? {
        return Err(ProvisionFailure::new(
            "database_exists",
            "同名数据库已存在，拒绝覆盖或删除",
        ));
    }
    let admin = rewrite_database(init_url, "mysql")?;
    let pool = open_server_pool(&admin).await?;
    let statement = format!(
        "CREATE DATABASE `{database_name}` CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci"
    );
    sqlx::raw_sql(&statement)
        .execute(&pool)
        .await
        .map_err(failure_from_sql)?;
    Ok(())
}

/// 只删除本平台生成的 `fl_test_` / `fl_region_` 库。拒绝 `cepri_data`、`cepri_test` 和任意其他名字。
pub async fn drop_physical_database(
    init_url: &str,
    database_name: &str,
) -> Result<(), ProvisionFailure> {
    if database_name == "cepri_data" || database_name == "cepri_test" || !is_generated_database_name(database_name) {
        return Err(ProvisionFailure::new(
            "drop_refused",
            "只允许删除本平台生成的临时或地区库，拒绝生产库和任意库名",
        ));
    }
    let admin = rewrite_database(init_url, "mysql")?;
    let pool = open_server_pool(&admin).await?;
    let statement = format!("DROP DATABASE `{database_name}`");
    sqlx::raw_sql(&statement)
        .execute(&pool)
        .await
        .map_err(failure_from_sql)?;
    Ok(())
}

/// 统计地区业务库里尚未结束的任务。连接失败必须向上返回，不能当成 0。
pub async fn count_open_jobs(init_url: &str, database_name: &str) -> Result<i64, ProvisionFailure> {
    if !is_generated_database_name(database_name) {
        return Err(ProvisionFailure::new(
            "drop_refused",
            "只统计本平台生成库里的任务",
        ));
    }
    let url = rewrite_database(init_url, database_name)?;
    let pool = open_server_pool(&url).await?;
    let count: i64 = sqlx::query("SELECT COUNT(*) AS n FROM jobs WHERE status IN ('queued', 'running')")
        .fetch_one(&pool)
        .await
        .map_err(failure_from_sql)?
        .try_get("n")
        .map_err(failure_from_sql)?;
    Ok(count)
}

pub async fn claim_owner(
    init_url: &str,
    database_name: &str,
    database_id: &str,
) -> Result<(), ProvisionFailure> {
    if !is_generated_database_name(database_name) {
        return Err(ProvisionFailure::new(
            "identifier_rejected",
            "拒绝认领未受控的数据库标识",
        ));
    }
    let url = rewrite_database(init_url, database_name)?;
    let pool = open_server_pool(&url).await?;
    sqlx::raw_sql(META_DDL)
        .execute(&pool)
        .await
        .map_err(failure_from_sql)?;
    let existing = sqlx::query("SELECT value FROM meta WHERE `key` = ?")
        .bind(REGIONAL_OWNER_KEY)
        .fetch_optional(&pool)
        .await
        .map_err(failure_from_sql)?;
    if let Some(row) = existing {
        let owner = read_text(&row, "value").map_err(failure_from_sql)?;
        if owner != database_id {
            return Err(ProvisionFailure::new(
                "unowned_database",
                "目标库归属与登记不一致，拒绝接管",
            ));
        }
        return Ok(());
    }
    sqlx::query("INSERT INTO meta(`key`, value) VALUES (?, ?)")
        .bind(REGIONAL_OWNER_KEY)
        .bind(database_id)
        .execute(&pool)
        .await
        .map_err(failure_from_sql)?;
    Ok(())
}

pub async fn read_owner(
    init_url: &str,
    database_name: &str,
) -> Result<Option<String>, ProvisionFailure> {
    if !is_safe_identifier(database_name) {
        return Err(ProvisionFailure::new(
            "identifier_rejected",
            "数据库标识不在允许的字符集内",
        ));
    }
    let url = rewrite_database(init_url, database_name)?;
    let pool = match open_server_pool(&url).await {
        Ok(pool) => pool,
        Err(error) if error.code == "database_missing" => return Ok(None),
        Err(error) => return Err(error),
    };
    let row = sqlx::query("SELECT value FROM meta WHERE `key` = ?")
        .bind(REGIONAL_OWNER_KEY)
        .fetch_optional(&pool)
        .await;
    match row {
        Ok(Some(row)) => Ok(Some(read_text(&row, "value").map_err(failure_from_sql)?)),
        Ok(None) => Ok(None),
        Err(error) => {
            let text = error.to_string().to_ascii_lowercase();
            if text.contains("doesn't exist") || text.contains("no such table") || text.contains("1146")
            {
                Ok(None)
            } else {
                Err(failure_from_sql(error))
            }
        }
    }
}

pub async fn migrate_owned(init_url: &str, database_name: &str) -> Result<Store, ProvisionFailure> {
    if !is_generated_database_name(database_name) {
        return Err(ProvisionFailure::new(
            "identifier_rejected",
            "拒绝初始化未受控的数据库标识",
        ));
    }
    let url = rewrite_database(init_url, database_name)?;
    Store::connect_mariadb(&url, true)
        .await
        .map_err(failure_from_store)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StructureCheck {
    pub schema_revision: Option<String>,
    pub revision_ok: bool,
    pub missing_views: Vec<String>,
    pub owner: Option<String>,
    pub owner_ok: bool,
    pub read_write_ok: bool,
}

pub async fn inspect_structure(
    url: &str,
    expected_owner: &str,
) -> Result<StructureCheck, ProvisionFailure> {
    let pool = open_server_pool(url).await?;
    let revision_row = sqlx::query("SELECT value FROM meta WHERE `key` = 'schema_revision'")
        .fetch_optional(&pool)
        .await
        .map_err(failure_from_sql)?;
    let schema_revision = match revision_row {
        Some(row) => Some(read_text(&row, "value").map_err(failure_from_sql)?),
        None => None,
    };
    let owner_row = sqlx::query("SELECT value FROM meta WHERE `key` = ?")
        .bind(REGIONAL_OWNER_KEY)
        .fetch_optional(&pool)
        .await
        .map_err(failure_from_sql)?;
    let owner = match owner_row {
        Some(row) => Some(read_text(&row, "value").map_err(failure_from_sql)?),
        None => None,
    };
    let rows = sqlx::query(
        "SELECT table_name AS name FROM information_schema.views WHERE table_schema = DATABASE()",
    )
    .fetch_all(&pool)
    .await
    .map_err(failure_from_sql)?;
    let mut present = HashSet::new();
    for row in rows {
        present.insert(read_text(&row, "name").map_err(failure_from_sql)?);
    }
    let mut missing_views = Vec::new();
    for table in crate::docx_views::DOCX_TABLES {
        if !present.contains(table.view) || !view_is_usable(&pool, table).await? {
            missing_views.push(table.view.to_string());
        }
    }
    for table in REQUIRED_BASE_TABLES {
        if !base_table_is_readable(&pool, table).await? {
            missing_views.push((*table).to_string());
        }
    }
    missing_views.sort();
    let revision_ok = schema_revision.as_deref() == Some(domain::SCHEMA_REVISION);
    let owner_ok = owner.as_deref() == Some(expected_owner);
    Ok(StructureCheck {
        schema_revision,
        revision_ok,
        missing_views,
        owner,
        owner_ok,
        read_write_ok: false,
    })
}

pub(crate) const REQUIRED_BASE_TABLES: &[&str] = &[
    "meta",
    "users",
    "generic_records",
    "waves",
    "fault_records",
    "alarm_records",
];

pub(crate) async fn view_is_usable(pool: &AnyPool, table: &crate::docx_views::DocxTable) -> Result<bool, ProvisionFailure> {
    let statement = format!("SELECT * FROM `{}` LIMIT 1", table.view);
    if sqlx::query(&statement).fetch_optional(pool).await.is_err() {
        return Ok(false);
    }
    let rows = sqlx::query(
        "SELECT column_name AS name FROM information_schema.columns WHERE table_schema = DATABASE() AND table_name = ?",
    )
    .bind(table.view)
    .fetch_all(pool)
    .await
    .map_err(failure_from_sql)?;
    let mut have = HashSet::new();
    for row in rows {
        have.insert(read_text(&row, "name").map_err(failure_from_sql)?);
    }
    Ok(crate::docx_views::columns_of(table)
        .iter()
        .all(|column| have.contains(column.name)))
}

pub(crate) async fn base_table_is_readable(pool: &AnyPool, table: &str) -> Result<bool, ProvisionFailure> {
    if !is_safe_identifier(table) {
        return Ok(false);
    }
    let statement = format!("SELECT * FROM `{table}` LIMIT 1");
    Ok(sqlx::query(&statement).fetch_optional(pool).await.is_ok())
}

/// 每次使用独立的 `meta` 主键，避免并发检查互相覆盖或删掉别人的探针。
pub async fn probe_read_write(url: &str) -> Result<(), ProvisionFailure> {
    let pool = open_server_pool(url).await?;
    let key = format!("regional_rw_probe_{}", uuid::Uuid::new_v4().simple());
    let token = uuid::Uuid::new_v4().simple().to_string();
    let inserted = sqlx::query("INSERT INTO meta(`key`, value) VALUES (?, ?)")
        .bind(&key)
        .bind(&token)
        .execute(&pool)
        .await;
    let echoed = if inserted.is_ok() {
        let row = sqlx::query("SELECT value FROM meta WHERE `key` = ?")
            .bind(&key)
            .fetch_optional(&pool)
            .await;
        match row {
            Ok(Some(row)) => read_text(&row, "value").ok(),
            _ => None,
        }
    } else {
        None
    };
    let deleted = sqlx::query("DELETE FROM meta WHERE `key` = ?")
        .bind(&key)
        .execute(&pool)
        .await
        .map_err(failure_from_sql)?;
    if echoed.as_deref() != Some(token.as_str()) || deleted.rows_affected() != 1 {
        return Err(ProvisionFailure::new(
            "read_write_failed",
            "有界写入没有读回原值，或探针清理失败",
        ));
    }
    Ok(())
}

pub async fn verify_runtime_access(url: &str) -> Result<RuntimeAccess, ProvisionFailure> {
    let pool = open_server_pool(url).await?;
    let mut missing = Vec::new();
    for table in REQUIRED_BASE_TABLES {
        if !base_table_is_readable(&pool, table).await? {
            missing.push((*table).to_string());
        }
    }
    for table in crate::docx_views::DOCX_TABLES {
        if !view_is_usable(&pool, table).await? {
            missing.push(table.view.to_string());
        }
    }
    let (write_ok, cleanup_ok) = probe_generic_record(&pool).await?;
    Ok(RuntimeAccess {
        ok: missing.is_empty() && write_ok && cleanup_ok,
        missing,
        write_ok,
        cleanup_ok,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeAccess {
    pub ok: bool,
    pub missing: Vec<String>,
    pub write_ok: bool,
    pub cleanup_ok: bool,
}

async fn probe_generic_record(pool: &AnyPool) -> Result<(bool, bool), ProvisionFailure> {
    let key = format!("regional_probe_{}", uuid::Uuid::new_v4().simple());
    let token = uuid::Uuid::new_v4().simple().to_string();
    if sqlx::query(
        "INSERT INTO generic_records(table_id, record_key, body) VALUES ('regional_probe', ?, ?)",
    )
    .bind(&key)
    .bind(&token)
    .execute(pool)
    .await
    .is_err()
    {
        return Ok((false, true));
    }
    let row = sqlx::query(
        "SELECT body FROM generic_records WHERE table_id = 'regional_probe' AND record_key = ?",
    )
    .bind(&key)
    .fetch_optional(pool)
    .await
    .map_err(failure_from_sql)?;
    let echoed = row.and_then(|row| read_text(&row, "body").ok());
    let deleted = sqlx::query(
        "DELETE FROM generic_records WHERE table_id = 'regional_probe' AND record_key = ?",
    )
    .bind(&key)
    .execute(pool)
    .await
    .map_err(failure_from_sql)?;
    let cleanup_ok = deleted.rows_affected() == 1;
    Ok((echoed.as_deref() == Some(token.as_str()) && cleanup_ok, cleanup_ok))
}

pub async fn write_generic_sample(
    init_url: &str,
    database_name: &str,
    key: &str,
    body: &str,
) -> Result<(), ProvisionFailure> {
    if !is_generated_database_name(database_name) || !is_safe_identifier(key) {
        return Err(ProvisionFailure::new(
            "identifier_rejected",
            "样例键或数据库标识不受控",
        ));
    }
    let url = rewrite_database(init_url, database_name)?;
    let pool = open_server_pool(&url).await?;
    sqlx::query(
        "INSERT INTO generic_records(table_id, record_key, body) VALUES ('regional_probe', ?, ?) \
         ON DUPLICATE KEY UPDATE body = VALUES(body)",
    )
    .bind(key)
    .bind(body)
    .execute(&pool)
    .await
    .map_err(failure_from_sql)?;
    Ok(())
}

pub async fn read_generic_sample(
    init_url: &str,
    database_name: &str,
    key: &str,
) -> Result<Option<String>, ProvisionFailure> {
    if !is_generated_database_name(database_name) || !is_safe_identifier(key) {
        return Err(ProvisionFailure::new(
            "identifier_rejected",
            "样例键或数据库标识不受控",
        ));
    }
    let url = rewrite_database(init_url, database_name)?;
    let pool = open_server_pool(&url).await?;
    let row = sqlx::query(
        "SELECT body FROM generic_records WHERE table_id = 'regional_probe' AND record_key = ?",
    )
    .bind(key)
    .fetch_optional(&pool)
    .await
    .map_err(failure_from_sql)?;
    match row {
        Some(row) => Ok(Some(read_text(&row, "body").map_err(failure_from_sql)?)),
        None => Ok(None),
    }
}

fn scoped_login(user: &str) -> Result<(), ProvisionFailure> {
    let rest = user
        .strip_prefix("fl_test_biz_")
        .or_else(|| user.strip_prefix("fl_test_nopriv_"))
        .or_else(|| user.strip_prefix("fl_test_meta_"));
    match rest {
        Some(rest)
            if (8..=32).contains(&rest.len())
                && rest.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit()) =>
        {
            Ok(())
        }
        _ => Err(ProvisionFailure::new(
            "identifier_rejected",
            "只允许操作本票生成的临时账号",
        )),
    }
}

fn hex_secret(secret: &str) -> Result<(), ProvisionFailure> {
    if (16..=64).contains(&secret.len()) && secret.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Ok(())
    } else {
        Err(ProvisionFailure::new(
            "identifier_rejected",
            "临时账号口令不符合受控字符集",
        ))
    }
}

pub async fn create_scoped_login(
    init_url: &str,
    user: &str,
    password: &str,
    grant_database: Option<&str>,
) -> Result<(), ProvisionFailure> {
    scoped_login(user)?;
    hex_secret(password)?;
    if let Some(database_name) = grant_database {
        if !is_generated_database_name(database_name) {
            return Err(ProvisionFailure::new(
                "identifier_rejected",
                "拒绝把业务权限授到非本票数据库",
            ));
        }
    }
    let admin = rewrite_database(init_url, "mysql")?;
    let pool = open_server_pool(&admin).await?;
    let create_user = format!(
        "CREATE USER '{user}'@'127.0.0.1' IDENTIFIED BY '{password}'"
    );
    sqlx::raw_sql(&create_user)
        .execute(&pool)
        .await
        .map_err(failure_from_sql)?;
    if let Some(database_name) = grant_database {
        let grant = format!(
            "GRANT SELECT, INSERT, UPDATE, DELETE ON `{database_name}`.* TO '{user}'@'127.0.0.1'"
        );
        sqlx::raw_sql(&grant)
            .execute(&pool)
            .await
            .map_err(failure_from_sql)?;
    }
    Ok(())
}

/// 测试工装：只授予 `meta` 的数据权限，用来证明缺少业务表权限时不能 ready。
pub async fn create_meta_only_login(
    init_url: &str,
    user: &str,
    password: &str,
    database_name: &str,
) -> Result<(), ProvisionFailure> {
    scoped_login(user)?;
    hex_secret(password)?;
    if !is_generated_database_name(database_name) || !user.starts_with("fl_test_meta_") {
        return Err(ProvisionFailure::new(
            "identifier_rejected",
            "只允许把 meta 权限授给本票临时账号和本票数据库",
        ));
    }
    let admin = rewrite_database(init_url, "mysql")?;
    let pool = open_server_pool(&admin).await?;
    let create_user = format!("CREATE USER '{user}'@'127.0.0.1' IDENTIFIED BY '{password}'");
    sqlx::raw_sql(&create_user)
        .execute(&pool)
        .await
        .map_err(failure_from_sql)?;
    let grant = format!(
        "GRANT SELECT, INSERT, UPDATE, DELETE ON `{database_name}`.`meta` TO '{user}'@'127.0.0.1'"
    );
    sqlx::raw_sql(&grant)
        .execute(&pool)
        .await
        .map_err(failure_from_sql)?;
    Ok(())
}

pub async fn drop_scoped_login(init_url: &str, user: &str) -> Result<(), ProvisionFailure> {
    scoped_login(user)?;
    let admin = rewrite_database(init_url, "mysql")?;
    let pool = open_server_pool(&admin).await?;
    let statement = format!("DROP USER IF EXISTS '{user}'@'127.0.0.1'");
    sqlx::raw_sql(&statement)
        .execute(&pool)
        .await
        .map_err(failure_from_sql)?;
    Ok(())
}

pub async fn drop_owned_view(
    init_url: &str,
    database_name: &str,
    view: &str,
) -> Result<(), ProvisionFailure> {
    if !is_generated_database_name(database_name) {
        return Err(ProvisionFailure::new(
            "identifier_rejected",
            "拒绝改动非本票数据库的视图",
        ));
    }
    if !crate::docx_views::DOCX_TABLES
        .iter()
        .any(|table| table.view == view)
    {
        return Err(ProvisionFailure::new(
            "identifier_rejected",
            "只允许摘掉已登记的兼容视图来模拟中断",
        ));
    }
    let url = rewrite_database(init_url, database_name)?;
    let pool = open_server_pool(&url).await?;
    let statement = format!("DROP VIEW `{view}`");
    sqlx::raw_sql(&statement)
        .execute(&pool)
        .await
        .map_err(failure_from_sql)?;
    Ok(())
}
