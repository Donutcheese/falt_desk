//! SQLite 持久化。查询全部绑定参数。生产写者是 API 进程。

use std::collections::HashSet;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use argon2::{
    password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString},
    Argon2,
};
use chrono::Utc;
use domain::parse_rules::{ParseRule, RuleSet};
use domain::wave_quality::{WaveQuality, WaveQualityPolicy};
use domain::{AlarmRecord, FaultRecord, IngestQuality, Page, Principal, WaveMetadata, SCHEMA_REVISION};
use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::any::AnyPoolOptions;
use sqlx::{AnyPool, Row};
use uuid::Uuid;

/// SQLite 锁冲突的报错文本判定：驱动给出的 code 不一定带，消息一定带。
fn busy_message(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("database is locked")
        || lower.contains("database table is locked")
        || lower.contains("database schema is locked")
}

/// 心跳写入的重试参数：默认 3 次、间隔 20 毫秒；越界或非法值回落默认（不因配置写错而拒绝心跳）。
fn bus_retry_settings_from(attempts: Option<&str>, backoff_ms: Option<&str>) -> (u32, u64) {
    let attempts = attempts
        .and_then(|value| value.trim().parse::<u32>().ok())
        .filter(|value| (1..=MAX_BUSY_RETRY_ATTEMPTS).contains(value))
        .unwrap_or(DEFAULT_BUSY_RETRY_ATTEMPTS);
    let backoff_ms = backoff_ms
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|value| (1..=MAX_BUSY_BACKOFF_MS).contains(value))
        .unwrap_or(DEFAULT_BUSY_BACKOFF_MS);
    (attempts, backoff_ms)
}

fn busy_retry_settings() -> (u32, u64) {
    let attempts = std::env::var("FAULT_PLATFORM_DB_BUSY_RETRY").ok();
    let backoff = std::env::var("FAULT_PLATFORM_DB_BUSY_BACKOFF_MS").ok();
    bus_retry_settings_from(attempts.as_deref(), backoff.as_deref())
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("{0}")]
    Message(String),
    #[error(transparent)]
    Sql(#[from] sqlx::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

pub type StoreResult<T> = Result<T, StoreError>;

/// 用户账号视图：只含界面需要的字段，永远不带 `password_hash`。
#[derive(Debug, Clone, Serialize)]
pub struct UserAccount {
    pub id: i64,
    pub username: String,
    pub role: String,
    pub disabled: bool,
}

/// 内置角色。`gateway` 只给采集端令牌用，不开放为用户角色。
pub const USER_ROLES: &[&str] = &["admin", "operator", "viewer"];
pub const USERNAME_MIN_LEN: usize = 3;
pub const USERNAME_MAX_LEN: usize = 32;
pub const PASSWORD_MIN_LEN: usize = 8;

#[derive(Debug, thiserror::Error)]
pub enum UserAccountError {
    #[error("用户名需为 {USERNAME_MIN_LEN}-{USERNAME_MAX_LEN} 位字母、数字、下划线、点或短横线")]
    InvalidUsername,
    #[error("用户名 {0} 已存在")]
    UsernameTaken(String),
    #[error("口令至少 {PASSWORD_MIN_LEN} 位")]
    WeakPassword,
    #[error("角色 {0} 不受支持（只支持 admin / operator / viewer）")]
    InvalidRole(String),
    #[error("用户 {0} 不存在")]
    UserMissing(i64),
    #[error(transparent)]
    Store(StoreError),
}

fn user_account_from_row(row: &sqlx::any::AnyRow) -> StoreResult<UserAccount> {
    let disabled: i64 = row.try_get("disabled")?;
    Ok(UserAccount {
        id: row.try_get("id")?,
        username: read_text(row, "username")?,
        role: read_text(row, "role")?,
        disabled: disabled != 0,
    })
}

fn validate_username(username: &str) -> Result<(), UserAccountError> {
    if username.len() < USERNAME_MIN_LEN || username.chars().count() > USERNAME_MAX_LEN {
        return Err(UserAccountError::InvalidUsername);
    }
    let valid = username
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'));
    if !valid {
        return Err(UserAccountError::InvalidUsername);
    }
    Ok(())
}

fn validate_password(password: &str) -> Result<(), UserAccountError> {
    if password.chars().count() < PASSWORD_MIN_LEN {
        return Err(UserAccountError::WeakPassword);
    }
    Ok(())
}

fn validate_role(role: &str) -> Result<(), UserAccountError> {
    if !USER_ROLES.contains(&role) {
        return Err(UserAccountError::InvalidRole(role.to_string()));
    }
    Ok(())
}

pub mod client_ip;
pub mod database_provisioning;
pub mod docx_views;
mod ha;
mod maintenance;
pub mod device_database_bindings;
pub mod ingest_routing;
pub mod runtime_database;
pub mod regional_databases;
pub mod regional_pools;
mod storage;
pub use database_provisioning::Purpose;
pub use regional_databases::{
    copy_parameter_tables, CreateRegion, ProvisionConfig, RegionalDatabaseService, RegionalError,
};
pub use regional_pools::{RegionalPoolRegistry, StoreLease};
pub use ha::{current_time_ms, HaLease, HA_LEASE_CALIBER};
pub use maintenance::{drill_restore, MigrationError};

pub use storage::PlatformStorage;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoCreateAdminResult {
    NotNeeded,
    Created,
    FailedBlocked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangePasswordError {
    InvalidOldPassword,
    EmptyNewPassword,
    UserMissing,
    Store,
}

/// 波形列表的服务端筛选条件（docx 7 索引/筛选口径）。
///
/// 只支持库里真实存在的列：装置、波形类型、剖面、完整性、入库时间窗与排序。
/// 线路/杆塔/文件完整性不在 `waves` 表上，需要先建立关联或改表，不能在后端假装支持。
#[derive(Debug, Clone, Default)]
pub struct WaveQuery {
    pub device_id: Option<String>,
    pub wave_kind: Option<String>,
    pub profile: Option<String>,
    pub integrity: Option<String>,
    pub start_at: Option<String>,
    pub end_at: Option<String>,
    /// true 表示 `received_at ASC`，默认 `received_at DESC, wave_id DESC`。
    pub ascending: bool,
    pub offset: i64,
    pub limit: i64,
}

/// docx 段 39：写入装置实时库的一条工况快照。数值保持协议原文单位（mV、℃、A），
/// 不做单位换算，也不补默认值——平台没有的量测就是没有。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkingStatusUpsert {
    pub device_id: String,
    pub clock_text: String,
    pub power_source: i64,
    pub battery_mv: i64,
    pub temperature_c: i64,
    pub current_a: i64,
    pub record_count: i64,
}

/// 心跳批量写入的一次性摘要：刷新了几条在线证据、写了几条实时库最新值。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HeartbeatWriteSummary {
    pub presence: usize,
    pub working_status: usize,
}

/// 心跳批量写入的分块大小：一块 32 台，SQLite 单语句参数上限内绰绰有余。
const HEARTBEAT_BATCH_CHUNK: usize = 32;

/// SQLite 在「同一时刻只允许一个写者」时会把写入打回（`database is locked`）。
/// 心跳这类可重放的写入撞到锁不该立刻判失败：默认再试 2 次（共 3 次），间隔 20/40 毫秒。
const DEFAULT_BUSY_RETRY_ATTEMPTS: u32 = 3;
const MAX_BUSY_RETRY_ATTEMPTS: u32 = 10;
const DEFAULT_BUSY_BACKOFF_MS: u64 = 20;
const MAX_BUSY_BACKOFF_MS: u64 = 500;

/// 需求④：设备的在线状态事实。`last_seen_at` 只前进不后退，避免乱序重传把时间改旧。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DevicePresence {
    pub device_id: String,
    pub last_seen_at: String,
    pub last_evidence: String,
    pub protocol: Option<String>,
    pub updated_at: String,
}

/// docx 段 227：采集端上报的一条通讯事件。`event` 取值受 API 侧白名单约束，
/// 这里只负责落库，不做语义判断。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkCommLogRecord {
    pub link_id: String,
    pub device_id: Option<String>,
    pub transport: String,
    pub event: String,
    pub phase: Option<String>,
    pub reason: Option<String>,
    pub detail: Option<String>,
    /// 事件发生时刻（采集端时钟，RFC3339）。留空会退回服务端当前时刻。
    pub occurred_at: Option<String>,
}

/// 通讯日志筛选。`link_id` / `event` 都为空表示不过滤。
#[derive(Debug, Clone, Default)]
pub struct LinkCommLogQuery {
    pub link_id: Option<String>,
    pub event: Option<String>,
    pub limit: i64,
    pub offset: i64,
}

/// docx 段 79：一条抽取留档。字段口径与 `domain::parse_rules::Extracted` 对齐，
/// 原始帧整帧 HEX 一起存，保证现场能逐字节复核「这个值是从哪几个字节算出来的」。
#[derive(Debug, Clone)]
pub struct ParseHit {
    pub rule_name: String,
    pub device_id: Option<String>,
    pub frame_type: Option<i64>,
    pub packet_type: Option<i64>,
    pub frame_len: i64,
    pub raw_hex: String,
    pub values: serde_json::Value,
    pub warnings: Vec<String>,
}

/// docx 段 228：一条异常留存的完整内容，供人工补录时按原样重放。
#[derive(Debug, Clone)]
pub struct QuarantineEntry {
    pub quarantine_id: String,
    pub device_id: String,
    pub packet_type: i64,
    pub reason: String,
    pub detail: String,
    pub sample_count: i64,
    pub sample_rate_hz: Option<f64>,
    pub samples: Vec<i32>,
    pub created_at: String,
    pub status: String,
}

const AUDIT_COLUMNS: &str =
    "id, occurred_at, subject, display_actor, action, resource_type, resource_id, outcome, detail, client_ip";

/// 取消通用任务的裁决结果（对应用例靠 `X-Job-Cancel` 响应头区分）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobCancelOutcome {
    /// 这次请求把任务从排队/运行改成逻辑终态 cancelled。
    Accepted,
    /// 任务早就是 cancelled，重复取消不改结束时间与结果。
    AlreadyCancelled,
    /// 任务已经成功或失败，取消被拒绝。
    Rejected,
    /// 任务不存在。
    NotFound,
}

/// 导入任务原子收尾的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportCommitOutcome {
    /// 任务收尾成功；`created=false` 表示幂等键命中了已有波形。
    Committed { wave_id: String, created: bool },
    /// 任务在收尾前已经被取消，本次不写波形、不发布成功。
    Cancelled,
    /// 任务行不存在。
    NotFound,
}

#[derive(Clone)]
pub struct Store {
    pool: AnyPool,
    mariadb: bool,
    maintenance: std::sync::Arc<tokio::sync::Mutex<maintenance::MaintenanceState>>,
}

/// 告警列表的服务端筛选条件（docx §4.4 三级告警回溯口径）。
#[derive(Debug, Clone, Default)]
pub struct AlarmQuery {
    pub level: Option<String>,
    pub status: Option<String>,
    pub category: Option<String>,
    pub line_id: Option<String>,
    pub device_id: Option<String>,
    pub start_at: Option<String>,
    pub end_at: Option<String>,
    /// 只看未结案（active/acknowledged/suppressed），供待办与弹窗使用。
    pub active_only: bool,
    /// 过滤掉仍在屏蔽期内的告警。
    pub hide_silenced: bool,
    pub ascending: bool,
    pub offset: i64,
    pub limit: i64,
}

/// 审计日志的服务端筛选条件（docx §4.5 四类审计与追溯口径）。
#[derive(Debug, Clone, Default)]
pub struct AuditQuery {
    /// 操作人账号（`subject`）。
    pub subject: Option<String>,
    pub action: Option<String>,
    pub resource_type: Option<String>,
    pub resource_id: Option<String>,
    pub outcome: Option<String>,
    pub start_at: Option<String>,
    pub end_at: Option<String>,
    pub ascending: bool,
    pub offset: i64,
    pub limit: i64,
}

/// 两次上送之间的平均间隔（秒）；不足两条时返回 `None`，避免除零与误读。
fn response_interval_seconds(
    first_at: Option<&str>,
    last_at: Option<&str>,
    count: i64,
) -> Option<f64> {
    if count < 2 {
        return None;
    }
    let first = chrono::DateTime::parse_from_rfc3339(first_at?).ok()?;
    let last = chrono::DateTime::parse_from_rfc3339(last_at?).ok()?;
    let millis = (last - first).num_milliseconds() as f64;
    Some(millis / 1000.0 / (count - 1) as f64)
}

/// 报表时间窗（docx §4.6）：起止时间都是可选闭区间，按时间文本前 19 位比较。
#[derive(Debug, Clone, Default)]
pub struct ReportWindow {
    pub start_at: Option<String>,
    pub end_at: Option<String>,
}

/// 把附加条件拼进已有的报表 WHERE 片段（空条件直接返回原片段）。
fn report_where_with(where_sql: &str, extra: &str) -> String {
    if extra.is_empty() {
        return where_sql.to_string();
    }
    if where_sql.is_empty() {
        format!(" WHERE {extra}")
    } else {
        format!("{where_sql} AND {extra}")
    }
}

/// 报表里回显时间窗，便于前端确认统计口径。
fn report_window_json(window: &ReportWindow) -> serde_json::Value {
    serde_json::json!({
        "start_at": window.start_at,
        "end_at": window.end_at,
    })
}

/// 告警写入参数。
#[derive(Debug, Clone)]
pub struct AlarmInput {
    pub occurred_at: String,
    pub level: String,
    pub category: String,
    pub title: String,
    pub content: String,
    pub line_id: Option<String>,
    pub line_name: Option<String>,
    pub device_id: Option<String>,
    pub source: String,
    pub dedup_key: Option<String>,
}

#[derive(Debug, Clone, Copy)]
pub struct AlarmWrite {
    pub id: i64,
    pub deduplicated: bool,
    pub revision: i64,
}

/// 告警策略（docx 段 62「告警分级参数：阈值 / 延时 / 屏蔽」）。
///
/// 一条策略约束一个 `category` 的上报行为；没有策略的分类按原样入库，行为与升级前一致。
#[derive(Debug, Clone, serde::Serialize)]
pub struct AlarmPolicy {
    pub category: String,
    /// 目标等级：`Some` 时覆盖上报等级（分级参数），`None` 表示沿用上报值。
    pub level: Option<String>,
    /// 数值门限：上报带 `metric_value` 且低于该值时丢弃（阈值参数）。
    pub threshold_value: Option<f64>,
    /// 延时确认秒数：首次上报只进待确认队列，持续到窗口结束才真正生成告警。
    pub delay_seconds: i64,
    /// 屏蔽窗口秒数：同一来源在该窗口内重复上报只刷新最近发生时间，不再新增行。
    pub silence_seconds: i64,
    pub enabled: bool,
    pub note: String,
    pub revision: i64,
    pub updated_at: String,
    pub updated_by: String,
}

/// 告警策略写入参数（`category` 为主键，重复写入即更新）。
#[derive(Debug, Clone, Default)]
pub struct AlarmPolicyInput {
    pub category: String,
    pub level: Option<String>,
    pub threshold_value: Option<f64>,
    pub delay_seconds: i64,
    pub silence_seconds: i64,
    pub enabled: bool,
    pub note: String,
    pub updated_by: String,
}

/// 告警准入结果：策略可能改等级、延时确认、屏蔽重复或直接丢弃。
#[derive(Debug, Clone, serde::Serialize)]
pub struct AlarmAdmission {
    /// created / deduplicated / delayed / silenced / skipped。
    pub outcome: String,
    /// 机器码，便于前端与脚本判断（skipped 时必有）。
    pub code: Option<String>,
    pub message: String,
    pub requested_level: String,
    pub level: String,
    pub category: String,
    pub policy_applied: bool,
    pub level_overridden: bool,
    /// 延时未到还需等待的秒数。
    pub fires_in_seconds: Option<i64>,
    /// 延时确认实际持续了多少秒（确认通过时回填）。
    pub confirmed_after_seconds: Option<i64>,
    /// 落库后的告警主键；未落库为 `None`。
    pub id: Option<i64>,
    pub deduplicated: bool,
    pub revision: i64,
}

const ALARM_COLUMNS: &str = "id, occurred_at, last_seen_at, level, category, title, content, line_id, \
     line_name, device_id, source, status, silenced_until, recovered, recovered_at, handled_by, \
     handled_at, handling_note, revision";

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
-- docx 段 13/237「双机主从 / 主备切换」：单行租约表，holder_node 为空或心跳过期即无人持有。
-- 用毫秒整数存心跳与接管时间，比较与过期判定不依赖字符串时间格式。
CREATE TABLE IF NOT EXISTS ha_lease (
  lease_id TEXT PRIMARY KEY,
  holder_node TEXT,
  epoch BIGINT NOT NULL DEFAULT 0,
  heartbeat_ms BIGINT NOT NULL DEFAULT 0,
  promoted_ms BIGINT NOT NULL DEFAULT 0,
  updated_ms BIGINT NOT NULL DEFAULT 0
);
INSERT OR IGNORE INTO ha_lease(lease_id, holder_node, epoch, heartbeat_ms, promoted_ms, updated_ms)
  VALUES ('primary', NULL, 0, 0, 0, 0);
CREATE TABLE IF NOT EXISTS users (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  username TEXT NOT NULL UNIQUE,
  password_hash TEXT NOT NULL,
  role TEXT NOT NULL,
  disabled INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS sessions (
  token_hash TEXT PRIMARY KEY,
  user_id INTEGER NOT NULL,
  expires_at TEXT NOT NULL,
  revoked INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS audit_logs (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  occurred_at TEXT NOT NULL,
  subject TEXT NOT NULL,
  display_actor TEXT,
  action TEXT NOT NULL,
  resource_type TEXT,
  resource_id TEXT,
  outcome TEXT NOT NULL,
  detail TEXT,
  client_ip TEXT
);
CREATE INDEX IF NOT EXISTS idx_audit_occurred ON audit_logs(occurred_at, id);
CREATE TABLE IF NOT EXISTS audit_chain (
  entry_id INTEGER PRIMARY KEY,
  prev_hash TEXT NOT NULL,
  entry_hash TEXT NOT NULL,
  created_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS audit_archives (
  archive_id TEXT PRIMARY KEY,
  before_at TEXT NOT NULL,
  from_id INTEGER NOT NULL,
  to_id INTEGER NOT NULL,
  row_count INTEGER NOT NULL,
  checksum TEXT NOT NULL,
  first_prev_hash TEXT NOT NULL,
  last_entry_hash TEXT NOT NULL,
  created_at TEXT NOT NULL,
  created_by TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS audit_archive_rows (
  archive_id TEXT NOT NULL,
  id INTEGER NOT NULL,
  prev_hash TEXT NOT NULL,
  entry_hash TEXT NOT NULL,
  occurred_at TEXT NOT NULL,
  subject TEXT NOT NULL,
  display_actor TEXT,
  action TEXT NOT NULL,
  resource_type TEXT,
  resource_id TEXT,
  outcome TEXT NOT NULL,
  detail TEXT,
  client_ip TEXT
);
CREATE INDEX IF NOT EXISTS idx_audit_archive_rows ON audit_archive_rows(archive_id, id);
CREATE TABLE IF NOT EXISTS fault_records (
  record_id TEXT PRIMARY KEY,
  occurred_at TEXT NOT NULL,
  line TEXT NOT NULL,
  line_id TEXT,
  fault_type TEXT NOT NULL,
  distance_km REAL,
  distance_a_km REAL,
  distance_b_km REAL,
  confidence REAL,
  status TEXT NOT NULL,
  review_note TEXT NOT NULL DEFAULT '',
  review_revision INTEGER NOT NULL DEFAULT 0,
  wave_file_ids TEXT NOT NULL DEFAULT '{}'
);
CREATE INDEX IF NOT EXISTS idx_fault_occurred ON fault_records(occurred_at, record_id);
CREATE INDEX IF NOT EXISTS idx_fault_line_occurred ON fault_records(line_id, occurred_at);
CREATE INDEX IF NOT EXISTS idx_fault_type_occurred ON fault_records(fault_type, occurred_at);
CREATE INDEX IF NOT EXISTS idx_fault_status_occurred ON fault_records(status, occurred_at);
CREATE TABLE IF NOT EXISTS generic_records (
  table_id TEXT NOT NULL,
  record_key TEXT NOT NULL,
  body TEXT NOT NULL,
  PRIMARY KEY (table_id, record_key)
);
CREATE TABLE IF NOT EXISTS waves (
  wave_id TEXT PRIMARY KEY,
  device_id TEXT NOT NULL,
  packet_type INTEGER NOT NULL,
  wave_kind TEXT NOT NULL,
  profile TEXT NOT NULL,
  encoding TEXT NOT NULL,
  channel_count INTEGER NOT NULL,
  sample_count INTEGER NOT NULL,
  sample_rate_hz REAL,
  sample_rate_source TEXT NOT NULL,
  ratio_u32 INTEGER,
  gps_valid INTEGER NOT NULL,
  clock_text TEXT,
  integrity TEXT NOT NULL,
  pack_status TEXT,
  raw_digest TEXT NOT NULL,
  samples_json TEXT NOT NULL,
  received_at TEXT NOT NULL,
  idempotency_key TEXT UNIQUE
);
CREATE INDEX IF NOT EXISTS idx_waves_received ON waves(received_at, wave_id);
CREATE INDEX IF NOT EXISTS idx_waves_device_received ON waves(device_id, received_at);
CREATE INDEX IF NOT EXISTS idx_waves_packet_received ON waves(packet_type, received_at);
CREATE TABLE IF NOT EXISTS wave_quality (
  wave_id TEXT PRIMARY KEY,
  checked INTEGER NOT NULL,
  clamped INTEGER NOT NULL,
  saturated INTEGER NOT NULL,
  zero_run_max INTEGER NOT NULL,
  nonzero_ratio REAL NOT NULL,
  verdict TEXT NOT NULL,
  flags_json TEXT NOT NULL,
  policy_json TEXT NOT NULL,
  created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_wave_quality_verdict ON wave_quality(verdict, created_at);
-- docx 段 79：自定义报文解析规则（不同型号采集终端的私有报文按规则抽字段）。
CREATE TABLE IF NOT EXISTS parse_rules (
  name TEXT PRIMARY KEY,
  enabled INTEGER NOT NULL,
  priority INTEGER NOT NULL,
  spec_json TEXT NOT NULL,
  description TEXT,
  updated_at TEXT NOT NULL,
  updated_by TEXT NOT NULL DEFAULT ''
);
CREATE INDEX IF NOT EXISTS idx_parse_rules_order ON parse_rules(priority, name);
-- 抽取结果与原始帧一起留档，便于与装置报文逐字节核对。
CREATE TABLE IF NOT EXISTS parse_rule_hits (
  hit_id TEXT PRIMARY KEY,
  rule_name TEXT NOT NULL,
  device_id TEXT,
  frame_type INTEGER,
  packet_type INTEGER,
  frame_len INTEGER NOT NULL,
  raw_hex TEXT NOT NULL,
  values_json TEXT NOT NULL,
  warnings_json TEXT NOT NULL,
  observed_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_parse_rule_hits_observed ON parse_rule_hits(observed_at, rule_name);
CREATE TABLE IF NOT EXISTS wave_packets (
  packet_id TEXT PRIMARY KEY,
  pack_key TEXT NOT NULL UNIQUE,
  line_id TEXT,
  line_name TEXT,
  window_start TEXT NOT NULL,
  window_end TEXT NOT NULL,
  window_ms INTEGER NOT NULL,
  device_count INTEGER NOT NULL,
  wave_count INTEGER NOT NULL,
  wave_ids TEXT NOT NULL,
  status TEXT NOT NULL,
  job_id TEXT,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_wave_packet_status ON wave_packets(status, window_start);
CREATE INDEX IF NOT EXISTS idx_wave_packet_line_window ON wave_packets(line_id, window_start);
CREATE TABLE IF NOT EXISTS pairing_evictions (
  wave_id TEXT PRIMARY KEY,
  device_id TEXT NOT NULL,
  line_id TEXT,
  line_name TEXT,
  received_at TEXT NOT NULL,
  waited_seconds INTEGER NOT NULL,
  evicted_at TEXT NOT NULL,
  reason TEXT NOT NULL,
  requeued_at TEXT,
  requeued_by TEXT
);
CREATE INDEX IF NOT EXISTS idx_pairing_evictions_evicted ON pairing_evictions(evicted_at);
CREATE TABLE IF NOT EXISTS compute_batches (
  batch_id TEXT PRIMARY KEY,
  window_ms INTEGER NOT NULL,
  status TEXT NOT NULL,
  total INTEGER NOT NULL,
  ready INTEGER NOT NULL,
  paused INTEGER NOT NULL,
  diagnose INTEGER NOT NULL DEFAULT 1,
  diagnosed INTEGER NOT NULL DEFAULT 0,
  diagnosis_failed INTEGER NOT NULL DEFAULT 0,
  created_by TEXT NOT NULL,
  created_at TEXT NOT NULL,
  finished_at TEXT
);
CREATE INDEX IF NOT EXISTS idx_compute_batch_created ON compute_batches(created_at);
CREATE TABLE IF NOT EXISTS compute_batch_items (
  batch_id TEXT NOT NULL,
  line_id TEXT NOT NULL,
  line_name TEXT,
  packet_id TEXT,
  wave_count INTEGER NOT NULL,
  status TEXT NOT NULL,
  reason TEXT,
  message TEXT,
  diagnosis TEXT,
  PRIMARY KEY (batch_id, line_id)
);
CREATE TABLE IF NOT EXISTS ingest_quarantine (
  quarantine_id TEXT PRIMARY KEY,
  device_id TEXT NOT NULL,
  packet_type INTEGER NOT NULL,
  reason TEXT NOT NULL,
  detail TEXT NOT NULL,
  sample_count INTEGER NOT NULL,
  sample_rate_hz REAL,
  samples_json TEXT NOT NULL,
  idempotency_key TEXT,
  created_at TEXT NOT NULL,
  status TEXT NOT NULL DEFAULT 'pending'
);
CREATE INDEX IF NOT EXISTS idx_ingest_quarantine_created ON ingest_quarantine(created_at);
-- docx 段 228：异常留存的处置记录（补录或丢弃），一条留存只处置一次。
CREATE TABLE IF NOT EXISTS ingest_quarantine_resolutions (
  quarantine_id TEXT PRIMARY KEY,
  action TEXT NOT NULL,
  actor TEXT NOT NULL,
  note TEXT,
  wave_id TEXT,
  created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_ingest_quarantine_resolutions_created ON ingest_quarantine_resolutions(created_at);
CREATE TABLE IF NOT EXISTS link_comm_logs (
  log_id TEXT PRIMARY KEY,
  link_id TEXT NOT NULL,
  device_id TEXT,
  transport TEXT NOT NULL,
  event TEXT NOT NULL,
  phase TEXT,
  reason TEXT,
  detail TEXT,
  occurred_at TEXT NOT NULL,
  recorded_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_link_comm_logs_occurred ON link_comm_logs(occurred_at);
CREATE INDEX IF NOT EXISTS idx_link_comm_logs_link ON link_comm_logs(link_id, occurred_at);
-- docx 817 段 39：装置上送的线路电流、电池状态、设备状态进实时库（每台装置一行，保留最新一次上报）。
CREATE TABLE IF NOT EXISTS device_working_status (
  device_id TEXT PRIMARY KEY,
  clock_text TEXT NOT NULL,
  power_source INTEGER NOT NULL,
  battery_mv INTEGER NOT NULL,
  temperature_c INTEGER NOT NULL,
  current_a INTEGER NOT NULL,
  record_count INTEGER NOT NULL,
  updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_device_working_status_updated ON device_working_status(updated_at);
-- 需求④：设备在线状态事实表。心跳、工况上报、波形入库都会刷新 last_seen_at；
-- 「在线/离线」的时间阈值由 API 按配置算，表里只存事实，不存判定结果。
CREATE TABLE IF NOT EXISTS device_presence (
  device_id TEXT PRIMARY KEY,
  last_seen_at TEXT NOT NULL,
  last_evidence TEXT NOT NULL,
  protocol TEXT,
  updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_device_presence_seen ON device_presence(last_seen_at);
CREATE TABLE IF NOT EXISTS retention_policies (
  table_name TEXT PRIMARY KEY,
  hot_days INTEGER NOT NULL,
  enabled INTEGER NOT NULL,
  updated_at TEXT NOT NULL,
  updated_by TEXT NOT NULL DEFAULT ''
);
CREATE TABLE IF NOT EXISTS cold_archives (
  archive_id TEXT PRIMARY KEY,
  table_name TEXT NOT NULL,
  cutoff_at TEXT NOT NULL,
  row_count INTEGER NOT NULL,
  checksum TEXT NOT NULL,
  payload TEXT NOT NULL,
  created_at TEXT NOT NULL,
  created_by TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_cold_archives_table ON cold_archives(table_name, created_at);
CREATE TABLE IF NOT EXISTS cold_archive_restores (
  restore_id TEXT PRIMARY KEY,
  archive_id TEXT NOT NULL,
  table_name TEXT NOT NULL,
  row_count INTEGER NOT NULL,
  restored INTEGER NOT NULL,
  skipped INTEGER NOT NULL,
  checksum TEXT NOT NULL,
  created_at TEXT NOT NULL,
  created_by TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_cold_archive_restores_archive ON cold_archive_restores(archive_id, created_at);
CREATE TABLE IF NOT EXISTS correction_profiles (
  correction_id TEXT PRIMARY KEY,
  scope TEXT NOT NULL,
  target_id TEXT NOT NULL,
  temperature_c REAL,
  wave_speed_factor REAL,
  amplitude_gain REAL,
  amplitude_offset REAL,
  source TEXT NOT NULL DEFAULT 'manual',
  note TEXT NOT NULL DEFAULT '',
  updated_at TEXT NOT NULL,
  updated_by TEXT NOT NULL,
  UNIQUE (scope, target_id)
);
CREATE TABLE IF NOT EXISTS line_towers (
  line_id TEXT NOT NULL,
  tower_no INTEGER NOT NULL,
  name TEXT NOT NULL DEFAULT '',
  distance_km REAL NOT NULL,
  updated_at TEXT NOT NULL,
  PRIMARY KEY (line_id, tower_no)
);
CREATE TABLE IF NOT EXISTS fault_spans (
  record_id TEXT PRIMARY KEY,
  line_id TEXT NOT NULL,
  from_tower INTEGER,
  to_tower INTEGER,
  from_distance_km REAL,
  to_distance_km REAL,
  offset_km REAL,
  span_km REAL,
  label TEXT NOT NULL DEFAULT '',
  computed_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS fault_type_judgements (
  record_id TEXT PRIMARY KEY,
  label TEXT NOT NULL,
  code TEXT NOT NULL,
  source TEXT NOT NULL,
  confidence REAL NOT NULL,
  evidence_json TEXT NOT NULL DEFAULT '[]',
  created_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS alarms (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  title TEXT NOT NULL,
  status TEXT NOT NULL,
  detail TEXT NOT NULL DEFAULT '',
  revision INTEGER NOT NULL DEFAULT 0
);CREATE TABLE IF NOT EXISTS alarm_records (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  occurred_at TEXT NOT NULL,
  last_seen_at TEXT NOT NULL,
  level TEXT NOT NULL,
  category TEXT NOT NULL DEFAULT '',
  title TEXT NOT NULL,
  content TEXT NOT NULL DEFAULT '',
  line_id TEXT,
  line_name TEXT,
  device_id TEXT,
  source TEXT NOT NULL DEFAULT 'manual',
  status TEXT NOT NULL DEFAULT 'active',
  silenced_until TEXT,
  recovered INTEGER NOT NULL DEFAULT 0,
  recovered_at TEXT,
  handled_by TEXT,
  handled_at TEXT,
  handling_note TEXT NOT NULL DEFAULT '',
  dedup_key TEXT UNIQUE,
  source_key TEXT,
  revision INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_alarm_occurred ON alarm_records(occurred_at, id);
CREATE INDEX IF NOT EXISTS idx_alarm_level_status ON alarm_records(level, status);
CREATE INDEX IF NOT EXISTS idx_alarm_line_occurred ON alarm_records(line_id, occurred_at);
CREATE INDEX IF NOT EXISTS idx_alarm_device_occurred ON alarm_records(device_id, occurred_at);
CREATE TABLE IF NOT EXISTS alarm_policies (
  category TEXT PRIMARY KEY,
  level TEXT,
  threshold_value REAL,
  delay_seconds INTEGER NOT NULL DEFAULT 0,
  silence_seconds INTEGER NOT NULL DEFAULT 0,
  enabled INTEGER NOT NULL DEFAULT 1,
  note TEXT NOT NULL DEFAULT '',
  revision INTEGER NOT NULL DEFAULT 0,
  updated_at TEXT NOT NULL,
  updated_by TEXT NOT NULL DEFAULT ''
);
CREATE TABLE IF NOT EXISTS alarm_pending (
  category TEXT NOT NULL,
  source_key TEXT NOT NULL,
  first_seen_at TEXT NOT NULL,
  last_seen_at TEXT NOT NULL,
  level TEXT NOT NULL,
  report_count INTEGER NOT NULL DEFAULT 1,
  PRIMARY KEY (category, source_key)
);
CREATE TABLE IF NOT EXISTS param_versions (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  table_id TEXT NOT NULL,
  record_key TEXT NOT NULL,
  version INTEGER NOT NULL,
  action TEXT NOT NULL,
  snapshot TEXT NOT NULL,
  actor TEXT NOT NULL DEFAULT '',
  created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_param_version_lookup ON param_versions(table_id, record_key, version DESC);
CREATE TABLE IF NOT EXISTS notifications (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  target TEXT NOT NULL,
  payload TEXT NOT NULL,
  status TEXT NOT NULL,
  attempt INTEGER NOT NULL DEFAULT 0,
  last_error TEXT,
  channel TEXT NOT NULL DEFAULT 'web_http'
);
CREATE TABLE IF NOT EXISTS topology_versions (
  version INTEGER PRIMARY KEY,
  body TEXT NOT NULL,
  created_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS jobs (
  job_id TEXT PRIMARY KEY,
  kind TEXT NOT NULL,
  status TEXT NOT NULL,
  request_json TEXT NOT NULL,
  result_json TEXT,
  idempotency_key TEXT,
  created_at TEXT NOT NULL,
  started_at TEXT,
  finished_at TEXT,
  reason TEXT,
  progress INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS events (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  cursor TEXT NOT NULL UNIQUE,
  event_type TEXT NOT NULL,
  occurred_at TEXT NOT NULL,
  entity_id TEXT NOT NULL,
  revision INTEGER NOT NULL,
  payload TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS backups (
  id TEXT PRIMARY KEY,
  path TEXT NOT NULL,
  digest TEXT NOT NULL,
  created_at TEXT NOT NULL,
  note TEXT NOT NULL
);
-- 需求①（工业级稳定性）：运行时指标的时间序列采样。只存标量，不存原始快照；
-- 每条由 metric_history 采样器写入，保留天数可配（默认 7 天），每次采样顺手清理过期行。
CREATE TABLE IF NOT EXISTS metric_samples (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  sampled_at TEXT NOT NULL,
  uptime_seconds INTEGER NOT NULL,
  inflight INTEGER NOT NULL,
  pool_size INTEGER NOT NULL,
  pool_idle INTEGER NOT NULL,
  pool_max INTEGER NOT NULL,
  faults_total INTEGER,
  quarantine_pending INTEGER,
  latency_upload_p95_ms REAL,
  latency_process_p95_ms REAL,
  timeout_total INTEGER NOT NULL,
  rejected_total INTEGER NOT NULL,
  rate_limited_total INTEGER NOT NULL,
  connections_active INTEGER NOT NULL,
  alerts_warn INTEGER NOT NULL,
  alerts_critical INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_metric_samples_at ON metric_samples(sampled_at, id);
CREATE TABLE IF NOT EXISTS server_profiles (
  server_profile_id TEXT PRIMARY KEY,
  code TEXT NOT NULL UNIQUE,
  display_name TEXT NOT NULL,
  host_label TEXT NOT NULL,
  port INTEGER NOT NULL,
  init_credential_ref TEXT NOT NULL,
  business_credential_ref TEXT NOT NULL,
  enabled INTEGER NOT NULL DEFAULT 1,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS regional_databases (
  database_id TEXT PRIMARY KEY,
  code TEXT NOT NULL UNIQUE,
  name TEXT NOT NULL,
  server_profile_id TEXT NOT NULL,
  database_name TEXT NOT NULL UNIQUE,
  state TEXT NOT NULL,
  config_revision INTEGER NOT NULL DEFAULT 1,
  is_default INTEGER NOT NULL DEFAULT 0,
  origin TEXT NOT NULL,
  failure_code TEXT,
  failure_message TEXT,
  schema_revision TEXT,
  request_hash TEXT,
  idempotency_key TEXT UNIQUE,
  active_task_id TEXT,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS regional_database_tasks (
  task_id TEXT PRIMARY KEY,
  database_id TEXT NOT NULL,
  kind TEXT NOT NULL,
  state TEXT NOT NULL,
  idempotency_key TEXT,
  step TEXT,
  detail_code TEXT,
  detail_message TEXT,
  lease_until TEXT,
  lease_token TEXT,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS regional_provision_steps (
  step_id INTEGER PRIMARY KEY AUTOINCREMENT,
  database_id TEXT NOT NULL,
  task_id TEXT NOT NULL,
  step TEXT NOT NULL,
  status TEXT NOT NULL,
  message TEXT,
  created_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS regional_database_grants (
  database_id TEXT NOT NULL,
  subject TEXT NOT NULL,
  access TEXT NOT NULL,
  created_at TEXT NOT NULL,
  PRIMARY KEY (database_id, subject)
);
CREATE TABLE IF NOT EXISTS device_database_bindings (
  binding_id TEXT PRIMARY KEY,
  device_identity TEXT NOT NULL,
  database_id TEXT NOT NULL,
  binding_version INTEGER NOT NULL,
  state TEXT NOT NULL,
  active_identity TEXT UNIQUE,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS ingest_routes (
  route_id TEXT PRIMARY KEY,
  device_identity TEXT NOT NULL,
  ingress_session TEXT,
  payload_identity TEXT NOT NULL,
  database_id TEXT,
  binding_version INTEGER NOT NULL DEFAULT 0,
  state TEXT NOT NULL,
  reason TEXT,
  payload_json TEXT NOT NULL,
  legacy_management INTEGER NOT NULL DEFAULT 0,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  UNIQUE(device_identity, payload_identity)
);
"#;

/// 自动组包选项：`window_ms` 为组包周期，`line_id` 可限定单条线路。
#[derive(Debug, Clone, Default)]
pub struct PackOptions {
    pub window_ms: i64,
    pub line_id: Option<String>,
    pub since: Option<String>,
    pub limit: i64,
}

/// 组包过程中按「线路 × 时间窗」聚合的中间结果。
struct PacketGroup {
    line_id: Option<String>,
    line_name: Option<String>,
    window_start: String,
    window_end: String,
    waves: Vec<String>,
    devices: std::collections::BTreeSet<String>,
}

/// 数据修正作用域（docx 817 §4.3「环境参数修正、设备误差修正」）。
pub const CORRECTION_SCOPES: [&str; 2] = ["line", "device"];

/// 修正配置写入参数。
#[derive(Debug, Clone, Default)]
pub struct CorrectionInput {
    pub scope: String,
    pub target_id: String,
    pub temperature_c: Option<f64>,
    pub wave_speed_factor: Option<f64>,
    pub amplitude_gain: Option<f64>,
    pub amplitude_offset: Option<f64>,
    pub source: String,
    pub note: String,
    pub updated_by: String,
}

const CORRECTION_COLUMNS: &str = "correction_id, scope, target_id, temperature_c, wave_speed_factor, amplitude_gain, amplitude_offset, source, note, updated_at, updated_by";

fn map_correction(row: &sqlx::any::AnyRow) -> Result<serde_json::Value, StoreError> {
    Ok(serde_json::json!({
        "correction_id": read_text(row, "correction_id")?,
        "scope": read_text(row, "scope")?,
        "target_id": read_text(row, "target_id")?,
        "temperature_c": read_optional_f64(row, "temperature_c"),
        "wave_speed_factor": read_optional_f64(row, "wave_speed_factor"),
        "amplitude_gain": read_optional_f64(row, "amplitude_gain"),
        "amplitude_offset": read_optional_f64(row, "amplitude_offset"),
        "source": read_text(row, "source")?,
        "note": read_text(row, "note")?,
        "updated_at": read_text(row, "updated_at")?,
        "updated_by": read_text(row, "updated_by")?,
    }))
}

/// 杆塔台账条目（docx 817 §4.3 段 88「定位故障杆塔、故障区间」）。
#[derive(Debug, Clone, Default)]
pub struct TowerInput {
    pub tower_no: i64,
    pub name: String,
    pub distance_km: f64,
}

const TOWER_COLUMNS: &str = "line_id, tower_no, name, distance_km, updated_at";

fn map_tower(row: &sqlx::any::AnyRow) -> StoreResult<serde_json::Value> {
    Ok(serde_json::json!({
        "line_id": read_text(row, "line_id")?,
        "tower_no": row.try_get::<i64, _>("tower_no")?,
        "name": read_text(row, "name")?,
        "distance_km": read_optional_f64(row, "distance_km"),
        "updated_at": read_text(row, "updated_at")?,
    }))
}

const PACKET_COLUMNS: &str = "packet_id, pack_key, line_id, line_name, window_start, window_end, \
                             window_ms, device_count, wave_count, wave_ids, status, job_id, \
                             created_at, updated_at";

const PAIRING_EVICTION_COLUMNS: &str = "wave_id, device_id, line_id, line_name, received_at, \
                                        waited_seconds, evicted_at, reason, requeued_at, \
                                        requeued_by";

fn map_pairing_eviction(row: &sqlx::any::AnyRow) -> StoreResult<serde_json::Value> {
    Ok(serde_json::json!({
        "wave_id": read_text(row, "wave_id")?,
        "device_id": read_text(row, "device_id")?,
        "line_id": read_optional_text(row, "line_id")?,
        "line_name": read_optional_text(row, "line_name")?,
        "received_at": read_text(row, "received_at")?,
        "waited_seconds": row.try_get::<i64, _>("waited_seconds")?,
        "evicted_at": read_text(row, "evicted_at")?,
        "reason": read_text(row, "reason")?,
        "requeued_at": read_optional_text(row, "requeued_at")?,
        "requeued_by": read_optional_text(row, "requeued_by")?,
    }))
}

fn map_packet(row: &sqlx::any::AnyRow) -> StoreResult<serde_json::Value> {
    let wave_ids = read_text(row, "wave_ids")?;
    Ok(serde_json::json!({
        "packet_id": read_text(row, "packet_id")?,
        "line_id": read_optional_text(row, "line_id")?,
        "line_name": read_optional_text(row, "line_name")?,
        "window_start": read_text(row, "window_start")?,
        "window_end": read_text(row, "window_end")?,
        "window_ms": row.try_get::<i64, _>("window_ms")?,
        "device_count": row.try_get::<i64, _>("device_count")?,
        "wave_count": row.try_get::<i64, _>("wave_count")?,
        "wave_ids": serde_json::from_str::<Vec<String>>(&wave_ids).unwrap_or_default(),
        "status": read_text(row, "status")?,
        "job_id": read_optional_text(row, "job_id")?,
        "created_at": read_text(row, "created_at")?,
        "updated_at": read_text(row, "updated_at")?,
    }))
}

/// 推送队列条目（docx §4.7 段 111 离线缓存补发）。
#[derive(Debug, Clone, Serialize)]
pub struct NotificationRecord {
    pub id: i64,
    pub target: String,
    pub payload: String,
    pub status: String,
    pub attempt: i64,
    pub last_error: Option<String>,
    /// docx 段 71/72：通知渠道（当前只有 `web_http` 真正可投递）。
    pub channel: String,
}

fn batch_json(
    row: &sqlx::any::AnyRow,
    _extra: Option<&str>,
) -> StoreResult<serde_json::Value> {
    Ok(serde_json::json!({
        "batch_id": read_text(row, "batch_id")?,
        "window_ms": row.try_get::<i64, _>("window_ms")?,
        "status": read_text(row, "status")?,
        "total": row.try_get::<i64, _>("total")?,
        "ready": row.try_get::<i64, _>("ready")?,
        "paused": row.try_get::<i64, _>("paused")?,
        "diagnose": row.try_get::<i64, _>("diagnose")? != 0,
        "diagnosed": row.try_get::<i64, _>("diagnosed")?,
        "diagnosis_failed": row.try_get::<i64, _>("diagnosis_failed")?,
        "created_by": read_text(row, "created_by")?,
        "created_at": read_text(row, "created_at")?,
        "finished_at": read_optional_text(row, "finished_at")?,
    }))
}

/// 一张可自动归档的历史数据表。
///
/// 只有「按时间只追加」的运行记录适合自动归档；线路、杆塔、参数当前值这类
/// 配置表不进清单，避免把系统跑起来必须的数据搬走。
struct ColdTable {
    table: &'static str,
    time_column: &'static str,
    id_column: &'static str,
    id_is_int: bool,
    default_hot_days: i64,
    /// (JSON 键, SQL 列表达式)，用于拼 `JSON_OBJECT(...)` 生成归档快照。
    columns: &'static [(&'static str, &'static str)],
}

/// 审计日志由既有 `archive_audit_logs`（带固化链）负责，其余走通用冷归档。
const AUDIT_LOG_TABLE: &str = "audit_logs";

const COLD_TABLES: &[ColdTable] = &[
    ColdTable {
        table: "link_comm_logs",
        time_column: "occurred_at",
        id_column: "log_id",
        id_is_int: false,
        default_hot_days: 30,
        columns: &[
            ("log_id", "log_id"),
            ("link_id", "link_id"),
            ("device_id", "device_id"),
            ("transport", "transport"),
            ("event", "event"),
            ("phase", "phase"),
            ("reason", "reason"),
            ("detail", "detail"),
            ("occurred_at", "occurred_at"),
            ("recorded_at", "recorded_at"),
        ],
    },
    ColdTable {
        table: "ingest_quarantine",
        time_column: "created_at",
        id_column: "quarantine_id",
        id_is_int: false,
        default_hot_days: 90,
        columns: &[
            ("quarantine_id", "quarantine_id"),
            ("device_id", "device_id"),
            ("packet_type", "packet_type"),
            ("reason", "reason"),
            ("detail", "detail"),
            ("sample_count", "sample_count"),
            ("sample_rate_hz", "sample_rate_hz"),
            ("samples_json", "samples_json"),
            ("idempotency_key", "idempotency_key"),
            ("created_at", "created_at"),
            ("status", "status"),
        ],
    },
    ColdTable {
        table: "param_versions",
        time_column: "created_at",
        id_column: "id",
        id_is_int: true,
        default_hot_days: 180,
        columns: &[
            ("id", "id"),
            ("table_id", "table_id"),
            ("record_key", "record_key"),
            ("version", "version"),
            ("action", "action"),
            ("snapshot", "snapshot"),
            ("actor", "actor"),
            ("created_at", "created_at"),
        ],
    },
    ColdTable {
        table: "wave_packets",
        time_column: "created_at",
        id_column: "packet_id",
        id_is_int: false,
        default_hot_days: 180,
        columns: &[
            ("packet_id", "packet_id"),
            ("pack_key", "pack_key"),
            ("line_id", "line_id"),
            ("line_name", "line_name"),
            ("window_start", "window_start"),
            ("window_end", "window_end"),
            ("window_ms", "window_ms"),
            ("device_count", "device_count"),
            ("wave_count", "wave_count"),
            ("wave_ids", "wave_ids"),
            ("status", "status"),
            ("job_id", "job_id"),
            ("created_at", "created_at"),
            ("updated_at", "updated_at"),
        ],
    },
];

/// 单次归档每张表最多搬走的行数：一次搬太多会让事务长时间占锁。
const COLD_ARCHIVE_BATCH: i64 = 500;

fn cold_table(table: &str) -> Option<&'static ColdTable> {
    COLD_TABLES.iter().find(|item| item.table == table)
}

/// docx 段 236 的可归档表清单（含审计日志），供接口校验与界面展示。
pub fn cold_archive_tables() -> Vec<&'static str> {
    let mut tables: Vec<&'static str> = COLD_TABLES.iter().map(|item| item.table).collect();
    tables.push(AUDIT_LOG_TABLE);
    tables
}

/// 某个策略对应的热数据截止时刻（`%Y-%m-%dT%H:%M:%S`，与库里时间串前 19 位可直接比较）。
fn cold_cutoff(hot_days: i64) -> String {
    let cutoff = Utc::now() - chrono::Duration::days(hot_days.max(0));
    cutoff.format("%Y-%m-%dT%H:%M:%S").to_string()
}

/// 拼归档快照查询：`SELECT JSON_OBJECT('k', col, ...) AS row_json`。
fn cold_select_sql(table: &ColdTable) -> String {
    let mut pairs = Vec::new();
    for (key, column) in table.columns {
        pairs.push(format!("'{}', {}", key, column));
    }
    format!(
        "SELECT JSON_OBJECT({}) AS row_json FROM {} WHERE substr({}, 1, 19) < ? ORDER BY {}, {} ASC LIMIT ?",
        pairs.join(", "),
        table.table,
        table.time_column,
        table.time_column,
        table.id_column
    )
}

/// 连接池上限与取连接期限的默认值：SQLite 仍然是单写者，给太多连接只会让写锁排队；
/// MariaDB 允许真并发，默认给到 16。
const SQLITE_DEFAULT_POOL: u32 = 8;
const MARIADB_DEFAULT_POOL: u32 = 16;
const DEFAULT_ACQUIRE_TIMEOUT_MS: u64 = 5000;
const MAX_POOL: u32 = 128;

/// 解析连接池设置（纯函数，便于单测；环境变量读取在 `pool_settings_from_env`）。
///
/// 允许环境变量覆盖的原因：50 台设备同时故障时 8 个连接会把入库排成一条长队，
/// 而现场机器的 CPU/IO 差异很大，写死一个数字不可能同时适合开发机与生产机。
fn resolve_pool_settings(
    mariadb: bool,
    max_connections: Option<&str>,
    acquire_timeout_ms: Option<&str>,
) -> (u32, Duration) {
    let default_pool = if mariadb {
        MARIADB_DEFAULT_POOL
    } else {
        SQLITE_DEFAULT_POOL
    };
    let pool = max_connections
        .and_then(|raw| raw.trim().parse::<u32>().ok())
        .filter(|value| *value >= 1)
        .map(|value| value.min(MAX_POOL))
        .unwrap_or(default_pool);
    let timeout = acquire_timeout_ms
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .filter(|value| *value >= 1)
        .map(|value| value.min(60_000))
        .unwrap_or(DEFAULT_ACQUIRE_TIMEOUT_MS);
    (pool, Duration::from_millis(timeout))
}

fn pool_settings_from_env(mariadb: bool) -> (u32, Duration) {
    let pool = std::env::var("FAULT_PLATFORM_DB_POOL").ok();
    let timeout = std::env::var("FAULT_PLATFORM_DB_ACQUIRE_TIMEOUT_MS").ok();
    resolve_pool_settings(mariadb, pool.as_deref(), timeout.as_deref())
}

impl Store {
    /// 连接池现状：给系统指标与排障用（不暴露连接串）。
    ///
    /// 返回 `(已建连接数, 空闲连接数, 上限)`：`size` 已到 `max` 且 `idle == 0` 说明池被打满，
    /// 这时新请求会在 `acquire_timeout` 内排队，排不到就报错。
    pub fn pool_stats(&self) -> (u32, u32, u32) {
        (
            self.pool.size(),
            self.pool.num_idle() as u32,
            self.pool.options().get_max_connections(),
        )
    }

    pub async fn connect(path: &Path) -> StoreResult<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| StoreError::Message(error.to_string()))?;
        }
        // URL authority 不得把 Windows 盘符的冒号解释成端口。
        let filename = path
            .to_str()
            .ok_or_else(|| StoreError::Message("数据库路径编码无效".into()))?;
        let encoded: String = filename
            .as_bytes()
            .iter()
            .map(|byte| format!("%{byte:02X}"))
            .collect();
        sqlx::any::install_default_drivers();
        let (max_connections, acquire_timeout) = pool_settings_from_env(false);
        let pool = AnyPoolOptions::new()
            .max_connections(max_connections)
            // 池满时按期限失败，而不是无限挂住请求：没有这条，50 台并发故障入库会把
            // 请求排队成「点了没反应」，运维也看不到池等待。
            .acquire_timeout(acquire_timeout)
            .after_connect(|connection, _| {
                Box::pin(async move {
                    sqlx::query("PRAGMA foreign_keys = ON")
                        .execute(&mut *connection)
                        .await?;
                    sqlx::query("PRAGMA busy_timeout = 5000")
                        .execute(&mut *connection)
                        .await?;
                    sqlx::query("PRAGMA journal_mode = WAL")
                        .execute(&mut *connection)
                        .await?;
                    Ok(())
                })
            })
            .connect(&format!("sqlite://{encoded}?mode=rwc"))
            .await?;
        let store = Self {
            pool,
            mariadb: false,
            maintenance: Default::default(),
        };
        store.migrate().await?;
        let _ = store.backfill_audit_chain().await?;
        Ok(store)
    }

    /// MariaDB 使用独立迁移账号建表，服务运行账号只需要业务 DML 权限。
    pub async fn connect_mariadb(url: &str, initialize: bool) -> StoreResult<Self> {
        let (max_connections, _) = pool_settings_from_env(true);
        Self::connect_mariadb_with_limit(url, initialize, max_connections).await
    }

    /// 地区业务池使用更小的连接上限，避免每个地区都按全局池再放大一遍。
    pub async fn connect_mariadb_with_limit(
        url: &str,
        initialize: bool,
        max_connections: u32,
    ) -> StoreResult<Self> {
        if !url.starts_with("mysql://") && !url.starts_with("mariadb://") {
            return Err(StoreError::Message("数据库 URL 协议无效".into()));
        }
        sqlx::any::install_default_drivers();
        let normalized = url.replacen("mariadb://", "mysql://", 1);
        let (_, acquire_timeout) = pool_settings_from_env(true);
        let pool = AnyPoolOptions::new()
            .max_connections(max_connections.max(1))
            .acquire_timeout(acquire_timeout)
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
            .await?;
        let store = Self {
            pool,
            mariadb: true,
            maintenance: Default::default(),
        };
        if initialize {
            store.migrate().await?;
            let _ = store.backfill_audit_chain().await?;
        }
        store.schema_revision().await?;
        Ok(store)
    }

    pub fn is_mariadb(&self) -> bool {
        self.mariadb
    }

    async fn migrate(&self) -> StoreResult<()> {
        sqlx::raw_sql(if self.mariadb {
            include_str!("schema_mariadb.sql")
        } else {
            SCHEMA
        })
        .execute(&self.pool)
        .await?;
        // 版本号必须覆盖写：老库已存在该行时，只用 INSERT IGNORE 会让 health 永远停在旧版本。
        sqlx::query(if self.mariadb {
            "INSERT INTO meta(`key`, value) VALUES ('schema_revision', ?) ON DUPLICATE KEY UPDATE value = VALUES(value)"
        } else {
            "INSERT INTO meta(key, value) VALUES ('schema_revision', ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value"
        })
        .bind(SCHEMA_REVISION)
        .execute(&self.pool)
        .await?;
        // docx 段 236：结构初始化时补齐保留策略默认行，生产 `init-schema` 因此也能一次到位。
        self.ensure_retention_policies().await?;
        // docx 段 234：批次的诊断结果需要落库，老库通过 ALTER TABLE 补列。
        self.ensure_compute_diagnosis_columns().await?;
        // docx 段 76：录波导入走 202 排队任务，任务表要能记录起止时间、进度与失败原因。
        self.ensure_job_progress_columns().await?;
        // docx 段 71/72：通知记录要带渠道，老库同样补列。
        self.ensure_notification_channel_column().await?;
        // docx 段 101：审计日志要记录操作 IP，老库的两张审计表同样补列。
        self.ensure_audit_client_ip_columns().await?;
        // docx 段 62：告警策略按「分类 + 来源」做屏蔽/延时判定，老库的 alarm_records 补 source_key。
        self.ensure_alarm_source_key_column().await?;
        // docx 段 117–225：12 张表的只读兼容视图（列名按 docx 原文，值从物理表投影）。
        // 视图用 UNION 合并装置来源，先对齐新表的排序规则，否则 MariaDB 报 1271。
        self.ensure_device_working_status_collation().await?;
        self.ensure_docx_views().await?;
        crate::regional_databases::ensure_task_lease(self).await?;
        Ok(())
    }

    /// 老库补字符集：`device_working_status` 若建库时继承了服务器默认排序规则，
    /// 与其它表的 `utf8mb4_unicode_ci` 不一致，`UNION device_id` 会报 1271 排序规则冲突。
    async fn ensure_device_working_status_collation(&self) -> StoreResult<()> {
        if !self.mariadb {
            return Ok(());
        }
        let row = sqlx::query(
            "SELECT table_collation FROM information_schema.tables \
             WHERE table_schema = DATABASE() AND table_name = 'device_working_status'",
        )
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(());
        };
        let current: Option<String> = sqlx::Row::try_get(&row, "table_collation").ok();
        if current.as_deref() == Some("utf8mb4_unicode_ci") {
            return Ok(());
        }
        sqlx::raw_sql(
            "ALTER TABLE device_working_status CONVERT TO CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci",
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// 老库补列：告警来源键（策略归并用）。
    ///
    /// 升级前的历史行没法还原真实来源（`dedup_key`/线路/装置当时的组合未知），统一回填为
    /// `title:<标题>`——历史告警只参与「按标题同源」的屏蔽判定，不会误伤新上报。
    ///
    /// 索引不能写在建表脚本里：老库的 `alarm_records` 还没有 `source_key` 列，脚本阶段建索引
    /// 会直接报 `Key column 'source_key' doesn't exist in table`（轮 42 首次上线踩过）。
    /// 所以列与索引都在这里补齐，且索引建在 ALTER 之后。
    async fn ensure_alarm_source_key_column(&self) -> StoreResult<()> {
        if !self.table_has_column("alarm_records", "source_key").await? {
            let definition = if self.mariadb { "VARCHAR(191)" } else { "TEXT" };
            sqlx::raw_sql(&format!(
                "ALTER TABLE alarm_records ADD COLUMN source_key {definition}"
            ))
            .execute(&self.pool)
            .await?;
            let backfill = if self.mariadb {
                "UPDATE alarm_records SET source_key = CONCAT('title:', title) WHERE source_key IS NULL"
            } else {
                "UPDATE alarm_records SET source_key = 'title:' || title WHERE source_key IS NULL"
            };
            sqlx::raw_sql(backfill).execute(&self.pool).await?;
        }
        self.ensure_alarm_source_key_index().await?;
        Ok(())
    }

    /// 补索引 `idx_alarm_category_source`（MariaDB 不支持 `CREATE INDEX IF NOT EXISTS`）。
    async fn ensure_alarm_source_key_index(&self) -> StoreResult<()> {
        if self.table_has_index("alarm_records", "idx_alarm_category_source").await? {
            return Ok(());
        }
        let statement = if self.mariadb {
            "CREATE INDEX idx_alarm_category_source ON alarm_records(category, source_key, last_seen_at)"
        } else {
            "CREATE INDEX IF NOT EXISTS idx_alarm_category_source ON alarm_records(category, source_key, last_seen_at)"
        };
        sqlx::raw_sql(statement).execute(&self.pool).await?;
        Ok(())
    }

    /// 老库补列：审计日志与归档行的来源 IP（`NULL` 表示升级前的历史条目）。
    async fn ensure_audit_client_ip_columns(&self) -> StoreResult<()> {
        for table in ["audit_logs", "audit_archive_rows"] {
            if self.table_has_column(table, "client_ip").await? {
                continue;
            }
            let definition = if self.mariadb { "LONGTEXT" } else { "TEXT" };
            sqlx::raw_sql(&format!(
                "ALTER TABLE {table} ADD COLUMN client_ip {definition}"
            ))
            .execute(&self.pool)
            .await?;
        }
        Ok(())
    }

    /// 老库补列：通知渠道（默认 `web_http`，即已接入的 HTTP 外发）。
    async fn ensure_notification_channel_column(&self) -> StoreResult<()> {
        if self.table_has_column("notifications", "channel").await? {
            return Ok(());
        }
        let definition = if self.mariadb {
            "VARCHAR(32) NOT NULL DEFAULT 'web_http'"
        } else {
            "TEXT NOT NULL DEFAULT 'web_http'"
        };
        sqlx::raw_sql(&format!(
            "ALTER TABLE notifications ADD COLUMN channel {definition}"
        ))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// 老库补列：批次诊断开关/计数与逐线路诊断结果。
    ///
    /// `CREATE TABLE IF NOT EXISTS` 不会给已存在的表加列，生产库在升级前就已建过
    /// `compute_batches`/`compute_batch_items`，所以这里显式检查后再 `ALTER TABLE`。
    async fn ensure_compute_diagnosis_columns(&self) -> StoreResult<()> {
        let batch_columns = vec![
            ("diagnose", "INTEGER NOT NULL DEFAULT 1"),
            ("diagnosed", "INTEGER NOT NULL DEFAULT 0"),
            ("diagnosis_failed", "INTEGER NOT NULL DEFAULT 0"),
        ];
        for (column, definition) in batch_columns {
            if !self.table_has_column("compute_batches", column).await? {
                let definition = if self.mariadb {
                    definition.replace("INTEGER", "INT")
                } else {
                    definition.to_string()
                };
                sqlx::raw_sql(&format!(
                    "ALTER TABLE compute_batches ADD COLUMN {column} {definition}"
                ))
                .execute(&self.pool)
                .await?;
            }
        }
        let item_definition = if self.mariadb { "LONGTEXT" } else { "TEXT" };
        if !self.table_has_column("compute_batch_items", "diagnosis").await? {
            sqlx::raw_sql(&format!(
                "ALTER TABLE compute_batch_items ADD COLUMN diagnosis {item_definition}"
            ))
            .execute(&self.pool)
            .await?;
        }
        Ok(())
    }

    /// 老库补列：任务进度、开始/结束时间与失败原因。
    ///
    /// 契约 `JobSnapshot` 要求 `progress`/`started_at`/`finished_at`/`reason` 四个字段，
    /// 而升级前的 `jobs` 表只有 `created_at`。这四列只由 202 排队类任务（本轮起为录波导入）
    /// 写入，历史任务保持 `NULL`/`0`，查询侧按「没有进度就报 0、没有时间就报 null」投影。
    async fn ensure_job_progress_columns(&self) -> StoreResult<()> {
        let columns: [(&str, &str, &str); 4] = [
            ("started_at", "TEXT", "LONGTEXT"),
            ("finished_at", "TEXT", "LONGTEXT"),
            ("reason", "TEXT", "LONGTEXT"),
            (
                "progress",
                "INTEGER NOT NULL DEFAULT 0",
                "INT NOT NULL DEFAULT 0",
            ),
        ];
        for (column, sqlite_definition, mariadb_definition) in columns {
            if self.table_has_column("jobs", column).await? {
                continue;
            }
            let definition = if self.mariadb {
                mariadb_definition
            } else {
                sqlite_definition
            };
            sqlx::raw_sql(&format!(
                "ALTER TABLE jobs ADD COLUMN {column} {definition}"
            ))
            .execute(&self.pool)
            .await?;
        }
        Ok(())
    }

    /// 判断某张表是否已有某列（SQLite 与 MariaDB 各走一条查询）。
    async fn table_has_column(&self, table: &str, column: &str) -> StoreResult<bool> {
        let count: i64 = if self.mariadb {
            sqlx::query(
                "SELECT COUNT(*) AS n FROM information_schema.columns \
                 WHERE table_schema = DATABASE() AND table_name = ? AND column_name = ?",
            )
            .bind(table)
            .bind(column)
            .fetch_one(&self.pool)
            .await?
            .try_get("n")?
        } else {
            sqlx::query("SELECT COUNT(*) AS n FROM pragma_table_info(?) WHERE name = ?")
                .bind(table)
                .bind(column)
                .fetch_one(&self.pool)
                .await?
                .try_get("n")?
        };
        Ok(count > 0)
    }

    /// 仅供迁移回归测试：直接在连接池上执行一条 SQL（不承诺对外语义，勿在业务里用）。
    #[doc(hidden)]
    pub async fn execute_raw(&self, statement: &str) -> StoreResult<()> {
        sqlx::raw_sql(statement).execute(&self.pool).await?;
        Ok(())
    }

    /// 仅供回归测试：返回上面那种语句实际改到的行数。
    #[doc(hidden)]
    pub async fn execute_raw_changes(&self, statement: &str) -> StoreResult<u64> {
        Ok(sqlx::raw_sql(statement).execute(&self.pool).await?.rows_affected())
    }

    /// 判断某张表是否已有某个索引（MariaDB 的 `CREATE INDEX` 没有 `IF NOT EXISTS`）。
    async fn table_has_index(&self, table: &str, index: &str) -> StoreResult<bool> {
        let count: i64 = if self.mariadb {
            sqlx::query(
                "SELECT COUNT(*) AS n FROM information_schema.statistics \
                 WHERE table_schema = DATABASE() AND table_name = ? AND index_name = ?",
            )
            .bind(table)
            .bind(index)
            .fetch_one(&self.pool)
            .await?
            .try_get("n")?
        } else {
            sqlx::query("SELECT COUNT(*) AS n FROM sqlite_master WHERE type = 'index' AND name = ?")
                .bind(index)
                .fetch_one(&self.pool)
                .await?
                .try_get("n")?
        };
        Ok(count > 0)
    }

    pub async fn schema_revision(&self) -> StoreResult<String> {
        let row = sqlx::query("SELECT value FROM meta WHERE `key` = 'schema_revision'")
            .fetch_one(&self.pool)
            .await?;
        Ok(read_text(&row, "value")?)
    }

    pub async fn count_enabled_admins(&self) -> StoreResult<i64> {
        let count: i64 =
            sqlx::query("SELECT COUNT(*) AS n FROM users WHERE role = 'admin' AND disabled = 0")
                .fetch_one(&self.pool)
                .await?
                .try_get("n")?;
        Ok(count)
    }

    /// API 启动：无启用 admin 时创建固定用户 `admin`；禁用或角色冲突则失败。
    pub async fn try_auto_create_default_admin(
        &self,
        password: &str,
    ) -> StoreResult<AutoCreateAdminResult> {
        if self.count_enabled_admins().await? > 0 {
            return Ok(AutoCreateAdminResult::NotNeeded);
        }
        let row = sqlx::query("SELECT role, disabled FROM users WHERE username = 'admin'")
            .fetch_optional(&self.pool)
            .await?;
        if let Some(row) = row {
            let role: String = read_text(&row, "role")?;
            let disabled: i64 = row.try_get("disabled")?;
            if disabled != 0 || role != "admin" {
                return Ok(AutoCreateAdminResult::FailedBlocked);
            }
        }
        let hash = hash_password(password)?;
        sqlx::query(
            "INSERT INTO users(username, password_hash, role, disabled) VALUES ('admin', ?, 'admin', 0)",
        )
        .bind(hash)
        .execute(&self.pool)
        .await?;
        Ok(AutoCreateAdminResult::Created)
    }

    /// bootstrap-admin 重置工具：固定 `admin` 用户口令（存在则更新，不存在则插入）。
    pub async fn reset_admin_password(&self, password: &str) -> StoreResult<i64> {
        let hash = hash_password(password)?;
        let updated = sqlx::query(
            "UPDATE users SET password_hash = ?, role = 'admin', disabled = 0 WHERE username = 'admin'",
        )
        .bind(&hash)
        .execute(&self.pool)
        .await?;
        if updated.rows_affected() > 0 {
            let id: i64 = sqlx::query("SELECT id FROM users WHERE username = 'admin'")
                .fetch_one(&self.pool)
                .await?
                .try_get("id")?;
            return Ok(id);
        }
        sqlx::query(
            "INSERT INTO users(username, password_hash, role, disabled) VALUES ('admin', ?, 'admin', 0)",
        )
        .bind(hash)
        .execute(&self.pool)
        .await?;
        let id: i64 = sqlx::query("SELECT id FROM users WHERE username = 'admin'")
            .fetch_one(&self.pool)
            .await?
            .try_get("id")?;
        Ok(id)
    }

    pub async fn bootstrap_admin(&self, username: &str, password: &str) -> StoreResult<bool> {
        let count: i64 =
            sqlx::query("SELECT COUNT(*) AS n FROM users WHERE role = 'admin' AND disabled = 0")
                .fetch_one(&self.pool)
                .await?
                .try_get("n")?;
        if count > 0 {
            return Ok(false);
        }
        let hash = hash_password(password)?;
        sqlx::query(
            "INSERT INTO users(username, password_hash, role, disabled) VALUES (?, ?, 'admin', 0)",
        )
        .bind(username)
        .bind(hash)
        .execute(&self.pool)
        .await?;
        Ok(true)
    }

    /// 校验用户名口令；会话由 API 层内存签发（§14.3）。
    pub async fn authenticate(
        &self,
        username: &str,
        password: &str,
    ) -> StoreResult<Option<Principal>> {
        let row =
            sqlx::query("SELECT id, password_hash, role, disabled FROM users WHERE username = ?")
                .bind(username)
                .fetch_optional(&self.pool)
                .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let disabled: i64 = row.try_get("disabled")?;
        if disabled != 0 {
            return Ok(None);
        }
        let hash: String = read_text(&row, "password_hash")?;
        if !verify_password(password, &hash) {
            return Ok(None);
        }
        let user_id: i64 = row.try_get("id")?;
        let role: String = read_text(&row, "role")?;
        let stored = self.load_stored_role_permissions(&role).await?;
        Ok(Some(principal_for_role(
            username,
            Some(user_id),
            &role,
            &stored,
        )))
    }

    pub async fn is_user_enabled(&self, user_id: i64) -> StoreResult<bool> {
        let row = sqlx::query("SELECT disabled FROM users WHERE id = ?")
            .bind(user_id)
            .fetch_optional(&self.pool)
            .await?;
        let Some(row) = row else {
            return Ok(false);
        };
        let disabled: i64 = row.try_get("disabled")?;
        Ok(disabled == 0)
    }

    pub async fn set_user_disabled(&self, user_id: i64) -> StoreResult<()> {
        sqlx::query("UPDATE users SET disabled = 1 WHERE id = ?")
            .bind(user_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    // ---- 用户与角色维护（轮 54，V2 账号管理）--------------------------------
    //
    // users 表本来就存 id/username/password_hash/role/disabled，之前只有登录、改密码、
    // 禁用（注销）三条路径；这里补上「列账号 / 建账号 / 改角色 / 启用停用 / 重置口令」。
    // 口令一律走 Argon2，返回值不带 password_hash。

    pub async fn list_users(&self) -> StoreResult<Vec<UserAccount>> {
        let rows = sqlx::query("SELECT id, username, role, disabled FROM users ORDER BY id")
            .fetch_all(&self.pool)
            .await?;
        let mut items = Vec::with_capacity(rows.len());
        for row in &rows {
            items.push(user_account_from_row(row)?);
        }
        Ok(items)
    }

    pub async fn user_account(&self, user_id: i64) -> StoreResult<Option<UserAccount>> {
        let row = sqlx::query("SELECT id, username, role, disabled FROM users WHERE id = ?")
            .bind(user_id)
            .fetch_optional(&self.pool)
            .await?;
        match row {
            Some(row) => Ok(Some(user_account_from_row(&row)?)),
            None => Ok(None),
        }
    }

    /// 启用状态的管理员数量：用于挡住「把最后一个管理员降级或停用」。
    pub async fn count_enabled_admin_accounts(&self) -> StoreResult<i64> {
        let row = sqlx::query("SELECT COUNT(*) AS n FROM users WHERE role = 'admin' AND disabled = 0")
            .fetch_one(&self.pool)
            .await?;
        Ok(row.try_get("n")?)
    }

    pub async fn create_user(
        &self,
        username: &str,
        password: &str,
        role: &str,
    ) -> Result<UserAccount, UserAccountError> {
        let username = username.trim();
        validate_username(username)?;
        validate_password(password)?;
        validate_role(role)?;
        if self
            .user_id_by_username(username)
            .await
            .map_err(UserAccountError::Store)?
            .is_some()
        {
            return Err(UserAccountError::UsernameTaken(username.to_string()));
        }
        let password_hash = hash_password(password).map_err(UserAccountError::Store)?;
        let inserted = sqlx::query(
            "INSERT INTO users(username, password_hash, role, disabled) VALUES (?, ?, ?, 0)",
        )
        .bind(username)
        .bind(&password_hash)
        .bind(role)
        .execute(&self.pool)
        .await;
        if let Err(error) = inserted {
            // 并发下可能撞唯一约束：优先按「用户名已存在」回报，而不是把 SQL 错误抛给界面。
            if self
                .user_id_by_username(username)
                .await
                .unwrap_or(None)
                .is_some()
            {
                return Err(UserAccountError::UsernameTaken(username.to_string()));
            }
            return Err(UserAccountError::Store(error.into()));
        }
        let user_id = self
            .user_id_by_username(username)
            .await
            .map_err(UserAccountError::Store)?
            .ok_or(UserAccountError::UserMissing(0))?;
        self.user_account(user_id)
            .await
            .map_err(UserAccountError::Store)?
            .ok_or(UserAccountError::UserMissing(user_id))
    }

    pub async fn update_user_role(
        &self,
        user_id: i64,
        role: &str,
    ) -> Result<UserAccount, UserAccountError> {
        validate_role(role)?;
        let affected = sqlx::query("UPDATE users SET role = ? WHERE id = ?")
            .bind(role)
            .bind(user_id)
            .execute(&self.pool)
            .await
            .map_err(|error| UserAccountError::Store(error.into()))?
            .rows_affected();
        if affected == 0 {
            return Err(UserAccountError::UserMissing(user_id));
        }
        self.user_account(user_id)
            .await
            .map_err(UserAccountError::Store)?
            .ok_or(UserAccountError::UserMissing(user_id))
    }

    pub async fn set_user_disabled_state(
        &self,
        user_id: i64,
        disabled: bool,
    ) -> Result<(), UserAccountError> {
        let affected = sqlx::query("UPDATE users SET disabled = ? WHERE id = ?")
            .bind(if disabled { 1_i64 } else { 0_i64 })
            .bind(user_id)
            .execute(&self.pool)
            .await
            .map_err(|error| UserAccountError::Store(error.into()))?
            .rows_affected();
        if affected == 0 {
            return Err(UserAccountError::UserMissing(user_id));
        }
        Ok(())
    }

    pub async fn reset_user_password(
        &self,
        user_id: i64,
        password: &str,
    ) -> Result<(), UserAccountError> {
        validate_password(password)?;
        let password_hash = hash_password(password).map_err(UserAccountError::Store)?;
        let affected = sqlx::query("UPDATE users SET password_hash = ? WHERE id = ?")
            .bind(&password_hash)
            .bind(user_id)
            .execute(&self.pool)
            .await
            .map_err(|error| UserAccountError::Store(error.into()))?
            .rows_affected();
        if affected == 0 {
            return Err(UserAccountError::UserMissing(user_id));
        }
        Ok(())
    }

    async fn user_id_by_username(&self, username: &str) -> StoreResult<Option<i64>> {
        let row = sqlx::query("SELECT id FROM users WHERE username = ?")
            .bind(username)
            .fetch_optional(&self.pool)
            .await?;
        match row {
            Some(row) => Ok(Some(row.try_get("id")?)),
            None => Ok(None),
        }
    }

    pub async fn change_password(
        &self,
        user_id: i64,
        old_password: &str,
        new_password: &str,
    ) -> Result<(), ChangePasswordError> {
        if new_password.is_empty() {
            return Err(ChangePasswordError::EmptyNewPassword);
        }
        let row = sqlx::query("SELECT password_hash FROM users WHERE id = ? AND disabled = 0")
            .bind(user_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(|_| ChangePasswordError::Store)?;
        let Some(row) = row else {
            return Err(ChangePasswordError::UserMissing);
        };
        let hash: String =
            read_text(&row, "password_hash").map_err(|_| ChangePasswordError::Store)?;
        if !verify_password(old_password, &hash) {
            return Err(ChangePasswordError::InvalidOldPassword);
        }
        let new_hash = hash_password(new_password).map_err(|_| ChangePasswordError::Store)?;
        sqlx::query("UPDATE users SET password_hash = ? WHERE id = ?")
            .bind(new_hash)
            .bind(user_id)
            .execute(&self.pool)
            .await
            .map_err(|_| ChangePasswordError::Store)?;
        Ok(())
    }

    pub async fn load_stored_role_permissions(&self, role: &str) -> StoreResult<Vec<String>> {
        let key = format!("role_permissions:{role}");
        let row = sqlx::query("SELECT value FROM meta WHERE `key` = ?")
            .bind(&key)
            .fetch_optional(&self.pool)
            .await?;
        let Some(row) = row else {
            return Ok(Vec::new());
        };
        let value: String = read_text(&row, "value")?;
        Ok(parse_stored_role_permissions_meta(role, &value))
    }

    pub async fn insert_fault(&self, record: &FaultRecord) -> StoreResult<()> {
        sqlx::query(
            "INSERT INTO fault_records(record_id, occurred_at, line, line_id, fault_type, distance_km, distance_a_km, distance_b_km, confidence, status, review_note, review_revision, wave_file_ids) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&record.record_id)
        .bind(&record.occurred_at)
        .bind(&record.line)
        .bind(&record.line_id)
        .bind(&record.fault_type)
        .bind(record.distance_km)
        .bind(record.distance_a_km)
        .bind(record.distance_b_km)
        .bind(record.confidence)
        .bind(&record.status)
        .bind(&record.review_note)
        .bind(record.review_revision)
        .bind(record.wave_file_ids.to_string())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn list_faults(
        &self,
        line_id: Option<&str>,
        line: Option<&str>,
        fault_type: Option<&str>,
        status: Option<&str>,
        start_at: Option<&str>,
        end_at: Option<&str>,
        offset: i64,
        limit: i64,
    ) -> StoreResult<Page<FaultRecord>> {
        if !(1..=1000).contains(&limit) || offset < 0 {
            return Err(StoreError::Message(
                "limit 必须在 1 到 1000 之间，offset 不能为负".into(),
            ));
        }
        let resolved_line = line_id.or(line);
        let mut filters = Vec::new();
        if resolved_line.is_some() {
            filters.push("line_id = ?");
        }
        if fault_type.is_some() {
            filters.push("fault_type = ?");
        }
        if status.is_some() {
            filters.push("status = ?");
        }
        if start_at.is_some() {
            filters.push("occurred_at >= ?");
        }
        if end_at.is_some() {
            filters.push("occurred_at <= ?");
        }
        let where_sql = if filters.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", filters.join(" AND "))
        };
        let count_sql = format!("SELECT COUNT(*) AS n FROM fault_records {where_sql}");
        let list_sql = format!(
            "SELECT record_id, occurred_at, line, line_id, fault_type, distance_km, distance_a_km, distance_b_km, confidence, status, review_note, review_revision, wave_file_ids FROM fault_records {where_sql} ORDER BY occurred_at DESC, record_id DESC LIMIT ? OFFSET ?"
        );
        let mut count_query = sqlx::query(&count_sql);
        let mut list_query = sqlx::query(&list_sql);
        if let Some(value) = resolved_line {
            count_query = count_query.bind(value);
            list_query = list_query.bind(value);
        }
        if let Some(value) = fault_type {
            count_query = count_query.bind(value);
            list_query = list_query.bind(value);
        }
        if let Some(value) = status {
            count_query = count_query.bind(value);
            list_query = list_query.bind(value);
        }
        if let Some(value) = start_at {
            count_query = count_query.bind(value);
            list_query = list_query.bind(value);
        }
        if let Some(value) = end_at {
            count_query = count_query.bind(value);
            list_query = list_query.bind(value);
        }
        let total: i64 = count_query.fetch_one(&self.pool).await?.try_get("n")?;
        let rows = list_query
            .bind(limit)
            .bind(offset)
            .fetch_all(&self.pool)
            .await?;
        let records = rows.iter().map(map_fault).collect::<Result<Vec<_>, _>>()?;
        Ok(Page {
            records,
            total,
            offset,
            limit,
        })
    }

    pub async fn get_fault(&self, record_id: &str) -> StoreResult<Option<FaultRecord>> {
        let row = sqlx::query("SELECT record_id, occurred_at, line, line_id, fault_type, distance_km, distance_a_km, distance_b_km, confidence, status, review_note, review_revision, wave_file_ids FROM fault_records WHERE record_id = ?")
            .bind(record_id)
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref().map(map_fault).transpose()
    }

    pub async fn replace_fault_distances(&self, id: &str, revision: i64, m: f64, n: f64, note: &str) -> StoreResult<bool> {
        let changed = sqlx::query("UPDATE fault_records SET distance_km = ?, distance_a_km = ?, distance_b_km = ?, confidence = NULL, status = 'pending', review_note = ?, review_revision = review_revision + 1 WHERE record_id = ? AND review_revision = ?")
            .bind(m).bind(m).bind(n).bind(note).bind(id).bind(revision)
            .execute(&self.pool).await?;
        Ok(changed.rows_affected() == 1)
    }

    pub async fn review_fault(
        &self,
        record_id: &str,
        status: &str,
        note: &str,
        expected_revision: Option<i64>,
        principal: &Principal,
        display_actor: &str,
    ) -> StoreResult<FaultRecord> {
        if !matches!(status, "confirmed" | "pending" | "error") {
            return Err(StoreError::Message("复核状态无效".into()));
        }
        if note.chars().count() > 2000 {
            return Err(StoreError::Message("备注不能超过 2000 字".into()));
        }
        let mut tx = self.pool.begin().await?;
        let current = sqlx::query("SELECT review_revision FROM fault_records WHERE record_id = ?")
            .bind(record_id)
            .fetch_optional(&mut *tx)
            .await?;
        let Some(current) = current else {
            return Err(StoreError::Message("故障记录不存在".into()));
        };
        let revision: i64 = current.try_get("review_revision")?;
        if let Some(expected) = expected_revision {
            if expected != revision {
                return Err(StoreError::Message("revision_conflict".into()));
            }
        }
        let next = revision + 1;
        let changed = sqlx::query(
            "UPDATE fault_records SET status = ?, review_note = ?, review_revision = ? WHERE record_id = ? AND review_revision = ?",
        )
        .bind(status)
        .bind(note)
        .bind(next)
        .bind(record_id)
        .bind(revision)
        .execute(&mut *tx)
        .await?;
        if changed.rows_affected() != 1 {
            return Err(StoreError::Message("revision_conflict".into()));
        }
        self.append_audit_tx(
            &mut tx,
            &Utc::now().to_rfc3339(),
            &principal.subject,
            Some(display_actor),
            "fault.review",
            Some("fault_record"),
            Some(record_id),
            "success",
            Some(note),
        )
        .await?;
        tx.commit().await?;
        // 契约 `final_events_guaranteed`：复核结论必须产生 review.changed，且 revision 用
        // 业务 revision（review_revision），前端据此丢弃乱序旧帧。事件发布失败不回滚复核结果，
        // 只记告警——复核已提交，让调用方报错会误导现场以为没保存。
        if let Err(error) = self
            .append_event(
                "review.changed",
                record_id,
                next,
                &serde_json::json!({
                    "record_id": record_id,
                    "status": status,
                    "review_revision": next,
                }),
            )
            .await
        {
            tracing::warn!(target: "persistence.events", %error, "review.changed 事件发布失败");
        }
        self.get_fault(record_id)
            .await?
            .ok_or_else(|| StoreError::Message("故障记录不存在".into()))
    }

    pub async fn upsert_generic(
        &self,
        table_id: &str,
        key: &str,
        body: &serde_json::Value,
    ) -> StoreResult<()> {
        sqlx::query(
            if self.mariadb {
                "INSERT INTO generic_records(table_id, record_key, body) VALUES (?, ?, ?) ON DUPLICATE KEY UPDATE body = VALUES(body)"
            } else { "INSERT INTO generic_records(table_id, record_key, body) VALUES (?, ?, ?) ON CONFLICT(table_id, record_key) DO UPDATE SET body = excluded.body" },
        )
        .bind(table_id)
        .bind(key)
        .bind(body.to_string())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn list_generic(
        &self,
        table_id: &str,
        offset: i64,
        limit: i64,
    ) -> StoreResult<Page<serde_json::Value>> {
        let total: i64 =
            sqlx::query("SELECT COUNT(*) AS n FROM generic_records WHERE table_id = ?")
                .bind(table_id)
                .fetch_one(&self.pool)
                .await?
                .try_get("n")?;
        let rows = sqlx::query("SELECT body FROM generic_records WHERE table_id = ? ORDER BY record_key LIMIT ? OFFSET ?")
            .bind(table_id)
            .bind(limit)
            .bind(offset)
            .fetch_all(&self.pool)
            .await?;
        let mut records = Vec::new();
        for row in rows {
            let body: String = read_text(&row, "body")?;
            records.push(serde_json::from_str(&body).unwrap_or(serde_json::json!({})));
        }
        Ok(Page {
            records,
            total,
            offset,
            limit,
        })
    }

    pub async fn list_generic_keyed(
        &self,
        table_id: &str,
        offset: i64,
        limit: i64,
    ) -> StoreResult<Vec<(String, serde_json::Value)>> {
        let rows = sqlx::query(
            "SELECT record_key, body FROM generic_records WHERE table_id = ? ORDER BY record_key LIMIT ? OFFSET ?",
        )
        .bind(table_id)
        .bind(limit)
        .bind(offset)
        .fetch_all(&self.pool)
        .await?;
        let mut records = Vec::new();
        for row in rows {
            let key = read_text(&row, "record_key")?;
            let body: String = read_text(&row, "body")?;
            records.push((key, serde_json::from_str(&body).unwrap_or(serde_json::json!({}))));
        }
        Ok(records)
    }

    pub async fn get_generic(
        &self,
        table_id: &str,
        key: &str,
    ) -> StoreResult<Option<(serde_json::Value, i64)>> {
        let row = sqlx::query("SELECT body FROM generic_records WHERE table_id = ? AND record_key = ?")
            .bind(table_id)
            .bind(key)
            .fetch_optional(&self.pool)
            .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let body: String = read_text(&row, "body")?;
        let record = serde_json::from_str(&body).unwrap_or(serde_json::json!({}));
        let version: i64 = sqlx::query(
            "SELECT COALESCE(MAX(version), 0) AS version FROM param_versions WHERE table_id = ? AND record_key = ?",
        )
        .bind(table_id)
        .bind(key)
        .fetch_one(&self.pool)
        .await?
        .try_get("version")?;
        Ok(Some((record, version)))
    }


}

impl Store {

    /// 自动组包：按「线路 × 时间窗」把尚未组包的波形聚合成组包记录。
    ///
    /// 线路来自装置通信参数（`device_communications` 的 `line_id`/`line_name`），
    /// 未登记线路的装置归入「未分配线路」；组包键为 `线路|窗口起点|周期`，
    /// 重复执行只会刷新同一组包而不会重复建包。
    pub async fn pack_waves(
        &self,
        options: &PackOptions,
        _actor: &str,
    ) -> StoreResult<serde_json::Value> {
        let window_ms = options.window_ms.max(1);
        let limit = options.limit.clamp(1, 5000);
        let mut line_of: std::collections::HashMap<String, (Option<String>, Option<String>)> =
            std::collections::HashMap::new();
        for record in self.all_generic("device_communications").await? {
            let Some(device_id) = record.get("device_id").and_then(|value| value.as_str()) else {
                continue;
            };
            let line_id = record.get("line_id").map(|value| match value {
                serde_json::Value::String(text) => text.clone(),
                other => other.to_string(),
            });
            let line_name = record
                .get("line_name")
                .and_then(|value| value.as_str())
                .map(str::to_string);
            line_of.insert(device_id.to_string(), (line_id, line_name));
        }
        let mut sql = String::from(
            "SELECT wave_id, device_id, received_at FROM waves \
             WHERE (pack_status IS NULL OR pack_status IN ('not_requested', 'not_packed'))",
        );
        let mut binds: Vec<String> = Vec::new();
        if let Some(since) = options.since.as_deref() {
            sql.push_str(" AND received_at >= ?");
            binds.push(since.to_string());
        }
        sql.push_str(" ORDER BY received_at ASC LIMIT ?");
        let mut query = sqlx::query(&sql);
        for bind in &binds {
            query = query.bind(bind);
        }
        let rows = query.bind(limit).fetch_all(&self.pool).await?;
        let mut groups: std::collections::BTreeMap<String, PacketGroup> =
            std::collections::BTreeMap::new();
        for row in &rows {
            let wave_id = read_text(row, "wave_id")?;
            let device_id = read_text(row, "device_id")?;
            let received_at = read_text(row, "received_at")?;
            let (line_id, line_name) = line_of.get(&device_id).cloned().unwrap_or_default();
            if let Some(filter) = options.line_id.as_deref() {
                let matches = line_id.as_deref() == Some(filter) || line_name.as_deref() == Some(filter);
                if !matches {
                    continue;
                }
            }
            let Ok(parsed) = chrono::DateTime::parse_from_rfc3339(&received_at) else {
                continue;
            };
            let ms = parsed.timestamp_millis();
            let start = ms - ms.rem_euclid(window_ms);
            let end = start + window_ms;
            let (Some(start_dt), Some(end_dt)) = (
                chrono::DateTime::<chrono::Utc>::from_timestamp_millis(start),
                chrono::DateTime::<chrono::Utc>::from_timestamp_millis(end),
            ) else {
                continue;
            };
            let window_start = start_dt.to_rfc3339();
            let window_end = end_dt.to_rfc3339();
            let line_key = line_id.clone().or_else(|| line_name.clone());
            let pack_key = format!(
                "{}|{}|{}",
                line_key.clone().unwrap_or_else(|| "unassigned".into()),
                window_start,
                window_ms
            );
            let group = groups.entry(pack_key).or_insert_with(|| PacketGroup {
                line_id: line_id.clone(),
                line_name: line_name.clone(),
                window_start: window_start.clone(),
                window_end,
                waves: Vec::new(),
                devices: std::collections::BTreeSet::new(),
            });
            group.waves.push(wave_id);
            group.devices.insert(device_id);
        }
        let created_at = Utc::now().to_rfc3339();
        let mut packets: Vec<serde_json::Value> = Vec::new();
        let mut packed_waves = 0usize;
        for (pack_key, group) in &groups {
            let packet_id = Uuid::new_v4().to_string();
            // 同一时间窗可能被多次增量组包：先把已有组包里的波形并入，避免覆盖掉先前波形。
            let mut merged: Vec<String> = Vec::new();
            if let Some(row) = sqlx::query("SELECT wave_ids FROM wave_packets WHERE pack_key = ?")
                .bind(pack_key)
                .fetch_optional(&self.pool)
                .await?
            {
                if let Some(text) = read_optional_text(&row, "wave_ids")? {
                    if let Ok(previous) = serde_json::from_str::<Vec<String>>(&text) {
                        merged.extend(previous);
                    }
                }
            }
            for wave_id in &group.waves {
                if !merged.iter().any(|existing| existing == wave_id) {
                    merged.push(wave_id.clone());
                }
            }
            let mut devices: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
            if !merged.is_empty() {
                let placeholders = vec!["?"; merged.len()].join(", ");
                let sql = format!(
                    "SELECT DISTINCT device_id FROM waves WHERE wave_id IN ({placeholders})"
                );
                let mut query = sqlx::query(&sql);
                for wave_id in &merged {
                    query = query.bind(wave_id);
                }
                for row in query.fetch_all(&self.pool).await? {
                    devices.insert(read_text(&row, "device_id")?);
                }
            }
            let wave_ids = serde_json::to_string(&merged)
                .map_err(|error| StoreError::Message(error.to_string()))?;
            let sql = if self.mariadb {
                "INSERT INTO wave_packets(packet_id, pack_key, line_id, line_name, window_start, \
                 window_end, window_ms, device_count, wave_count, wave_ids, status, created_at, \
                 updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'packed', ?, ?) \
                 ON DUPLICATE KEY UPDATE wave_ids = VALUES(wave_ids), \
                 wave_count = VALUES(wave_count), device_count = VALUES(device_count), \
                 updated_at = VALUES(updated_at)"
            } else {
                "INSERT INTO wave_packets(packet_id, pack_key, line_id, line_name, window_start, \
                 window_end, window_ms, device_count, wave_count, wave_ids, status, created_at, \
                 updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'packed', ?, ?) \
                 ON CONFLICT(pack_key) DO UPDATE SET wave_ids = excluded.wave_ids, \
                 wave_count = excluded.wave_count, device_count = excluded.device_count, \
                 updated_at = excluded.updated_at"
            };
            sqlx::query(sql)
                .bind(&packet_id)
                .bind(pack_key)
                .bind(&group.line_id)
                .bind(&group.line_name)
                .bind(&group.window_start)
                .bind(&group.window_end)
                .bind(window_ms)
                .bind(devices.len() as i64)
                .bind(merged.len() as i64)
                .bind(&wave_ids)
                .bind(&created_at)
                .bind(&created_at)
                .execute(&self.pool)
                .await?;
            let row = sqlx::query(&format!(
                "SELECT {PACKET_COLUMNS} FROM wave_packets WHERE pack_key = ?"
            ))
            .bind(pack_key)
            .fetch_one(&self.pool)
            .await?;
            packets.push(map_packet(&row)?);
            for wave_id in &merged {
                sqlx::query("UPDATE waves SET pack_status = 'packed' WHERE wave_id = ?")
                    .bind(wave_id)
                    .execute(&self.pool)
                    .await?;
                packed_waves += 1;
            }
        }
        Ok(serde_json::json!({
            "window_ms": window_ms,
            "line_id": options.line_id,
            "since": options.since,
            "packets": packets,
            "packed_waves": packed_waves,
            "scanned_waves": rows.len(),
            "generated_at": chrono::Utc::now().to_rfc3339(),
        }))
    }

    /// 组包列表，按时间窗倒序分页。
    pub async fn list_packets(&self, offset: i64, limit: i64) -> StoreResult<Page<serde_json::Value>> {
        let limit = limit.clamp(1, 200);
        let total: i64 = sqlx::query("SELECT COUNT(*) AS n FROM wave_packets")
            .fetch_one(&self.pool)
            .await?
            .try_get("n")?;
        let rows = sqlx::query(&format!(
            "SELECT {PACKET_COLUMNS} FROM wave_packets ORDER BY window_start DESC, packet_id DESC \
             LIMIT ? OFFSET ?"
        ))
        .bind(limit)
        .bind(offset.max(0))
        .fetch_all(&self.pool)
        .await?;
        let records = rows.iter().map(map_packet).collect::<Result<Vec<_>, _>>()?;
        Ok(Page {
            records,
            total,
            offset: offset.max(0),
            limit,
        })
    }

    /// 单个组包详情。
    pub async fn get_packet(&self, packet_id: &str) -> StoreResult<Option<serde_json::Value>> {
        let row = sqlx::query(&format!(
            "SELECT {PACKET_COLUMNS} FROM wave_packets WHERE packet_id = ?"
        ))
        .bind(packet_id)
        .fetch_optional(&self.pool)
        .await?;
        match row {
            Some(row) => Ok(Some(map_packet(&row)?)),
            None => Ok(None),
        }
    }

    /// 配对等待超时清退（docx 段 48）：未完成配对组包的波形超过 TTL 后弹出 FIFO。
    ///
    /// 只动 `waves.pack_status`（置 `expired`）并写一条 `pairing_evictions` 留痕，不删波形本体：
    /// 波形数据本身仍是可查的历史记录，清退的是「等待配对」这件事。
    /// 清退后 `pack_waves` 不会再把它捡起来（其筛选只认 `NULL`/`not_requested`/`not_packed`）。
    pub async fn evict_stale_pairing_waves(
        &self,
        ttl_seconds: i64,
        limit: i64,
    ) -> StoreResult<serde_json::Value> {
        let ttl = ttl_seconds.clamp(60, 30 * 24 * 3600);
        let limit = limit.clamp(1, 5_000);
        let mut line_of: std::collections::HashMap<String, (Option<String>, Option<String>)> =
            std::collections::HashMap::new();
        for record in self.all_generic("device_communications").await? {
            let Some(device_id) = record.get("device_id").and_then(|value| value.as_str()) else {
                continue;
            };
            let line_id = record.get("line_id").map(|value| match value {
                serde_json::Value::String(text) => text.clone(),
                other => other.to_string(),
            });
            let line_name = record
                .get("line_name")
                .and_then(|value| value.as_str())
                .map(str::to_string);
            line_of.insert(device_id.to_string(), (line_id, line_name));
        }
        let rows = sqlx::query(
            "SELECT wave_id, device_id, received_at FROM waves \
             WHERE (pack_status IS NULL OR pack_status IN ('not_requested', 'not_packed')) \
             ORDER BY received_at ASC LIMIT ?",
        )
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        let now = chrono::Utc::now();
        let mut evicted: Vec<serde_json::Value> = Vec::new();
        let mut waiting = 0i64;
        let mut unparsed = 0i64;
        for row in &rows {
            let wave_id = read_text(row, "wave_id")?;
            let device_id = read_text(row, "device_id")?;
            let received_at = read_text(row, "received_at")?;
            let Ok(parsed) = chrono::DateTime::parse_from_rfc3339(&received_at) else {
                unparsed += 1;
                continue;
            };
            let waited = now.signed_duration_since(parsed).num_seconds();
            if waited < ttl {
                waiting += 1;
                continue;
            }
            let (line_id, line_name) = line_of.get(&device_id).cloned().unwrap_or_default();
            let evicted_at = now.to_rfc3339();
            let reason = format!(
                "配对等待 {waited} 秒超过 TTL {ttl} 秒，未等到对端波形，已弹出组包 FIFO"
            );
            let sql = if self.mariadb {
                "INSERT IGNORE INTO pairing_evictions(wave_id, device_id, line_id, line_name, \
                 received_at, waited_seconds, evicted_at, reason) VALUES (?, ?, ?, ?, ?, ?, ?, ?)"
            } else {
                "INSERT OR IGNORE INTO pairing_evictions(wave_id, device_id, line_id, line_name, \
                 received_at, waited_seconds, evicted_at, reason) VALUES (?, ?, ?, ?, ?, ?, ?, ?)"
            };
            sqlx::query(sql)
                .bind(&wave_id)
                .bind(&device_id)
                .bind(&line_id)
                .bind(&line_name)
                .bind(&received_at)
                .bind(waited)
                .bind(&evicted_at)
                .bind(&reason)
                .execute(&self.pool)
                .await?;
            sqlx::query("UPDATE waves SET pack_status = 'expired' WHERE wave_id = ?")
                .bind(&wave_id)
                .execute(&self.pool)
                .await?;
            evicted.push(serde_json::json!({
                "wave_id": wave_id,
                "device_id": device_id,
                "line_id": line_id,
                "line_name": line_name,
                "received_at": received_at,
                "waited_seconds": waited,
                "evicted_at": evicted_at,
                "reason": reason,
            }));
        }
        Ok(serde_json::json!({
            "ttl_seconds": ttl,
            "scanned": rows.len(),
            "evicted": evicted.len(),
            "waiting": waiting,
            "unparsed": unparsed,
            "items": evicted,
            "generated_at": now.to_rfc3339(),
            "caliber": "只清退「未配对」的等待项：已组包波形（pack_status=packed）不动，波形本体不删除，\
                        清退后置 pack_status=expired 并可人工重新入队；TTL 按采集端 received_at 计算。",
        }))
    }

    /// 配对清退记录列表，按清退时刻倒序。
    pub async fn list_pairing_evictions(
        &self,
        offset: i64,
        limit: i64,
    ) -> StoreResult<Page<serde_json::Value>> {
        let limit = limit.clamp(1, 200);
        let offset = offset.max(0);
        let total: i64 = sqlx::query("SELECT COUNT(*) AS n FROM pairing_evictions")
            .fetch_one(&self.pool)
            .await?
            .try_get("n")?;
        let rows = sqlx::query(&format!(
            "SELECT {PAIRING_EVICTION_COLUMNS} FROM pairing_evictions \
             ORDER BY evicted_at DESC, wave_id DESC LIMIT ? OFFSET ?"
        ))
        .bind(limit)
        .bind(offset)
        .fetch_all(&self.pool)
        .await?;
        let mut records: Vec<serde_json::Value> = Vec::new();
        for row in &rows {
            records.push(map_pairing_eviction(row)?);
        }
        Ok(Page {
            records,
            total,
            offset,
            limit,
        })
    }

    /// 把已清退的波形重新放回配对 FIFO（人工补对端后重跑组包）。
    pub async fn requeue_pairing_eviction(
        &self,
        wave_id: &str,
        actor: &str,
    ) -> StoreResult<Option<serde_json::Value>> {
        let existing = sqlx::query(&format!(
            "SELECT {PAIRING_EVICTION_COLUMNS} FROM pairing_evictions WHERE wave_id = ?"
        ))
        .bind(wave_id)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = existing else {
            return Ok(None);
        };
        let requeued_at = chrono::Utc::now().to_rfc3339();
        sqlx::query(
            "UPDATE pairing_evictions SET requeued_at = ?, requeued_by = ? WHERE wave_id = ?",
        )
        .bind(&requeued_at)
        .bind(actor)
        .bind(wave_id)
        .execute(&self.pool)
        .await?;
        sqlx::query("UPDATE waves SET pack_status = 'not_packed' WHERE wave_id = ?")
            .bind(wave_id)
            .execute(&self.pool)
            .await?;
        let mut record = map_pairing_eviction(&row)?;
        if let Some(object) = record.as_object_mut() {
            object.insert("requeued_at".into(), serde_json::json!(requeued_at));
            object.insert("requeued_by".into(), serde_json::json!(actor));
        }
        Ok(Some(record))
    }

    /// 读取全部（或按作用域/目标过滤）的修正配置。
    pub async fn list_corrections(
        &self,
        scope: Option<&str>,
        target_id: Option<&str>,
    ) -> StoreResult<Vec<serde_json::Value>> {
        let mut conditions: Vec<&'static str> = Vec::new();
        if scope.is_some() {
            conditions.push("scope = ?");
        }
        if target_id.is_some() {
            conditions.push("target_id = ?");
        }
        let mut sql = format!("SELECT {CORRECTION_COLUMNS} FROM correction_profiles");
        if !conditions.is_empty() {
            sql.push_str(" WHERE ");
            sql.push_str(&conditions.join(" AND "));
        }
        sql.push_str(" ORDER BY updated_at DESC, correction_id DESC");
        let mut query = sqlx::query(&sql);
        if let Some(scope) = scope {
            query = query.bind(scope);
        }
        if let Some(target_id) = target_id {
            query = query.bind(target_id);
        }
        let rows = query.fetch_all(&self.pool).await?;
        let mut items = Vec::with_capacity(rows.len());
        for row in rows {
            items.push(map_correction(&row)?);
        }
        Ok(items)
    }

    /// 按（作用域，目标）读取一条修正配置；没有则返回 `None`。
    pub async fn get_correction(
        &self,
        scope: &str,
        target_id: &str,
    ) -> StoreResult<Option<serde_json::Value>> {
        let sql = format!(
            "SELECT {CORRECTION_COLUMNS} FROM correction_profiles WHERE scope = ? AND target_id = ?"
        );
        let rows = sqlx::query(&sql)
            .bind(scope)
            .bind(target_id)
            .fetch_all(&self.pool)
            .await?;
        rows.first().map(map_correction).transpose()
    }

    /// 写入（或覆盖）修正配置，返回落库后的完整记录。
    pub async fn upsert_correction(
        &self,
        input: &CorrectionInput,
    ) -> StoreResult<serde_json::Value> {
        let now = chrono::Utc::now().to_rfc3339();
        let existing = self.get_correction(&input.scope, &input.target_id).await?;
        match existing {
            Some(record) => {
                let correction_id = record
                    .get("correction_id")
                    .and_then(|value| value.as_str())
                    .unwrap_or_default()
                    .to_string();
                let sql = "UPDATE correction_profiles SET temperature_c = ?, wave_speed_factor = ?, amplitude_gain = ?, amplitude_offset = ?, source = ?, note = ?, updated_at = ?, updated_by = ? WHERE correction_id = ?";
                let mut query = sqlx::query(sql);
                for value in [
                    input.temperature_c,
                    input.wave_speed_factor,
                    input.amplitude_gain,
                    input.amplitude_offset,
                ] {
                    query = query.bind(value);
                }
                query
                    .bind(&input.source)
                    .bind(&input.note)
                    .bind(&now)
                    .bind(&input.updated_by)
                    .bind(&correction_id)
                    .execute(&self.pool)
                    .await?;
            }
            None => {
                let correction_id = Uuid::new_v4().to_string();
                let sql = "INSERT INTO correction_profiles (correction_id, scope, target_id, temperature_c, wave_speed_factor, amplitude_gain, amplitude_offset, source, note, updated_at, updated_by) VALUES (?,?,?,?,?,?,?,?,?,?,?)";
                let mut query = sqlx::query(sql);
                query = query
                    .bind(&correction_id)
                    .bind(&input.scope)
                    .bind(&input.target_id);
                for value in [
                    input.temperature_c,
                    input.wave_speed_factor,
                    input.amplitude_gain,
                    input.amplitude_offset,
                ] {
                    query = query.bind(value);
                }
                query
                    .bind(&input.source)
                    .bind(&input.note)
                    .bind(&now)
                    .bind(&input.updated_by)
                    .execute(&self.pool)
                    .await?;
            }
        }
        self.get_correction(&input.scope, &input.target_id)
            .await?
            .ok_or_else(|| StoreError::Message("修正配置写入后读取失败".into()))
    }

    /// 删除修正配置，返回是否命中。
    pub async fn delete_correction(&self, correction_id: &str) -> StoreResult<bool> {
        let sql = format!("SELECT {CORRECTION_COLUMNS} FROM correction_profiles WHERE correction_id = ?");
        let rows = sqlx::query(&sql).bind(correction_id).fetch_all(&self.pool).await?;
        if rows.is_empty() {
            return Ok(false);
        }
        sqlx::query("DELETE FROM correction_profiles WHERE correction_id = ?")
            .bind(correction_id)
            .execute(&self.pool)
            .await?;
        Ok(true)
    }

    /// 回写组包诊断状态（诊断成功/失败、关联任务号）。
    pub async fn set_packet_diagnosis(
        &self,
        packet_id: &str,
        status: &str,
        job_id: Option<&str>,
    ) -> StoreResult<bool> {
        let result = sqlx::query(
            "UPDATE wave_packets SET status = ?, job_id = ?, updated_at = ? WHERE packet_id = ?",
        )
        .bind(status)
        .bind(job_id)
        .bind(Utc::now().to_rfc3339())
        .bind(packet_id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }
}

impl Store {

    /// 参数库批量读取（导出用），按主键排序，不分页。
    pub async fn all_generic(&self, table_id: &str) -> StoreResult<Vec<serde_json::Value>> {
        let rows = sqlx::query("SELECT body FROM generic_records WHERE table_id = ? ORDER BY record_key")
            .bind(table_id)
            .fetch_all(&self.pool)
            .await?;
        let mut items = Vec::with_capacity(rows.len());
        for row in rows {
            let body = read_text(&row, "body")?;
            items.push(serde_json::from_str::<serde_json::Value>(&body).unwrap_or(serde_json::Value::Null));
        }
        Ok(items)
    }

    /// 参数库版本列表，按版本号倒序；snapshot 为该版本的参数全文。
    pub async fn list_param_versions(
        &self,
        table_id: &str,
        record_key: &str,
    ) -> StoreResult<Vec<serde_json::Value>> {
        let rows = sqlx::query(
            "SELECT version, action, snapshot, actor, created_at FROM param_versions \
             WHERE table_id = ? AND record_key = ? ORDER BY version DESC",
        )
        .bind(table_id)
        .bind(record_key)
        .fetch_all(&self.pool)
        .await?;
        let mut items = Vec::with_capacity(rows.len());
        for row in rows {
            let snapshot = read_text(&row, "snapshot")?;
            items.push(serde_json::json!({
                "version": row.try_get::<i64, _>("version")?,
                "action": read_text(&row, "action")?,
                "snapshot": serde_json::from_str::<serde_json::Value>(&snapshot).unwrap_or(serde_json::Value::Null),
                "actor": read_text(&row, "actor")?,
                "created_at": read_text(&row, "created_at")?,
            }));
        }
        Ok(items)
    }

    /// 版本化写入：同一事务里 upsert 参数并追加一条快照，返回 `{version, action}`。
    pub async fn upsert_generic_versioned(
        &self,
        table_id: &str,
        key: &str,
        body: &serde_json::Value,
        actor: &str,
    ) -> StoreResult<serde_json::Value> {
        let mut tx = self.pool.begin().await?;
        let existing: Option<String> = {
            let row = sqlx::query("SELECT body FROM generic_records WHERE table_id = ? AND record_key = ?")
                .bind(table_id)
                .bind(key)
                .fetch_optional(&mut *tx)
                .await?;
            match row {
                Some(row) => Some(read_text(&row, "body")?),
                None => None,
            }
        };
        let action = if existing.is_some() { "update" } else { "create" };
        let sql = if self.mariadb {
            "INSERT INTO generic_records(table_id, record_key, body) VALUES (?, ?, ?) \
             ON DUPLICATE KEY UPDATE body = VALUES(body)"
        } else {
            "INSERT INTO generic_records(table_id, record_key, body) VALUES (?, ?, ?) \
             ON CONFLICT(table_id, record_key) DO UPDATE SET body = excluded.body"
        };
        sqlx::query(sql)
            .bind(table_id)
            .bind(key)
            .bind(body.to_string())
            .execute(&mut *tx)
            .await?;
        let version = next_param_version(&mut tx, table_id, key).await?;
        append_param_version(&mut tx, table_id, key, version, action, body, actor).await?;
        tx.commit().await?;
        Ok(serde_json::json!({"version": version, "action": action}))
    }

    /// 按已读到的版本写入。版本不符时不覆盖。已有记录只覆盖本次提交的字段。
    pub async fn upsert_generic_expect(
        &self,
        table_id: &str,
        key: &str,
        patch: &serde_json::Value,
        actor: &str,
        expected_version: i64,
    ) -> StoreResult<serde_json::Value> {
        let mut tx = self.pool.begin().await?;
        let existing: Option<String> = {
            let row = sqlx::query("SELECT body FROM generic_records WHERE table_id = ? AND record_key = ?")
                .bind(table_id)
                .bind(key)
                .fetch_optional(&mut *tx)
                .await?;
            match row {
                Some(row) => Some(read_text(&row, "body")?),
                None => None,
            }
        };
        let current: i64 = sqlx::query(
            "SELECT COALESCE(MAX(version), 0) AS version FROM param_versions WHERE table_id = ? AND record_key = ?",
        )
        .bind(table_id)
        .bind(key)
        .fetch_one(&mut *tx)
        .await?
        .try_get("version")?;
        if current != expected_version {
            tx.rollback().await?;
            return Err(StoreError::Message("revision_conflict".into()));
        }
        let mut merged = existing
            .as_deref()
            .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok())
            .unwrap_or_else(|| serde_json::json!({}));
        if let (Some(target), Some(incoming)) = (merged.as_object_mut(), patch.as_object()) {
            for (field, value) in incoming {
                target.insert(field.clone(), value.clone());
            }
        } else {
            merged = patch.clone();
        }
        let action = if existing.is_some() { "update" } else { "create" };
        let sql = if self.mariadb {
            "INSERT INTO generic_records(table_id, record_key, body) VALUES (?, ?, ?) \
             ON DUPLICATE KEY UPDATE body = VALUES(body)"
        } else {
            "INSERT INTO generic_records(table_id, record_key, body) VALUES (?, ?, ?) \
             ON CONFLICT(table_id, record_key) DO UPDATE SET body = excluded.body"
        };
        sqlx::query(sql)
            .bind(table_id)
            .bind(key)
            .bind(merged.to_string())
            .execute(&mut *tx)
            .await?;
        let version = next_param_version(&mut tx, table_id, key).await?;
        append_param_version(&mut tx, table_id, key, version, action, &merged, actor).await?;
        tx.commit().await?;
        Ok(serde_json::json!({"version": version, "action": action, "record": merged}))
    }

    /// 只插入新参数。目标已有同键时返回 `copy_conflict`，不覆盖。
    pub async fn insert_generic_new(
        &self,
        table_id: &str,
        key: &str,
        body: &serde_json::Value,
        actor: &str,
    ) -> StoreResult<()> {
        let mut tx = self.pool.begin().await?;
        let sql = "INSERT INTO generic_records(table_id, record_key, body) VALUES (?, ?, ?)";
        if let Err(error) = sqlx::query(sql)
            .bind(table_id)
            .bind(key)
            .bind(body.to_string())
            .execute(&mut *tx)
            .await
        {
            let text = error.to_string().to_ascii_lowercase();
            if text.contains("unique") || text.contains("duplicate") || text.contains("constraint") {
                tx.rollback().await?;
                return Err(StoreError::Message("copy_conflict".into()));
            }
            return Err(StoreError::from(error));
        }
        let version = next_param_version(&mut tx, table_id, key).await?;
        append_param_version(&mut tx, table_id, key, version, "create", body, actor).await?;
        tx.commit().await?;
        Ok(())
    }

    /// 在目标库的一个事务里写入全部参数。提交前取消会随事务回滚，不会留下半套记录。
    pub async fn insert_generic_batch(
        &self,
        rows: &[(String, String, serde_json::Value)],
        actor: &str,
    ) -> StoreResult<i64> {
        let mut tx = self.pool.begin().await?;
        for (table_id, key, body) in rows {
            let existing: i64 = sqlx::query(
                "SELECT COUNT(*) AS n FROM generic_records WHERE table_id = ? AND record_key = ?",
            )
            .bind(table_id)
            .bind(key)
            .fetch_one(&mut *tx)
            .await?
            .try_get("n")?;
            if existing > 0 {
                tx.rollback().await?;
                return Err(StoreError::Message("copy_conflict".into()));
            }
            sqlx::query("INSERT INTO generic_records(table_id, record_key, body) VALUES (?, ?, ?)")
                .bind(table_id)
                .bind(key)
                .bind(body.to_string())
                .execute(&mut *tx)
                .await?;
            let version = next_param_version(&mut tx, table_id, key).await?;
            append_param_version(&mut tx, table_id, key, version, "create", body, actor).await?;
            tokio::task::yield_now().await;
        }
        tokio::task::yield_now().await;
        tx.commit().await?;
        Ok(rows.len() as i64)
    }

    pub async fn delete_generic_key(&self, table_id: &str, key: &str) -> StoreResult<()> {
        sqlx::query("DELETE FROM generic_records WHERE table_id = ? AND record_key = ?")
            .bind(table_id)
            .bind(key)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// 回滚到指定版本：把该版本快照写回参数库，并追加一条 action=rollback 的新版本。
    pub async fn rollback_param(
        &self,
        table_id: &str,
        key: &str,
        version: i64,
        actor: &str,
    ) -> StoreResult<Option<serde_json::Value>> {
        let mut tx = self.pool.begin().await?;
        let row = sqlx::query(
            "SELECT snapshot FROM param_versions WHERE table_id = ? AND record_key = ? AND version = ?",
        )
        .bind(table_id)
        .bind(key)
        .bind(version)
        .fetch_optional(&mut *tx)
        .await?;
        let snapshot = match row {
            Some(row) => read_text(&row, "snapshot")?,
            None => {
                tx.rollback().await?;
                return Ok(None);
            }
        };
        let body = serde_json::from_str::<serde_json::Value>(&snapshot)
            .map_err(|error| StoreError::Message(format!("版本快照不是合法 JSON：{error}")))?;
        let sql = if self.mariadb {
            "INSERT INTO generic_records(table_id, record_key, body) VALUES (?, ?, ?) \
             ON DUPLICATE KEY UPDATE body = VALUES(body)"
        } else {
            "INSERT INTO generic_records(table_id, record_key, body) VALUES (?, ?, ?) \
             ON CONFLICT(table_id, record_key) DO UPDATE SET body = excluded.body"
        };
        sqlx::query(sql)
            .bind(table_id)
            .bind(key)
            .bind(body.to_string())
            .execute(&mut *tx)
            .await?;
        let next = next_param_version(&mut tx, table_id, key).await?;
        append_param_version(&mut tx, table_id, key, next, "rollback", &body, actor).await?;
        tx.commit().await?;
        Ok(Some(serde_json::json!({
            "version": next,
            "restored_from": version,
            "snapshot": body,
        })))
    }

    /// 版本化删除：先留存被删快照，再删除记录。
    pub async fn delete_generic_versioned(
        &self,
        table_id: &str,
        key: &str,
        actor: &str,
    ) -> StoreResult<bool> {
        let mut tx = self.pool.begin().await?;
        let row = sqlx::query("SELECT body FROM generic_records WHERE table_id = ? AND record_key = ?")
            .bind(table_id)
            .bind(key)
            .fetch_optional(&mut *tx)
            .await?;
        let body = match row {
            Some(row) => read_text(&row, "body")?,
            None => {
                tx.rollback().await?;
                return Ok(false);
            }
        };
        sqlx::query("DELETE FROM generic_records WHERE table_id = ? AND record_key = ?")
            .bind(table_id)
            .bind(key)
            .execute(&mut *tx)
            .await?;
        let snapshot = serde_json::from_str::<serde_json::Value>(&body).unwrap_or(serde_json::Value::Null);
        let version = next_param_version(&mut tx, table_id, key).await?;
        append_param_version(&mut tx, table_id, key, version, "delete", &snapshot, actor).await?;
        tx.commit().await?;
        Ok(true)
    }

    /// 批量导入：单事务写入，逐条留存版本；返回 (新增数, 更新数)。
    pub async fn import_generic_versioned(
        &self,
        table_id: &str,
        entries: &[(String, serde_json::Value)],
        actor: &str,
    ) -> StoreResult<(usize, usize)> {
        let mut tx = self.pool.begin().await?;
        let sql = if self.mariadb {
            "INSERT INTO generic_records(table_id, record_key, body) VALUES (?, ?, ?) \
             ON DUPLICATE KEY UPDATE body = VALUES(body)"
        } else {
            "INSERT INTO generic_records(table_id, record_key, body) VALUES (?, ?, ?) \
             ON CONFLICT(table_id, record_key) DO UPDATE SET body = excluded.body"
        };
        let (mut created, mut updated) = (0usize, 0usize);
        for (key, body) in entries {
            let row = sqlx::query("SELECT body FROM generic_records WHERE table_id = ? AND record_key = ?")
                .bind(table_id)
                .bind(key)
                .fetch_optional(&mut *tx)
                .await?;
            let action = if row.is_some() {
                updated += 1;
                "update"
            } else {
                created += 1;
                "create"
            };
            sqlx::query(sql)
                .bind(table_id)
                .bind(key)
                .bind(body.to_string())
                .execute(&mut *tx)
                .await?;
            let version = next_param_version(&mut tx, table_id, key).await?;
            append_param_version(&mut tx, table_id, key, version, action, body, actor).await?;
        }
        tx.commit().await?;
        Ok((created, updated))
    }

    pub async fn delete_generic(&self, table_id: &str, key: &str) -> StoreResult<bool> {
        if table_id == "device_settings" {
            let refs: i64 = sqlx::query("SELECT COUNT(*) AS n FROM generic_records WHERE table_id = 'device_communications' AND record_key = ?")
                .bind(key)
                .fetch_one(&self.pool)
                .await?
                .try_get("n")?;
            if refs > 0 {
                return Err(StoreError::Message("参数仍被通信台账引用".into()));
            }
        }
        let result =
            sqlx::query("DELETE FROM generic_records WHERE table_id = ? AND record_key = ?")
                .bind(table_id)
                .bind(key)
                .execute(&self.pool)
                .await?;
        Ok(result.rows_affected() == 1)
    }

    pub async fn register_wave(
        &self,
        wave: &WaveMetadata,
        samples: &[i32],
        idempotency_key: &str,
    ) -> StoreResult<WaveMetadata> {
        if let Some(existing) = sqlx::query("SELECT wave_id FROM waves WHERE idempotency_key = ?")
            .bind(idempotency_key)
            .fetch_optional(&self.pool)
            .await?
        {
            let wave_id: String = read_text(&existing, "wave_id")?;
            return self
                .get_wave(&wave_id)
                .await?
                .ok_or_else(|| StoreError::Message("波形不存在".into()));
        }
        let samples_json = serde_json::to_string(samples)
            .map_err(|error| StoreError::Message(error.to_string()))?;
        let mut tx = self.pool.begin().await?;
        sqlx::query("INSERT INTO waves(wave_id, device_id, packet_type, wave_kind, profile, encoding, channel_count, sample_count, sample_rate_hz, sample_rate_source, ratio_u32, gps_valid, clock_text, integrity, pack_status, raw_digest, samples_json, received_at, idempotency_key) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)")
            .bind(&wave.wave_id)
            .bind(&wave.device_id)
            .bind(i64::from(wave.packet_type))
            .bind(&wave.wave_kind)
            .bind(&wave.profile)
            .bind(&wave.encoding)
            .bind(i64::from(wave.channel_count))
            .bind(wave.sample_count as i64)
            .bind(wave.sample_rate_hz)
            .bind(&wave.sample_rate_source)
            .bind(wave.ratio_u32.map(i64::from))
            .bind(i64::from(wave.gps_valid))
            .bind(&wave.clock_text)
            .bind(&wave.integrity)
            .bind(&wave.pack_status)
            .bind(&wave.raw_digest)
            .bind(samples_json)
            .bind(&wave.received_at)
            .bind(idempotency_key)
            .execute(&mut *tx)
            .await?;
        // docx 段 228：波形写入与 wave.ready 事件放在同一事务里，任一步失败整体回滚，
        // 避免出现「波形在库但界面收不到事件」或「事件已发但波形缺失」的半成品状态。
        let event_id = Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO events(`cursor`, event_type, occurred_at, entity_id, revision, payload) VALUES (?, ?, ?, ?, ?, ?)")
            .bind(&event_id)
            .bind("wave.ready")
            .bind(Utc::now().to_rfc3339())
            .bind(&wave.wave_id)
            .bind(1_i64)
            .bind(serde_json::json!({"integrity": wave.integrity}).to_string())
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(wave.clone())
    }

    pub async fn get_wave(&self, wave_id: &str) -> StoreResult<Option<WaveMetadata>> {
        let row = sqlx::query("SELECT wave_id, device_id, packet_type, wave_kind, profile, encoding, channel_count, sample_count, sample_rate_hz, sample_rate_source, ratio_u32, gps_valid, clock_text, integrity, pack_status, raw_digest, received_at FROM waves WHERE wave_id = ?")
            .bind(wave_id)
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref().map(map_wave).transpose()
    }

    pub async fn wave_samples(&self, wave_id: &str) -> StoreResult<Option<Vec<i32>>> {
        let row = sqlx::query("SELECT samples_json FROM waves WHERE wave_id = ?")
            .bind(wave_id)
            .fetch_optional(&self.pool)
            .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let text: String = read_text(&row, "samples_json")?;
        let samples =
            serde_json::from_str(&text).map_err(|error| StoreError::Message(error.to_string()))?;
        Ok(Some(samples))
    }

    /// docx 段 45：把一帧样点的预处理结论随波形入库（同一 `wave_id` 覆盖写入）。
    ///
    /// 口径：质量报告只是**标记**，不改波形内容；`wave_quality` 与 `waves` 是 1:1，
    /// 重放/补录同一 `wave_id` 时报告跟着覆盖，避免留下上一条的结论。
    pub async fn upsert_wave_quality(
        &self,
        wave_id: &str,
        report: &WaveQuality,
        policy: &WaveQualityPolicy,
    ) -> StoreResult<()> {
        let flags_json = serde_json::to_string(&report.flags)
            .map_err(|error| StoreError::Message(error.to_string()))?;
        let policy_json = policy.to_json().to_string();
        let created_at = Utc::now().to_rfc3339();
        let checked = i64::try_from(report.checked).unwrap_or(i64::MAX);
        let clamped = i64::try_from(report.clamped).unwrap_or(i64::MAX);
        let saturated = i64::try_from(report.saturated).unwrap_or(i64::MAX);
        let zero_run_max = i64::try_from(report.zero_run_max).unwrap_or(i64::MAX);
        let sql = if self.is_mariadb() {
            "INSERT INTO wave_quality(wave_id, checked, clamped, saturated, zero_run_max, nonzero_ratio, verdict, flags_json, policy_json, created_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
             ON DUPLICATE KEY UPDATE checked = VALUES(checked), clamped = VALUES(clamped), saturated = VALUES(saturated), \
             zero_run_max = VALUES(zero_run_max), nonzero_ratio = VALUES(nonzero_ratio), verdict = VALUES(verdict), \
             flags_json = VALUES(flags_json), policy_json = VALUES(policy_json), created_at = VALUES(created_at)"
        } else {
            "INSERT INTO wave_quality(wave_id, checked, clamped, saturated, zero_run_max, nonzero_ratio, verdict, flags_json, policy_json, created_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT(wave_id) DO UPDATE SET checked = excluded.checked, clamped = excluded.clamped, \
             saturated = excluded.saturated, zero_run_max = excluded.zero_run_max, nonzero_ratio = excluded.nonzero_ratio, \
             verdict = excluded.verdict, flags_json = excluded.flags_json, policy_json = excluded.policy_json, \
             created_at = excluded.created_at"
        };
        sqlx::query(sql)
            .bind(wave_id)
            .bind(checked)
            .bind(clamped)
            .bind(saturated)
            .bind(zero_run_max)
            .bind(report.nonzero_ratio)
            .bind(&report.verdict)
            .bind(flags_json)
            .bind(policy_json)
            .bind(created_at)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// docx 段 45：查一帧波形的预处理标记；没有报告（旧数据或未预处理）返回 `None`。
    pub async fn wave_quality(&self, wave_id: &str) -> StoreResult<Option<serde_json::Value>> {
        let row = sqlx::query("SELECT wave_id, checked, clamped, saturated, zero_run_max, nonzero_ratio, verdict, flags_json, policy_json, created_at FROM wave_quality WHERE wave_id = ?")
            .bind(wave_id)
            .fetch_optional(&self.pool)
            .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let flags_json: String = read_text(&row, "flags_json")?;
        let policy_json: String = read_text(&row, "policy_json")?;
        let flags: serde_json::Value =
            serde_json::from_str(&flags_json).unwrap_or_else(|_| serde_json::json!([]));
        let policy: serde_json::Value =
            serde_json::from_str(&policy_json).unwrap_or_else(|_| serde_json::json!({}));
        Ok(Some(serde_json::json!({
            "wave_id": read_text(&row, "wave_id")?,
            "checked": sqlx::Row::try_get::<i64, _>(&row, "checked")?,
            "clamped": sqlx::Row::try_get::<i64, _>(&row, "clamped")?,
            "saturated": sqlx::Row::try_get::<i64, _>(&row, "saturated")?,
            "zero_run_max": sqlx::Row::try_get::<i64, _>(&row, "zero_run_max")?,
            "nonzero_ratio": sqlx::Row::try_get::<f64, _>(&row, "nonzero_ratio")?,
            "verdict": read_text(&row, "verdict")?,
            "flags": flags,
            "policy": policy,
            "created_at": read_text(&row, "created_at")?,
        })))
    }

    pub async fn list_waves(&self, offset: i64, limit: i64) -> StoreResult<Page<WaveMetadata>> {
        self.list_waves_filtered(&WaveQuery {
            offset,
            limit,
            ..WaveQuery::default()
        })
        .await
    }

    /// 服务端筛选的波形列表。
    ///
    /// 时间窗只比较到秒（`substr(received_at, 1, 19)`）：`received_at` 由服务端统一写 UTC
    /// ISO 文本，但小数位长度随来源变化，直接按全文比较会被 `Z`/`+00:00` 与纳秒位数干扰。
    /// 入参由 API 层归一化成 `YYYY-MM-DDTHH:MM:SS`（UTC）。
    ///
    /// 参数占位符保持 `?` 且每个条件重复绑定两次，不用 `?1` 编号形式：SQLite 两种都支持，
    /// 但 MariaDB 只认 `?`，而生产库是 MariaDB。
    pub async fn list_waves_filtered(&self, query: &WaveQuery) -> StoreResult<Page<WaveMetadata>> {
        const WHERE_CLAUSE: &str = "WHERE (? IS NULL OR device_id = ?) \
             AND (? IS NULL OR wave_kind = ?) \
             AND (? IS NULL OR profile = ?) \
             AND (? IS NULL OR integrity = ?) \
             AND (? IS NULL OR substr(received_at, 1, 19) >= ?) \
             AND (? IS NULL OR substr(received_at, 1, 19) <= ?)";
        let count_sql = format!("SELECT COUNT(*) AS n FROM waves {WHERE_CLAUSE}");
        let total: i64 = sqlx::query(&count_sql)
            .bind(query.device_id.as_deref())
            .bind(query.device_id.as_deref())
            .bind(query.wave_kind.as_deref())
            .bind(query.wave_kind.as_deref())
            .bind(query.profile.as_deref())
            .bind(query.profile.as_deref())
            .bind(query.integrity.as_deref())
            .bind(query.integrity.as_deref())
            .bind(query.start_at.as_deref())
            .bind(query.start_at.as_deref())
            .bind(query.end_at.as_deref())
            .bind(query.end_at.as_deref())
            .fetch_one(&self.pool)
            .await?
            .try_get("n")?;
        // 排序只用固定字面量，不拼接调用方传入的内容。
        let order = if query.ascending {
            "ORDER BY received_at ASC, wave_id ASC"
        } else {
            "ORDER BY received_at DESC, wave_id DESC"
        };
        let page_sql = format!(
            "SELECT wave_id, device_id, packet_type, wave_kind, profile, encoding, channel_count, \
             sample_count, sample_rate_hz, sample_rate_source, ratio_u32, gps_valid, clock_text, \
             integrity, pack_status, raw_digest, received_at FROM waves {WHERE_CLAUSE} \
             {order} LIMIT ? OFFSET ?"
        );
        let rows = sqlx::query(&page_sql)
            .bind(query.device_id.as_deref())
            .bind(query.device_id.as_deref())
            .bind(query.wave_kind.as_deref())
            .bind(query.wave_kind.as_deref())
            .bind(query.profile.as_deref())
            .bind(query.profile.as_deref())
            .bind(query.integrity.as_deref())
            .bind(query.integrity.as_deref())
            .bind(query.start_at.as_deref())
            .bind(query.start_at.as_deref())
            .bind(query.end_at.as_deref())
            .bind(query.end_at.as_deref())
            .bind(query.limit)
            .bind(query.offset)
            .fetch_all(&self.pool)
            .await?;
        let records = rows.iter().map(map_wave).collect::<Result<Vec<_>, _>>()?;
        Ok(Page {
            records,
            total,
            offset: query.offset,
            limit: query.limit,
        })
    }

    pub async fn append_event(
        &self,
        event_type: &str,
        entity_id: &str,
        revision: i64,
        payload: &serde_json::Value,
    ) -> StoreResult<String> {
        let id = Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO events(`cursor`, event_type, occurred_at, entity_id, revision, payload) VALUES (?, ?, ?, ?, ?, ?)")
            .bind(&id)
            .bind(event_type)
            .bind(Utc::now().to_rfc3339())
            .bind(entity_id)
            .bind(revision)
            .bind(payload.to_string())
            .execute(&self.pool)
            .await?;
        Ok(id)
    }

    /// 同一实体的事件 revision 必须单调递增，否则前端按 `revision <= prev` 去重时会丢弃
    /// 后续事件（见 `web/src/api/events.ts`）。取该实体历史最大 revision + 1。
    pub async fn next_event_revision(&self, entity_id: &str) -> StoreResult<i64> {
        let row = sqlx::query("SELECT COALESCE(MAX(revision), 0) + 1 AS next_revision FROM events WHERE entity_id = ?")
            .bind(entity_id)
            .fetch_one(&self.pool)
            .await?;
        Ok(row.try_get("next_revision")?)
    }

    /// 按实体自增 revision 发布事件，供没有独立业务版本号的资源（任务、波形失败）使用。
    pub async fn publish_entity_event(
        &self,
        event_type: &str,
        entity_id: &str,
        payload: &serde_json::Value,
    ) -> StoreResult<i64> {
        let revision = self.next_event_revision(entity_id).await?;
        self.append_event(event_type, entity_id, revision, payload)
            .await?;
        Ok(revision)
    }

    pub async fn list_events_after(
        &self,
        after: Option<&str>,
    ) -> StoreResult<Vec<serde_json::Value>> {
        let rows = if let Some(after) = after {
            sqlx::query("SELECT id, `cursor`, event_type, occurred_at, entity_id, revision, payload FROM events WHERE id > (SELECT id FROM events WHERE `cursor` = ?) ORDER BY id LIMIT 500")
                .bind(after)
                .fetch_all(&self.pool)
                .await?
        } else {
            sqlx::query("SELECT id, `cursor`, event_type, occurred_at, entity_id, revision, payload FROM events ORDER BY id DESC LIMIT 200")
                .fetch_all(&self.pool)
                .await?
        };
        let mut out = Vec::new();
        for row in rows {
            let payload: String = read_text(&row, "payload")?;
            out.push(serde_json::json!({
                "event_id": read_text(&row, "cursor")?,
                "cursor": read_text(&row, "cursor")?,
                "type": read_text(&row, "event_type")?,
                "occurred_at": read_text(&row, "occurred_at")?,
                "entity_id": read_text(&row, "entity_id")?,
                "revision": row.try_get::<i64, _>("revision")?,
                "payload": serde_json::from_str::<serde_json::Value>(&payload).unwrap_or(serde_json::json!({})),
            }));
        }
        Ok(out)
    }

    /// 事件历史回放：按 id 倒序分页读已落库事件，供界面补看「打开页面之前」发生了什么。
    ///
    /// 与 [`Self::list_events_after`] 的区别：那个给 SSE 续推增量（id 递增、限 500 条），
    /// 这个给历史回放（id 递减、`before` 游标向更旧翻页、可按 `event_type` 过滤）。
    /// `before` 传的是事件游标（uuid），不是自增 id——对外只暴露游标，不暴露主键。
    pub async fn list_event_history(
        &self,
        limit: i64,
        before: Option<&str>,
        event_type: Option<&str>,
    ) -> StoreResult<Vec<serde_json::Value>> {
        let limit = limit.clamp(1, 500);
        let mut sql = String::from(
            "SELECT id, `cursor`, event_type, occurred_at, entity_id, revision, payload FROM events WHERE 1 = 1",
        );
        if before.is_some() {
            sql.push_str(" AND id < (SELECT id FROM events WHERE `cursor` = ?)");
        }
        if event_type.is_some() {
            sql.push_str(" AND event_type = ?");
        }
        sql.push_str(" ORDER BY id DESC LIMIT ?");
        let mut query = sqlx::query(&sql);
        if let Some(before) = before {
            query = query.bind(before);
        }
        if let Some(event_type) = event_type {
            query = query.bind(event_type);
        }
        let rows = query.bind(limit).fetch_all(&self.pool).await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let payload: String = read_text(&row, "payload")?;
            out.push(serde_json::json!({
                "event_id": read_text(&row, "cursor")?,
                "cursor": read_text(&row, "cursor")?,
                "type": read_text(&row, "event_type")?,
                "occurred_at": read_text(&row, "occurred_at")?,
                "entity_id": read_text(&row, "entity_id")?,
                "revision": row.try_get::<i64, _>("revision")?,
                "payload": serde_json::from_str::<serde_json::Value>(&payload).unwrap_or(serde_json::json!({})),
            }));
        }
        Ok(out)
    }

    /// 历史事件总数（可按类型过滤）。界面用它显示「共 N 条」，不靠翻到底才知道。
    pub async fn count_event_history(&self, event_type: Option<&str>) -> StoreResult<i64> {
        let row = match event_type {
            Some(event_type) => {
                sqlx::query("SELECT COUNT(*) AS total FROM events WHERE event_type = ?")
                    .bind(event_type)
                    .fetch_one(&self.pool)
                    .await?
            }
            None => {
                sqlx::query("SELECT COUNT(*) AS total FROM events")
                    .fetch_one(&self.pool)
                    .await?
            }
        };
        Ok(row.try_get::<i64, _>("total")?)
    }

    /// 事件类型分布（类型 + 条数，按类型名排序）。前端筛选项直接用这份数据，不手写枚举。
    pub async fn list_event_types(&self) -> StoreResult<Vec<(String, i64)>> {
        let rows = sqlx::query(
            "SELECT event_type, COUNT(*) AS total FROM events GROUP BY event_type ORDER BY event_type",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            out.push((
                read_text(&row, "event_type")?,
                row.try_get::<i64, _>("total")?,
            ));
        }
        Ok(out)
    }

    /// 最新事件游标；无事件时为 `None`。SSE 订阅缺省位点（只推订阅之后的新事件）用。
    pub async fn latest_event_cursor(&self) -> StoreResult<Option<String>> {
        let row = sqlx::query("SELECT `cursor` FROM events ORDER BY id DESC LIMIT 1")
            .fetch_optional(&self.pool)
            .await?;
        match row {
            Some(row) => Ok(Some(read_text(&row, "cursor")?)),
            None => Ok(None),
        }
    }

    /// 游标是否仍在事件集内。不在则按契约先发 `resync_required(cursor_expired)`。
    pub async fn event_cursor_exists(&self, cursor: &str) -> StoreResult<bool> {
        let row = sqlx::query("SELECT 1 AS present FROM events WHERE `cursor` = ? LIMIT 1")
            .bind(cursor)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.is_some())
    }

    /// 事件保留清理：同时守住「至少保留 N 条」与「至少保留 H 小时」两条下限。
    ///
    /// 契约 `retention_min_events: 10000` / `retention_min_hours: 24` 是**下限**，不是删除阈值：
    /// 只在「比第 N 条更旧」且「早于 H 小时前」时才删，避免把刚上线时的少量事件清空。
    /// 被删游标会让客户端在下次续订时收到 `resync_required(cursor_expired)`，这是契约允许的路径。
    pub async fn trim_events(&self, retain_hours: i64, retain_min_events: i64) -> StoreResult<u64> {
        let keep = retain_min_events.max(0);
        // 第 keep 新的那条事件；keep=0 表示不设条数下限。
        let cutoff_id: Option<i64> = if keep == 0 {
            None
        } else {
            let row = sqlx::query("SELECT id FROM events ORDER BY id DESC LIMIT 1 OFFSET ?")
                .bind(keep)
                .fetch_optional(&self.pool)
                .await?;
            match row {
                Some(row) => Some(row.try_get::<i64, _>("id")?),
                None => return Ok(0),
            }
        };
        let horizon = (Utc::now() - chrono::Duration::hours(retain_hours.max(0))).to_rfc3339();
        let deleted = match cutoff_id {
            Some(cutoff) => sqlx::query("DELETE FROM events WHERE id <= ? AND occurred_at < ?")
                .bind(cutoff)
                .bind(&horizon)
                .execute(&self.pool)
                .await?
                .rows_affected(),
            None => sqlx::query("DELETE FROM events WHERE occurred_at < ?")
                .bind(&horizon)
                .execute(&self.pool)
                .await?
                .rows_affected(),
        };
        Ok(deleted)
    }

    /// 事件表行数（健康检查/测试用）。
    pub async fn count_events(&self) -> StoreResult<i64> {
        let row = sqlx::query("SELECT COUNT(*) AS n FROM events")
            .fetch_one(&self.pool)
            .await?;
        Ok(row.try_get("n")?)
    }

    pub async fn put_topology(
        &self,
        expected: Option<i64>,
        body: &serde_json::Value,
    ) -> StoreResult<i64> {
        let mut tx = self.pool.begin().await?;
        let current: Option<i64> = sqlx::query("SELECT MAX(version) AS v FROM topology_versions")
            .fetch_one(&mut *tx)
            .await?
            .try_get("v")?;
        let comparable = current.unwrap_or(0);
        if let Some(expected) = expected {
            if expected != comparable {
                return Err(StoreError::Message("topology_version_conflict".into()));
            }
        }
        let next = comparable + 1;
        sqlx::query("INSERT INTO topology_versions(version, body, created_at) VALUES (?, ?, ?)")
            .bind(next)
            .bind(body.to_string())
            .bind(Utc::now().to_rfc3339())
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(next)
    }

    pub async fn latest_topology(&self) -> StoreResult<Option<(i64, serde_json::Value)>> {
        let row = sqlx::query(
            "SELECT version, body FROM topology_versions ORDER BY version DESC LIMIT 1",
        )
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let version: i64 = row.try_get("version")?;
        let body: String = read_text(&row, "body")?;
        Ok(Some((
            version,
            serde_json::from_str(&body).unwrap_or(serde_json::json!({})),
        )))
    }

    pub async fn create_job(
        &self,
        kind: &str,
        request: &serde_json::Value,
        idempotency_key: Option<&str>,
        result: Option<&serde_json::Value>,
        status: &str,
    ) -> StoreResult<String> {
        if let Some(key) = idempotency_key {
            if let Some(row) =
                sqlx::query("SELECT job_id, request_json FROM jobs WHERE idempotency_key = ?")
                    .bind(key)
                    .fetch_optional(&self.pool)
                    .await?
            {
                let previous: String = read_text(&row, "request_json")?;
                if serde_json::from_str::<serde_json::Value>(&previous)
                    .ok()
                    .as_ref()
                    != Some(request)
                {
                    return Err(StoreError::Message("idempotency_conflict".into()));
                }
                return Ok(read_text(&row, "job_id")?);
            }
        }
        let job_id = Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO jobs(job_id, kind, status, request_json, result_json, idempotency_key, created_at) VALUES (?, ?, ?, ?, ?, ?, ?)")
            .bind(&job_id)
            .bind(kind)
            .bind(status)
            .bind(request.to_string())
            .bind(result.map(|value| value.to_string()))
            .bind(idempotency_key)
            .bind(Utc::now().to_rfc3339())
            .execute(&self.pool)
            .await?;
        if let Err(error) = self
            .publish_entity_event(
                "job.changed",
                &job_id,
                &serde_json::json!({"job_id": job_id, "kind": kind, "status": status}),
            )
            .await
        {
            tracing::warn!(target: "persistence.events", %error, "job.changed 事件发布失败");
        }
        Ok(job_id)
    }

    /// 读一个任务，按契约 `JobSnapshot` 投影。
    ///
    /// `kind` 与 `request` 是历史字段，界面已有引用，保留不删；`job_type` 是契约字段，
    /// 只对契约枚举里的四类给出原名，维护类任务（backup/migration）如实回自己的 kind，
    /// 不硬塞成 export/report。
    pub async fn get_job(&self, job_id: &str) -> StoreResult<Option<serde_json::Value>> {
        let row = sqlx::query(
            "SELECT job_id, kind, status, request_json, result_json, created_at, \
             started_at, finished_at, reason, progress FROM jobs WHERE job_id = ?",
        )
        .bind(job_id)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let result: Option<String> = read_optional_text(&row, "result_json")?;
        let kind = read_text(&row, "kind")?;
        let job_type = match kind.as_str() {
            "filter" | "location" | "import" | "export" | "report" => kind.clone(),
            _ => kind.clone(),
        };
        let progress: i64 = sqlx::Row::try_get(&row, "progress").unwrap_or(0);
        // 契约要求：import/export 这类任务快照里的 request 为 null（原样请求体只留在审计里）。
        let request_json = if kind == "import" || kind == "export" {
            serde_json::Value::Null
        } else {
            serde_json::from_str::<serde_json::Value>(&read_text(&row, "request_json")?)
                .unwrap_or(serde_json::json!({}))
        };
        Ok(Some(serde_json::json!({
            "job_id": read_text(&row, "job_id")?,
            "kind": kind,
            "job_type": job_type,
            "status": read_text(&row, "status")?,
            "progress": progress,
            "created_at": read_text(&row, "created_at")?,
            "started_at": read_optional_text(&row, "started_at")?,
            "finished_at": read_optional_text(&row, "finished_at")?,
            "reason": read_optional_text(&row, "reason")?,
            "request": request_json,
            "result": result.and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok()),
        })))
    }

    /// 任务开工：写 `started_at` 并把状态切到 `running`（排队任务被后台真正捡起来时调用）。
    pub async fn mark_job_running(&self, job_id: &str) -> StoreResult<bool> {
        let affected = sqlx::query(
            "UPDATE jobs SET status = 'running', started_at = ?, progress = 1 \
             WHERE job_id = ? AND status = 'queued'",
        )
        .bind(Utc::now().to_rfc3339())
        .bind(job_id)
        .execute(&self.pool)
        .await?
        .rows_affected();
        Ok(affected > 0)
    }

    /// 任务收尾：写终态、`finished_at`、进度（成功 100）与失败原因。
    pub async fn finish_job(
        &self,
        job_id: &str,
        status: &str,
        result: Option<&serde_json::Value>,
        reason: Option<&str>,
    ) -> StoreResult<bool> {
        let progress = if status == "succeeded" { 100 } else { 0 };
        let affected = sqlx::query(
            // 契约 x-cancel-rules：已取消的任务不得再发布成功结果，所以终态写入要排除 cancelled。\
            "UPDATE jobs SET status = ?, result_json = ?, reason = ?, finished_at = ?, \
             progress = ? WHERE job_id = ? AND status <> 'cancelled'",
        )
        .bind(status)
        .bind(result.map(|value| value.to_string()))
        .bind(reason)
        .bind(Utc::now().to_rfc3339())
        .bind(progress)
        .bind(job_id)
        .execute(&self.pool)
        .await?
        .rows_affected();
        if affected > 0 {
            if let Err(error) = self
                .publish_entity_event(
                    "job.changed",
                    job_id,
                    &serde_json::json!({"job_id": job_id, "status": status}),
                )
                .await
            {
                tracing::warn!(target: "persistence.events", %error, "job.changed 事件发布失败");
            }
        }
        Ok(affected > 0)
    }

    /// 按 kind 取任务快照（后台 worker 用）。
    ///
    /// 只读 `job_id / status / request_json` 三列：后台任务不需要完整投影，也不该顺手把
    /// 结果集整份抬进内存。按 `created_at` 升序，保证先入队先处理。
    pub async fn list_jobs_of_kind(
        &self,
        kind: &str,
        limit: i64,
    ) -> StoreResult<Vec<(String, String, String)>> {
        let limit = limit.clamp(1, 5000);
        let rows = sqlx::query(
            "SELECT job_id, status, request_json FROM jobs WHERE kind = ? ORDER BY created_at ASC LIMIT ?",
        )
        .bind(kind)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        let mut jobs = Vec::with_capacity(rows.len());
        for row in &rows {
            let job_id = read_text(row, "job_id")?;
            let status = read_text(row, "status")?;
            let request = read_optional_text(row, "request_json")?.unwrap_or_else(|| "{}".to_string());
            jobs.push((job_id, status, request));
        }
        Ok(jobs)
    }

    /// 抢占一条排队中的任务（`queued -> running`）。
    ///
    /// 用带状态条件的 UPDATE 做唯一裁决点：多个 worker 同时扫到同一条时只有一个能拿到
    /// `true`，其余拿到 `false` 后跳过，避免同一条任务被重复执行。
    pub async fn claim_job(&self, job_id: &str, kind: &str) -> StoreResult<bool> {
        let affected = sqlx::query(
            "UPDATE jobs SET status = 'running', started_at = ? \
             WHERE job_id = ? AND kind = ? AND status = 'queued'",
        )
        .bind(Utc::now().to_rfc3339())
        .bind(job_id)
        .bind(kind)
        .execute(&self.pool)
        .await?
        .rows_affected();
        if affected > 0 {
            if let Err(error) = self
                .publish_entity_event(
                    "job.changed",
                    job_id,
                    &serde_json::json!({"job_id": job_id, "status": "running"}),
                )
                .await
            {
                tracing::warn!(target: "persistence.events", %error, "job.changed 事件发布失败");
            }
        }
        Ok(affected > 0)
    }

    /// 取消通用任务的裁决结果。
    ///
    /// 契约 `x-cancel-rules` 要求「取消与成功在同一次裁决里决定先后」，所以这里用一条
    /// 带状态条件的 UPDATE 作为唯一裁决点：抢到 `queued/running` 才算接受取消；抢不到时
    /// 再按快照区分「已经取消」「已经成功或失败」「任务不存在」三种情况。
    pub async fn cancel_job(&self, job_id: &str, reason: &str) -> StoreResult<JobCancelOutcome> {
        let affected = sqlx::query(
            "UPDATE jobs SET status = 'cancelled', finished_at = ?, reason = ? \
             WHERE job_id = ? AND status IN ('queued', 'running')",
        )
        .bind(Utc::now().to_rfc3339())
        .bind(reason)
        .bind(job_id)
        .execute(&self.pool)
        .await?
        .rows_affected();
        if affected > 0 {
            if let Err(error) = self
                .publish_entity_event(
                    "job.changed",
                    job_id,
                    &serde_json::json!({"job_id": job_id, "status": "cancelled"}),
                )
                .await
            {
                tracing::warn!(target: "persistence.events", %error, "job.changed 事件发布失败");
            }
            return Ok(JobCancelOutcome::Accepted);
        }
        let Some(snapshot) = self.get_job(job_id).await? else {
            return Ok(JobCancelOutcome::NotFound);
        };
        let status = snapshot.get("status").and_then(|value| value.as_str()).unwrap_or("");
        if status == "cancelled" {
            Ok(JobCancelOutcome::AlreadyCancelled)
        } else {
            Ok(JobCancelOutcome::Rejected)
        }
    }

    /// 导入任务收尾与波形入库放在同一条事务里。
    ///
    /// 任务行用「还处于 `queued/running`」做条件更新，抢不到说明已经被取消（或已收尾），
    /// 此时整体回滚：不写波形、不发 `wave.ready`、不发布成功结果，符合契约
    /// `accepted_cancel_blocks_success: true` 与 `arbitration: single_atomic_point`。
    pub async fn commit_import_job(
        &self,
        job_id: &str,
        wave: &WaveMetadata,
        samples: &[i32],
        idempotency_key: &str,
        result: &serde_json::Value,
    ) -> StoreResult<ImportCommitOutcome> {
        let samples_json = serde_json::to_string(samples)
            .map_err(|error| StoreError::Message(error.to_string()))?;
        let mut tx = self.pool.begin().await?;
        let affected = sqlx::query(
            "UPDATE jobs SET status = 'succeeded', progress = 100, result_json = ?, reason = NULL, \
             finished_at = ? WHERE job_id = ? AND status IN ('queued', 'running')",
        )
        .bind(result.to_string())
        .bind(Utc::now().to_rfc3339())
        .bind(job_id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if affected == 0 {
            tx.rollback().await?;
            let exists = sqlx::query("SELECT job_id FROM jobs WHERE job_id = ?")
                .bind(job_id)
                .fetch_optional(&self.pool)
                .await?;
            return Ok(if exists.is_some() {
                ImportCommitOutcome::Cancelled
            } else {
                ImportCommitOutcome::NotFound
            });
        }
        let existing = sqlx::query("SELECT wave_id FROM waves WHERE idempotency_key = ?")
            .bind(idempotency_key)
            .fetch_optional(&mut *tx)
            .await?;
        let (wave_id, created) = match existing {
            Some(row) => (read_text(&row, "wave_id")?, false),
            None => {
                sqlx::query("INSERT INTO waves(wave_id, device_id, packet_type, wave_kind, profile, encoding, channel_count, sample_count, sample_rate_hz, sample_rate_source, ratio_u32, gps_valid, clock_text, integrity, pack_status, raw_digest, samples_json, received_at, idempotency_key) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)")
                    .bind(&wave.wave_id)
                    .bind(&wave.device_id)
                    .bind(i64::from(wave.packet_type))
                    .bind(&wave.wave_kind)
                    .bind(&wave.profile)
                    .bind(&wave.encoding)
                    .bind(i64::from(wave.channel_count))
                    .bind(wave.sample_count as i64)
                    .bind(wave.sample_rate_hz)
                    .bind(&wave.sample_rate_source)
                    .bind(wave.ratio_u32.map(i64::from))
                    .bind(i64::from(wave.gps_valid))
                    .bind(&wave.clock_text)
                    .bind(&wave.integrity)
                    .bind(&wave.pack_status)
                    .bind(&wave.raw_digest)
                    .bind(samples_json)
                    .bind(&wave.received_at)
                    .bind(idempotency_key)
                    .execute(&mut *tx)
                    .await?;
                let event_id = Uuid::new_v4().to_string();
                sqlx::query("INSERT INTO events(`cursor`, event_type, occurred_at, entity_id, revision, payload) VALUES (?, ?, ?, ?, ?, ?)")
                    .bind(&event_id)
                    .bind("wave.ready")
                    .bind(Utc::now().to_rfc3339())
                    .bind(&wave.wave_id)
                    .bind(1_i64)
                    .bind(serde_json::json!({"integrity": wave.integrity}).to_string())
                    .execute(&mut *tx)
                    .await?;
                (wave.wave_id.clone(), true)
            }
        };
        tx.commit().await?;
        if let Err(error) = self
            .publish_entity_event(
                "job.changed",
                job_id,
                &serde_json::json!({"job_id": job_id, "status": "succeeded"}),
            )
            .await
        {
            tracing::warn!(target: "persistence.events", %error, "job.changed 事件发布失败");
        }
        Ok(ImportCommitOutcome::Committed { wave_id, created })
    }

    /// 覆盖任务结果 JSON。目前只用于「单端候选复核后回填 confirmed_record_id」。
    pub async fn set_job_result(
        &self,
        job_id: &str,
        result: &serde_json::Value,
    ) -> StoreResult<bool> {
        let affected = sqlx::query("UPDATE jobs SET result_json = ? WHERE job_id = ?")
            .bind(result.to_string())
            .bind(job_id)
            .execute(&self.pool)
            .await?
            .rows_affected();
        Ok(affected > 0)
    }


    /// 兼容 v1 的告警创建：写入告警中心，等级默认「三级提示」。
    pub async fn insert_alarm(&self, title: &str) -> StoreResult<i64> {
        let write = self
            .insert_alarm_record(&AlarmInput {
                occurred_at: Utc::now().to_rfc3339(),
                level: "info".into(),
                category: "legacy".into(),
                title: title.to_string(),
                content: String::new(),
                line_id: None,
                line_name: None,
                device_id: None,
                source: "manual".into(),
                dedup_key: None,
            })
            .await?;
        Ok(write.id)
    }

    /// 兼容 v1 的告警状态流转，落到统一的告警状态机。
    pub async fn transition_alarm(
        &self,
        id: i64,
        transition: &str,
        principal: &Principal,
    ) -> StoreResult<String> {
        let record = self
            .change_alarm(id, transition, &principal.subject, "", 30)
            .await?;
        Ok(record.status)
    }

    /// 兼容 v1 的告警列表，字段与旧契约保持一致（`detail` 映射告警内容）。
    pub async fn list_alarms(&self) -> StoreResult<Vec<serde_json::Value>> {
        let records = self
            .list_alarm_records(&AlarmQuery {
                limit: 200,
                ..AlarmQuery::default()
            })
            .await?;
        Ok(records
            .records
            .into_iter()
            .map(|record| {
                serde_json::json!({
                    "id": record.id,
                    "title": record.title,
                    "status": record.status,
                    "detail": record.content,
                    "revision": record.revision,
                })
            })
            .collect())
    }

    /// 新建告警（不做告警策略判定）。带 `dedup_key` 时同键只保留一条，重复上报只刷新最近发生时间并自增版本。
    pub async fn insert_alarm_record(&self, input: &AlarmInput) -> StoreResult<AlarmWrite> {
        if let Some(key) = input.dedup_key.as_deref() {
            let existing = sqlx::query("SELECT id, revision FROM alarm_records WHERE dedup_key = ?")
                .bind(key)
                .fetch_optional(&self.pool)
                .await?;
            if let Some(row) = existing {
                let id: i64 = row.try_get("id")?;
                let revision: i64 = row.try_get("revision")?;
                let next_revision = revision + 1;
                sqlx::query("UPDATE alarm_records SET last_seen_at = ?, revision = ? WHERE id = ?")
                    .bind(&input.occurred_at)
                    .bind(next_revision)
                    .bind(id)
                    .execute(&self.pool)
                    .await?;
                self.publish_alarm_changed(id, input.level.as_str(), "active", next_revision, "dedup")
                    .await?;
                return Ok(AlarmWrite {
                    id,
                    deduplicated: true,
                    revision: next_revision,
                });
            }
        }
        // 主键要在同一条连接上取：`last_insert_rowid()`/`LAST_INSERT_ID()` 都是连接级的，
        // 连接池会把第二次查询派给别的连接，导致拿到 0 或别的行主键。
        let mut conn = self.pool.acquire().await?;
        sqlx::query(
            "INSERT INTO alarm_records(occurred_at, last_seen_at, level, category, title, content, \
             line_id, line_name, device_id, source, status, recovered, handling_note, dedup_key, \
             source_key, revision) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'active', 0, '', ?, ?, 0)",
        )
        .bind(&input.occurred_at)
        .bind(&input.occurred_at)
        .bind(&input.level)
        .bind(&input.category)
        .bind(&input.title)
        .bind(&input.content)
        .bind(input.line_id.as_deref())
        .bind(input.line_name.as_deref())
        .bind(input.device_id.as_deref())
        .bind(&input.source)
        .bind(input.dedup_key.as_deref())
        .bind(alarm_source_key(input))
        .execute(&mut *conn)
        .await?;
        let id: i64 = sqlx::query(if self.mariadb {
            "SELECT LAST_INSERT_ID() AS id"
        } else {
            "SELECT last_insert_rowid() AS id"
        })
        .fetch_one(&mut *conn)
        .await?
        .try_get("id")?;
        drop(conn);
        self.publish_alarm_changed(id, input.level.as_str(), "active", 0, "create")
            .await?;
        Ok(AlarmWrite {
            id,
            deduplicated: false,
            revision: 0,
        })
    }

    /// 按告警策略做准入判定后落库（docx 段 62「告警分级参数」、段 97「延时屏蔽」）。
    ///
    /// 判定顺序：等级覆盖 → 阈值 → 屏蔽窗口 → 延时确认 → 落库。
    /// 返回的 `AlarmAdmission` 说明这次上报发生了什么，调用方据此决定 HTTP 状态与外发事件。
    pub async fn admit_alarm_record(
        &self,
        input: &AlarmInput,
        metric_value: Option<f64>,
    ) -> StoreResult<AlarmAdmission> {
        let requested_level = input.level.clone();
        let now = chrono::Utc::now();
        let now_text = now.to_rfc3339();
        let Some(policy) = self
            .find_alarm_policy(&input.category)
            .await?
            .filter(|policy| policy.enabled)
        else {
            let write = self.insert_alarm_record(input).await?;
            return Ok(AlarmAdmission {
                outcome: if write.deduplicated {
                    "deduplicated".to_string()
                } else {
                    "created".to_string()
                },
                code: None,
                message: if write.deduplicated {
                    "命中去重键，已刷新最近发生时间".to_string()
                } else {
                    "分类未配置告警策略，按上报内容直接入库".to_string()
                },
                requested_level: requested_level.clone(),
                level: requested_level,
                category: input.category.clone(),
                policy_applied: false,
                level_overridden: false,
                fires_in_seconds: None,
                confirmed_after_seconds: None,
                id: Some(write.id),
                deduplicated: write.deduplicated,
                revision: write.revision,
            });
        };

        // 分级参数：策略里的等级覆盖上报等级。
        let mut level = requested_level.clone();
        let mut level_overridden = false;
        if let Some(target) = policy
            .level
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
        {
            if target != requested_level {
                level = target.to_string();
                level_overridden = true;
            }
        }

        // 阈值参数：上报带数值且低于门限时不生成告警。
        if let (Some(threshold), Some(metric)) = (policy.threshold_value, metric_value) {
            if metric < threshold {
                return Ok(AlarmAdmission {
                    outcome: "skipped".to_string(),
                    code: Some("below_threshold".to_string()),
                    message: format!(
                        "上报值 {metric} 低于分类「{}」的策略阈值 {threshold}，未生成告警",
                        input.category
                    ),
                    requested_level,
                    level,
                    category: input.category.clone(),
                    policy_applied: true,
                    level_overridden,
                    fires_in_seconds: None,
                    confirmed_after_seconds: None,
                    id: None,
                    deduplicated: false,
                    revision: 0,
                });
            }
        }

        let source_key = alarm_source_key(input);
        let silence_seconds = policy.silence_seconds.clamp(0, 86_400);
        let delay_seconds = policy.delay_seconds.clamp(0, 3_600);

        // 屏蔽窗口：同分类同来源在窗口内已有未结案告警时，只刷新最近发生时间。
        if silence_seconds > 0 {
            let since = (now - chrono::Duration::seconds(silence_seconds)).to_rfc3339();
            if let Some((id, revision)) = self
                .recent_open_alarm(&input.category, &source_key, &since)
                .await?
            {
                let next_revision = revision + 1;
                sqlx::query("UPDATE alarm_records SET last_seen_at = ?, revision = ? WHERE id = ?")
                    .bind(&now_text)
                    .bind(next_revision)
                    .bind(id)
                    .execute(&self.pool)
                    .await?;
                self.publish_alarm_changed(id, &level, "active", next_revision, "dedup")
                    .await?;
                return Ok(AlarmAdmission {
                    outcome: "silenced".to_string(),
                    code: Some("silence_window".to_string()),
                    message: format!(
                        "分类「{}」在 {silence_seconds} 秒屏蔽窗口内已有未结案告警，本次只刷新最近发生时间",
                        input.category
                    ),
                    requested_level,
                    level,
                    category: input.category.clone(),
                    policy_applied: true,
                    level_overridden,
                    fires_in_seconds: None,
                    confirmed_after_seconds: None,
                    id: Some(id),
                    deduplicated: true,
                    revision: next_revision,
                });
            }
        }

        // 延时确认：首次上报只进待确认队列，持续到窗口结束才真正生成告警。
        let mut confirmed_after_seconds = None;
        if delay_seconds > 0 {
            match self.pending_alarm(&input.category, &source_key).await? {
                None => {
                    self.upsert_pending_alarm(&input.category, &source_key, &level, &now_text)
                        .await?;
                    return Ok(AlarmAdmission {
                        outcome: "delayed".to_string(),
                        code: Some("delay_pending".to_string()),
                        message: format!(
                            "分类「{}」需持续 {delay_seconds} 秒才生成告警，本次上报已进入待确认队列",
                            input.category
                        ),
                        requested_level,
                        level,
                        category: input.category.clone(),
                        policy_applied: true,
                        level_overridden,
                        fires_in_seconds: Some(delay_seconds),
                        confirmed_after_seconds: None,
                        id: None,
                        deduplicated: false,
                        revision: 0,
                    });
                }
                Some((first_seen_at, _)) => {
                    let elapsed = chrono::DateTime::parse_from_rfc3339(&first_seen_at)
                        .map(|first| (now - first.with_timezone(&chrono::Utc)).num_seconds())
                        .unwrap_or(delay_seconds);
                    if elapsed < delay_seconds {
                        self.upsert_pending_alarm(&input.category, &source_key, &level, &now_text)
                            .await?;
                        return Ok(AlarmAdmission {
                            outcome: "delayed".to_string(),
                            code: Some("delay_pending".to_string()),
                            message: format!(
                                "分类「{}」的告警需持续 {delay_seconds} 秒，当前已持续 {elapsed} 秒，继续等待",
                                input.category
                            ),
                            requested_level,
                            level,
                            category: input.category.clone(),
                            policy_applied: true,
                            level_overridden,
                            fires_in_seconds: Some(delay_seconds - elapsed),
                            confirmed_after_seconds: None,
                            id: None,
                            deduplicated: false,
                            revision: 0,
                        });
                    }
                    self.delete_pending_alarm(&input.category, &source_key)
                        .await?;
                    confirmed_after_seconds = Some(elapsed);
                }
            }
        }

        let adjusted = AlarmInput {
            level: level.clone(),
            ..input.clone()
        };
        let write = self.insert_alarm_record(&adjusted).await?;
        Ok(AlarmAdmission {
            outcome: if write.deduplicated {
                "deduplicated".to_string()
            } else {
                "created".to_string()
            },
            code: None,
            message: match confirmed_after_seconds {
                Some(seconds) => format!("告警持续 {seconds} 秒达到延时确认条件，已生成"),
                None => "已按策略生成告警".to_string(),
            },
            requested_level,
            level,
            category: input.category.clone(),
            policy_applied: true,
            level_overridden,
            fires_in_seconds: None,
            confirmed_after_seconds,
            id: Some(write.id),
            deduplicated: write.deduplicated,
            revision: write.revision,
        })
    }

    /// 告警策略列表（按分类升序）。
    pub async fn list_alarm_policies(&self) -> StoreResult<Vec<AlarmPolicy>> {
        let rows = sqlx::query(
            "SELECT category, level, threshold_value, delay_seconds, silence_seconds, enabled, note, \
             revision, updated_at, updated_by FROM alarm_policies ORDER BY category",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(map_alarm_policy).collect()
    }

    /// 取单个分类的策略；没有配置返回 `None`。
    pub async fn find_alarm_policy(&self, category: &str) -> StoreResult<Option<AlarmPolicy>> {
        let row = sqlx::query(
            "SELECT category, level, threshold_value, delay_seconds, silence_seconds, enabled, note, \
             revision, updated_at, updated_by FROM alarm_policies WHERE category = ?",
        )
        .bind(category)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(map_alarm_policy).transpose()
    }

    /// 写入（新增或更新）一个分类的告警策略；每次写入自增版本，便于回溯改动。
    pub async fn upsert_alarm_policy(&self, input: &AlarmPolicyInput) -> StoreResult<AlarmPolicy> {
        let current = sqlx::query("SELECT revision FROM alarm_policies WHERE category = ?")
            .bind(&input.category)
            .fetch_optional(&self.pool)
            .await?;
        let revision = current
            .as_ref()
            .and_then(|row| row.try_get::<i64, _>("revision").ok())
            .unwrap_or(0)
            + 1;
        let now_text = chrono::Utc::now().to_rfc3339();
        let level = input
            .level
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_string);
        if self.mariadb {
            sqlx::query(
                "INSERT INTO alarm_policies(category, level, threshold_value, delay_seconds, \
                 silence_seconds, enabled, note, revision, updated_at, updated_by) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
                 ON DUPLICATE KEY UPDATE level = VALUES(level), threshold_value = VALUES(threshold_value), \
                 delay_seconds = VALUES(delay_seconds), silence_seconds = VALUES(silence_seconds), \
                 enabled = VALUES(enabled), note = VALUES(note), revision = VALUES(revision), \
                 updated_at = VALUES(updated_at), updated_by = VALUES(updated_by)",
            )
            .bind(&input.category)
            .bind(level.as_deref())
            .bind(input.threshold_value)
            .bind(input.delay_seconds)
            .bind(input.silence_seconds)
            .bind(i64::from(input.enabled))
            .bind(&input.note)
            .bind(revision)
            .bind(&now_text)
            .bind(&input.updated_by)
            .execute(&self.pool)
            .await?;
        } else {
            sqlx::query(
                "INSERT INTO alarm_policies(category, level, threshold_value, delay_seconds, \
                 silence_seconds, enabled, note, revision, updated_at, updated_by) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
                 ON CONFLICT(category) DO UPDATE SET level = excluded.level, \
                 threshold_value = excluded.threshold_value, delay_seconds = excluded.delay_seconds, \
                 silence_seconds = excluded.silence_seconds, enabled = excluded.enabled, \
                 note = excluded.note, revision = excluded.revision, updated_at = excluded.updated_at, \
                 updated_by = excluded.updated_by",
            )
            .bind(&input.category)
            .bind(level.as_deref())
            .bind(input.threshold_value)
            .bind(input.delay_seconds)
            .bind(input.silence_seconds)
            .bind(i64::from(input.enabled))
            .bind(&input.note)
            .bind(revision)
            .bind(&now_text)
            .bind(&input.updated_by)
            .execute(&self.pool)
            .await?;
        }
        self.find_alarm_policy(&input.category)
            .await?
            .ok_or_else(|| StoreError::Message("告警策略写入后读取失败".into()))
    }

    /// 删除分类策略；返回是否真的删掉了一行。
    pub async fn delete_alarm_policy(&self, category: &str) -> StoreResult<bool> {
        let result = sqlx::query("DELETE FROM alarm_policies WHERE category = ?")
            .bind(category)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }

    /// 清理超期未确认的延时队列行（策略被改小或上报源消失时避免堆积）。
    pub async fn prune_alarm_pending(&self, older_than: &str) -> StoreResult<u64> {
        let result = sqlx::query("DELETE FROM alarm_pending WHERE last_seen_at < ?")
            .bind(older_than)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected())
    }

    /// 屏蔽窗口判定用：同分类同来源、未结案、且最近出现在 `since` 之后的告警。
    async fn recent_open_alarm(
        &self,
        category: &str,
        source_key: &str,
        since: &str,
    ) -> StoreResult<Option<(i64, i64)>> {
        let row = sqlx::query(
            "SELECT id, revision FROM alarm_records WHERE category = ? AND source_key = ? \
             AND status IN ('active', 'acknowledged', 'suppressed') AND last_seen_at >= ? \
             ORDER BY last_seen_at DESC LIMIT 1",
        )
        .bind(category)
        .bind(source_key)
        .bind(since)
        .fetch_optional(&self.pool)
        .await?;
        match row {
            Some(row) => Ok(Some((row.try_get("id")?, row.try_get("revision")?))),
            None => Ok(None),
        }
    }

    /// 延时队列里的待确认行（返回首次出现时间与上报次数）。
    async fn pending_alarm(
        &self,
        category: &str,
        source_key: &str,
    ) -> StoreResult<Option<(String, i64)>> {
        let row = sqlx::query(
            "SELECT first_seen_at, report_count FROM alarm_pending WHERE category = ? AND source_key = ?",
        )
        .bind(category)
        .bind(source_key)
        .fetch_optional(&self.pool)
        .await?;
        match row {
            Some(row) => Ok(Some((
                row.try_get("first_seen_at")?,
                row.try_get("report_count")?,
            ))),
            None => Ok(None),
        }
    }

    /// 首次进入延时队列，或刷新已有行的最近出现时间与次数（首次出现时间保持不变）。
    async fn upsert_pending_alarm(
        &self,
        category: &str,
        source_key: &str,
        level: &str,
        now_text: &str,
    ) -> StoreResult<()> {
        if self.mariadb {
            sqlx::query(
                "INSERT INTO alarm_pending(category, source_key, first_seen_at, last_seen_at, level, \
                 report_count) VALUES (?, ?, ?, ?, ?, 1) \
                 ON DUPLICATE KEY UPDATE last_seen_at = VALUES(last_seen_at), \
                 report_count = report_count + 1, level = VALUES(level)",
            )
            .bind(category)
            .bind(source_key)
            .bind(now_text)
            .bind(now_text)
            .bind(level)
            .execute(&self.pool)
            .await?;
        } else {
            sqlx::query(
                "INSERT INTO alarm_pending(category, source_key, first_seen_at, last_seen_at, level, \
                 report_count) VALUES (?, ?, ?, ?, ?, 1) \
                 ON CONFLICT(category, source_key) DO UPDATE SET last_seen_at = excluded.last_seen_at, \
                 report_count = report_count + 1, level = excluded.level",
            )
            .bind(category)
            .bind(source_key)
            .bind(now_text)
            .bind(now_text)
            .bind(level)
            .execute(&self.pool)
            .await?;
        }
        Ok(())
    }

    /// 延时确认通过后清掉待确认行。
    async fn delete_pending_alarm(&self, category: &str, source_key: &str) -> StoreResult<()> {
        sqlx::query("DELETE FROM alarm_pending WHERE category = ? AND source_key = ?")
            .bind(category)
            .bind(source_key)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// 告警状态机：确认、处置、延时屏蔽、重新打开、恢复判定。
    ///
    /// 允许的状态迁移写死在这里，避免调用方绕开 docx §4.4 的处置约束：
    /// active/suppressed → acknowledged；active/acknowledged/suppressed → resolved；
    /// active/acknowledged → suppressed（同时写入屏蔽到期时间）；resolved/suppressed → active。
    pub async fn change_alarm(
        &self,
        id: i64,
        action: &str,
        actor: &str,
        note: &str,
        silence_minutes: i64,
    ) -> StoreResult<AlarmRecord> {
        let current = self.get_alarm_record(id).await?;
        let Some(current) = current else {
            return Err(StoreError::Message("告警不存在".into()));
        };
        let now = Utc::now();
        let now_text = now.to_rfc3339();
        let (next_status, silenced_until, handled_flag): (&str, Option<String>, bool) = match (current.status.as_str(), action) {
            ("active" | "suppressed", "acknowledge") => ("acknowledged", None, true),
            ("active" | "acknowledged" | "suppressed", "resolve") => ("resolved", None, true),
            ("active" | "acknowledged", "suppress") => {
                let until = now + chrono::Duration::minutes(silence_minutes.clamp(1, 24 * 60));
                ("suppressed", Some(until.to_rfc3339()), false)
            }
            ("resolved" | "suppressed", "reopen") => ("active", None, false),
            ("active" | "acknowledged" | "suppressed", "recover") => {
                ("recovered", None, false)
            }
            _ => {
                return Err(StoreError::Message(format!(
                    "告警当前状态 {} 不能这样转换：{}",
                    current.status, action
                )))
            }
        };
        let revision = current.revision + 1;
        let handling_note = if note.trim().is_empty() {
            current.handling_note.clone()
        } else if current.handling_note.is_empty() {
            note.to_string()
        } else {
            format!("{}\n{}", current.handling_note, note)
        };
        let handled_by = if handled_flag {
            Some(actor.to_string())
        } else {
            current.handled_by.clone()
        };
        let handled_at = if handled_flag {
            Some(now_text.clone())
        } else {
            current.handled_at.clone()
        };
        let recovered = action == "recover" || current.recovered;
        let recovered_at = if action == "recover" {
            Some(now_text.clone())
        } else {
            current.recovered_at.clone()
        };
        let mut tx = self.pool.begin().await?;
        let changed = sqlx::query(
            "UPDATE alarm_records SET status = ?, silenced_until = ?, handled_by = ?, handled_at = ?, \
             handling_note = ?, recovered = ?, recovered_at = ?, revision = ? WHERE id = ? AND revision = ?",
        )
        .bind(next_status)
        .bind(silenced_until.as_deref())
        .bind(handled_by.as_deref())
        .bind(handled_at.as_deref())
        .bind(&handling_note)
        .bind(if recovered { 1_i64 } else { 0_i64 })
        .bind(recovered_at.as_deref())
        .bind(revision)
        .bind(id)
        .bind(current.revision)
        .execute(&mut *tx)
        .await?;
        if changed.rows_affected() != 1 {
            return Err(StoreError::Message("告警已被并发修改，请刷新后重试".into()));
        }
        self.append_audit_tx(
            &mut tx,
            &now_text,
            actor,
            Some(actor),
            "alarm.transition",
            Some("alarm"),
            Some(&id.to_string()),
            "success",
            Some(&format!(
                "{action} → {next_status}{}",
                if note.is_empty() {
                    String::new()
                } else {
                    format!("；备注：{note}")
                }
            )),
        )
        .await?;
        tx.commit().await?;
        self.publish_alarm_changed(id, current.level.as_str(), next_status, revision, action)
            .await?;
        self.get_alarm_record(id)
            .await?
            .ok_or_else(|| StoreError::Message("告警读取失败".into()))
    }

    async fn publish_alarm_changed(
        &self,
        id: i64,
        level: &str,
        status: &str,
        revision: i64,
        action: &str,
    ) -> StoreResult<()> {
        let entity = format!("alarm:{id}");
        let next = self.next_event_revision(&entity).await?;
        self.append_event(
            "alarm.changed",
            &entity,
            next.max(revision),
            &serde_json::json!({
                "id": id,
                "level": level,
                "status": status,
                "revision": revision,
                "action": action,
            }),
        )
        .await?;
        Ok(())
    }

    pub async fn get_alarm_record(&self, id: i64) -> StoreResult<Option<AlarmRecord>> {
        let row = sqlx::query(&format!("SELECT {ALARM_COLUMNS} FROM alarm_records WHERE id = ?"))
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        match row {
            Some(row) => Ok(Some(map_alarm(&row)?)),
            None => Ok(None),
        }
    }

    pub async fn list_alarm_records(&self, query: &AlarmQuery) -> StoreResult<Page<AlarmRecord>> {
        let mut clauses: Vec<&'static str> = Vec::new();
        let mut binds: Vec<String> = Vec::new();
        if let Some(value) = query.level.as_deref() {
            clauses.push("level = ?");
            binds.push(value.to_string());
        }
        if let Some(value) = query.status.as_deref() {
            clauses.push("status = ?");
            binds.push(value.to_string());
        }
        if let Some(value) = query.category.as_deref() {
            clauses.push("category = ?");
            binds.push(value.to_string());
        }
        if let Some(value) = query.line_id.as_deref() {
            clauses.push("line_id = ?");
            binds.push(value.to_string());
        }
        if let Some(value) = query.device_id.as_deref() {
            clauses.push("device_id = ?");
            binds.push(value.to_string());
        }
        if let Some(value) = query.start_at.as_deref() {
            clauses.push("substr(occurred_at, 1, 19) >= ?");
            binds.push(value.to_string());
        }
        if let Some(value) = query.end_at.as_deref() {
            clauses.push("substr(occurred_at, 1, 19) <= ?");
            binds.push(value.to_string());
        }
        if query.active_only {
            clauses.push("status IN ('active', 'acknowledged', 'suppressed')");
        }
        if query.hide_silenced {
            clauses.push("(silenced_until IS NULL OR silenced_until <= ?)");
            binds.push(Utc::now().to_rfc3339());
        }
        let where_sql = if clauses.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", clauses.join(" AND "))
        };
        let count_sql = format!("SELECT COUNT(*) AS n FROM alarm_records {where_sql}");
        let mut count_query = sqlx::query(&count_sql);
        for bind in &binds {
            count_query = count_query.bind(bind);
        }
        let total: i64 = count_query.fetch_one(&self.pool).await?.try_get("n")?;
        // 排序只用固定字面量，不拼接调用方传入的内容。
        let order = if query.ascending {
            "ORDER BY occurred_at ASC, id ASC"
        } else {
            "ORDER BY occurred_at DESC, id DESC"
        };
        let page_sql =
            format!("SELECT {ALARM_COLUMNS} FROM alarm_records {where_sql} {order} LIMIT ? OFFSET ?");
        let mut page_query = sqlx::query(&page_sql);
        for bind in &binds {
            page_query = page_query.bind(bind);
        }
        let rows = page_query
            .bind(query.limit)
            .bind(query.offset)
            .fetch_all(&self.pool)
            .await?;
        let records = rows.iter().map(map_alarm).collect::<Result<Vec<_>, _>>()?;
        Ok(Page {
            records,
            total,
            offset: query.offset,
            limit: query.limit,
        })
    }

    /// 告警统计：按等级、按状态、屏蔽/恢复计数与最近 7 天分布，供三级告警看板使用。
    pub async fn alarm_stats(&self) -> StoreResult<serde_json::Value> {
        let mut by_level = serde_json::Map::new();
        let rows = sqlx::query("SELECT level, COUNT(*) AS n FROM alarm_records GROUP BY level")
            .fetch_all(&self.pool)
            .await?;
        for level in ["critical", "warning", "info"] {
            by_level.insert(level.to_string(), serde_json::json!(0));
        }
        for row in rows {
            let level = read_text(&row, "level")?;
            let count: i64 = row.try_get("n")?;
            by_level.insert(level, serde_json::json!(count));
        }
        let mut by_status = serde_json::Map::new();
        let rows = sqlx::query("SELECT status, COUNT(*) AS n FROM alarm_records GROUP BY status")
            .fetch_all(&self.pool)
            .await?;
        for status in ["active", "acknowledged", "suppressed", "resolved", "recovered"] {
            by_status.insert(status.to_string(), serde_json::json!(0));
        }
        for row in rows {
            let status = read_text(&row, "status")?;
            let count: i64 = row.try_get("n")?;
            by_status.insert(status, serde_json::json!(count));
        }
        let total: i64 = sqlx::query("SELECT COUNT(*) AS n FROM alarm_records")
            .fetch_one(&self.pool)
            .await?
            .try_get("n")?;
        let recovered: i64 = sqlx::query("SELECT COUNT(*) AS n FROM alarm_records WHERE recovered = 1")
            .fetch_one(&self.pool)
            .await?
            .try_get("n")?;
        let silenced: i64 = sqlx::query(
            "SELECT COUNT(*) AS n FROM alarm_records WHERE silenced_until IS NOT NULL AND silenced_until > ?",
        )
        .bind(Utc::now().to_rfc3339())
        .fetch_one(&self.pool)
        .await?
        .try_get("n")?;
        let since = (Utc::now() - chrono::Duration::days(6))
            .format("%Y-%m-%d")
            .to_string();
        let rows = sqlx::query(
            "SELECT substr(occurred_at, 1, 10) AS day, COUNT(*) AS n FROM alarm_records \
             WHERE substr(occurred_at, 1, 10) >= ? GROUP BY day ORDER BY day",
        )
        .bind(&since)
        .fetch_all(&self.pool)
        .await?;
        let mut daily = Vec::new();
        for row in rows {
            daily.push(serde_json::json!({
                "date": read_text(&row, "day")?,
                "count": row.try_get::<i64, _>("n")?,
            }));
        }
        let rows = sqlx::query(
            "SELECT category, COUNT(*) AS n FROM alarm_records GROUP BY category ORDER BY n DESC LIMIT 5",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut top_categories = Vec::new();
        for row in rows {
            top_categories.push(serde_json::json!({
                "category": read_text(&row, "category")?,
                "count": row.try_get::<i64, _>("n")?,
            }));
        }
        Ok(serde_json::json!({
            "total": total,
            "by_level": by_level,
            "by_status": by_status,
            "recovered": recovered,
            "silenced": silenced,
            "daily": daily,
            "top_categories": top_categories,
        }))
    }

    /// 事务内追加审计日志：与业务写入同事务提交，并同步追加固化链。
    ///
    /// 复核、告警处置这类「状态变更 + 审计」必须原子提交，所以不能走 `append_audit`
    /// 的独立连接；这里复用同一事务连接写日志与链，避免出现只有日志、没有链记录的
    /// `missing_chain` 空洞。
    #[allow(clippy::too_many_arguments)]
    async fn append_audit_tx(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Any>,
        occurred_at: &str,
        subject: &str,
        display_actor: Option<&str>,
        action: &str,
        resource_type: Option<&str>,
        resource_id: Option<&str>,
        outcome: &str,
        detail: Option<&str>,
    ) -> Result<(), sqlx::Error> {
        let client_ip = client_ip::current();
        sqlx::query(
            "INSERT INTO audit_logs(occurred_at, subject, display_actor, action, resource_type, resource_id, outcome, detail, client_ip) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(occurred_at)
        .bind(subject)
        .bind(display_actor)
        .bind(action)
        .bind(resource_type)
        .bind(resource_id)
        .bind(outcome)
        .bind(detail)
        .bind(client_ip.as_deref())
        .execute(&mut **tx)
        .await?;
        let id_row = sqlx::query(if self.mariadb {
            "SELECT LAST_INSERT_ID() AS id"
        } else {
            "SELECT last_insert_rowid() AS id"
        })
        .fetch_one(&mut **tx)
        .await?;
        let entry_id: i64 = id_row.try_get("id")?;
        let prev_hash = audit_chain_head(&mut *tx).await?;
        let canonical = audit_canonical(
            entry_id,
            occurred_at,
            subject,
            display_actor,
            action,
            resource_type,
            resource_id,
            outcome,
            detail,
        );
        let entry_hash = audit_entry_hash(&prev_hash, &canonical);
        sqlx::query(
            "INSERT INTO audit_chain(entry_id, prev_hash, entry_hash, created_at) VALUES (?, ?, ?, ?)",
        )
        .bind(entry_id)
        .bind(&prev_hash)
        .bind(&entry_hash)
        .bind(occurred_at)
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    pub async fn append_audit(
        &self,
        subject: &str,
        display_actor: &str,
        action: &str,
        resource_type: &str,
        resource_id: &str,
        outcome: &str,
        detail: &str,
    ) -> StoreResult<()> {
        // docx §4.5「日志自动固化，禁止手动删除、修改」：每条日志写入后立刻追加一条
        // 哈希链记录，链上任意一条被篡改都能在固化校验里暴露出来。
        let occurred_at = Utc::now().to_rfc3339();
        let client_ip = client_ip::current();
        let mut conn = self.pool.acquire().await?;
        sqlx::query(
            "INSERT INTO audit_logs(occurred_at, subject, display_actor, action, resource_type, resource_id, outcome, detail, client_ip) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&occurred_at)
        .bind(subject)
        .bind(display_actor)
        .bind(action)
        .bind(resource_type)
        .bind(resource_id)
        .bind(outcome)
        .bind(detail)
        .bind(client_ip.as_deref())
        .execute(&mut *conn)
        .await?;
        let id_row = sqlx::query(if self.mariadb {
            "SELECT LAST_INSERT_ID() AS id"
        } else {
            "SELECT last_insert_rowid() AS id"
        })
        .fetch_one(&mut *conn)
        .await?;
        let entry_id: i64 = id_row.try_get("id")?;
        let prev_hash = audit_chain_head(&mut conn).await?;
        let entry_hash = audit_entry_hash(
            &prev_hash,
            &audit_canonical(
                entry_id,
                &occurred_at,
                subject,
                Some(display_actor),
                action,
                Some(resource_type),
                Some(resource_id),
                outcome,
                Some(detail),
            ),
        );
        sqlx::query(
            "INSERT INTO audit_chain(entry_id, prev_hash, entry_hash, created_at) VALUES (?, ?, ?, ?)",
        )
        .bind(entry_id)
        .bind(&prev_hash)
        .bind(&entry_hash)
        .bind(&occurred_at)
        .execute(&mut *conn)
        .await?;
        Ok(())
    }


    /// 审计日志的服务端筛选查询：账号、动作、资源类型/ID、结果、时间窗与分页。
    ///
    /// 时间列 `occurred_at` 是 RFC3339 文本，用 `substr(..., 1, 19)` 比较前缀，
    /// 避免 SQLite 与 MariaDB 的日期函数差异（`?1` 占位两边也不通用，条件按需拼、参数重复绑定）。
    pub async fn list_audit_filtered(
        &self,
        query: &AuditQuery,
    ) -> StoreResult<Page<serde_json::Value>> {
        let mut clauses: Vec<&'static str> = Vec::new();
        let mut binds: Vec<String> = Vec::new();
        if let Some(value) = query.subject.as_deref() {
            clauses.push("subject = ?");
            binds.push(value.to_string());
        }
        if let Some(value) = query.action.as_deref() {
            clauses.push("action = ?");
            binds.push(value.to_string());
        }
        if let Some(value) = query.resource_type.as_deref() {
            clauses.push("resource_type = ?");
            binds.push(value.to_string());
        }
        if let Some(value) = query.resource_id.as_deref() {
            clauses.push("resource_id = ?");
            binds.push(value.to_string());
        }
        if let Some(value) = query.outcome.as_deref() {
            clauses.push("outcome = ?");
            binds.push(value.to_string());
        }
        if let Some(value) = query.start_at.as_deref() {
            clauses.push("substr(occurred_at, 1, 19) >= ?");
            binds.push(value.to_string());
        }
        if let Some(value) = query.end_at.as_deref() {
            clauses.push("substr(occurred_at, 1, 19) <= ?");
            binds.push(value.to_string());
        }
        let where_sql = if clauses.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", clauses.join(" AND "))
        };
        let count_sql = format!("SELECT COUNT(*) AS n FROM audit_logs {where_sql}");
        let mut count_query = sqlx::query(&count_sql);
        for bind in &binds {
            count_query = count_query.bind(bind);
        }
        let total: i64 = count_query.fetch_one(&self.pool).await?.try_get("n")?;
        // 排序只用固定字面量，不拼接调用方传入的内容。
        let order = if query.ascending {
            "ORDER BY occurred_at ASC, id ASC"
        } else {
            "ORDER BY occurred_at DESC, id DESC"
        };
        let page_sql = format!(
            "SELECT {AUDIT_COLUMNS} FROM audit_logs {where_sql} {order} LIMIT ? OFFSET ?"
        );
        let mut page_query = sqlx::query(&page_sql);
        for bind in &binds {
            page_query = page_query.bind(bind);
        }
        let rows = page_query
            .bind(query.limit)
            .bind(query.offset)
            .fetch_all(&self.pool)
            .await?;
        let records = rows.iter().map(map_audit).collect::<Result<Vec<_>, _>>()?;
        Ok(Page {
            records,
            total,
            offset: query.offset,
            limit: query.limit,
        })
    }

    /// 审计统计：总量、按动作/结果/资源类型分布、近 7 天分布与保留策略说明。
    pub async fn audit_stats(&self) -> StoreResult<serde_json::Value> {
        let total: i64 = sqlx::query("SELECT COUNT(*) AS n FROM audit_logs")
            .fetch_one(&self.pool)
            .await?
            .try_get("n")?;
        let by_action = self
            .audit_group("action", "COUNT(*) AS n", "ORDER BY n DESC LIMIT 12")
            .await?;
        let by_outcome = self.audit_group("outcome", "COUNT(*) AS n", "ORDER BY n DESC").await?;
        let by_resource_type = self
            .audit_group(
                "COALESCE(resource_type, '未标注')",
                "COUNT(*) AS n",
                "ORDER BY n DESC LIMIT 12",
            )
            .await?;
        // 近 7 天按日分布（occurred_at 前 10 位即日期）。
        let mut daily = Vec::new();
        let rows = sqlx::query(
            "SELECT substr(occurred_at, 1, 10) AS day, COUNT(*) AS n FROM audit_logs              WHERE substr(occurred_at, 1, 10) >= ? GROUP BY day ORDER BY day ASC",
        )
        .bind(Utc::now().date_naive().to_string())
        .fetch_all(&self.pool)
        .await?;
        for row in rows {
            daily.push(serde_json::json!({
                "day": read_text(&row, "day")?,
                "count": row.try_get::<i64, _>("n")?,
            }));
        }
        Ok(serde_json::json!({
            "total": total,
            "by_action": by_action,
            "by_outcome": by_outcome,
            "by_resource_type": by_resource_type,
            "daily": daily,
            "retention": "在线日志按保留策略留存（默认 180 天，可在历史数据归档里调整）；超过保留期的日志连同固化链归档后从在线表移出，归档段保存在 audit_archives",
        }))
    }

    /// 审计分组统计的小工具：列表达式与聚合只接受本模块内的固定字面量。
    async fn audit_group(
        &self,
        column: &str,
        aggregate: &str,
        tail: &str,
    ) -> StoreResult<Vec<serde_json::Value>> {
        let sql = format!("SELECT {column} AS k, {aggregate} FROM audit_logs GROUP BY k {tail}");
        let rows = sqlx::query(&sql).fetch_all(&self.pool).await?;
        let mut out = Vec::new();
        for row in rows {
            out.push(serde_json::json!({
                "key": read_optional_text(&row, "k")?,
                "count": row.try_get::<i64, _>("n")?,
            }));
        }
        Ok(out)
    }

    /// 导出用：按筛选条件取一段审计记录（调用方限制上限，避免一次拉全库）。
    pub async fn audit_export(
        &self,
        query: &AuditQuery,
    ) -> StoreResult<Vec<serde_json::Value>> {
        let mut page = query.clone();
        page.offset = 0;
        let page = self.list_audit_filtered(&page).await?;
        Ok(page.records)
    }

    /// 报表时间窗：按时间列前 19 位（`YYYY-MM-DDTHH:MM:SS`）比较，空值表示不限制。
    fn report_window_clause(&self, column: &str, window: &ReportWindow) -> (String, Vec<String>) {
        let mut clauses: Vec<String> = Vec::new();
        let mut binds: Vec<String> = Vec::new();
        if let Some(start) = window.start_at.as_deref() {
            clauses.push(format!("substr({column}, 1, 19) >= ?"));
            binds.push(start.to_string());
        }
        if let Some(end) = window.end_at.as_deref() {
            clauses.push(format!("substr({column}, 1, 19) <= ?"));
            binds.push(end.to_string());
        }
        let where_sql = if clauses.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", clauses.join(" AND "))
        };
        (where_sql, binds)
    }

    /// 线路故障统计（docx §4.6）：总量、状态/类型分布、按线路 Top20、按日分布。
    pub async fn report_fault_stats(&self, window: &ReportWindow) -> StoreResult<serde_json::Value> {
        let (where_sql, binds) = self.report_window_clause("occurred_at", window);
        let total: i64 = {
            let sql = format!("SELECT COUNT(*) AS n FROM fault_records{where_sql}");
            let mut query = sqlx::query(&sql);
            for bind in &binds {
                query = query.bind(bind);
            }
            query.fetch_one(&self.pool).await?.try_get("n")?
        };
        let mut by_status = Vec::new();
        {
            let sql = format!(
                "SELECT COALESCE(NULLIF(status, ''), '未标注') AS k, COUNT(*) AS n FROM fault_records{where_sql} GROUP BY k ORDER BY n DESC"
            );
            let mut query = sqlx::query(&sql);
            for bind in &binds {
                query = query.bind(bind);
            }
            for row in query.fetch_all(&self.pool).await? {
                by_status.push(serde_json::json!({
                    "key": read_optional_text(&row, "k")?,
                    "count": row.try_get::<i64, _>("n")?,
                }));
            }
        }
        let mut by_type = Vec::new();
        {
            let sql = format!(
                "SELECT COALESCE(NULLIF(fault_type, ''), '未判定') AS k, COUNT(*) AS n FROM fault_records{where_sql} GROUP BY k ORDER BY n DESC LIMIT 12"
            );
            let mut query = sqlx::query(&sql);
            for bind in &binds {
                query = query.bind(bind);
            }
            for row in query.fetch_all(&self.pool).await? {
                by_type.push(serde_json::json!({
                    "key": read_optional_text(&row, "k")?,
                    "count": row.try_get::<i64, _>("n")?,
                }));
            }
        }
        let mut by_line = Vec::new();
        {
            let sql = format!(
                "SELECT COALESCE(NULLIF(line_id, ''), line) AS k, MAX(line) AS line_name, COUNT(*) AS n, MAX(occurred_at) AS last_at, AVG(confidence) AS avg_conf FROM fault_records{where_sql} GROUP BY k ORDER BY n DESC LIMIT 20"
            );
            let mut query = sqlx::query(&sql);
            for bind in &binds {
                query = query.bind(bind);
            }
            for row in query.fetch_all(&self.pool).await? {
                by_line.push(serde_json::json!({
                    "line_id": read_optional_text(&row, "k")?,
                    "line_name": read_optional_text(&row, "line_name")?,
                    "count": row.try_get::<i64, _>("n")?,
                    "last_occurred_at": read_optional_text(&row, "last_at")?,
                    "avg_confidence": row.try_get::<Option<f64>, _>("avg_conf")?,
                }));
            }
        }
        let mut daily = Vec::new();
        {
            let sql = format!(
                "SELECT substr(occurred_at, 1, 10) AS day, COUNT(*) AS n FROM fault_records{where_sql} GROUP BY day ORDER BY day ASC"
            );
            let mut query = sqlx::query(&sql);
            for bind in &binds {
                query = query.bind(bind);
            }
            for row in query.fetch_all(&self.pool).await? {
                daily.push(serde_json::json!({
                    "day": read_text(&row, "day")?,
                    "count": row.try_get::<i64, _>("n")?,
                }));
            }
        }
        Ok(serde_json::json!({
            "window": report_window_json(window),
            "total": total,
            "by_status": by_status,
            "by_type": by_type,
            "by_line": by_line,
            "daily": daily,
            "generated_at": Utc::now().to_rfc3339(),
        }))
    }

    /// 告警统计（docx §4.6）：总量、等级/状态/类型分布、线路 Top10、按日分布与恢复情况。
    pub async fn report_alarm_stats(&self, window: &ReportWindow) -> StoreResult<serde_json::Value> {
        let (where_sql, binds) = self.report_window_clause("occurred_at", window);
        let count_with = |extra: &str| {
            let filtered = report_where_with(&where_sql, extra);
            let sql = format!("SELECT COUNT(*) AS n FROM alarm_records{filtered}");
            let binds = binds.clone();
            async move {
                let mut query = sqlx::query(&sql);
                for bind in &binds {
                    query = query.bind(bind);
                }
                query.fetch_one(&self.pool).await?.try_get::<i64, _>("n")
            }
        };
        let total = count_with("").await?;
        let critical = count_with("level = 'critical'").await?;
        let warning = count_with("level = 'warning'").await?;
        let info = count_with("level = 'info'").await?;
        let open = count_with("status IN ('active', 'acknowledged')").await?;
        let recovered = count_with("recovered = 1").await?;
        let suppressed = count_with("status = 'suppressed'").await?;
        let mut by_status = Vec::new();
        {
            let sql = format!(
                "SELECT COALESCE(NULLIF(status, ''), '未标注') AS k, COUNT(*) AS n FROM alarm_records{where_sql} GROUP BY k ORDER BY n DESC"
            );
            let mut query = sqlx::query(&sql);
            for bind in &binds {
                query = query.bind(bind);
            }
            for row in query.fetch_all(&self.pool).await? {
                by_status.push(serde_json::json!({
                    "key": read_optional_text(&row, "k")?,
                    "count": row.try_get::<i64, _>("n")?,
                }));
            }
        }
        let mut by_category = Vec::new();
        {
            let sql = format!(
                "SELECT COALESCE(NULLIF(category, ''), '未分类') AS k, COUNT(*) AS n FROM alarm_records{where_sql} GROUP BY k ORDER BY n DESC LIMIT 12"
            );
            let mut query = sqlx::query(&sql);
            for bind in &binds {
                query = query.bind(bind);
            }
            for row in query.fetch_all(&self.pool).await? {
                by_category.push(serde_json::json!({
                    "key": read_optional_text(&row, "k")?,
                    "count": row.try_get::<i64, _>("n")?,
                }));
            }
        }
        let mut by_line = Vec::new();
        {
            let sql = format!(
                "SELECT COALESCE(NULLIF(line_id, ''), COALESCE(line_name, '未标注')) AS k, MAX(line_name) AS line_name, COUNT(*) AS n FROM alarm_records{where_sql} GROUP BY k ORDER BY n DESC LIMIT 10"
            );
            let mut query = sqlx::query(&sql);
            for bind in &binds {
                query = query.bind(bind);
            }
            for row in query.fetch_all(&self.pool).await? {
                by_line.push(serde_json::json!({
                    "line_id": read_optional_text(&row, "k")?,
                    "line_name": read_optional_text(&row, "line_name")?,
                    "count": row.try_get::<i64, _>("n")?,
                }));
            }
        }
        let mut daily = Vec::new();
        {
            let sql = format!(
                "SELECT substr(occurred_at, 1, 10) AS day, COUNT(*) AS n FROM alarm_records{where_sql} GROUP BY day ORDER BY day ASC"
            );
            let mut query = sqlx::query(&sql);
            for bind in &binds {
                query = query.bind(bind);
            }
            for row in query.fetch_all(&self.pool).await? {
                daily.push(serde_json::json!({
                    "day": read_text(&row, "day")?,
                    "count": row.try_get::<i64, _>("n")?,
                }));
            }
        }
        Ok(serde_json::json!({
            "window": report_window_json(window),
            "total": total,
            "by_level": {
                "critical": critical,
                "warning": warning,
                "info": info,
            },
            "open": open,
            "recovered": recovered,
            "suppressed": suppressed,
            "by_status": by_status,
            "by_category": by_category,
            "by_line": by_line,
            "daily": daily,
            "generated_at": Utc::now().to_rfc3339(),
        }))
    }

    /// 装置运行状态统计（docx §4.6）：登记数、波形上送、活跃装置与通信类告警。
    pub async fn report_device_stats(&self, window: &ReportWindow) -> StoreResult<serde_json::Value> {
        let registered: i64 = sqlx::query(
            "SELECT COUNT(*) AS n FROM generic_records WHERE table_id = 'device_communications'",
        )
        .fetch_one(&self.pool)
        .await?
        .try_get("n")?;
        let (where_sql, binds) = self.report_window_clause("received_at", window);
        let count_waves = |extra: &str| {
            let sql = format!("SELECT COUNT(*) AS n FROM waves{where_sql}{extra}");
            let binds = binds.clone();
            async move {
                let mut query = sqlx::query(&sql);
                for bind in &binds {
                    query = query.bind(bind);
                }
                query.fetch_one(&self.pool).await?.try_get::<i64, _>("n")
            }
        };
        let waves = count_waves("").await?;
        let active: i64 = {
            let sql =
                format!("SELECT COUNT(DISTINCT device_id) AS n FROM waves{where_sql}");
            let mut query = sqlx::query(&sql);
            for bind in &binds {
                query = query.bind(bind);
            }
            query.fetch_one(&self.pool).await?.try_get("n")?
        };
        let mut devices = Vec::new();
        {
            let sql = format!(
                "SELECT device_id AS k, COUNT(*) AS n, MAX(received_at) AS last_at FROM waves{where_sql} GROUP BY k ORDER BY n DESC LIMIT 20"
            );
            let mut query = sqlx::query(&sql);
            for bind in &binds {
                query = query.bind(bind);
            }
            for row in query.fetch_all(&self.pool).await? {
                devices.push(serde_json::json!({
                    "device_id": read_optional_text(&row, "k")?,
                    "waves": row.try_get::<i64, _>("n")?,
                    "last_received_at": read_optional_text(&row, "last_at")?,
                }));
            }
        }
        let (alarm_where, alarm_binds) = self.report_window_clause("occurred_at", window);
        let comm_where = if alarm_where.is_empty() {
            " WHERE category LIKE '%通信%'".to_string()
        } else {
            format!("{alarm_where} AND category LIKE '%通信%'")
        };
        let comm_alarms: i64 = {
            let sql = format!("SELECT COUNT(*) AS n FROM alarm_records{comm_where}");
            let mut query = sqlx::query(&sql);
            for bind in &alarm_binds {
                query = query.bind(bind);
            }
            query.fetch_one(&self.pool).await?.try_get("n")?
        };
        let offline = (registered - active).max(0);
        Ok(serde_json::json!({
            "window": report_window_json(window),
            "registered_devices": registered,
            "active_devices": active,
            "offline_devices": offline,
            "waves": waves,
            "comm_alarms": comm_alarms,
            "devices": devices,
            "generated_at": Utc::now().to_rfc3339(),
        }))
    }

    /// 通讯状态报表（docx §4.1）：统计波形上传频率、报文完整性与终端离线次数。
    ///
    /// 口径说明：平台目前没有帧级链路计数器，「报文错误率」按入库波形的完整性给出
    /// （`integrity <> 'complete'` 计为异常），「终端离线次数」按通信类告警统计；
    /// 两个口径都随接口原样返回，避免把近似值当作帧级精确统计。
    pub async fn report_communication_stats(
        &self,
        window: &ReportWindow,
    ) -> StoreResult<serde_json::Value> {
        let (wave_where, wave_binds) = self.report_window_clause("received_at", window);
        let count_waves = |extra: &str| {
            let filtered = report_where_with(&wave_where, extra);
            let sql = format!("SELECT COUNT(*) AS n FROM waves{filtered}");
            let binds = wave_binds.clone();
            async move {
                let mut query = sqlx::query(&sql);
                for bind in &binds {
                    query = query.bind(bind);
                }
                query.fetch_one(&self.pool).await?.try_get::<i64, _>("n")
            }
        };
        let total_waves = count_waves("").await?;
        let complete_waves = count_waves("integrity = 'complete'").await?;
        let incomplete_waves = count_waves("integrity <> 'complete'").await?;
        let integrity_rate = if total_waves > 0 {
            serde_json::json!(complete_waves as f64 / total_waves as f64)
        } else {
            serde_json::Value::Null
        };
        let error_rate = if total_waves > 0 {
            serde_json::json!(incomplete_waves as f64 / total_waves as f64)
        } else {
            serde_json::Value::Null
        };

        let mut daily = Vec::new();
        {
            let sql = format!(
                "SELECT substr(received_at,1,10) AS day, COUNT(*) AS n FROM waves{wave_where} GROUP BY day ORDER BY day"
            );
            let mut query = sqlx::query(&sql);
            for bind in &wave_binds {
                query = query.bind(bind);
            }
            for row in query.fetch_all(&self.pool).await? {
                daily.push(serde_json::json!({
                    "day": read_optional_text(&row, "day")?,
                    "count": row.try_get::<i64, _>("n")?,
                }));
            }
        }
        let days = daily.len() as f64;
        let avg_uploads_per_day = if days > 0.0 {
            serde_json::json!(total_waves as f64 / days)
        } else {
            serde_json::Value::Null
        };

        let mut devices = Vec::new();
        {
            let sql = format!(
                "SELECT device_id AS k, COUNT(*) AS n, MIN(received_at) AS first_at, MAX(received_at) AS last_at FROM waves{wave_where} GROUP BY k ORDER BY n DESC LIMIT 50"
            );
            let mut query = sqlx::query(&sql);
            for bind in &wave_binds {
                query = query.bind(bind);
            }
            for row in query.fetch_all(&self.pool).await? {
                let count: i64 = row.try_get("n")?;
                let first_at = read_optional_text(&row, "first_at")?;
                let last_at = read_optional_text(&row, "last_at")?;
                let avg_interval_seconds =
                    response_interval_seconds(first_at.as_deref(), last_at.as_deref(), count);
                devices.push(serde_json::json!({
                    "device_id": read_optional_text(&row, "k")?,
                    "waves": count,
                    "first_received_at": first_at,
                    "last_received_at": last_at,
                    "avg_interval_seconds": avg_interval_seconds,
                }));
            }
        }

        let (alarm_where, alarm_binds) = self.report_window_clause("occurred_at", window);
        let offline_where = report_where_with(&alarm_where, "category LIKE '%通信%'");
        let (offline_total, offline_devices, offline_last_at): (i64, i64, Option<String>) = {
            let sql = format!(
                "SELECT COUNT(*) AS n, COUNT(DISTINCT device_id) AS d, MAX(occurred_at) AS last_at FROM alarm_records{offline_where}"
            );
            let mut query = sqlx::query(&sql);
            for bind in &alarm_binds {
                query = query.bind(bind);
            }
            let row = query.fetch_one(&self.pool).await?;
            (
                row.try_get("n")?,
                row.try_get("d")?,
                read_optional_text(&row, "last_at")?,
            )
        };

        // docx 段 42：帧级过滤计数。采集端每 30 秒上报一次累计值，这里按链路取窗口内
        // 最新一条（累加值，不是区间增量），再加总成帧级错误率。
        let (frame_where, frame_binds) = self.report_window_clause("occurred_at", window);
        let frame_where = report_where_with(&frame_where, "event = 'frame_stats'");
        let mut frame_links: Vec<serde_json::Value> = Vec::new();
        let mut frame_seen: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        let mut frame_totals = [0i64; 6];
        {
            let sql = format!(
                "SELECT link_id, transport, detail, occurred_at FROM link_comm_logs{frame_where} ORDER BY occurred_at DESC"
            );
            let mut query = sqlx::query(&sql);
            for bind in &frame_binds {
                query = query.bind(bind);
            }
            for row in query.fetch_all(&self.pool).await? {
                let link_id = read_optional_text(&row, "link_id")?.unwrap_or_default();
                if link_id.is_empty() || !frame_seen.insert(link_id.clone()) {
                    continue;
                }
                let detail = read_optional_text(&row, "detail")?;
                let counters: serde_json::Value = match detail.as_deref() {
                    Some(text) => serde_json::from_str(text).unwrap_or(serde_json::Value::Null),
                    None => serde_json::Value::Null,
                };
                let counter = |key: &str| counters.get(key).and_then(serde_json::Value::as_i64).unwrap_or(0);
                let values = [
                    counter("frames_ok"),
                    counter("checksum_failures"),
                    counter("resyncs"),
                    counter("desync_bytes"),
                    counter("overflows"),
                    counter("bytes_in"),
                ];
                for (total, value) in frame_totals.iter_mut().zip(values.iter()) {
                    *total += *value;
                }
                let judged = values[0] + values[1];
                let error_rate = (judged > 0).then(|| values[1] as f64 / judged as f64);
                frame_links.push(serde_json::json!({
                    "link_id": link_id,
                    "transport": read_optional_text(&row, "transport")?,
                    "frames_ok": values[0],
                    "checksum_failures": values[1],
                    "resyncs": values[2],
                    "desync_bytes": values[3],
                    "overflows": values[4],
                    "bytes_in": values[5],
                    "error_rate": error_rate,
                    "reported_at": read_optional_text(&row, "occurred_at")?,
                }));
            }
        }
        let frame_judged = frame_totals[0] + frame_totals[1];
        let frame_error_rate = (frame_judged > 0).then(|| frame_totals[1] as f64 / frame_judged as f64);

        Ok(serde_json::json!({
            "window": report_window_json(window),
            "total_waves": total_waves,
            "complete_waves": complete_waves,
            "incomplete_waves": incomplete_waves,
            "integrity_rate": integrity_rate,
            "error_rate": error_rate,
            "avg_uploads_per_day": avg_uploads_per_day,
            "daily": daily,
            "devices": devices,
            "offline": {
                "total": offline_total,
                "devices": offline_devices,
                "last_at": offline_last_at,
            },
            "frame": {
                "links": frame_links,
                "frames_ok": frame_totals[0],
                "checksum_failures": frame_totals[1],
                "resyncs": frame_totals[2],
                "desync_bytes": frame_totals[3],
                "overflows": frame_totals[4],
                "bytes_in": frame_totals[5],
                "error_rate": frame_error_rate,
                "caliber": "帧级计数由采集端分帧器累计上报（每链路每 30 秒最多一条，取窗口内最新一条）：frames_ok 只计校验码通过的帧，checksum_failures 计校验不符次数，resyncs/desync_bytes 计帧头丢失后的重新对齐；终端 ID 与线路 ID 过滤发生在业务层，不计入此错误率。没有帧级上报时 error_rate 为 null。",
            },
            "generated_at": Utc::now().to_rfc3339(),
        }))
    }

    /// 报表总览（docx §4.6）：故障、告警、装置、波形四类关键指标。
    pub async fn report_overview(&self, window: &ReportWindow) -> StoreResult<serde_json::Value> {
        let (fault_where, fault_binds) = self.report_window_clause("occurred_at", window);
        let fault_count = |extra: &str| {
            let filtered = report_where_with(&fault_where, extra);
            let sql = format!("SELECT COUNT(*) AS n FROM fault_records{filtered}");
            let binds = fault_binds.clone();
            async move {
                let mut query = sqlx::query(&sql);
                for bind in &binds {
                    query = query.bind(bind);
                }
                query.fetch_one(&self.pool).await?.try_get::<i64, _>("n")
            }
        };
        let faults_total = fault_count("").await?;
        let faults_pending = fault_count("status = 'pending'").await?;
        let alarm_stats = self.report_alarm_stats(window).await?;
        let device_stats = self.report_device_stats(window).await?;
        Ok(serde_json::json!({
            "window": report_window_json(window),
            "faults": {
                "total": faults_total,
                "pending": faults_pending,
            },
            "alarms": {
                "total": alarm_stats["total"],
                "critical": alarm_stats["by_level"]["critical"],
                "open": alarm_stats["open"],
                "recovered": alarm_stats["recovered"],
            },
            "devices": {
                "registered": device_stats["registered_devices"],
                "active": device_stats["active_devices"],
                "offline": device_stats["offline_devices"],
                "comm_alarms": device_stats["comm_alarms"],
            },
            "waves": {
                "total": device_stats["waves"],
            },
            "generated_at": Utc::now().to_rfc3339(),
        }))
    }

    /// docx §4.5：校验日志固化链是否被篡改。
    pub async fn verify_audit_chain(&self) -> StoreResult<serde_json::Value> {
        let anchor = self.latest_archive_hash().await?;
        let rows = sqlx::query(
            "SELECT a.id, a.occurred_at, a.subject, a.display_actor, a.action, a.resource_type, \
             a.resource_id, a.outcome, a.detail, c.prev_hash, c.entry_hash \
             FROM audit_logs a LEFT JOIN audit_chain c ON c.entry_id = a.id ORDER BY a.id ASC",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut prev = anchor.clone().unwrap_or_default();
        let mut checked = 0i64;
        let mut missing_chain = 0i64;
        let mut first_bad: Option<i64> = None;
        for row in &rows {
            let entry_id: i64 = row.try_get("id")?;
            let stored_prev: Option<String> = row.try_get("prev_hash").unwrap_or(None);
            let stored_hash: Option<String> = row.try_get("entry_hash").unwrap_or(None);
            let (Some(stored_prev), Some(stored_hash)) = (stored_prev, stored_hash) else {
                missing_chain += 1;
                continue;
            };
            let canonical = audit_canonical(
                entry_id,
                &read_text(row, "occurred_at")?,
                &read_text(row, "subject")?,
                read_optional_text(row, "display_actor")?.as_deref(),
                &read_text(row, "action")?,
                read_optional_text(row, "resource_type")?.as_deref(),
                read_optional_text(row, "resource_id")?.as_deref(),
                &read_text(row, "outcome")?,
                read_optional_text(row, "detail")?.as_deref(),
            );
            let computed = audit_entry_hash(&stored_prev, &canonical);
            if stored_prev != prev || computed != stored_hash {
                first_bad = Some(entry_id);
                break;
            }
            prev = computed;
            checked += 1;
        }
        Ok(serde_json::json!({
            "verified": first_bad.is_none(),
            "checked": checked,
            "missing_chain": missing_chain,
            "first_bad_entry": first_bad,
            "archive_anchor": anchor,
            "head_hash": prev,
            "caliber": "每条日志写入即追加 SHA-256 哈希链记录；校验从最近一次归档的链尾继续，逐条重算并比对存储哈希，任一条被改写或删除都会定位到 first_bad_entry。",
        }))
    }

    /// 最近一次归档的链尾哈希，作为在线日志校验的起点。
    async fn latest_archive_hash(&self) -> StoreResult<Option<String>> {
        let row = sqlx::query(
            "SELECT last_entry_hash FROM audit_archives ORDER BY created_at DESC, archive_id DESC LIMIT 1",
        )
        .fetch_optional(&self.pool)
        .await?;
        match row {
            Some(row) => Ok(Some(read_text(&row, "last_entry_hash")?)),
            None => Ok(None),
        }
    }

    /// 老库补齐固化链：给还没有链记录的日志按 id 顺序补算哈希。
    ///
    /// 从 Python 版本升级上来的库，历史日志没有链记录；不补齐的话
    /// `verify_audit_chain` 的 `missing_chain` 会一直非 0，日志完整性面板和
    /// 自动预警会长期停在「异常」，反而掩盖真正被篡改的条目。
    pub async fn backfill_audit_chain(&self) -> StoreResult<i64> {
        let rows = sqlx::query(
            "SELECT a.id, a.occurred_at, a.subject, a.display_actor, a.action, a.resource_type, \
             a.resource_id, a.outcome, a.detail FROM audit_logs a \
             LEFT JOIN audit_chain c ON c.entry_id = a.id WHERE c.entry_id IS NULL ORDER BY a.id ASC",
        )
        .fetch_all(&self.pool)
        .await?;
        if rows.is_empty() {
            return Ok(0);
        }
        let mut connection = self.pool.acquire().await?;
        let mut prev_hash = audit_chain_head(&mut connection).await?;
        let mut filled = 0i64;
        for row in &rows {
            let entry_id: i64 = row.try_get("id")?;
            let canonical = audit_canonical(
                entry_id,
                &read_text(row, "occurred_at")?,
                &read_text(row, "subject")?,
                read_optional_text(row, "display_actor")?.as_deref(),
                &read_text(row, "action")?,
                read_optional_text(row, "resource_type")?.as_deref(),
                read_optional_text(row, "resource_id")?.as_deref(),
                &read_text(row, "outcome")?,
                read_optional_text(row, "detail")?.as_deref(),
            );
            let entry_hash = audit_entry_hash(&prev_hash, &canonical);
            sqlx::query(
                "INSERT INTO audit_chain(entry_id, prev_hash, entry_hash, created_at) VALUES (?, ?, ?, ?)",
            )
            .bind(entry_id)
            .bind(&prev_hash)
            .bind(&entry_hash)
            .bind(&read_text(row, "occurred_at")?)
            .execute(&mut *connection)
            .await?;
            prev_hash = entry_hash;
            filled += 1;
        }
        Ok(filled)
    }

    /// docx §4.5：把 `before_at` 之前的日志归档（连同固化链），返回归档校验和。
    pub async fn archive_audit_logs(
        &self,
        before_at: &str,
        created_by: &str,
    ) -> StoreResult<serde_json::Value> {
        let rows = sqlx::query(
            "SELECT a.id, a.occurred_at, a.subject, a.display_actor, a.action, a.resource_type, \
             a.resource_id, a.outcome, a.detail, a.client_ip, COALESCE(c.prev_hash, '') AS prev_hash, \
             COALESCE(c.entry_hash, '') AS entry_hash \
             FROM audit_logs a LEFT JOIN audit_chain c ON c.entry_id = a.id \
             WHERE substr(a.occurred_at, 1, 19) < substr(?, 1, 19) ORDER BY a.id ASC",
        )
        .bind(before_at)
        .fetch_all(&self.pool)
        .await?;
        if rows.is_empty() {
            return Ok(serde_json::json!({
                "archived": 0,
                "row_count": 0,
                "checksum": serde_json::Value::Null,
                "from_id": serde_json::Value::Null,
                "to_id": serde_json::Value::Null,
                "caliber": "没有满足条件的日志可归档",
            }));
        }
        let archive_id = Uuid::new_v4().to_string();
        // 整段校验和只覆盖 9 个业务字段：来源 IP 是取证辅助信息，与固化链保持同一口径，
        // 这样本次升级前已归档的整段校验和仍然成立，不会出现「老归档全部校验不过」。
        let mut payload = String::new();
        let mut first_id = 0i64;
        let mut last_id = 0i64;
        let mut first_prev = String::new();
        let mut last_entry = String::new();
        for (index, row) in rows.iter().enumerate() {
            let id: i64 = row.try_get("id")?;
            if index == 0 {
                first_id = id;
                first_prev = read_text(row, "prev_hash")?;
            }
            last_id = id;
            last_entry = read_text(row, "entry_hash")?;
            payload.push_str(&format!(
                "{}|{}|{}|{}|{}|{}|{}|{}|{}\n",
                id,
                read_text(row, "occurred_at")?,
                read_text(row, "subject")?,
                read_optional_text(row, "display_actor")?.unwrap_or_default(),
                read_text(row, "action")?,
                read_optional_text(row, "resource_type")?.unwrap_or_default(),
                read_optional_text(row, "resource_id")?.unwrap_or_default(),
                read_text(row, "outcome")?,
                read_optional_text(row, "detail")?.unwrap_or_default(),
            ));
        }
        let checksum = sha256_hex(payload.as_bytes());
        let created_at = Utc::now().to_rfc3339();
        let row_count = rows.len() as i64;
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "INSERT INTO audit_archives(archive_id, before_at, from_id, to_id, row_count, checksum, \
             first_prev_hash, last_entry_hash, created_at, created_by) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&archive_id)
        .bind(before_at)
        .bind(first_id)
        .bind(last_id)
        .bind(row_count)
        .bind(&checksum)
        .bind(&first_prev)
        .bind(&last_entry)
        .bind(&created_at)
        .bind(created_by)
        .execute(&mut *tx)
        .await?;
        for row in &rows {
            sqlx::query(
                "INSERT INTO audit_archive_rows(archive_id, id, prev_hash, entry_hash, occurred_at, \
                 subject, display_actor, action, resource_type, resource_id, outcome, detail, client_ip) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(&archive_id)
            .bind(row.try_get::<i64, _>("id")?)
            .bind(read_text(row, "prev_hash")?)
            .bind(read_text(row, "entry_hash")?)
            .bind(read_text(row, "occurred_at")?)
            .bind(read_text(row, "subject")?)
            .bind(read_optional_text(row, "display_actor")?)
            .bind(read_text(row, "action")?)
            .bind(read_optional_text(row, "resource_type")?)
            .bind(read_optional_text(row, "resource_id")?)
            .bind(read_text(row, "outcome")?)
            .bind(read_optional_text(row, "detail")?)
            .bind(read_optional_text(row, "client_ip")?)
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query("DELETE FROM audit_chain WHERE entry_id >= ? AND entry_id <= ?")
            .bind(first_id)
            .bind(last_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM audit_logs WHERE id >= ? AND id <= ?")
            .bind(first_id)
            .bind(last_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(serde_json::json!({
            "archive_id": archive_id,
            "archived": row_count,
            "row_count": row_count,
            "checksum": checksum,
            "from_id": first_id,
            "to_id": last_id,
            "before_at": before_at,
            "caliber": "归档把日志连同固化链搬入 audit_archive_rows 并记录整段校验和；归档后在线日志从该归档链尾继续校验。",
        }))
    }

    /// 归档列表（按创建时间倒序）。
    pub async fn list_audit_archives(&self) -> StoreResult<Vec<serde_json::Value>> {
        let rows = sqlx::query(
            "SELECT archive_id, before_at, from_id, to_id, row_count, checksum, first_prev_hash, \
             last_entry_hash, created_at, created_by FROM audit_archives \
             ORDER BY created_at DESC, archive_id DESC",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut archives = Vec::with_capacity(rows.len());
        for row in &rows {
            archives.push(serde_json::json!({
                "archive_id": read_text(row, "archive_id")?,
                "before_at": read_text(row, "before_at")?,
                "from_id": row.try_get::<i64, _>("from_id")?,
                "to_id": row.try_get::<i64, _>("to_id")?,
                "row_count": row.try_get::<i64, _>("row_count")?,
                "checksum": read_text(row, "checksum")?,
                "first_prev_hash": read_text(row, "first_prev_hash")?,
                "last_entry_hash": read_text(row, "last_entry_hash")?,
                "created_at": read_text(row, "created_at")?,
                "created_by": read_text(row, "created_by")?,
            }));
        }
        Ok(archives)
    }

    /// 取某个归档的日志行（导出用）。
    pub async fn archive_audit_rows(
        &self,
        archive_id: &str,
    ) -> StoreResult<Vec<serde_json::Value>> {
        let rows = sqlx::query(
            "SELECT id, occurred_at, subject, display_actor, action, resource_type, resource_id, \
             outcome, detail, client_ip, prev_hash, entry_hash FROM audit_archive_rows \
             WHERE archive_id = ? ORDER BY id ASC",
        )
        .bind(archive_id)
        .fetch_all(&self.pool)
        .await?;
        let mut entries = Vec::with_capacity(rows.len());
        for row in &rows {
            entries.push(serde_json::json!({
                "id": row.try_get::<i64, _>("id")?,
                "occurred_at": read_text(row, "occurred_at")?,
                "subject": read_text(row, "subject")?,
                "display_actor": read_optional_text(row, "display_actor")?,
                "action": read_text(row, "action")?,
                "resource_type": read_optional_text(row, "resource_type")?,
                "resource_id": read_optional_text(row, "resource_id")?,
                "outcome": read_text(row, "outcome")?,
                "detail": read_optional_text(row, "detail")?,
                "client_ip": read_optional_text(row, "client_ip")?,
                "prev_hash": read_text(row, "prev_hash")?,
                "entry_hash": read_text(row, "entry_hash")?,
            }));
        }
        Ok(entries)
    }

    /// docx 段 236：初始化保留策略默认行（幂等，可由 `init-schema` 重复执行）。
    pub async fn ensure_retention_policies(&self) -> StoreResult<()> {
        let now = Utc::now().to_rfc3339();
        let mut defaults: Vec<(&'static str, i64)> = COLD_TABLES
            .iter()
            .map(|table| (table.table, table.default_hot_days))
            .collect();
        defaults.push((AUDIT_LOG_TABLE, 180));
        for (table, hot_days) in defaults {
            let sql = if self.mariadb {
                "INSERT IGNORE INTO retention_policies(table_name, hot_days, enabled, updated_at, updated_by) \
                 VALUES (?, ?, 1, ?, 'system')"
            } else {
                "INSERT OR IGNORE INTO retention_policies(table_name, hot_days, enabled, updated_at, updated_by) \
                 VALUES (?, ?, 1, ?, 'system')"
            };
            sqlx::query(sql)
                .bind(table)
                .bind(hot_days)
                .bind(&now)
                .execute(&self.pool)
                .await?;
        }
        Ok(())
    }

    async fn retention_candidates(&self, table: &str, cutoff: &str) -> StoreResult<i64> {
        if table == AUDIT_LOG_TABLE {
            let count: i64 = sqlx::query(
                "SELECT COUNT(*) AS n FROM audit_logs WHERE substr(occurred_at, 1, 19) < ?",
            )
            .bind(cutoff)
            .fetch_one(&self.pool)
            .await?
            .try_get("n")?;
            return Ok(count);
        }
        let Some(spec) = cold_table(table) else {
            return Ok(0);
        };
        let sql = format!(
            "SELECT COUNT(*) AS n FROM {} WHERE substr({}, 1, 19) < ?",
            spec.table, spec.time_column
        );
        let count: i64 = sqlx::query(&sql)
            .bind(cutoff)
            .fetch_one(&self.pool)
            .await?
            .try_get("n")?;
        Ok(count)
    }

    /// 策略列表：附带总行数与「已超过热数据保留期」的候选行数，界面据此提示。
    pub async fn list_retention_policies(&self) -> StoreResult<Vec<serde_json::Value>> {
        self.ensure_retention_policies().await?;
        let rows = sqlx::query(
            "SELECT table_name, hot_days, enabled, updated_at, updated_by FROM retention_policies ORDER BY table_name",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut policies = Vec::with_capacity(rows.len());
        for row in &rows {
            let table = read_text(row, "table_name")?;
            let hot_days: i64 = row.try_get("hot_days")?;
            let cutoff = cold_cutoff(hot_days);
            let total_rows = if table == AUDIT_LOG_TABLE {
                let count: i64 = sqlx::query("SELECT COUNT(*) AS n FROM audit_logs")
                    .fetch_one(&self.pool)
                    .await?
                    .try_get("n")?;
                count
            } else if let Some(spec) = cold_table(&table) {
                let sql = format!("SELECT COUNT(*) AS n FROM {}", spec.table);
                let count: i64 = sqlx::query(&sql).fetch_one(&self.pool).await?.try_get("n")?;
                count
            } else {
                0
            };
            let archivable_rows = self.retention_candidates(&table, &cutoff).await?;
            policies.push(serde_json::json!({
                "table_name": table,
                "hot_days": hot_days,
                "enabled": row.try_get::<i64, _>("enabled")? != 0,
                "updated_at": read_text(row, "updated_at")?,
                "updated_by": read_text(row, "updated_by")?,
                "cutoff_at": cutoff,
                "total_rows": total_rows,
                "archivable_rows": archivable_rows,
            }));
        }
        Ok(policies)
    }

    /// 保存单张表的保留策略（热数据保留天数与是否启用）。
    pub async fn update_retention_policy(
        &self,
        table_name: &str,
        hot_days: i64,
        enabled: bool,
        updated_by: &str,
    ) -> StoreResult<serde_json::Value> {
        if table_name != AUDIT_LOG_TABLE && cold_table(table_name).is_none() {
            return Err(StoreError::Message(format!("不支持归档的表: {table_name}")));
        }
        self.ensure_retention_policies().await?;
        let now = Utc::now().to_rfc3339();
        let enabled_int = i64::from(enabled);
        let sql = if self.mariadb {
            "INSERT INTO retention_policies(table_name, hot_days, enabled, updated_at, updated_by) \
             VALUES (?, ?, ?, ?, ?) ON DUPLICATE KEY UPDATE hot_days = VALUES(hot_days), \
             enabled = VALUES(enabled), updated_at = VALUES(updated_at), updated_by = VALUES(updated_by)"
        } else {
            "INSERT INTO retention_policies(table_name, hot_days, enabled, updated_at, updated_by) \
             VALUES (?, ?, ?, ?, ?) ON CONFLICT(table_name) DO UPDATE SET hot_days = excluded.hot_days, \
             enabled = excluded.enabled, updated_at = excluded.updated_at, updated_by = excluded.updated_by"
        };
        sqlx::query(sql)
            .bind(table_name)
            .bind(hot_days)
            .bind(enabled_int)
            .bind(&now)
            .bind(updated_by)
            .execute(&self.pool)
            .await?;
        let cutoff = cold_cutoff(hot_days);
        Ok(serde_json::json!({
            "table_name": table_name,
            "hot_days": hot_days,
            "enabled": enabled,
            "updated_at": now,
            "updated_by": updated_by,
            "cutoff_at": cutoff,
            "archivable_rows": self.retention_candidates(table_name, &cutoff).await?,
        }))
    }

    /// docx 段 236：按策略把超过热数据保留期的行搬进 `cold_archives` 再从在线表删除。
    ///
    /// `dry_run=true` 只统计候选行，不动数据；真正的搬迁在同一个事务里完成，
    /// 归档快照失败就不会删任何一行。
    pub async fn run_cold_retention(
        &self,
        dry_run: bool,
        created_by: &str,
    ) -> StoreResult<serde_json::Value> {
        self.ensure_retention_policies().await?;
        let policies = sqlx::query(
            "SELECT table_name, hot_days FROM retention_policies WHERE enabled <> 0 ORDER BY table_name",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut results = Vec::with_capacity(policies.len());
        let mut archived_total = 0i64;
        for policy in &policies {
            let table = read_text(policy, "table_name")?;
            let hot_days: i64 = policy.try_get("hot_days")?;
            let cutoff = cold_cutoff(hot_days);
            let candidates = self.retention_candidates(&table, &cutoff).await?;
            if table == AUDIT_LOG_TABLE {
                if dry_run || candidates == 0 {
                    results.push(serde_json::json!({
                        "table_name": table,
                        "hot_days": hot_days,
                        "cutoff_at": cutoff,
                        "candidates": candidates,
                        "archived": 0,
                        "dry_run": dry_run,
                        "handler": "audit_chain",
                    }));
                    continue;
                }
                let outcome = self.archive_audit_logs(&cutoff, created_by).await?;
                let archived = outcome["archived"].as_i64().unwrap_or(0);
                archived_total += archived;
                results.push(serde_json::json!({
                    "table_name": table,
                    "hot_days": hot_days,
                    "cutoff_at": cutoff,
                    "candidates": candidates,
                    "archived": archived,
                    "dry_run": false,
                    "handler": "audit_chain",
                    "archive_id": outcome["archive_id"].clone(),
                    "checksum": outcome["checksum"].clone(),
                }));
                continue;
            }
            let Some(spec) = cold_table(&table) else {
                results.push(serde_json::json!({
                    "table_name": table,
                    "hot_days": hot_days,
                    "cutoff_at": cutoff,
                    "candidates": candidates,
                    "archived": 0,
                    "dry_run": dry_run,
                    "handler": "unsupported",
                }));
                continue;
            };
            if dry_run || candidates == 0 {
                results.push(serde_json::json!({
                    "table_name": table,
                    "hot_days": hot_days,
                    "cutoff_at": cutoff,
                    "candidates": candidates,
                    "archived": 0,
                    "dry_run": dry_run,
                    "handler": "cold_archive",
                }));
                continue;
            }
            let batch = candidates.min(COLD_ARCHIVE_BATCH);
            let select_sql = cold_select_sql(spec);
            let rows = sqlx::query(&select_sql)
                .bind(&cutoff)
                .bind(batch)
                .fetch_all(&self.pool)
                .await?;
            let mut json_rows: Vec<String> = Vec::with_capacity(rows.len());
            for row in &rows {
                json_rows.push(read_text(row, "row_json")?);
            }
            let id_sql = format!(
                "SELECT {} AS id FROM {} WHERE substr({}, 1, 19) < ? ORDER BY {}, {} ASC LIMIT ?",
                spec.id_column, spec.table, spec.time_column, spec.time_column, spec.id_column
            );
            let id_rows = sqlx::query(&id_sql)
                .bind(&cutoff)
                .bind(batch)
                .fetch_all(&self.pool)
                .await?;
            if id_rows.len() != json_rows.len() {
                return Err(StoreError::Message(format!(
                    "归档行数与主键数不一致: {} vs {}",
                    json_rows.len(),
                    id_rows.len()
                )));
            }
            // 文本主键才按字符串读；整数主键表直接绑 i64，避免 BIGINT 被当文本解码。
            let ids: Vec<String> = if spec.id_is_int {
                Vec::new()
            } else {
                id_rows
                    .iter()
                    .map(|row| read_text(row, "id").map_err(StoreError::from))
                    .collect::<StoreResult<Vec<String>>>()?
            };
            let payload = format!("[{}]", json_rows.join(","));
            let checksum = sha256_hex(payload.as_bytes());
            let archive_id = Uuid::new_v4().to_string();
            let created_at = Utc::now().to_rfc3339();
            let row_count = json_rows.len() as i64;
            let placeholders = vec!["?"; ids.len()].join(", ");
            let delete_sql = format!(
                "DELETE FROM {} WHERE {} IN ({})",
                spec.table, spec.id_column, placeholders
            );
            let mut tx = self.pool.begin().await?;
            sqlx::query(
                "INSERT INTO cold_archives(archive_id, table_name, cutoff_at, row_count, checksum, payload, created_at, created_by) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(&archive_id)
            .bind(spec.table)
            .bind(&cutoff)
            .bind(row_count)
            .bind(&checksum)
            .bind(&payload)
            .bind(&created_at)
            .bind(created_by)
            .execute(&mut *tx)
            .await?;
            let mut delete = sqlx::query(&delete_sql);
            if spec.id_is_int {
                for row in &id_rows {
                    delete = delete.bind(row.try_get::<i64, _>("id")?);
                }
            } else {
                for id in &ids {
                    delete = delete.bind(id.clone());
                }
            }
            delete.execute(&mut *tx).await?;
            tx.commit().await?;
            archived_total += row_count;
            results.push(serde_json::json!({
                "table_name": table,
                "hot_days": hot_days,
                "cutoff_at": cutoff,
                "candidates": candidates,
                "archived": row_count,
                "dry_run": false,
                "handler": "cold_archive",
                "archive_id": archive_id,
                "checksum": checksum,
            }));
        }
        Ok(serde_json::json!({
            "dry_run": dry_run,
            "tables": results,
            "archived_total": archived_total,
            "batch_limit": COLD_ARCHIVE_BATCH,
            "caliber": "只归档超过热数据保留期的行；归档快照与删除在同一事务里完成，快照写入失败则不删任何行。单表单次最多搬 500 行，剩余行等下一次任务继续。",
        }))
    }

    /// 冷归档列表（不含快照正文）。
    pub async fn list_cold_archives(
        &self,
        limit: i64,
        offset: i64,
    ) -> StoreResult<Page<serde_json::Value>> {
        let total: i64 = sqlx::query("SELECT COUNT(*) AS n FROM cold_archives")
            .fetch_one(&self.pool)
            .await?
            .try_get("n")?;
        let rows = sqlx::query(
            "SELECT c.archive_id, c.table_name, c.cutoff_at, c.row_count, c.checksum, c.created_at, \
             c.created_by, \
             (SELECT MAX(r.created_at) FROM cold_archive_restores r WHERE r.archive_id = c.archive_id) AS restored_at, \
             (SELECT r.created_by FROM cold_archive_restores r WHERE r.archive_id = c.archive_id \
              ORDER BY r.created_at DESC, r.restore_id DESC LIMIT 1) AS restored_by, \
             (SELECT SUM(r.restored) FROM cold_archive_restores r WHERE r.archive_id = c.archive_id) AS restored_rows \
             FROM cold_archives c ORDER BY c.created_at DESC, c.archive_id DESC LIMIT ? OFFSET ?",
        )
        .bind(limit)
        .bind(offset)
        .fetch_all(&self.pool)
        .await?;
        let mut records = Vec::with_capacity(rows.len());
        for row in &rows {
            records.push(serde_json::json!({
                "archive_id": read_text(row, "archive_id")?,
                "table_name": read_text(row, "table_name")?,
                "cutoff_at": read_text(row, "cutoff_at")?,
                "row_count": row.try_get::<i64, _>("row_count")?,
                "checksum": read_text(row, "checksum")?,
                "created_at": read_text(row, "created_at")?,
                "created_by": read_text(row, "created_by")?,
                "restored_at": read_optional_text(row, "restored_at")?,
                "restored_by": read_optional_text(row, "restored_by")?,
                "restored_rows": row.try_get::<Option<i64>, _>("restored_rows")?,
            }));
        }
        Ok(Page {
            records,
            total,
            limit,
            offset,
        })
    }

    /// 冷归档回灌记录（docx 段 236 冷热分离的回程：谁在什么时候把哪批冷数据搬回在线表）。
    pub async fn list_cold_archive_restores(
        &self,
        limit: i64,
        offset: i64,
    ) -> StoreResult<Page<serde_json::Value>> {
        let total: i64 = sqlx::query("SELECT COUNT(*) AS n FROM cold_archive_restores")
            .fetch_one(&self.pool)
            .await?
            .try_get("n")?;
        let rows = sqlx::query(
            "SELECT restore_id, archive_id, table_name, row_count, restored, skipped, checksum, \
             created_at, created_by FROM cold_archive_restores \
             ORDER BY created_at DESC, restore_id DESC LIMIT ? OFFSET ?",
        )
        .bind(limit)
        .bind(offset)
        .fetch_all(&self.pool)
        .await?;
        let mut records = Vec::with_capacity(rows.len());
        for row in &rows {
            records.push(serde_json::json!({
                "restore_id": read_text(row, "restore_id")?,
                "archive_id": read_text(row, "archive_id")?,
                "table_name": read_text(row, "table_name")?,
                "row_count": row.try_get::<i64, _>("row_count")?,
                "restored": row.try_get::<i64, _>("restored")?,
                "skipped": row.try_get::<i64, _>("skipped")?,
                "checksum": read_text(row, "checksum")?,
                "created_at": read_text(row, "created_at")?,
                "created_by": read_text(row, "created_by")?,
            }));
        }
        Ok(Page {
            records,
            total,
            limit,
            offset,
        })
    }

    /// 把某个冷归档快照按主键回灌回在线表。
    ///
    /// 只回灌通用冷归档（`handler: cold_archive`）；审计日志归档带固化链，
    /// 回灌会破坏链序，因此明确拒绝。回灌按主键幂等：在线表已存在的行跳过，
    /// 重复回灌不会产生重复行，`skipped` 如实记录跳过条数。
    pub async fn restore_cold_archive(
        &self,
        archive_id: &str,
        created_by: &str,
    ) -> StoreResult<serde_json::Value> {
        let row = sqlx::query(
            "SELECT archive_id, table_name, row_count, checksum, payload FROM cold_archives \
             WHERE archive_id = ?",
        )
        .bind(archive_id)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Err(StoreError::Message(format!("冷归档不存在: {archive_id}")));
        };
        let table = read_text(&row, "table_name")?;
        if table == AUDIT_LOG_TABLE {
            return Err(StoreError::Message(
                "审计日志归档带固化链，回灌会破坏链序；审计归档请走审计归档接口".to_string(),
            ));
        }
        let spec = cold_table(&table)
            .ok_or_else(|| StoreError::Message(format!("不支持回灌的表: {table}")))?;
        let payload = read_text(&row, "payload")?;
        let stored_checksum = read_text(&row, "checksum")?;
        let checksum = sha256_hex(payload.as_bytes());
        if checksum != stored_checksum {
            return Err(StoreError::Message(
                "归档快照校验和不匹配，拒绝回灌".to_string(),
            ));
        }
        let rows: Vec<serde_json::Value> = serde_json::from_str(&payload)
            .map_err(|error| StoreError::Message(format!("归档快照解析失败: {error}")))?;
        let row_count: i64 = row.try_get("row_count")?;
        let columns: Vec<&'static str> = spec.columns.iter().map(|(key, _)| *key).collect();
        let insert_sql = format!(
            "INSERT {} INTO {}({}) VALUES ({})",
            if self.mariadb { "IGNORE" } else { "OR IGNORE" },
            spec.table,
            columns.join(", "),
            vec!["?"; columns.len()].join(", ")
        );
        let restore_id = Uuid::new_v4().to_string();
        let created_at = Utc::now().to_rfc3339();
        let mut tx = self.pool.begin().await?;
        let mut restored = 0i64;
        for item in &rows {
            let Some(object) = item.as_object() else {
                continue;
            };
            let mut query = sqlx::query(&insert_sql);
            for column in &columns {
                let value = object.get(*column);
                match value {
                    None | Some(serde_json::Value::Null) => {
                        // 空值统一按文本绑 NULL：Any 驱动不接受 `Option<()>`。
                        query = query.bind(Option::<String>::None);
                    }
                    Some(serde_json::Value::String(text)) => {
                        query = query.bind(text.clone());
                    }
                    Some(other) => {
                        // 数字/布尔按文本绑，交给列类型亲和性转换（SQLite 与 MariaDB 都会转）。
                        query = query.bind(other.to_string());
                    }
                }
            }
            restored += query.execute(&mut *tx).await?.rows_affected() as i64;
        }
        let skipped = rows.len() as i64 - restored;
        sqlx::query(
            "INSERT INTO cold_archive_restores(restore_id, archive_id, table_name, row_count, \
             restored, skipped, checksum, created_at, created_by) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&restore_id)
        .bind(archive_id)
        .bind(&table)
        .bind(row_count)
        .bind(restored)
        .bind(skipped)
        .bind(&checksum)
        .bind(&created_at)
        .bind(created_by)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(serde_json::json!({
            "restore_id": restore_id,
            "archive_id": archive_id,
            "table_name": table,
            "row_count": row_count,
            "snapshot_rows": rows.len() as i64,
            "restored": restored,
            "skipped": skipped,
            "checksum": checksum,
            "created_at": created_at,
            "created_by": created_by,
            "caliber": "回灌按主键幂等：在线表已存在的行跳过，不会产生重复行；回灌只搬数据，不改归档快照本身，因此同一归档可以多次回灌。审计日志归档带固化链，不支持回灌。",
        }))
    }

    /// 取某个冷归档的快照（导出行数据用）。
    pub async fn cold_archive_payload(
        &self,
        archive_id: &str,
    ) -> StoreResult<Option<serde_json::Value>> {
        let row = sqlx::query(
            "SELECT archive_id, table_name, cutoff_at, row_count, checksum, payload, created_at, \
             created_by FROM cold_archives WHERE archive_id = ?",
        )
        .bind(archive_id)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let payload = read_text(&row, "payload")?;
        let rows: serde_json::Value = serde_json::from_str(&payload).unwrap_or_else(|_| {
            serde_json::Value::Array(Vec::new())
        });
        Ok(Some(serde_json::json!({
            "archive_id": read_text(&row, "archive_id")?,
            "table_name": read_text(&row, "table_name")?,
            "cutoff_at": read_text(&row, "cutoff_at")?,
            "row_count": row.try_get::<i64, _>("row_count")?,
            "checksum": read_text(&row, "checksum")?,
            "created_at": read_text(&row, "created_at")?,
            "created_by": read_text(&row, "created_by")?,
            "rows": rows,
        })))
    }

    /// 健康视图用：冷归档条数与最近一次归档时刻。
    pub async fn retention_summary(&self) -> StoreResult<serde_json::Value> {
        let total: i64 = sqlx::query("SELECT COUNT(*) AS n FROM cold_archives")
            .fetch_one(&self.pool)
            .await?
            .try_get("n")?;
        let latest: Option<String> =
            sqlx::query("SELECT MAX(created_at) AS t FROM cold_archives")
                .fetch_one(&self.pool)
                .await?
                .try_get("t")?;
        let enabled: i64 = sqlx::query("SELECT COUNT(*) AS n FROM retention_policies WHERE enabled <> 0")
            .fetch_one(&self.pool)
            .await?
            .try_get("n")?;
        Ok(serde_json::json!({
            "cold_archives": total,
            "last_archived_at": latest,
            "enabled_tables": enabled,
            "available": true,
        }))
    }

    /// docx 817 段 238：主备切换的就绪检查（单机模式下只读披露缺口）。
    ///
    /// 段 238 原文写的是「后期支持主备切换」；轮 59 起用数据库单行租约把「谁是主」
    /// 做成真实可切换的能力（`ha_status_with` 带上运行态），单机模式下仍如实披露缺口。
    pub async fn ha_status(&self) -> StoreResult<serde_json::Value> {
        self.ha_status_with("single", "unknown", "primary", 0, None).await
    }

    /// 带运行态的主备检查：`mode` 是 `single` / `lease`，`role` 是 `primary` / `standby`。
    ///
    /// 前置条件逐条判定：租约模式下「多实例协调」和「切换手册与演练」由真实实现与文档补齐，
    /// 数据库复制与客户端地址切换仍如实标为缺口——只移交「谁是主」，不假装做了复制与 VIP。
    pub async fn ha_status_with(
        &self,
        mode: &str,
        node_id: &str,
        role: &str,
        ttl_ms: i64,
        lease: Option<&HaLease>,
    ) -> StoreResult<serde_json::Value> {
        let engine = if self.mariadb { "mariadb" } else { "sqlite" };
        let shared_storage = self.mariadb;
        let lease_mode = mode == "lease";
        let now = ha::current_time_ms();
        let lease_available = lease.is_some();
        let holder_text = match lease.and_then(|value| value.holder_node.as_deref()) {
            Some(node) => format!("当前持有者 {node}，纪元 {}", lease.map(|v| v.epoch).unwrap_or(0)),
            None => "当前无人持有租约".to_string(),
        };
        let prerequisites = serde_json::json!([
            {
                "key": "database.engine",
                "label": "数据库引擎支持多实例访问",
                "state": if shared_storage { "satisfied" } else { "unsatisfied" },
                "detail": if shared_storage {
                    "MariaDB 支持多客户端并发访问，租约表可被多个 API 实例同时读写。"
                } else {
                    "当前是 SQLite 单文件库，只能单进程访问；租约表已建好，但多实例要先迁移到 MariaDB。"
                },
            },
            {
                "key": "ha.lease",
                "label": "主备租约可读写",
                "state": if lease_available { "satisfied" } else { "unsatisfied" },
                "detail": if lease_available {
                    "ha_lease 表里的单行租约可读可写，心跳与纪元按条件 UPDATE 维护。"
                } else {
                    "未启用租约模式（FAULT_PLATFORM_HA_MODE 不是 lease），或租约表不可读写。"
                },
            },
            {
                "key": "database.replication",
                "label": "已配置主从复制",
                "state": "unknown",
                "detail": "复制状态需要数据库侧高权限查询（SHOW REPLICA STATUS），平台账号无权读取，需运维手工核对；租约只决定谁是主，不做数据复制。",
            },
            {
                "key": "service.multi_instance",
                "label": "存在可接管的第二服务实例",
                "state": if lease_mode { "satisfied" } else { "unsatisfied" },
                "detail": if lease_mode {
                    "租约模式下多实例共用同一数据库：备用实例心跳抢不到租约时保持只读待命，主机失联超过 TTL 后自动接管。"
                } else {
                    "当前按单实例部署（FaultLocation-API / FaultLocation-Ingest 各一个），没有备用实例。"
                },
            },
            {
                "key": "client.endpoint.switch",
                "label": "客户端可切换访问地址",
                "state": "unsatisfied",
                "detail": "前端与采集端写死单地址，没有 VIP / 域名 / 负载均衡层；换主后需要把地址指到新主机，这一步仍需运维操作。",
            },
            {
                "key": "health.probe",
                "label": "健康探针可用于切换判据",
                "state": "satisfied",
                "detail": "GET /api/v1/health 汇报数据库、结构版本、过载、留存、延迟与主备角色，可作为切换判据的来源。",
            },
            {
                "key": "audit.chain",
                "label": "审计固化链可在切换后继续",
                "state": "satisfied",
                "detail": "审计链按 entry_hash 串接且支持完整性校验；切换与交接都写 `ha.switchover` 审计，由新实例接着写即可保持链序。",
            },
            {
                "key": "failover.runbook",
                "label": "切换手册与演练记录",
                "state": if lease_mode { "satisfied" } else { "unsatisfied" },
                "detail": if lease_mode {
                    "自动接管（心跳超 TTL）与手动交接（POST /api/v2/ops/ha/switchover）都已实现，手册见上线 runbook 第 44 节，演练记录随该节更新。"
                } else {
                    "尚无主备切换手册与演练记录；未演练过的切换不能算能力。"
                },
            }
        ]);
        let satisfied = prerequisites
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter(|item| item.get("state").and_then(|value| value.as_str()) == Some("satisfied"))
                    .count()
            })
            .unwrap_or(0);
        let total = prerequisites.as_array().map(|items| items.len()).unwrap_or(0);
        let mut body = serde_json::json!({
            "mode": if lease_mode { "lease" } else { "single" },
            "engine": engine,
            "switchover_supported": lease_mode,
            "deferred": !lease_mode,
            "deferred_reason": if lease_mode {
                serde_json::Value::Null
            } else {
                serde_json::json!("单机模式（FAULT_PLATFORM_HA_MODE 缺省为 single）：租约能力已实现但未启用，因此仍列后期项；要启用请两台实例连同一数据库并设 FAULT_PLATFORM_HA_MODE=lease。")
            },
            "prerequisites": prerequisites,
            "satisfied": satisfied,
            "total": total,
            "available": true,
            "node_id": node_id,
            "role": role,
            "lease_ttl_ms": if lease_mode { serde_json::json!(ttl_ms) } else { serde_json::Value::Null },
            "epoch": lease.map(|value| value.epoch).unwrap_or(0),
            "holder_node": lease.and_then(|value| value.holder_node.clone()),
            "heartbeat_age_ms": lease.and_then(|value| value.heartbeat_age_ms(now)),
            "lease": lease.map(|value| value.to_json(now)),
            "caliber": if lease_mode {
                "就绪检查逐条列出主备切换的前置条件与实际状态：satisfied 有真实依据，unsatisfied 是当前明确缺失，unknown 是平台账号无法判定（例如数据库复制状态）。租约模式已提供自动接管与手动交接，但数据库复制与客户端地址切换不在平台账号权限内。"
            } else {
                "就绪检查逐条列出主备切换的前置条件与实际状态：satisfied 有真实依据，unsatisfied 是当前明确缺失，unknown 是平台账号无法判定（例如数据库复制状态）。当前为单机模式，切换能力未启用。"
            },
        });
        if let Some(object) = body.as_object_mut() {
            object.insert("lease_detail".into(), serde_json::json!(holder_text));
        }
        Ok(body)
    }

    /// 仅供契约测试证明「篡改可被发现」；生产代码不调用。
    #[doc(hidden)]
    pub async fn tamper_audit_detail(&self, id: i64, detail: &str) -> StoreResult<()> {
        sqlx::query("UPDATE audit_logs SET detail = ? WHERE id = ?")
            .bind(detail)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn list_audit(&self, limit: i64) -> StoreResult<Vec<serde_json::Value>> {
        let rows = sqlx::query("SELECT id, occurred_at, subject, display_actor, action, resource_type, resource_id, outcome, detail FROM audit_logs ORDER BY id DESC LIMIT ?")
            .bind(limit)
            .fetch_all(&self.pool)
            .await?;
        let mut out = Vec::new();
        for row in rows {
            out.push(serde_json::json!({
                "id": row.try_get::<i64, _>("id")?,
                "occurred_at": read_text(&row, "occurred_at")?,
                "subject": read_text(&row, "subject")?,
                "display_actor": read_optional_text(&row, "display_actor")?,
                "action": read_text(&row, "action")?,
                "resource_type": read_optional_text(&row, "resource_type")?,
                "resource_id": read_optional_text(&row, "resource_id")?,
                "outcome": read_text(&row, "outcome")?,
                "detail": read_optional_text(&row, "detail")?,
            }));
        }
        Ok(out)
    }

    pub async fn enqueue_notification(
        &self,
        target: &str,
        payload: &str,
        channel: &str,
    ) -> StoreResult<i64> {
        // 主键必须在同一条连接上取：`last_insert_rowid()`/`LAST_INSERT_ID()` 都是连接级的，
        // 连接池会把第二次查询派给别的连接，导致拿到 0 或别的行主键。
        let mut conn = self.pool.acquire().await?;
        sqlx::query(
            "INSERT INTO notifications(target, payload, status, attempt, channel) \
             VALUES (?, ?, 'pending', 0, ?)",
        )
            .bind(target)
            .bind(payload)
            .bind(channel)
            .execute(&mut *conn)
            .await?;
        let id: i64 = sqlx::query(if self.mariadb {
            "SELECT LAST_INSERT_ID() AS id"
        } else {
            "SELECT last_insert_rowid() AS id"
        })
        .fetch_one(&mut *conn)
        .await?
        .try_get("id")?;
        Ok(id)
    }

    /// 真实推送积压：(待发送, 死信) 条数。health.backpressure 用，禁止再写死 0。
    pub async fn notification_backpressure(&self) -> StoreResult<(i64, i64)> {
        let pending: i64 =
            sqlx::query("SELECT COUNT(*) AS n FROM notifications WHERE status = 'pending'")
                .fetch_one(&self.pool)
                .await?
                .try_get("n")?;
        let dead: i64 = sqlx::query("SELECT COUNT(*) AS n FROM notifications WHERE status = 'failed'")
            .fetch_one(&self.pool)
            .await?
            .try_get("n")?;
        Ok((pending, dead))
    }

    /// 推送队列分页（docx §4.7 段 111 离线缓存补发）；`status` 为空表示不过滤。
    pub async fn list_notifications(
        &self,
        status: Option<&str>,
        limit: i64,
        offset: i64,
    ) -> StoreResult<(Vec<NotificationRecord>, i64)> {
        let (rows, total) = match status {
            Some(status) => {
                let total: i64 =
                    sqlx::query("SELECT COUNT(*) AS n FROM notifications WHERE status = ?")
                        .bind(status)
                        .fetch_one(&self.pool)
                        .await?
                        .try_get("n")?;
                let rows = sqlx::query(
                    "SELECT id, target, payload, status, attempt, last_error, channel FROM notifications \
                     WHERE status = ? ORDER BY id DESC LIMIT ? OFFSET ?",
                )
                .bind(status)
                .bind(limit)
                .bind(offset)
                .fetch_all(&self.pool)
                .await?;
                (rows, total)
            }
            None => {
                let total: i64 = sqlx::query("SELECT COUNT(*) AS n FROM notifications")
                    .fetch_one(&self.pool)
                    .await?
                    .try_get("n")?;
                let rows = sqlx::query(
                    "SELECT id, target, payload, status, attempt, last_error, channel FROM notifications \
                     ORDER BY id DESC LIMIT ? OFFSET ?",
                )
                .bind(limit)
                .bind(offset)
                .fetch_all(&self.pool)
                .await?;
                (rows, total)
            }
        };
        let mut records = Vec::with_capacity(rows.len());
        for row in rows {
            records.push(NotificationRecord {
                id: row.try_get("id")?,
                target: read_text(&row, "target")?,
                payload: read_text(&row, "payload")?,
                status: read_text(&row, "status")?,
                attempt: row.try_get("attempt")?,
                last_error: read_optional_text(&row, "last_error")?,
                channel: read_text(&row, "channel").unwrap_or_else(|_| "web_http".to_string()),
            });
        }
        Ok((records, total))
    }

    /// 待补发的推送（按入队顺序，旧的先发）。
    pub async fn pending_notifications(&self, limit: i64) -> StoreResult<Vec<NotificationRecord>> {
        let rows = sqlx::query(
            "SELECT id, target, payload, status, attempt, last_error, channel FROM notifications \
             WHERE status = 'pending' ORDER BY id ASC LIMIT ?",
        )
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        let mut records = Vec::with_capacity(rows.len());
        for row in rows {
            records.push(NotificationRecord {
                id: row.try_get("id")?,
                target: read_text(&row, "target")?,
                payload: read_text(&row, "payload")?,
                status: read_text(&row, "status")?,
                attempt: row.try_get("attempt")?,
                last_error: read_optional_text(&row, "last_error")?,
                channel: read_text(&row, "channel").unwrap_or_else(|_| "web_http".to_string()),
            });
        }
        Ok(records)
    }

    /// 队列计数：待发送 / 已发送 / 死信 / 累计尝试次数。
    pub async fn notification_stats(&self) -> StoreResult<(i64, i64, i64, i64)> {
        let rows = sqlx::query(
            "SELECT status, COUNT(*) AS n, COALESCE(SUM(attempt), 0) AS tries FROM notifications \
             GROUP BY status",
        )
        .fetch_all(&self.pool)
        .await?;
        let (mut pending, mut sent, mut failed, mut tries) = (0_i64, 0_i64, 0_i64, 0_i64);
        for row in rows {
            let status = read_text(&row, "status")?;
            let count: i64 = row.try_get("n")?;
            let attempts: i64 = row.try_get("tries")?;
            tries += attempts;
            match status.as_str() {
                "sent" => sent += count,
                "failed" => failed += count,
                _ => pending += count,
            }
        }
        Ok((pending, sent, failed, tries))
    }

    /// 标记一条推送已送达。
    pub async fn mark_notification_sent(&self, id: i64) -> StoreResult<bool> {
        let result = sqlx::query(
            "UPDATE notifications SET status = 'sent', last_error = NULL WHERE id = ?",
        )
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    /// 记录一次投递失败：尝试次数 +1，达到上限转死信，否则留在队列等待补发。
    pub async fn mark_notification_failed(
        &self,
        id: i64,
        error: &str,
        max_attempts: i64,
    ) -> StoreResult<bool> {
        let result = sqlx::query(
            "UPDATE notifications SET attempt = attempt + 1, \
             status = CASE WHEN attempt + 1 >= ? THEN 'failed' ELSE 'pending' END, \
             last_error = ? WHERE id = ?",
        )
        .bind(max_attempts)
        .bind(error)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    /// 死信重新入队（人工确认后补发）。
    pub async fn rearm_notification(&self, id: i64) -> StoreResult<bool> {
        let result = sqlx::query(
            "UPDATE notifications SET status = 'pending', attempt = 0, last_error = NULL \
             WHERE id = ? AND status = 'failed'",
        )
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    /// 杆塔台账：按线路读取，按距 A 端距离升序。
    pub async fn list_towers(&self, line_id: &str) -> StoreResult<Vec<serde_json::Value>> {
        let sql = format!("SELECT {TOWER_COLUMNS} FROM line_towers WHERE line_id = ? ORDER BY distance_km ASC, tower_no ASC");
        let rows = sqlx::query(&sql)
            .bind(line_id)
            .fetch_all(&self.pool)
            .await?;
        rows.iter().map(map_tower).collect()
    }

    /// 整线覆盖式写入杆塔台账（先删后插，单事务），返回写入条数。
    pub async fn replace_towers(
        &self,
        line_id: &str,
        towers: &[TowerInput],
    ) -> StoreResult<i64> {
        let now = chrono::Utc::now().to_rfc3339();
        let mut tx = self.pool.begin().await?;
        sqlx::query("DELETE FROM line_towers WHERE line_id = ?")
            .bind(line_id)
            .execute(&mut *tx)
            .await?;
        for tower in towers {
            sqlx::query(
                "INSERT INTO line_towers(line_id, tower_no, name, distance_km, updated_at) \
                 VALUES (?, ?, ?, ?, ?)",
            )
            .bind(line_id)
            .bind(tower.tower_no)
            .bind(&tower.name)
            .bind(tower.distance_km)
            .bind(&now)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(towers.len() as i64)
    }

    pub async fn delete_tower(&self, line_id: &str, tower_no: i64) -> StoreResult<bool> {
        let result = sqlx::query("DELETE FROM line_towers WHERE line_id = ? AND tower_no = ?")
            .bind(line_id)
            .bind(tower_no)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }

    /// 记录诊断落点所在杆塔区间（失败时不影响主流程，调用方自行忽略错误）。
    pub async fn save_fault_span(&self, span: &serde_json::Value) -> StoreResult<()> {
        let record_id = span
            .get("record_id")
            .and_then(|value| value.as_str())
            .unwrap_or_default()
            .to_string();
        if record_id.is_empty() {
            return Ok(());
        }
        let now = chrono::Utc::now().to_rfc3339();
        let sql = if self.mariadb {
            "REPLACE INTO fault_spans(record_id, line_id, from_tower, to_tower, from_distance_km, \
             to_distance_km, offset_km, span_km, label, computed_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"
        } else {
            "INSERT INTO fault_spans(record_id, line_id, from_tower, to_tower, from_distance_km, \
             to_distance_km, offset_km, span_km, label, computed_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT(record_id) DO UPDATE SET line_id = excluded.line_id, \
             from_tower = excluded.from_tower, to_tower = excluded.to_tower, \
             from_distance_km = excluded.from_distance_km, to_distance_km = excluded.to_distance_km, \
             offset_km = excluded.offset_km, span_km = excluded.span_km, label = excluded.label, \
             computed_at = excluded.computed_at"
        };
        sqlx::query(sql)
            .bind(&record_id)
            .bind(span.get("line_id").and_then(|value| value.as_str()).unwrap_or_default())
            .bind(span.get("from_tower").and_then(|value| value.as_i64()))
            .bind(span.get("to_tower").and_then(|value| value.as_i64()))
            .bind(span.get("from_distance_km").and_then(|value| value.as_f64()))
            .bind(span.get("to_distance_km").and_then(|value| value.as_f64()))
            .bind(span.get("offset_km").and_then(|value| value.as_f64()))
            .bind(span.get("span_km").and_then(|value| value.as_f64()))
            .bind(span.get("label").and_then(|value| value.as_str()).unwrap_or_default())
            .bind(&now)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn fault_span(&self, record_id: &str) -> StoreResult<Option<serde_json::Value>> {
        let row = sqlx::query(
            "SELECT record_id, line_id, from_tower, to_tower, from_distance_km, to_distance_km, \
             offset_km, span_km, label, computed_at FROM fault_spans WHERE record_id = ?",
        )
        .bind(record_id)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        Ok(Some(serde_json::json!({
            "record_id": read_text(&row, "record_id")?,
            "line_id": read_text(&row, "line_id")?,
            "from_tower": row.try_get::<Option<i64>, _>("from_tower")?,
            "to_tower": row.try_get::<Option<i64>, _>("to_tower")?,
            "from_distance_km": read_optional_f64(&row, "from_distance_km"),
            "to_distance_km": read_optional_f64(&row, "to_distance_km"),
            "offset_km": read_optional_f64(&row, "offset_km"),
            "span_km": read_optional_f64(&row, "span_km"),
            "label": read_text(&row, "label")?,
            "computed_at": read_text(&row, "computed_at")?,
        })))
    }

    /// 记录故障类型判定结果（由规则或调用方给出），供故障详情回读判定依据。
    pub async fn save_fault_type_judgement(
        &self,
        record_id: &str,
        code: &str,
        label: &str,
        source: &str,
        confidence: f64,
        evidence: &[String],
    ) -> StoreResult<()> {
        if record_id.is_empty() {
            return Ok(());
        }
        let now = chrono::Utc::now().to_rfc3339();
        let evidence_json = serde_json::to_string(evidence).unwrap_or_else(|_| "[]".to_string());
        let sql = if self.mariadb {
            "REPLACE INTO fault_type_judgements(record_id, label, code, source, confidence, \
             evidence_json, created_at) VALUES (?, ?, ?, ?, ?, ?, ?)"
        } else {
            "INSERT INTO fault_type_judgements(record_id, label, code, source, confidence, \
             evidence_json, created_at) VALUES (?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT(record_id) DO UPDATE SET label = excluded.label, code = excluded.code, \
             source = excluded.source, confidence = excluded.confidence, \
             evidence_json = excluded.evidence_json, created_at = excluded.created_at"
        };
        sqlx::query(sql)
            .bind(record_id)
            .bind(label)
            .bind(code)
            .bind(source)
            .bind(confidence)
            .bind(&evidence_json)
            .bind(&now)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn fault_type_judgement(&self, record_id: &str) -> StoreResult<Option<serde_json::Value>> {
        let row = sqlx::query(
            "SELECT record_id, label, code, source, confidence, evidence_json, created_at \
             FROM fault_type_judgements WHERE record_id = ?",
        )
        .bind(record_id)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let raw_evidence = read_text(&row, "evidence_json")?;
        let evidence: Vec<String> = serde_json::from_str(&raw_evidence).unwrap_or_default();
        Ok(Some(serde_json::json!({
            "record_id": read_text(&row, "record_id")?,
            "label": read_text(&row, "label")?,
            "code": read_text(&row, "code")?,
            "source": read_text(&row, "source")?,
            "confidence": read_optional_f64(&row, "confidence"),
            "evidence": evidence,
            "created_at": read_text(&row, "created_at")?,
        })))
    }

    /// 新建计算批次（记录时间窗、总数与创建人），随后逐线路写入明细。
    // 批次头字段多且都是标量，拆结构体反而让调用侧更啰嗦，这里按既有 append_audit 的口径放行。
    #[allow(clippy::too_many_arguments)]
    pub async fn insert_compute_batch(
        &self,
        batch_id: &str,
        window_ms: i64,
        status: &str,
        total: i64,
        ready: i64,
        paused: i64,
        created_by: &str,
        created_at: &str,
    ) -> StoreResult<()> {
        sqlx::query(
            "INSERT INTO compute_batches(batch_id, window_ms, status, total, ready, paused, created_by, created_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(batch_id)
        .bind(window_ms)
        .bind(status)
        .bind(total)
        .bind(ready)
        .bind(paused)
        .bind(created_by)
        .bind(created_at)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// 写入单条线路判定：`ready` 可计算、`paused` 暂停并隔离，`reason` 记录缺口。
    // 明细字段同样都是标量，与 insert_compute_batch 同口径。
    #[allow(clippy::too_many_arguments)]
    pub async fn insert_compute_batch_item(
        &self,
        batch_id: &str,
        line_id: &str,
        line_name: Option<&str>,
        packet_id: Option<&str>,
        wave_count: i64,
        status: &str,
        reason: Option<&str>,
        message: Option<&str>,
    ) -> StoreResult<()> {
        sqlx::query(
            "INSERT INTO compute_batch_items(batch_id, line_id, line_name, packet_id, wave_count, status, reason, message) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(batch_id)
        .bind(line_id)
        .bind(line_name)
        .bind(packet_id)
        .bind(wave_count)
        .bind(status)
        .bind(reason)
        .bind(message)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn finish_compute_batch(
        &self,
        batch_id: &str,
        status: &str,
        ready: i64,
        paused: i64,
        finished_at: &str,
    ) -> StoreResult<()> {
        sqlx::query(
            "UPDATE compute_batches SET status = ?, ready = ?, paused = ?, finished_at = ? WHERE batch_id = ?",
        )
        .bind(status)
        .bind(ready)
        .bind(paused)
        .bind(finished_at)
        .bind(batch_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// docx 段 234：批次跑完诊断后回写开关与成功/失败计数。
    pub async fn update_compute_batch_diagnosis(
        &self,
        batch_id: &str,
        diagnose: bool,
        diagnosed: i64,
        diagnosis_failed: i64,
    ) -> StoreResult<()> {
        sqlx::query(
            "UPDATE compute_batches SET diagnose = ?, diagnosed = ?, diagnosis_failed = ? WHERE batch_id = ?",
        )
        .bind(if diagnose { 1 } else { 0 })
        .bind(diagnosed)
        .bind(diagnosis_failed)
        .bind(batch_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// docx 段 234：把单条线路的诊断结果（任务号、距离、置信度）落到批次明细。
    pub async fn set_compute_batch_item_diagnosis(
        &self,
        batch_id: &str,
        line_id: &str,
        diagnosis: &serde_json::Value,
    ) -> StoreResult<()> {
        sqlx::query("UPDATE compute_batch_items SET diagnosis = ? WHERE batch_id = ? AND line_id = ?")
            .bind(diagnosis.to_string())
            .bind(batch_id)
            .bind(line_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn list_compute_batches(
        &self,
        limit: i64,
        offset: i64,
    ) -> StoreResult<Page<serde_json::Value>> {
        let limit = limit.clamp(1, 200);
        let total: i64 = sqlx::query("SELECT COUNT(*) AS n FROM compute_batches")
            .fetch_one(&self.pool)
            .await?
            .try_get("n")?;
        let rows = sqlx::query(
            "SELECT batch_id, window_ms, status, total, ready, paused, diagnose, diagnosed, diagnosis_failed, \
             created_by, created_at, finished_at FROM compute_batches \
             ORDER BY created_at DESC, batch_id DESC LIMIT ? OFFSET ?",
        )
        .bind(limit)
        .bind(offset.max(0))
        .fetch_all(&self.pool)
        .await?;
        let mut records = Vec::with_capacity(rows.len());
        for row in &rows {
            records.push(batch_json(row, None)?);
        }
        Ok(Page {
            records,
            total,
            offset: offset.max(0),
            limit,
        })
    }

    /// 读取单个批次：返回批次头与逐线路明细（含暂停原因）。
    pub async fn get_compute_batch(&self, batch_id: &str) -> StoreResult<Option<serde_json::Value>> {
        let row = sqlx::query(
            "SELECT batch_id, window_ms, status, total, ready, paused, diagnose, diagnosed, diagnosis_failed, \
             created_by, created_at, finished_at FROM compute_batches WHERE batch_id = ?",
        )
        .bind(batch_id)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let item_rows = sqlx::query(
            "SELECT line_id, line_name, packet_id, wave_count, status, reason, message, diagnosis \
             FROM compute_batch_items WHERE batch_id = ? ORDER BY status ASC, line_id ASC",
        )
        .bind(batch_id)
        .fetch_all(&self.pool)
        .await?;
        let mut items = Vec::with_capacity(item_rows.len());
        for item in &item_rows {
            let diagnosis = read_optional_text(item, "diagnosis")?
                .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok());
            items.push(serde_json::json!({
                "line_id": read_text(item, "line_id")?,
                "line_name": read_optional_text(item, "line_name")?,
                "packet_id": read_optional_text(item, "packet_id")?,
                "wave_count": item.try_get::<i64, _>("wave_count")?,
                "status": read_text(item, "status")?,
                "reason": read_optional_text(item, "reason")?,
                "message": read_optional_text(item, "message")?,
                "diagnosis": diagnosis,
            }));
        }
        let mut value = batch_json(&row, Some("line_id"))?;
        let isolated: Vec<serde_json::Value> = items
            .iter()
            .filter(|item| item.get("status").and_then(|v| v.as_str()) == Some("paused"))
            .cloned()
            .collect();
        if let Some(object) = value.as_object_mut() {
            object.insert("items".to_string(), serde_json::Value::Array(items));
            object.insert("isolated".to_string(), serde_json::Value::Array(isolated));
        }
        Ok(Some(value))
    }

    /// 当前被隔离（暂停）的线路：取每个线路最近一次判定为 `paused` 的批次明细。
    pub async fn isolated_lines(&self) -> StoreResult<Vec<serde_json::Value>> {
        let rows = sqlx::query(
            "SELECT DISTINCT i.line_id, i.line_name, i.reason, b.batch_id, b.created_at \
             FROM compute_batch_items i JOIN compute_batches b ON b.batch_id = i.batch_id \
             WHERE i.status = 'paused' ORDER BY b.created_at DESC",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut seen: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        let mut items = Vec::new();
        for row in &rows {
            let line_id = read_text(row, "line_id")?;
            if !seen.insert(line_id.clone()) {
                continue;
            }
            items.push(serde_json::json!({
                "line_id": line_id,
                "line_name": read_optional_text(row, "line_name")?,
                "reason": read_optional_text(row, "reason")?,
                "batch_id": read_text(row, "batch_id")?,
                "created_at": read_text(row, "created_at")?,
            }));
        }
        Ok(items)
    }

    /// docx 段 228：异常数据单独留存标记，不进入正式波形表，也不打断同批其它数据。
    #[allow(clippy::too_many_arguments)]
    pub async fn quarantine_wave(
        &self,
        device_id: &str,
        packet_type: i32,
        reason: &str,
        detail: &str,
        samples: &[i32],
        sample_rate_hz: Option<f64>,
        idempotency_key: &str,
    ) -> StoreResult<String> {
        // docx 段 234：批量入库重传时同一条异常报文不能重复留存，按幂等键返回首次的留存 ID。
        if let Some(existing) = sqlx::query(
            "SELECT quarantine_id FROM ingest_quarantine WHERE idempotency_key = ? ORDER BY created_at DESC LIMIT 1",
        )
        .bind(idempotency_key)
        .fetch_optional(&self.pool)
        .await?
        {
            return read_text(&existing, "quarantine_id").map_err(StoreError::from);
        }
        // 样点全量留存没有上限，异常报文可能很大；只截前 2000 点做取证，够定位问题又不撑爆库。
        const MAX_QUARANTINE_SAMPLES: usize = 2000;
        let capped = if samples.len() > MAX_QUARANTINE_SAMPLES {
            &samples[..MAX_QUARANTINE_SAMPLES]
        } else {
            samples
        };
        let samples_json = serde_json::to_string(capped)
            .map_err(|error| StoreError::Message(error.to_string()))?;
        let quarantine_id = Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO ingest_quarantine(quarantine_id, device_id, packet_type, reason, detail, sample_count, sample_rate_hz, samples_json, idempotency_key, created_at, status) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'pending')")
            .bind(&quarantine_id)
            .bind(device_id)
            .bind(i64::from(packet_type))
            .bind(reason)
            .bind(detail)
            .bind(samples.len() as i64)
            .bind(sample_rate_hz)
            .bind(samples_json)
            .bind(idempotency_key)
            .bind(Utc::now().to_rfc3339())
            .execute(&self.pool)
            .await?;
        Ok(quarantine_id)
    }

    /// docx 段 228：异常留存清单。`status` 为空表示不过滤（`pending`/`replayed`/`discarded`）。
    pub async fn list_ingest_quarantine(
        &self,
        limit: i64,
        offset: i64,
        status: Option<&str>,
    ) -> StoreResult<Page<serde_json::Value>> {
        let total: i64 = match status {
            Some(status) => {
                sqlx::query("SELECT COUNT(*) AS n FROM ingest_quarantine WHERE status = ?")
                    .bind(status)
                    .fetch_one(&self.pool)
                    .await?
                    .try_get("n")?
            }
            None => {
                sqlx::query("SELECT COUNT(*) AS n FROM ingest_quarantine")
                    .fetch_one(&self.pool)
                    .await?
                    .try_get("n")?
            }
        };
        const COLUMNS: &str = "SELECT q.quarantine_id, q.device_id, q.packet_type, q.reason, q.detail, q.sample_count, q.sample_rate_hz, q.idempotency_key, q.created_at, q.status, r.action AS resolved_action, r.actor AS resolved_by, r.note AS resolution_note, r.wave_id AS replay_wave_id, r.created_at AS resolved_at FROM ingest_quarantine q LEFT JOIN ingest_quarantine_resolutions r ON r.quarantine_id = q.quarantine_id";
        let rows = match status {
            Some(status) => {
                sqlx::query(&format!(
                    "{COLUMNS} WHERE q.status = ? ORDER BY q.created_at DESC, q.quarantine_id DESC LIMIT ? OFFSET ?"
                ))
                .bind(status)
                .bind(limit)
                .bind(offset)
                .fetch_all(&self.pool)
                .await?
            }
            None => {
                sqlx::query(&format!(
                    "{COLUMNS} ORDER BY q.created_at DESC, q.quarantine_id DESC LIMIT ? OFFSET ?"
                ))
                .bind(limit)
                .bind(offset)
                .fetch_all(&self.pool)
                .await?
            }
        };
        let mut records = Vec::with_capacity(rows.len());
        for row in &rows {
            records.push(serde_json::json!({
                "quarantine_id": read_text(row, "quarantine_id")?,
                "device_id": read_text(row, "device_id")?,
                "packet_type": row.try_get::<i64, _>("packet_type")?,
                "reason": read_text(row, "reason")?,
                "detail": read_text(row, "detail")?,
                "sample_count": row.try_get::<i64, _>("sample_count")?,
                "sample_rate_hz": read_optional_f64(row, "sample_rate_hz"),
                "idempotency_key": read_optional_text(row, "idempotency_key")?,
                "created_at": read_text(row, "created_at")?,
                "status": read_text(row, "status")?,
                "resolved_action": read_optional_text(row, "resolved_action")?,
                "resolved_by": read_optional_text(row, "resolved_by")?,
                "resolution_note": read_optional_text(row, "resolution_note")?,
                "replay_wave_id": read_optional_text(row, "replay_wave_id")?,
                "resolved_at": read_optional_text(row, "resolved_at")?,
            }));
        }
        Ok(Page {
            records,
            total,
            limit,
            offset,
        })
    }

    pub async fn ingest_quarantine_count(&self) -> StoreResult<i64> {
        let row = sqlx::query("SELECT COUNT(*) AS n FROM ingest_quarantine WHERE status = 'pending'")
            .fetch_one(&self.pool)
            .await?;
        Ok(row.try_get("n")?)
    }

    /// 需求①「采集数据质量」：窗口内入库波形与隔离报文数，外加最集中的隔离原因。
    ///
    /// `since` 是 RFC3339 秒精度的窗口起点（与 `waves.received_at` / `ingest_quarantine.created_at`
    /// 同一格式），字符串比较即等价于时间比较；`reasons` 只取前 5 个原因，避免大表分组拖慢健康检查。
    pub async fn ingest_quality(
        &self,
        since: &str,
        window_hours: i64,
    ) -> StoreResult<IngestQuality> {
        let waves_row = sqlx::query(
            "SELECT COUNT(*) AS n, MAX(received_at) AS last FROM waves WHERE received_at >= ?",
        )
        .bind(since)
        .fetch_one(&self.pool)
        .await?;
        let mut last_wave_at: Option<String> = waves_row.try_get("last")?;
        let waves_in_window: i64 = waves_row.try_get("n")?;
        if last_wave_at.is_none() {
            let last_row = sqlx::query("SELECT MAX(received_at) AS last FROM waves")
                .fetch_one(&self.pool)
                .await?;
            last_wave_at = last_row.try_get("last")?;
        }
        let quarantine_row = sqlx::query(
            "SELECT COUNT(*) AS n FROM ingest_quarantine WHERE created_at >= ?",
        )
        .bind(since)
        .fetch_one(&self.pool)
        .await?;
        let quarantine_in_window: i64 = quarantine_row.try_get("n")?;
        let pending_row =
            sqlx::query("SELECT COUNT(*) AS n FROM ingest_quarantine WHERE status = 'pending'")
                .fetch_one(&self.pool)
                .await?;
        let quarantine_pending: i64 = pending_row.try_get("n")?;
        let reason_rows = sqlx::query(
            "SELECT reason, COUNT(*) AS n FROM ingest_quarantine WHERE created_at >= ? GROUP BY reason ORDER BY n DESC LIMIT 5",
        )
        .bind(since)
        .fetch_all(&self.pool)
        .await?;
        let mut reasons = Vec::with_capacity(reason_rows.len());
        for row in reason_rows {
            reasons.push((read_text(&row, "reason")?, row.try_get::<i64, _>("n")?));
        }
        Ok(IngestQuality {
            window_hours,
            waves_in_window,
            last_wave_at,
            quarantine_in_window,
            quarantine_pending,
            reasons,
        })
    }

    /// docx 段 228：读取一条异常留存的完整内容（含留存样点），供人工补录时按原样重放。
    pub async fn ingest_quarantine_entry(
        &self,
        quarantine_id: &str,
    ) -> StoreResult<Option<QuarantineEntry>> {
        let row = sqlx::query("SELECT quarantine_id, device_id, packet_type, reason, detail, sample_count, sample_rate_hz, samples_json, created_at, status FROM ingest_quarantine WHERE quarantine_id = ?")
            .bind(quarantine_id)
            .fetch_optional(&self.pool)
            .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let samples_json = read_optional_text(&row, "samples_json")?.unwrap_or_default();
        let samples: Vec<i32> = serde_json::from_str(&samples_json).unwrap_or_default();
        Ok(Some(QuarantineEntry {
            quarantine_id: read_text(&row, "quarantine_id")?,
            device_id: read_text(&row, "device_id")?,
            packet_type: row.try_get::<i64, _>("packet_type")?,
            reason: read_text(&row, "reason")?,
            detail: read_text(&row, "detail")?,
            sample_count: row.try_get::<i64, _>("sample_count")?,
            sample_rate_hz: read_optional_f64(&row, "sample_rate_hz"),
            samples,
            created_at: read_text(&row, "created_at")?,
            status: read_text(&row, "status")?,
        }))
    }

    /// docx 段 228：处置一条异常留存（`discard` 丢弃 / `replay` 补录）。状态机只允许 pending → 终态，
    /// 重复处置返回错误，避免同一条异常被补录两次。
    pub async fn resolve_ingest_quarantine(
        &self,
        quarantine_id: &str,
        action: &str,
        actor: &str,
        note: Option<&str>,
        wave_id: Option<&str>,
    ) -> StoreResult<()> {
        let status = match action {
            "discard" => "discarded",
            "replay" => "replayed",
            other => {
                return Err(StoreError::Message(format!("不支持的处置动作: {other}")));
            }
        };
        let mut tx = self.pool.begin().await?;
        let updated = sqlx::query("UPDATE ingest_quarantine SET status = ? WHERE quarantine_id = ? AND status = 'pending'")
            .bind(status)
            .bind(quarantine_id)
            .execute(&mut *tx)
            .await?;
        if updated.rows_affected() == 0 {
            return Err(StoreError::Message(
                "异常留存不存在或已处置，不能重复处置".into(),
            ));
        }
        sqlx::query("INSERT INTO ingest_quarantine_resolutions(quarantine_id, action, actor, note, wave_id, created_at) VALUES (?, ?, ?, ?, ?, ?)")
            .bind(quarantine_id)
            .bind(action)
            .bind(actor)
            .bind(note)
            .bind(wave_id)
            .bind(Utc::now().to_rfc3339())
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// docx 段 227：通讯故障日志实时记录。采集端把链路事件批量上报，这里整批一个事务追加，
    /// 避免半批写入让时间线出现缺口。
    pub async fn append_link_comm_logs(&self, records: &[LinkCommLogRecord]) -> StoreResult<usize> {
        if records.is_empty() {
            return Ok(0);
        }
        let now = Utc::now().to_rfc3339();
        let mut tx = self.pool.begin().await?;
        let mut written = 0usize;
        for record in records {
            let occurred_at = record.occurred_at.clone().unwrap_or_else(|| now.clone());
            sqlx::query(
                "INSERT INTO link_comm_logs(log_id, link_id, device_id, transport, event, phase, reason, detail, occurred_at, recorded_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(Uuid::new_v4().to_string())
            .bind(&record.link_id)
            .bind(record.device_id.as_deref())
            .bind(&record.transport)
            .bind(&record.event)
            .bind(record.phase.as_deref())
            .bind(record.reason.as_deref())
            .bind(record.detail.as_deref())
            .bind(&occurred_at)
            .bind(&now)
            .execute(&mut *tx)
            .await?;
            written += 1;
        }
        tx.commit().await?;
        Ok(written)
    }

    /// docx 段 39：装置工况（线路电流、电池、机箱温度、电源）写入实时库。
    ///
    /// 实时库语义是「每台装置只有最新一条」，所以按 `device_id` 做 upsert 而不是追加流水；
    /// 同一批里同一台装置出现多次时按上报顺序取最后一条（采集端是按时间顺序上报的）。
    pub async fn upsert_device_working_status(
        &self,
        rows: &[WorkingStatusUpsert],
    ) -> StoreResult<usize> {
        if rows.is_empty() {
            return Ok(0);
        }
        let now = Utc::now().to_rfc3339();
        let mut latest: std::collections::BTreeMap<&str, &WorkingStatusUpsert> =
            std::collections::BTreeMap::new();
        for row in rows {
            latest.insert(row.device_id.as_str(), row);
        }
        let mut tx = self.pool.begin().await?;
        let mariadb = self.is_mariadb();
        let mut written = 0usize;
        for row in latest.values() {
            let conflict = if mariadb {
                "ON DUPLICATE KEY UPDATE clock_text = VALUES(clock_text), power_source = VALUES(power_source), battery_mv = VALUES(battery_mv), temperature_c = VALUES(temperature_c), current_a = VALUES(current_a), record_count = VALUES(record_count), updated_at = VALUES(updated_at)"
            } else {
                "ON CONFLICT(device_id) DO UPDATE SET clock_text = excluded.clock_text, power_source = excluded.power_source, battery_mv = excluded.battery_mv, temperature_c = excluded.temperature_c, current_a = excluded.current_a, record_count = excluded.record_count, updated_at = excluded.updated_at"
            };
            let sql = format!(
                "INSERT INTO device_working_status(device_id, clock_text, power_source, battery_mv, temperature_c, current_a, record_count, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?) {conflict}"
            );
            sqlx::query(&sql)
                .bind(&row.device_id)
                .bind(&row.clock_text)
                .bind(row.power_source)
                .bind(row.battery_mv)
                .bind(row.temperature_c)
                .bind(row.current_a)
                .bind(row.record_count)
                .bind(&now)
                .execute(&mut *tx)
                .await?;
            written += 1;
        }
        tx.commit().await?;
        Ok(written)
    }

    /// 判断一条 SQLite 错误是否属于「锁冲突、重试即可能成功」。
    ///
    /// 真实报错长这样：`error returned from database: (code: 5) database is locked`。
    /// 只认这条路径（MariaDB 的死锁/超时另走各自的恢复策略），避免把真实故障也重试掉。
    fn is_busy_retryable(error: &StoreError) -> bool {
        let StoreError::Sql(sqlx::Error::Database(db)) = error else {
            return false;
        };
        if let Some(code) = db.code() {
            if code == "5" || code == "6" {
                return true;
            }
        }
        busy_message(db.message())
    }
    /// 需求④ + docx 段 39：一次事务里同时刷新「装置在线证据」与「实时库最新工况」。
    ///
    /// 采集端 1000 台 1 Hz 心跳时，逐台 `SELECT` + 逐行 `INSERT` 会把数据库往返放大一倍以上：
    /// 这里改成「一次 IN 查询取回旧时间 + 两条多行 upsert」，两类写入同一事务提交，
    /// 避免出现「在线灯亮了但实时库没有值」的半截状态。
    ///
    /// 48 小时长稳（12,825,980 次请求、74 次/秒）暴露：SQLite 单写者锁会让整笔心跳回滚并回 503。
    /// 心跳可重放，因此撞到「锁冲突」时按 `FAULT_PLATFORM_DB_BUSY_RETRY`（默认 3 次，1..=10）
    /// 与 `FAULT_PLATFORM_DB_BUSY_BACKOFF_MS`（默认 20 毫秒，1..=500）退避重试；其它错误照旧直接失败。
    pub async fn record_heartbeat_batch(
        &self,
        rows: &[WorkingStatusUpsert],
        evidence: &str,
        protocol: Option<&str>,
        seen_at: &str,
    ) -> StoreResult<HeartbeatWriteSummary> {
        let (attempts, backoff_ms) = busy_retry_settings();
        let mut attempt: u32 = 1;
        loop {
            match self
                .record_heartbeat_batch_once(rows, evidence, protocol, seen_at)
                .await
            {
                Ok(summary) => return Ok(summary),
                Err(error) => {
                    if attempt >= attempts || !Self::is_busy_retryable(&error) {
                        return Err(error);
                    }
                    tracing::warn!(
                        attempt,
                        attempts,
                        "心跳写库遇到数据库锁冲突，退避后重试：{error}"
                    );
                    tokio::time::sleep(std::time::Duration::from_millis(
                        backoff_ms.saturating_mul(u64::from(attempt)),
                    ))
                    .await;
                    attempt += 1;
                }
            }
        }
    }
    /// 需求④ + docx 段 39：一次事务里同时刷新「装置在线证据」与「实时库最新工况」。
    ///
    /// 采集端 1000 台 1 Hz 心跳时，逐台 `SELECT` + 逐行 `INSERT` 会把数据库往返放大一倍以上：
    /// 这里改成「一次 IN 查询取回旧时间 + 两条多行 upsert」，两类写入同一事务提交，
    /// 避免出现「在线灯亮了但实时库没有值」的半截状态。
    async fn record_heartbeat_batch_once(
        &self,
        rows: &[WorkingStatusUpsert],
        evidence: &str,
        protocol: Option<&str>,
        seen_at: &str,
    ) -> StoreResult<HeartbeatWriteSummary> {
        let mut summary = HeartbeatWriteSummary::default();
        if rows.is_empty() {
            return Ok(summary);
        }
        // 同一批里同一台装置取最后一条（采集端按时间顺序上报）。
        let mut latest: std::collections::BTreeMap<&str, &WorkingStatusUpsert> =
            std::collections::BTreeMap::new();
        for row in rows {
            latest.insert(row.device_id.as_str(), row);
        }
        let now = Utc::now().to_rfc3339();
        let mariadb = self.is_mariadb();
        let presence_conflict = if mariadb {
            "ON DUPLICATE KEY UPDATE last_seen_at = VALUES(last_seen_at), last_evidence = VALUES(last_evidence), protocol = VALUES(protocol), updated_at = VALUES(updated_at)"
        } else {
            "ON CONFLICT(device_id) DO UPDATE SET last_seen_at = excluded.last_seen_at, last_evidence = excluded.last_evidence, protocol = excluded.protocol, updated_at = excluded.updated_at"
        };
        let status_conflict = if mariadb {
            "ON DUPLICATE KEY UPDATE clock_text = VALUES(clock_text), power_source = VALUES(power_source), battery_mv = VALUES(battery_mv), temperature_c = VALUES(temperature_c), current_a = VALUES(current_a), record_count = VALUES(record_count), updated_at = VALUES(updated_at)"
        } else {
            "ON CONFLICT(device_id) DO UPDATE SET clock_text = excluded.clock_text, power_source = excluded.power_source, battery_mv = excluded.battery_mv, temperature_c = excluded.temperature_c, current_a = excluded.current_a, record_count = excluded.record_count, updated_at = excluded.updated_at"
        };
        let ordered: Vec<&WorkingStatusUpsert> = latest.values().copied().collect();
        let mut tx = self.pool.begin().await?;
        for chunk in ordered.chunks(HEARTBEAT_BATCH_CHUNK) {
            // 1) 一次取回这批装置的旧时间，用于「只前进不后退」判定。
            let placeholders = vec!["?"; chunk.len()].join(", ");
            let select_sql = format!(
                "SELECT device_id, last_seen_at FROM device_presence WHERE device_id IN ({placeholders})"
            );
            let mut select = sqlx::query(&select_sql);
            for row in chunk {
                select = select.bind(&row.device_id);
            }
            let existing = select.fetch_all(&mut *tx).await?;
            let mut previous: std::collections::HashMap<String, String> =
                std::collections::HashMap::new();
            for row in existing {
                let device_id: String = sqlx::Row::try_get(&row, "device_id")?;
                let last_seen: String = sqlx::Row::try_get(&row, "last_seen_at")?;
                previous.insert(device_id, last_seen);
            }
            let advancing: Vec<&WorkingStatusUpsert> = chunk
                .iter()
                .copied()
                .filter(|row| match previous.get(&row.device_id) {
                    Some(last) => seen_at >= last.as_str(),
                    None => true,
                })
                .collect();
            // 2) 在线证据：一条多行 upsert。
            if !advancing.is_empty() {
                let values = vec!["(?, ?, ?, ?, ?)"; advancing.len()].join(", ");
                let sql = format!(
                    "INSERT INTO device_presence(device_id, last_seen_at, last_evidence, protocol, updated_at) VALUES {values} {presence_conflict}"
                );
                let mut query = sqlx::query(&sql);
                for row in &advancing {
                    query = query
                        .bind(&row.device_id)
                        .bind(seen_at)
                        .bind(evidence)
                        .bind(protocol)
                        .bind(&now);
                }
                query.execute(&mut *tx).await?;
            }
            // 3) 实时库最新值：一条多行 upsert。
            let status_values = vec!["(?, ?, ?, ?, ?, ?, ?, ?)"; chunk.len()].join(", ");
            let sql = format!(
                "INSERT INTO device_working_status(device_id, clock_text, power_source, battery_mv, temperature_c, current_a, record_count, updated_at) VALUES {status_values} {status_conflict}"
            );
            let mut query = sqlx::query(&sql);
            for row in chunk {
                query = query
                    .bind(&row.device_id)
                    .bind(&row.clock_text)
                    .bind(row.power_source)
                    .bind(row.battery_mv)
                    .bind(row.temperature_c)
                    .bind(row.current_a)
                    .bind(row.record_count)
                    .bind(&now);
            }
            query.execute(&mut *tx).await?;
            summary.presence += advancing.len();
            summary.working_status += chunk.len();
        }
        tx.commit().await?;
        Ok(summary)
    }

    /// 装置实时状态列表（实时库当前值，按最近上报时间倒序）。
    pub async fn list_device_working_status(
        &self,
        limit: i64,
    ) -> StoreResult<Vec<serde_json::Value>> {
        let limit = limit.clamp(1, 500);
        let rows = sqlx::query(
            "SELECT device_id, clock_text, power_source, battery_mv, temperature_c, current_a, record_count, updated_at FROM device_working_status ORDER BY updated_at DESC, device_id ASC LIMIT ?",
        )
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in &rows {
            out.push(serde_json::json!({
                "device_id": sqlx::Row::try_get::<String, _>(row, "device_id")?,
                "clock": sqlx::Row::try_get::<String, _>(row, "clock_text")?,
                "power_source": sqlx::Row::try_get::<i64, _>(row, "power_source")?,
                "battery_mv": sqlx::Row::try_get::<i64, _>(row, "battery_mv")?,
                "temperature_c": sqlx::Row::try_get::<i64, _>(row, "temperature_c")?,
                "current_a": sqlx::Row::try_get::<i64, _>(row, "current_a")?,
                "record_count": sqlx::Row::try_get::<i64, _>(row, "record_count")?,
                "updated_at": sqlx::Row::try_get::<String, _>(row, "updated_at")?,
            }));
        }
        Ok(out)
    }

    /// 需求④：记录一次「这台装置刚刚有动静」。只把 `last_seen_at` 往前推：
    /// 采集端乱序重传旧报文时不能用旧时间覆盖新时间，否则在线状态灯会无故变红。
    pub async fn touch_device_presence(
        &self,
        device_ids: &[String],
        evidence: &str,
        protocol: Option<&str>,
        seen_at: &str,
    ) -> StoreResult<usize> {
        if device_ids.is_empty() {
            return Ok(0);
        }
        let now = Utc::now().to_rfc3339();
        let mut unique: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
        for device_id in device_ids {
            if !device_id.is_empty() {
                unique.insert(device_id.as_str());
            }
        }
        if unique.is_empty() {
            return Ok(0);
        }
        let mariadb = self.is_mariadb();
        let mut tx = self.pool.begin().await?;
        let mut written = 0usize;
        for device_id in unique {
            let existing = sqlx::query("SELECT last_seen_at FROM device_presence WHERE device_id = ?")
                .bind(device_id)
                .fetch_optional(&mut *tx)
                .await?;
            let advance = match existing.as_ref() {
                Some(row) => {
                    let previous: String = sqlx::Row::try_get(row, "last_seen_at")?;
                    seen_at >= previous.as_str()
                }
                None => true,
            };
            if !advance {
                continue;
            }
            let conflict = if mariadb {
                "ON DUPLICATE KEY UPDATE last_seen_at = VALUES(last_seen_at), last_evidence = VALUES(last_evidence), protocol = VALUES(protocol), updated_at = VALUES(updated_at)"
            } else {
                "ON CONFLICT(device_id) DO UPDATE SET last_seen_at = excluded.last_seen_at, last_evidence = excluded.last_evidence, protocol = excluded.protocol, updated_at = excluded.updated_at"
            };
            let sql = format!(
                "INSERT INTO device_presence(device_id, last_seen_at, last_evidence, protocol, updated_at) VALUES (?, ?, ?, ?, ?) {conflict}"
            );
            sqlx::query(&sql)
                .bind(device_id)
                .bind(seen_at)
                .bind(evidence)
                .bind(protocol)
                .bind(&now)
                .execute(&mut *tx)
                .await?;
            written += 1;
        }
        tx.commit().await?;
        Ok(written)
    }

    /// 需求④：全部装置的在线状态事实（按最近一次上报倒序）。判定在线与否交给调用方，
    /// 这里不把阈值写死进 SQL，换阈值不用改库。
    pub async fn list_device_presence(&self) -> StoreResult<Vec<DevicePresence>> {
        let rows = sqlx::query(
            "SELECT device_id, last_seen_at, last_evidence, protocol, updated_at FROM device_presence ORDER BY last_seen_at DESC, device_id ASC",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in &rows {
            out.push(DevicePresence {
                device_id: sqlx::Row::try_get::<String, _>(row, "device_id")?,
                last_seen_at: sqlx::Row::try_get::<String, _>(row, "last_seen_at")?,
                last_evidence: sqlx::Row::try_get::<String, _>(row, "last_evidence")?,
                protocol: sqlx::Row::try_get::<Option<String>, _>(row, "protocol")?,
                updated_at: sqlx::Row::try_get::<String, _>(row, "updated_at")?,
            });
        }
        Ok(out)
    }

    /// 单台装置的实时状态；不在实时库里返回 `None`（不造默认值）。
    pub async fn device_working_status(
        &self,
        device_id: &str,
    ) -> StoreResult<Option<serde_json::Value>> {
        let row = sqlx::query(
            "SELECT device_id, clock_text, power_source, battery_mv, temperature_c, current_a, record_count, updated_at FROM device_working_status WHERE device_id = ?",
        )
        .bind(device_id)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        Ok(Some(serde_json::json!({
            "device_id": sqlx::Row::try_get::<String, _>(&row, "device_id")?,
            "clock": sqlx::Row::try_get::<String, _>(&row, "clock_text")?,
            "power_source": sqlx::Row::try_get::<i64, _>(&row, "power_source")?,
            "battery_mv": sqlx::Row::try_get::<i64, _>(&row, "battery_mv")?,
            "temperature_c": sqlx::Row::try_get::<i64, _>(&row, "temperature_c")?,
            "current_a": sqlx::Row::try_get::<i64, _>(&row, "current_a")?,
            "record_count": sqlx::Row::try_get::<i64, _>(&row, "record_count")?,
            "updated_at": sqlx::Row::try_get::<String, _>(&row, "updated_at")?,
        })))
    }

    // ---- docx 段 79：自定义报文解析规则与抽取留档 ----

    /// 解析规则列表（按 priority、name 排序）。`spec_json` 坏了直接报错，不静默丢规则。
    pub async fn list_parse_rules(&self) -> StoreResult<Vec<serde_json::Value>> {
        let rows = sqlx::query(
            "SELECT name, enabled, priority, spec_json, description, updated_at, updated_by FROM parse_rules ORDER BY priority ASC, name ASC",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in &rows {
            let rule = parse_rule_from_row(row)?;
            out.push(serde_json::json!({
                "name": rule.name,
                "enabled": rule.enabled,
                "priority": rule.priority,
                "description": rule.description,
                "field_count": rule.fields.len(),
                "match": rule.match_conditions,
                "fields": rule.fields,
                "updated_at": sqlx::Row::try_get::<String, _>(row, "updated_at")?,
                "updated_by": sqlx::Row::try_get::<String, _>(row, "updated_by")?,
            }));
        }
        Ok(out)
    }

    /// 规则集快照：抽取流程直接按优先级匹配，不需要再查库。
    pub async fn load_parse_rule_set(&self) -> StoreResult<RuleSet> {
        let rows = sqlx::query(
            "SELECT name, enabled, priority, spec_json, description FROM parse_rules ORDER BY priority ASC, name ASC",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut rules = Vec::with_capacity(rows.len());
        for row in &rows {
            rules.push(parse_rule_from_row(row)?);
        }
        Ok(RuleSet::new(rules))
    }

    /// 写入一条规则（同名覆盖）。返回 `true` 表示新建、`false` 表示覆盖既有规则。
    pub async fn upsert_parse_rule(&self, rule: &ParseRule, updated_by: &str) -> StoreResult<bool> {
        let now = Utc::now().to_rfc3339();
        let existed = sqlx::query("SELECT name FROM parse_rules WHERE name = ?")
            .bind(&rule.name)
            .fetch_optional(&self.pool)
            .await?
            .is_some();
        let spec_json = serde_json::to_string(rule)
            .map_err(|err| StoreError::Message(format!("解析规则无法序列化成 JSON：{err}")))?;
        let conflict = if self.is_mariadb() {
            "ON DUPLICATE KEY UPDATE enabled = VALUES(enabled), priority = VALUES(priority), spec_json = VALUES(spec_json), description = VALUES(description), updated_at = VALUES(updated_at), updated_by = VALUES(updated_by)"
        } else {
            "ON CONFLICT(name) DO UPDATE SET enabled = excluded.enabled, priority = excluded.priority, spec_json = excluded.spec_json, description = excluded.description, updated_at = excluded.updated_at, updated_by = excluded.updated_by"
        };
        let sql = format!(
            "INSERT INTO parse_rules(name, enabled, priority, spec_json, description, updated_at, updated_by) VALUES (?, ?, ?, ?, ?, ?, ?) {conflict}"
        );
        sqlx::query(&sql)
            .bind(&rule.name)
            .bind(if rule.enabled { 1i64 } else { 0i64 })
            .bind(i64::from(rule.priority))
            .bind(&spec_json)
            .bind(rule.description.as_deref())
            .bind(&now)
            .bind(updated_by)
            .execute(&self.pool)
            .await?;
        Ok(!existed)
    }

    /// 删除一条规则；返回是否真的删掉（不存在返回 `false`，不报错）。
    pub async fn delete_parse_rule(&self, name: &str) -> StoreResult<bool> {
        let affected = sqlx::query("DELETE FROM parse_rules WHERE name = ?")
            .bind(name)
            .execute(&self.pool)
            .await?
            .rows_affected();
        Ok(affected > 0)
    }

    /// 抽取结果留档（与原始帧 HEX 一起）。单条写失败直接冒泡，不做静默重试。
    pub async fn record_parse_hits(&self, hits: &[ParseHit]) -> StoreResult<usize> {
        if hits.is_empty() {
            return Ok(0);
        }
        let mut tx = self.pool.begin().await?;
        let mut written = 0usize;
        for hit in hits {
            // 逐条取时间戳：同一批留档也要能按写入顺序倒序列出（UUID 主键不保证顺序）。
            let now = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Nanos, true);
            let values_json = serde_json::to_string(&hit.values)
                .map_err(|err| StoreError::Message(format!("抽取结果无法序列化成 JSON：{err}")))?;
            let warnings_json = serde_json::to_string(&hit.warnings)
                .map_err(|err| StoreError::Message(format!("抽取警告无法序列化成 JSON：{err}")))?;
            sqlx::query(
                "INSERT INTO parse_rule_hits(hit_id, rule_name, device_id, frame_type, packet_type, frame_len, raw_hex, values_json, warnings_json, observed_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(Uuid::new_v4().to_string())
            .bind(&hit.rule_name)
            .bind(hit.device_id.as_deref())
            .bind(hit.frame_type)
            .bind(hit.packet_type)
            .bind(hit.frame_len)
            .bind(&hit.raw_hex)
            .bind(&values_json)
            .bind(&warnings_json)
            .bind(&now)
            .execute(&mut *tx)
            .await?;
            written += 1;
        }
        tx.commit().await?;
        Ok(written)
    }

    /// 抽取留档列表（按观察时刻倒序）；`values_json` / `warnings_json` 解析失败即报错。
    pub async fn list_parse_rule_hits(&self, limit: i64) -> StoreResult<Vec<serde_json::Value>> {
        let limit = limit.clamp(1, 500);
        let rows = sqlx::query(
            "SELECT hit_id, rule_name, device_id, frame_type, packet_type, frame_len, raw_hex, values_json, warnings_json, observed_at FROM parse_rule_hits ORDER BY observed_at DESC, hit_id DESC LIMIT ?",
        )
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in &rows {
            out.push(serde_json::json!({
                "hit_id": sqlx::Row::try_get::<String, _>(row, "hit_id")?,
                "rule": sqlx::Row::try_get::<String, _>(row, "rule_name")?,
                "device_id": sqlx::Row::try_get::<Option<String>, _>(row, "device_id")?,
                "frame_type": sqlx::Row::try_get::<Option<i64>, _>(row, "frame_type")?,
                "packet_type": sqlx::Row::try_get::<Option<i64>, _>(row, "packet_type")?,
                "frame_len": sqlx::Row::try_get::<i64, _>(row, "frame_len")?,
                "raw_hex": sqlx::Row::try_get::<String, _>(row, "raw_hex")?,
                "values": parse_json_column(row, "values_json")?,
                "warnings": parse_json_column(row, "warnings_json")?,
                "observed_at": sqlx::Row::try_get::<String, _>(row, "observed_at")?,
            }));
        }
        Ok(out)
    }

    /// 通讯日志列表。筛选条件只支持库里真实存在的两列：链路标识与事件类型。
    pub async fn list_link_comm_logs(
        &self,
        query: &LinkCommLogQuery,
    ) -> StoreResult<Page<serde_json::Value>> {
        let mut clauses: Vec<&str> = Vec::new();
        if query.link_id.as_deref().is_some_and(|value| !value.is_empty()) {
            clauses.push("link_id = ?");
        }
        if query.event.as_deref().is_some_and(|value| !value.is_empty()) {
            clauses.push("event = ?");
        }
        let where_clause = if clauses.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", clauses.join(" AND "))
        };

        let count_sql = format!("SELECT COUNT(*) AS n FROM link_comm_logs{where_clause}");
        let mut count = sqlx::query(&count_sql);
        if let Some(link_id) = query.link_id.as_deref().filter(|value| !value.is_empty()) {
            count = count.bind(link_id);
        }
        if let Some(event) = query.event.as_deref().filter(|value| !value.is_empty()) {
            count = count.bind(event);
        }
        let total: i64 = count.fetch_one(&self.pool).await?.try_get("n")?;

        let list_sql = format!(
            "SELECT log_id, link_id, device_id, transport, event, phase, reason, detail, occurred_at, recorded_at FROM link_comm_logs{where_clause} ORDER BY occurred_at DESC, log_id DESC LIMIT ? OFFSET ?"
        );
        let mut list = sqlx::query(&list_sql);
        if let Some(link_id) = query.link_id.as_deref().filter(|value| !value.is_empty()) {
            list = list.bind(link_id);
        }
        if let Some(event) = query.event.as_deref().filter(|value| !value.is_empty()) {
            list = list.bind(event);
        }
        let rows = list
            .bind(query.limit)
            .bind(query.offset)
            .fetch_all(&self.pool)
            .await?;
        let mut records = Vec::with_capacity(rows.len());
        for row in &rows {
            records.push(serde_json::json!({
                "log_id": read_text(row, "log_id")?,
                "link_id": read_text(row, "link_id")?,
                "device_id": read_optional_text(row, "device_id")?,
                "transport": read_text(row, "transport")?,
                "event": read_text(row, "event")?,
                "phase": read_optional_text(row, "phase")?,
                "reason": read_optional_text(row, "reason")?,
                "detail": read_optional_text(row, "detail")?,
                "occurred_at": read_text(row, "occurred_at")?,
                "recorded_at": read_text(row, "recorded_at")?,
            }));
        }
        Ok(Page {
            records,
            total,
            limit: query.limit,
            offset: query.offset,
        })
    }

    /// 通讯日志概览：总数、按事件计数、最近一条时刻。界面用它在列表上方给口径。
    pub async fn link_comm_log_summary(&self) -> StoreResult<serde_json::Value> {
        let rows = sqlx::query("SELECT event, COUNT(*) AS n FROM link_comm_logs GROUP BY event")
            .fetch_all(&self.pool)
            .await?;
        let mut by_event = serde_json::Map::new();
        let mut total = 0i64;
        for row in &rows {
            let count: i64 = row.try_get("n")?;
            total += count;
            by_event.insert(read_text(row, "event")?, serde_json::Value::from(count));
        }
        let latest: Option<String> = sqlx::query("SELECT MAX(occurred_at) AS latest FROM link_comm_logs")
            .fetch_one(&self.pool)
            .await?
            .try_get("latest")?;
        Ok(serde_json::json!({
            "total": total,
            "by_event": serde_json::Value::Object(by_event),
            "latest_occurred_at": latest,
        }))
    }

    pub async fn count_faults(&self) -> StoreResult<i64> {
        Ok(sqlx::query("SELECT COUNT(*) AS n FROM fault_records")
            .fetch_one(&self.pool)
            .await?
            .try_get("n")?)
    }

    /// 备份台账里最新的一条（id、文件路径、登记摘要）。恢复演练用它挑目标，不猜路径。
    pub async fn latest_backup(&self) -> StoreResult<Option<(String, String, String)>> {
        let row = sqlx::query(
            "SELECT id, path, digest FROM backups ORDER BY created_at DESC, id DESC LIMIT 1",
        )
        .fetch_optional(&self.pool)
        .await?;
        match row {
            None => Ok(None),
            Some(row) => Ok(Some((
                read_text(&row, "id")?,
                read_text(&row, "path")?,
                read_text(&row, "digest")?,
            ))),
        }
    }

    pub async fn backup_to(&self, directory: &Path) -> StoreResult<(String, String)> {
        if self.mariadb {
            return self.logical_backup(directory).await;
        }
        std::fs::create_dir_all(directory)?;
        let id = Uuid::new_v4().to_string();
        let path = directory.join(format!("{id}.sqlite"));
        // 连接使用 WAL。直接复制主库文件不会带上 `-wal`，已提交页可能还没 checkpoint。
        // `VACUUM INTO` 走在线备份，写出不依赖侧车文件的一致快照。
        let literal = sqlite_path_literal(&path)?;
        sqlx::raw_sql(&format!("VACUUM INTO {literal}"))
            .execute(&self.pool)
            .await?;
        let bytes = std::fs::read(&path)?;
        let digest = sha256_hex(&bytes);
        sqlx::query("INSERT INTO backups(id, path, digest, created_at, note) VALUES (?, ?, ?, ?, '确认创建数据库备份')")
            .bind(&id)
            .bind(path.display().to_string())
            .bind(&digest)
            .bind(Utc::now().to_rfc3339())
            .execute(&self.pool)
            .await?;
        Ok((id, digest))
    }
}

/// 供 API 内存会话构造 `Principal`。
pub fn principal_for_user(
    subject: &str,
    user_id: Option<i64>,
    role: &str,
    stored: &[String],
) -> Principal {
    principal_for_role(subject, user_id, role, stored)
}

/// SQLite 字符串字面量。路径来自本进程生成的备份文件名，仍转义引号。
fn sqlite_path_literal(path: &Path) -> StoreResult<String> {
    let text = path
        .to_str()
        .ok_or_else(|| StoreError::Message("备份路径不是合法 UTF-8".into()))?;
    if text.contains('\0') {
        return Err(StoreError::Message("备份路径包含空字节".into()));
    }
    Ok(format!("'{}'", text.replace('\'', "''")))
}

// SQLx Any 将 MariaDB TEXT 映射为 BLOB；显式进行严格 UTF-8 解码。

/// 告警来源键：策略的「屏蔽窗口 / 延时确认」按它归并同源上报。
///
/// 优先级：显式 `dedup_key` → 线路+装置 → 线路 → 装置 → 标题。入库时刻算一次并落进
/// `alarm_records.source_key`，之后只做等值比较，避免在 SQL 里拼一套等价表达式。
fn alarm_source_key(input: &AlarmInput) -> String {
    if let Some(key) = input
        .dedup_key
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
    {
        return format!("key:{key}");
    }
    let line = input.line_id.as_deref().unwrap_or("").trim();
    let device = input.device_id.as_deref().unwrap_or("").trim();
    if !line.is_empty() || !device.is_empty() {
        return format!("line:{line}|device:{device}");
    }
    format!("title:{}", input.title.trim())
}

fn map_alarm_policy(row: &sqlx::any::AnyRow) -> Result<AlarmPolicy, StoreError> {
    let threshold = match row.try_get::<Option<f64>, _>("threshold_value") {
        Ok(value) => value,
        Err(sqlx::Error::ColumnDecode { .. }) => {
            row.try_get::<Option<f32>, _>("threshold_value")?.map(f64::from)
        }
        Err(error) => return Err(error.into()),
    };
    Ok(AlarmPolicy {
        category: read_text(row, "category")?,
        level: read_optional_text(row, "level")?,
        threshold_value: threshold,
        delay_seconds: row.try_get("delay_seconds")?,
        silence_seconds: row.try_get("silence_seconds")?,
        enabled: row.try_get::<i64, _>("enabled")? != 0,
        note: read_optional_text(row, "note")?.unwrap_or_default(),
        revision: row.try_get("revision")?,
        updated_at: read_text(row, "updated_at")?,
        updated_by: read_optional_text(row, "updated_by")?.unwrap_or_default(),
    })
}

fn map_audit(row: &sqlx::any::AnyRow) -> Result<serde_json::Value, StoreError> {
    Ok(serde_json::json!({
        "id": row.try_get::<i64, _>("id")?,
        "occurred_at": read_text(row, "occurred_at")?,
        "subject": read_text(row, "subject")?,
        "display_actor": read_optional_text(row, "display_actor")?,
        "action": read_text(row, "action")?,
        "resource_type": read_optional_text(row, "resource_type")?,
        "resource_id": read_optional_text(row, "resource_id")?,
        "outcome": read_text(row, "outcome")?,
        "detail": read_optional_text(row, "detail")?,
        // docx 段 101「记录操作 IP」：来源 IP 只作取证参考，不参与固化链哈希。
        "client_ip": read_optional_text(row, "client_ip")?,
    }))
}

fn read_optional_text(
    row: &sqlx::any::AnyRow,
    column: &str,
) -> Result<Option<String>, sqlx::Error> {
    match row.try_get::<Option<String>, _>(column) {
        Ok(value) => Ok(value),
        Err(sqlx::Error::ColumnDecode { .. }) => {
            let bytes: Option<Vec<u8>> = row.try_get(column)?;
            bytes
                .map(String::from_utf8)
                .transpose()
                .map_err(|error| sqlx::Error::ColumnDecode {
                    index: column.into(),
                    source: Box::new(error),
                })
        }
        Err(error) => Err(error),
    }
}
/// 读取可空浮点数；SQLite 会把 REAL 存成整数时也能解析。
fn read_optional_f64(row: &sqlx::any::AnyRow, column: &str) -> Option<f64> {
    if let Ok(value) = row.try_get::<Option<f64>, _>(column) {
        return value;
    }
    if let Ok(value) = row.try_get::<Option<i64>, _>(column) {
        return value.map(|item| item as f64);
    }
    None
}

/// docx 段 79：把 `parse_rules` 一行还原成领域规则。数据库列上的 name / enabled / priority /
/// description 是权威值，`spec_json` 只提供匹配条件与字段描述——现场直接改库也能生效。
fn parse_rule_from_row(row: &sqlx::any::AnyRow) -> StoreResult<ParseRule> {
    let name = read_text(row, "name")?;
    let spec_json = read_text(row, "spec_json")?;
    let mut rule: ParseRule = serde_json::from_str(&spec_json).map_err(|error| {
        StoreError::Message(format!(
            "解析规则「{name}」的 spec_json 不是合法规则：{error}"
        ))
    })?;
    rule.name = name;
    rule.enabled = row.try_get::<i64, _>("enabled")? != 0;
    rule.priority = row.try_get::<i64, _>("priority")? as i32;
    rule.description = read_optional_text(row, "description")?;
    Ok(rule)
}

/// 解析 TEXT 列里的 JSON；坏数据直接报错，不返回 null 冒充。
fn parse_json_column(row: &sqlx::any::AnyRow, column: &str) -> StoreResult<serde_json::Value> {
    let text = read_text(row, column)?;
    serde_json::from_str(&text)
        .map_err(|error| StoreError::Message(format!("列 {column} 不是合法 JSON：{error}")))
}

/// 审计日志的规范化串：字段顺序固定，用于计算固化链哈希。
#[allow(clippy::too_many_arguments)]
fn audit_canonical(
    id: i64,
    occurred_at: &str,
    subject: &str,
    display_actor: Option<&str>,
    action: &str,
    resource_type: Option<&str>,
    resource_id: Option<&str>,
    outcome: &str,
    detail: Option<&str>,
) -> String {
    format!(
        "{id}|{occurred_at}|{subject}|{}|{action}|{}|{}|{outcome}|{}",
        display_actor.unwrap_or_default(),
        resource_type.unwrap_or_default(),
        resource_id.unwrap_or_default(),
        detail.unwrap_or_default(),
    )
}

/// 链式哈希：`sha256(prev_hash + "\n" + canonical)`，首条前驱为空串。
fn audit_entry_hash(prev_hash: &str, canonical: &str) -> String {
    sha256_hex(format!("{prev_hash}\n{canonical}").as_bytes())
}

/// 当前固化链的链尾哈希（含归档锚点）。
async fn audit_chain_head(
    conn: &mut sqlx::AnyConnection,
) -> Result<String, sqlx::Error> {
    let archive = sqlx::query(
        "SELECT last_entry_hash FROM audit_archives ORDER BY created_at DESC, archive_id DESC LIMIT 1",
    )
    .fetch_optional(&mut *conn)
    .await?;
    if let Some(row) = archive {
        return read_text(&row, "last_entry_hash");
    }
    let row = sqlx::query("SELECT entry_hash FROM audit_chain ORDER BY entry_id DESC LIMIT 1")
        .fetch_optional(&mut *conn)
        .await?;
    match row {
        Some(row) => read_text(&row, "entry_hash"),
        None => Ok(String::new()),
    }
}

fn read_text(row: &sqlx::any::AnyRow, column: &str) -> Result<String, sqlx::Error> {
    read_optional_text(row, column)?.ok_or_else(|| sqlx::Error::ColumnDecode {
        index: column.into(),
        source: Box::new(sqlx::error::UnexpectedNullError),
    })
}

/// 事务内取下一个参数版本号；表为空时从 1 开始。
async fn next_param_version(
    tx: &mut sqlx::Transaction<'_, sqlx::Any>,
    table_id: &str,
    record_key: &str,
) -> Result<i64, sqlx::Error> {
    let row = sqlx::query(
        "SELECT COALESCE(MAX(version), 0) + 1 AS next FROM param_versions \
         WHERE table_id = ? AND record_key = ?",
    )
    .bind(table_id)
    .bind(record_key)
    .fetch_one(&mut **tx)
    .await?;
    row.try_get::<i64, _>("next")
}

/// 事务内追加一条参数版本快照。
async fn append_param_version(
    tx: &mut sqlx::Transaction<'_, sqlx::Any>,
    table_id: &str,
    record_key: &str,
    version: i64,
    action: &str,
    body: &serde_json::Value,
    actor: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO param_versions(table_id, record_key, version, action, snapshot, actor, created_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(table_id)
    .bind(record_key)
    .bind(version)
    .bind(action)
    .bind(body.to_string())
    .bind(actor)
    .bind(Utc::now().to_rfc3339())
    .execute(&mut **tx)
    .await?;
    Ok(())
}

fn map_alarm(row: &sqlx::any::AnyRow) -> Result<AlarmRecord, sqlx::Error> {
    Ok(AlarmRecord {
        id: row.try_get("id")?,
        occurred_at: read_text(row, "occurred_at")?,
        last_seen_at: read_text(row, "last_seen_at")?,
        level: read_text(row, "level")?,
        category: read_text(row, "category")?,
        title: read_text(row, "title")?,
        content: read_text(row, "content")?,
        line_id: read_optional_text(row, "line_id")?,
        line_name: read_optional_text(row, "line_name")?,
        device_id: read_optional_text(row, "device_id")?,
        source: read_text(row, "source")?,
        status: read_text(row, "status")?,
        silenced_until: read_optional_text(row, "silenced_until")?,
        recovered: row.try_get::<i64, _>("recovered")? != 0,
        recovered_at: read_optional_text(row, "recovered_at")?,
        handled_by: read_optional_text(row, "handled_by")?,
        handled_at: read_optional_text(row, "handled_at")?,
        handling_note: read_text(row, "handling_note")?,
        revision: row.try_get("revision")?,
    })
}

fn map_fault(row: &sqlx::any::AnyRow) -> StoreResult<FaultRecord> {
    let wave: String = read_text(row, "wave_file_ids")?;
    Ok(FaultRecord {
        record_id: read_text(row, "record_id")?,
        occurred_at: read_text(row, "occurred_at")?,
        line: read_text(row, "line")?,
        line_id: read_optional_text(row, "line_id")?,
        fault_type: read_text(row, "fault_type")?,
        distance_km: row.try_get("distance_km")?,
        distance_a_km: row.try_get("distance_a_km")?,
        distance_b_km: row.try_get("distance_b_km")?,
        confidence: row.try_get("confidence")?,
        status: read_text(row, "status")?,
        wave_file_ids: serde_json::from_str(&wave).unwrap_or(serde_json::json!({})),
        review_note: read_text(row, "review_note")?,
        review_revision: row.try_get("review_revision")?,
    })
}

fn map_wave(row: &sqlx::any::AnyRow) -> StoreResult<WaveMetadata> {
    let ratio: Option<i64> = row.try_get("ratio_u32")?;
    let gps: i64 = row.try_get("gps_valid")?;
    Ok(WaveMetadata {
        wave_id: read_text(row, "wave_id")?,
        device_id: read_text(row, "device_id")?,
        packet_type: row.try_get::<i64, _>("packet_type")? as u8,
        wave_kind: read_text(row, "wave_kind")?,
        profile: read_text(row, "profile")?,
        encoding: read_text(row, "encoding")?,
        channel_count: row.try_get::<i64, _>("channel_count")? as u8,
        sample_count: row.try_get::<i64, _>("sample_count")? as u64,
        sample_rate_hz: row.try_get("sample_rate_hz")?,
        sample_rate_source: read_text(row, "sample_rate_source")?,
        ratio_u32: ratio.map(|value| value as u32),
        gps_valid: gps != 0,
        clock_text: read_optional_text(row, "clock_text")?,
        integrity: read_text(row, "integrity")?,
        pack_status: read_optional_text(row, "pack_status")?,
        raw_digest: read_text(row, "raw_digest")?,
        received_at: read_text(row, "received_at")?,
    })
}

static ROLE_PERMISSION_META_WARNED: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

fn warn_role_permission_meta_once(role: &str, reason: &str) {
    let slot = ROLE_PERMISSION_META_WARNED.get_or_init(|| Mutex::new(HashSet::new()));
    let key = format!("{role}:{reason}");
    if let Ok(mut seen) = slot.lock() {
        if seen.insert(key) {
            eprintln!("警告：角色 {role} 的 meta 权限{reason}");
        }
    }
}

/// 解析 `meta.role_permissions:{role}`；仅 `"*"` 分支生效，其余忽略（登录不因解析失败报错）。
fn parse_stored_role_permissions_meta(role: &str, value: &str) -> Vec<String> {
    let parsed: Vec<String> = match serde_json::from_str(value) {
        Ok(items) => items,
        Err(_) => {
            if is_known_builtin_role(role) {
                warn_role_permission_meta_once(role, " JSON 解析失败，已忽略，改用内置列表");
            } else {
                warn_unknown_role_permissions_once(role);
            }
            return Vec::new();
        }
    };
    if parsed.iter().any(|item| item == "*") {
        return parsed;
    }
    if !parsed.is_empty() {
        if is_known_builtin_role(role) {
            warn_role_permission_meta_once(role, " 存的是非 \"*\" 列表，已忽略，改用内置列表");
        } else {
            warn_unknown_role_permissions_once(role);
        }
    }
    Vec::new()
}

fn is_known_builtin_role(role: &str) -> bool {
    matches!(role, "admin" | "operator" | "gateway" | "viewer")
}

/// 读库 meta 含 `"*"` 时的内存展开（N-52：仅 admin 展开为 33 项；其它已知内置角色回落内置列表）。
pub fn expand_stored_role_permissions(role: &str, stored: &[String]) -> Vec<String> {
    if !stored.iter().any(|item| item == "*") {
        return Vec::new();
    }
    if role == "admin" {
        warn_role_permission_meta_once(role, " 存为 \"*\"，已在内存中展开为显式权限列表");
        return admin_role_permissions();
    }
    if is_known_builtin_role(role) {
        warn_role_permission_meta_once(role, " 存为 \"*\"，已忽略，改用内置列表");
        return builtin_role_permissions(role);
    }
    warn_unknown_role_permissions_once(role);
    Vec::new()
}

fn warn_unknown_role_permissions_once(role: &str) {
    warn_role_permission_meta_once(role, " 无法识别，权限为空");
}

/// 一条运行时指标采样。读不到的数据面计数写 `None`，不写 0 冒充「真的没有」。
#[derive(Debug, Clone, Serialize)]
pub struct MetricSample {
    pub sampled_at: String,
    pub uptime_seconds: i64,
    pub inflight: i64,
    pub pool_size: i64,
    pub pool_idle: i64,
    pub pool_max: i64,
    pub faults_total: Option<i64>,
    pub quarantine_pending: Option<i64>,
    pub latency_upload_p95_ms: Option<f64>,
    pub latency_process_p95_ms: Option<f64>,
    pub timeout_total: i64,
    pub rejected_total: i64,
    pub rate_limited_total: i64,
    pub connections_active: i64,
    pub alerts_warn: i64,
    pub alerts_critical: i64,
}

impl Store {
    /// 追加一条指标采样。
    pub async fn insert_metric_sample(&self, sample: &MetricSample) -> StoreResult<()> {
        sqlx::query(
            "INSERT INTO metric_samples(sampled_at, uptime_seconds, inflight, pool_size, pool_idle, pool_max, \
             faults_total, quarantine_pending, latency_upload_p95_ms, latency_process_p95_ms, timeout_total, \
             rejected_total, rate_limited_total, connections_active, alerts_warn, alerts_critical) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&sample.sampled_at)
        .bind(sample.uptime_seconds)
        .bind(sample.inflight)
        .bind(sample.pool_size)
        .bind(sample.pool_idle)
        .bind(sample.pool_max)
        .bind(sample.faults_total)
        .bind(sample.quarantine_pending)
        .bind(sample.latency_upload_p95_ms)
        .bind(sample.latency_process_p95_ms)
        .bind(sample.timeout_total)
        .bind(sample.rejected_total)
        .bind(sample.rate_limited_total)
        .bind(sample.connections_active)
        .bind(sample.alerts_warn)
        .bind(sample.alerts_critical)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// 取最近 `limit` 条采样，按时间正序返回（给界面直接画，不用再翻）。
    pub async fn list_metric_samples(&self, limit: i64) -> StoreResult<Vec<MetricSample>> {
        let rows = sqlx::query(
            "SELECT sampled_at, uptime_seconds, inflight, pool_size, pool_idle, pool_max, faults_total, \
             quarantine_pending, latency_upload_p95_ms, latency_process_p95_ms, timeout_total, rejected_total, \
             rate_limited_total, connections_active, alerts_warn, alerts_critical \
             FROM metric_samples ORDER BY sampled_at DESC, id DESC LIMIT ?",
        )
        .bind(limit.clamp(1, 5_000))
        .fetch_all(&self.pool)
        .await?;
        let mut samples: Vec<MetricSample> = rows
            .iter()
            .map(|row| MetricSample {
                sampled_at: row.get("sampled_at"),
                uptime_seconds: row.get("uptime_seconds"),
                inflight: row.get("inflight"),
                pool_size: row.get("pool_size"),
                pool_idle: row.get("pool_idle"),
                pool_max: row.get("pool_max"),
                faults_total: row.get("faults_total"),
                quarantine_pending: row.get("quarantine_pending"),
                latency_upload_p95_ms: row.get("latency_upload_p95_ms"),
                latency_process_p95_ms: row.get("latency_process_p95_ms"),
                timeout_total: row.get("timeout_total"),
                rejected_total: row.get("rejected_total"),
                rate_limited_total: row.get("rate_limited_total"),
                connections_active: row.get("connections_active"),
                alerts_warn: row.get("alerts_warn"),
                alerts_critical: row.get("alerts_critical"),
            })
            .collect();
        samples.reverse();
        Ok(samples)
    }

    /// 删除 `before_at` 之前的采样，返回删除行数。
    pub async fn prune_metric_samples(&self, before_at: &str) -> StoreResult<u64> {
        let result = sqlx::query("DELETE FROM metric_samples WHERE sampled_at < ?")
            .bind(before_at)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected())
    }

    /// 清理已结束的历史任务行。
    ///
    /// docx 段 236 的保留策略只覆盖冷数据表与审计日志，任务表 `jobs` 一直没人清：单端测距、
    /// 波形导入、故障归档每跑一次都会留一行，长期运行会把在线库撑大。这里只删「已结束」的状态
    /// （succeeded/failed/cancelled），运行中（queued/running）一律保留——正在跑的任务不能被清掉。
    pub async fn prune_finished_jobs(&self, before_created_at: &str) -> StoreResult<u64> {
        let result = sqlx::query(
            "DELETE FROM jobs WHERE created_at < ? AND status IN ('succeeded', 'failed', 'cancelled')",
        )
        .bind(before_created_at)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected())
    }

    /// 任务表规模：总数与未结束数量，给指标与面板看。
    pub async fn count_jobs(&self) -> StoreResult<(i64, i64)> {
        let row = sqlx::query(
            "SELECT COUNT(*) AS total, \
             COALESCE(SUM(CASE WHEN status IN ('succeeded', 'failed', 'cancelled') THEN 0 ELSE 1 END), 0) AS running \
             FROM jobs",
        )
        .fetch_one(&self.pool)
        .await?;
        let total: i64 = row.try_get("total")?;
        let running: i64 = row.try_get("running")?;
        Ok((total, running))
    }

    /// 当前库里的业务表清单（MariaDB 走 information_schema，SQLite 走 sqlite_master）。
    ///
    /// 用「枚举真实表」而不是写死名单：以后加表不用改这里；只接受 `[a-z0-9_]` 形式的表名，
    /// 免得把信息模式里的怪名字带进 `COUNT(*)` 拼接。
    pub async fn user_tables(&self) -> StoreResult<Vec<String>> {
        let sql = if self.is_mariadb() {
            "SELECT table_name AS name FROM information_schema.tables \
             WHERE table_schema = DATABASE() AND table_type = 'BASE TABLE' ORDER BY table_name"
        } else {
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name"
        };
        let rows = sqlx::query(sql).fetch_all(&self.pool).await?;
        let mut names = Vec::with_capacity(rows.len());
        for row in rows {
            let name: String = row.try_get("name")?;
            let plain = !name.is_empty()
                && name.len() <= 64
                && name
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
            if plain {
                names.push(name);
            }
        }
        Ok(names)
    }

    /// 每张表的行数：`COUNT(*)` 逐表现算（不是统计估算），给「库容与保留」面板看。
    pub async fn table_row_counts(&self) -> StoreResult<Vec<(String, i64)>> {
        let names = self.user_tables().await?;
        let mut counts = Vec::with_capacity(names.len());
        for name in names {
            let sql = format!("SELECT COUNT(*) AS n FROM {name}");
            let row = sqlx::query(&sql).fetch_one(&self.pool).await?;
            let n: i64 = row.try_get("n")?;
            counts.push((name, n));
        }
        Ok(counts)
    }

    /// 库规模（字节）。MariaDB 取 information_schema 的 data_length + index_length（InnoDB 估算值，
    /// 含索引）；SQLite 取 page_count × page_size（真实文件页数）。读不到就返回 `None`，不编造 0。
    /// `SUM(...)` 在 MariaDB 上是 DECIMAL、在 SQLite 上是 INTEGER，`Any` 驱动解出来的
    /// Rust 类型并不一致；这里按 i64 → f64 → 字符串依次尝试，读不到返回 `None`（不写 0 冒充）。
    fn bytes_from_any_row(row: &sqlx::any::AnyRow) -> Option<u64> {
        if let Ok(value) = row.try_get::<i64, _>("bytes") {
            return Some(value.max(0) as u64);
        }
        if let Ok(Some(value)) = row.try_get::<Option<i64>, _>("bytes") {
            return Some(value.max(0) as u64);
        }
        if let Ok(Some(value)) = row.try_get::<Option<f64>, _>("bytes") {
            return Some(value.max(0.0).round() as u64);
        }
        if let Ok(Some(value)) = row.try_get::<Option<String>, _>("bytes") {
            if let Ok(parsed) = value.trim().parse::<f64>() {
                return Some(parsed.max(0.0).round() as u64);
            }
        }
        None
    }

    pub async fn database_bytes(&self) -> StoreResult<Option<u64>> {
        if self.is_mariadb() {
            let row = sqlx::query(
                "SELECT CAST(COALESCE(SUM(data_length + index_length), 0) AS SIGNED) AS bytes \
                 FROM information_schema.tables WHERE table_schema = DATABASE()",
            )
            .fetch_one(&self.pool)
            .await;
            return Ok(match row {
                Ok(row) => Self::bytes_from_any_row(&row),
                Err(_) => None,
            });
        }
        let row = sqlx::query(
            "SELECT (SELECT page_count FROM pragma_page_count()) * (SELECT page_size FROM pragma_page_size()) AS bytes",
        )
        .fetch_one(&self.pool)
        .await;
        Ok(match row {
            Ok(row) => Self::bytes_from_any_row(&row),
            Err(_) => None,
        })
    }
}

#[cfg(test)]
fn role_permission_meta_warned_keys_snapshot() -> HashSet<String> {
    ROLE_PERMISSION_META_WARNED
        .get_or_init(|| Mutex::new(HashSet::new()))
        .lock()
        .map(|guard| guard.clone())
        .unwrap_or_else(|poisoned| poisoned.into_inner().clone())
}

fn permissions_for_role(role: &str, stored: &[String]) -> Vec<String> {
    if stored.iter().any(|item| item == "*") {
        return expand_stored_role_permissions(role, stored);
    }
    if !is_known_builtin_role(role) {
        warn_unknown_role_permissions_once(role);
        return Vec::new();
    }
    builtin_role_permissions(role)
}

fn builtin_role_permissions(role: &str) -> Vec<String> {
    match role {
        "admin" => admin_role_permissions(),
        "operator" => operator_role_permissions(),
        "gateway" => vec!["ingestion.write".into()],
        "viewer" => viewer_role_permissions(),
        _ => Vec::new(),
    }
}

/// §1 operator 25 项（与 `api/src/auth.rs` `OPERATOR_PERMISSIONS`、补充契约 §1 逐项一致）。
fn operator_role_permissions() -> Vec<String> {
    [
        "alarms.read",
        "alarms.write",
        "analysis.read",
        "analysis.run",
        "audit.read",
        "devices.read",
        "diagnostics.read",
        "events.read",
        "exports.create",
        "faults.read",
        "faults.review",
        "jobs.cancel",
        "jobs.read",
        "links.commands.submit",
        "links.read",
        "location.write",
        "monitor.read",
        "notifications.read",
        "notifications.write",
        "parameters.read",
        "parameters.write",
        "realtime.read",
        "reports.create",
        "topology.read",
        "waves.import",
        "waves.read",
    ]
    .iter()
    .map(|item| (*item).to_string())
    .collect()
}

/// §1 viewer 14 项（与 `auth.rs`/`role-permissions.ts`/补充契约一致；`auth.rs` 无静态 viewer 主体）。
fn viewer_role_permissions() -> Vec<String> {
    [
        "alarms.read",
        "analysis.read",
        "devices.read",
        "diagnostics.read",
        "events.read",
        "faults.read",
        "jobs.read",
        "links.read",
        "monitor.read",
        "notifications.read",
        "parameters.read",
        "realtime.read",
        "topology.read",
        "waves.read",
    ]
    .iter()
    .map(|item| (*item).to_string())
    .collect()
}

fn admin_role_permissions() -> Vec<String> {
    [
        "admin.backups.read",
        "admin.backups.write",
        "admin.migrations.manage",
        "admin.users.manage",
        "alarms.read",
        "alarms.write",
        "analysis.read",
        "analysis.run",
        "audit.read",
        "devices.read",
        "devices.reset",
        "diagnostics.read",
        "diagnostics.write",
        "events.read",
        "exports.create",
        "faults.read",
        "faults.review",
        "jobs.cancel",
        "jobs.read",
        "links.commands.submit",
        "links.manage",
        "links.read",
        "location.write",
        "monitor.read",
        "notifications.read",
        "notifications.write",
        "ops.ha.switchover",
        "ops.manage",
        "parameters.read",
        "parameters.write",
        "realtime.read",
        "reports.create",
        "topology.read",
        "topology.write",
        "waves.import",
        "waves.read",
        "databases.read",
        "databases.manage",
    ]
    .iter()
    .map(|item| (*item).to_string())
    .collect()
}

fn principal_for_role(
    subject: &str,
    user_id: Option<i64>,
    role: &str,
    stored: &[String],
) -> Principal {
    let permissions = permissions_for_role(role, stored);
    Principal {
        subject: subject.to_string(),
        user_id,
        roles: vec![role.to_string()],
        permissions,
    }
}

pub fn legacy_principal(subject: &str) -> Principal {
    principal_for_role(subject, None, subject, &[])
}

#[cfg(test)]
fn admin_permissions() -> Vec<String> {
    admin_role_permissions()
}

#[cfg(test)]
fn operator_permissions() -> Vec<String> {
    operator_role_permissions()
}

#[cfg(test)]
fn viewer_permissions() -> Vec<String> {
    viewer_role_permissions()
}

#[cfg(test)]
mod role_permission_tests {
    use super::*;
    use super::{admin_permissions, operator_permissions, viewer_permissions};

    #[test]
    fn admin_stored_wildcard_expands_to_full_list() {
        let expanded = expand_stored_role_permissions("admin", &["*".into()]);
        let expected = admin_role_permissions();
        assert_eq!(expanded.len(), expected.len());
        for permission in &expected {
            assert!(expanded.contains(permission), "缺少 {permission}");
        }
    }

    // 依据 CTO 13:15 N-52 裁定，取代 13:02。
    #[test]
    fn non_admin_stored_wildcard_falls_back_to_builtin() {
        assert_eq!(
            expand_stored_role_permissions("operator", &["*".into()]),
            builtin_role_permissions("operator")
        );
        assert_eq!(
            expand_stored_role_permissions("viewer", &["*".into()]),
            builtin_role_permissions("viewer")
        );
        assert!(expand_stored_role_permissions("custom_role", &["*".into()]).is_empty());
    }

    #[test]
    fn operator_stored_explicit_list_falls_back_to_builtin_without_debug_frame() {
        let permissions = permissions_for_role("operator", &["links.commands.debug_frame".into()]);
        assert_eq!(permissions, builtin_role_permissions("operator"));
        assert!(!permissions.contains(&"links.commands.debug_frame".to_string()));
    }

    #[test]
    fn operator_stored_wildcard_falls_back_to_builtin() {
        assert_eq!(
            permissions_for_role("operator", &["*".into()]),
            builtin_role_permissions("operator")
        );
    }

    #[test]
    fn permissions_for_role_without_stored_uses_builtin_admin() {
        let permissions = permissions_for_role("admin", &[]);
        assert_eq!(permissions.len(), admin_role_permissions().len());
    }

    #[test]
    fn non_wildcard_meta_list_falls_back_to_builtin_admin() {
        let permissions = permissions_for_role("admin", &["links.commands.debug_frame".into()]);
        assert_eq!(permissions, admin_role_permissions());
    }

    #[test]
    fn invalid_meta_json_falls_back_to_builtin_admin() {
        assert!(parse_stored_role_permissions_meta("admin", "not-json").is_empty());
        let permissions = permissions_for_role("admin", &[]);
        assert_eq!(permissions, admin_role_permissions());
    }

    #[test]
    fn viewer_without_meta_uses_builtin_viewer_list() {
        assert_eq!(
            permissions_for_role("viewer", &[]),
            viewer_role_permissions()
        );
    }

    // 依据 CTO 13:23 裁定：persistence operator 与 auth.rs OPERATOR_PERMISSIONS 一致。
    #[test]
    fn operator_without_meta_uses_builtin_operator_list() {
        let permissions = permissions_for_role("operator", &[]);
        let expected = operator_role_permissions();
        // 26 条：docx §4.7 段 110/111 的人工补发需要 notifications.write。
        assert_eq!(permissions.len(), 26);
        assert_eq!(permissions, expected);
        assert!(permissions.contains(&"notifications.write".to_string()));
        assert!(!permissions.contains(&"devices.write".to_string()));
    }

    #[test]
    fn unknown_role_without_meta_has_empty_permissions() {
        assert!(permissions_for_role("custom_role", &[]).is_empty());
    }

    // 依据补充契约 §1 L53：未知角色 warn 且 permissions 为空。
    #[test]
    fn unknown_role_without_meta_records_warn_dedup_key() {
        let role = "custom_role_warn_dedup_key";
        assert!(permissions_for_role(role, &[]).is_empty());
        let keys = role_permission_meta_warned_keys_snapshot();
        assert!(keys.contains(&format!("{role}: 无法识别，权限为空")));
    }

    #[test]
    fn operator_invalid_meta_json_falls_back_to_builtin_list() {
        assert!(parse_stored_role_permissions_meta("operator", "not-json").is_empty());
        assert_eq!(
            permissions_for_role("operator", &[]),
            operator_role_permissions()
        );
    }

    #[test]
    fn gateway_stored_wildcard_falls_back_to_single_builtin_permission() {
        let permissions = permissions_for_role("gateway", &["*".into()]);
        assert_eq!(permissions, builtin_role_permissions("gateway"));
        assert_eq!(permissions, vec!["ingestion.write".to_string()]);
    }

    #[test]
    fn gateway_stored_non_wildcard_meta_falls_back_to_builtin() {
        assert!(parse_stored_role_permissions_meta("gateway", "[\"faults.read\"]").is_empty());
        assert_eq!(
            permissions_for_role("gateway", &[]),
            vec!["ingestion.write".to_string()]
        );
    }

    #[test]
    fn operator_has_alarms_write_not_devices_reset() {
        let principal = legacy_principal("operator");
        assert_eq!(principal.permissions, operator_permissions());
        assert!(principal.allows("alarms.write"));
        assert!(!principal.allows("devices.reset"));
        assert!(!principal.allows("diagnostics.write"));
        assert!(principal.allows("location.write"));
    }

    #[test]
    fn viewer_has_no_admin_prefix_permissions() {
        let principal = legacy_principal("viewer");
        assert_eq!(principal.permissions, viewer_permissions());
        assert!(!principal.allows("audit.read"));
        assert!(!principal.allows("admin.backups.read"));
    }

    #[test]
    fn admin_is_explicit_not_wildcard() {
        let principal = legacy_principal("admin");
        assert_eq!(principal.permissions, admin_permissions());
        assert!(principal.allows("links.manage"));
        assert!(principal.allows("topology.write"));
        assert!(principal.allows("devices.reset"));
        assert!(!principal.permissions.iter().any(|item| item == "*"));
        assert!(!principal.allows("links.commands.debug_frame"));
        assert!(!principal.allows("ingestion.write"));
    }

    #[test]
    fn unknown_role_has_no_permissions() {
        let principal = legacy_principal("custom");
        assert!(principal.permissions.is_empty());
    }
}

fn hash_password(password: &str) -> StoreResult<String> {
    let salt = SaltString::encode_b64(&Uuid::new_v4().into_bytes())
        .map_err(|error| StoreError::Message(error.to_string()))?;
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(|error| StoreError::Message(error.to_string()))
}

fn verify_password(password: &str, hash: &str) -> bool {
    let Ok(parsed) = PasswordHash::new(hash) else {
        return false;
    };
    Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok()
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub fn wave_kind(packet_type: u8) -> &'static str {
    match packet_type {
        0x01 => "traveling_wave_current",
        0x03 => "power_frequency_current",
        0x04 => "traveling_wave_voltage",
        0x05 => "power_frequency_voltage",
        0x09 => "hazard_current",
        _ => "unknown",
    }
}

#[cfg(test)]
mod pool_settings_tests {
    use super::*;

    #[test]
    fn defaults_follow_the_engine() {
        assert_eq!(resolve_pool_settings(false, None, None).0, 8);
        assert_eq!(resolve_pool_settings(true, None, None).0, 16);
        assert_eq!(
            resolve_pool_settings(false, None, None).1,
            Duration::from_millis(5000)
        );
    }

    #[test]
    fn environment_overrides_are_clamped() {
        // 0 与非法文本当作没写，不许把池配成 0 连接。
        assert_eq!(resolve_pool_settings(false, Some("0"), Some("0")).0, 8);
        assert_eq!(resolve_pool_settings(false, Some("abc"), None).0, 8);
        assert_eq!(resolve_pool_settings(false, Some(" 24 "), None).0, 24);
        // 上限 128：再大也不许绕过，否则 SQLite 写锁只会排队更久。
        assert_eq!(resolve_pool_settings(false, Some("900"), None).0, 128);
        assert_eq!(
            resolve_pool_settings(false, None, Some("60000")).1,
            Duration::from_millis(60000)
        );
        assert_eq!(
            resolve_pool_settings(false, None, Some("-5")).1,
            Duration::from_millis(5000)
        );
    }
}

#[cfg(test)]
mod busy_retry_tests {
    use super::*;

    #[test]
    fn 锁冲突消息认得出而真实故障认不出() {
        assert!(busy_message(
            "error returned from database: (code: 5) database is locked"
        ));
        assert!(busy_message("database table is locked: waves"));
        assert!(!busy_message(
            "error returned from database: (code: 1) no such table: waves"
        ));
        assert!(!busy_message("connection refused"));
    }

    #[test]
    fn 重试参数缺省三次二十毫秒且越界回落() {
        assert_eq!(bus_retry_settings_from(None, None), (3, 20));
        assert_eq!(bus_retry_settings_from(Some("5"), Some("50")), (5, 50));
        assert_eq!(bus_retry_settings_from(Some("0"), Some("0")), (3, 20));
        assert_eq!(bus_retry_settings_from(Some("99"), Some("9999")), (3, 20));
        assert_eq!(bus_retry_settings_from(Some("abc"), Some("-5")), (3, 20));
    }
}
