//! 领域类型与口径常量。
use serde::{Deserialize, Serialize};

pub mod comtrade_import;
pub mod frame_signature;
pub mod parse_rules;
pub mod wave_all;
pub mod wave_table;
pub mod wave_quality;

pub const SCHEMA_REVISION: &str = "rust-platform-2026-11-02-regional-databases";


#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Page<T> {
    pub records: Vec<T>,
    pub total: i64,
    pub offset: i64,
    pub limit: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FaultRecord {
    pub record_id: String,
    pub occurred_at: String,
    pub line: String,
    pub line_id: Option<String>,
    pub fault_type: String,
    pub distance_km: Option<f64>,
    pub distance_a_km: Option<f64>,
    pub distance_b_km: Option<f64>,
    pub confidence: Option<f64>,
    pub status: String,
    pub wave_file_ids: serde_json::Value,
    pub review_note: String,
    pub review_revision: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WaveMetadata {
    pub wave_id: String,
    pub device_id: String,
    pub packet_type: u8,
    pub wave_kind: String,
    pub profile: String,
    pub encoding: String,
    pub channel_count: u8,
    pub sample_count: u64,
    pub sample_rate_hz: Option<f64>,
    pub sample_rate_source: String,
    pub ratio_u32: Option<u32>,
    pub gps_valid: bool,
    pub clock_text: Option<String>,
    pub integrity: String,
    pub pack_status: Option<String>,
    pub raw_digest: String,
    pub received_at: String,
}

/// 需求①「采集数据质量」的统一口径：窗口内入库波形数、被隔离报文数与最集中的隔离原因。
///
/// 含义边界：只统计平台收到并落库/留存的记录；装置侧丢包没有计数器，无法测，
/// 不能拿「没有故障波形」当成「数据质量好」。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IngestQuality {
    pub window_hours: i64,
    pub waves_in_window: i64,
    pub last_wave_at: Option<String>,
    pub quarantine_in_window: i64,
    pub quarantine_pending: i64,
    pub reasons: Vec<(String, i64)>,
}

/// docx §4.4 三级告警：一级紧急、二级预警、三级提示。
pub const ALARM_LEVELS: [&str; 3] = ["critical", "warning", "info"];

/// 告警策略参数的取值范围（docx 段 62「告警分级参数：阈值 / 延时 / 屏蔽」）。
///
/// 延时上限 1 小时、屏蔽上限 24 小时：再长就不该用告警策略表达，应该直接停用该分类。
pub const ALARM_DELAY_MAX_SECONDS: i64 = 3_600;

/// 屏蔽窗口秒数上限（24 小时）。
pub const ALARM_SILENCE_MAX_SECONDS: i64 = 86_400;

/// 告警等级排序权重：数值越小越紧急。
pub fn alarm_level_rank(level: &str) -> u8 {
    match level {
        "critical" => 1,
        "warning" => 2,
        _ => 3,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AlarmRecord {
    pub id: i64,
    pub occurred_at: String,
    pub last_seen_at: String,
    /// critical / warning / info
    pub level: String,
    /// 告警类型（线路跳闸、装置离线、通信中断、波形异常…）
    pub category: String,
    pub title: String,
    pub content: String,
    pub line_id: Option<String>,
    pub line_name: Option<String>,
    pub device_id: Option<String>,
    /// manual / rule / diagnosis / device
    pub source: String,
    /// active / acknowledged / suppressed / resolved
    pub status: String,
    /// 延时屏蔽到期时间；早于当前时间即视为恢复
    pub silenced_until: Option<String>,
    /// 恢复判定：现场或规则确认故障已恢复
    pub recovered: bool,
    pub recovered_at: Option<String>,
    pub handled_by: Option<String>,
    pub handled_at: Option<String>,
    pub handling_note: String,
    pub revision: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Principal {
    pub subject: String,
    pub user_id: Option<i64>,
    pub roles: Vec<String>,
    pub permissions: Vec<String>,
}

impl Principal {
    pub fn allows(&self, permission: &str) -> bool {
        self.permissions.iter().any(|item| item == permission)
    }
}
