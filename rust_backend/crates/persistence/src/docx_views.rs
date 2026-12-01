//! docx 段 117–225：12 张表的**只读兼容视图**。
//!
//! docx 第 6 章按「表名 + 固定列」验收库表结构，但本平台的物理表是按业务边界设计的
//! （`generic_records` 承载参数库、`waves` 承载波形、`fault_records`/`alarm_records`/
//! `audit_logs` 承载结果类数据）。为了让甲方能按 docx 的列名直接查库，这里为 12 张表
//! 各建一个只读视图：视图名带 `tb_` 前缀（docx 点名的 `tb_audit_log`、`tb_device_info`
//! 原样使用），列名用 docx 中文原文，值一律从既有物理表投影。
//!
//! 三条硬约束（也是本模块存在的理由）：
//! - **只读**：视图不能成为第二条写路径。参数与结果仍只从 API 写。
//! - **不伪造**：平台确实没有的字段（如装置通讯延时、装置工频电流值）照样给列，
//!   但值恒为 `NULL`，并在 `source` 里写明「平台无该数据源」，不做假数据。
//! - **不引方言分支到调用方**：SQLite 用 `json_extract` + `strftime`，MariaDB 用
//!   `JSON_EXTRACT` + `UNIX_TIMESTAMP`，同一个视图定义生成两份 DDL。
//!
//! 视图在 `Store::migrate()` 里创建（`init-schema` 与普通启动都会走到），
//! 因此老库升级后无需额外步骤。

use serde_json::{json, Value};

use crate::{Store, StoreResult};

/// 视图列的类型。只用于文档与 API 输出，DDL 里会按方言转成对应 CAST。
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DocxKind {
    /// docx「整形数」
    Integer,
    /// docx「浮点数」
    Float,
    /// docx「字符串」/「选项」/「年月日」
    Text,
    /// docx「世纪秒」/「世纪秒+毫秒」
    Timestamp,
    /// docx 只写「时间」的字段：给人看的「YYYY-MM-DD HH:MM:SS」
    DateTime,
}

impl DocxKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Integer => "整形数",
            Self::Float => "浮点数",
            Self::Text => "字符串",
            Self::Timestamp => "世纪秒",
            Self::DateTime => "日期时间",
        }
    }
}

/// 一列：docx 字段名 + 类型 + 取值表达式 + 单位/区间 + 来源说明。
///
/// `expr` 是一个小模板：
/// - `{json:key}` → 从 `generic_records.body` 里取字段（两个方言各自展开）
/// - `{epoch:col}` → 把 RFC3339 文本列换成世纪秒（docx 明写「世纪秒」的列用这个）
/// - `{datetime:col}` → 把 RFC3339 文本列换成「YYYY-MM-DD HH:MM:SS」（docx 只写「时间」的列用这个）
/// - `{rowno:col}` → 行号
/// - 其他原样进入 SQL（物理列名、`NULL`、`CASE …`、字符串字面量）
#[derive(Clone)]
pub struct DocxColumn {
    pub name: &'static str,
    pub kind: DocxKind,
    pub expr: &'static str,
    pub unit: &'static str,
    pub source: &'static str,
}

/// 一张 docx 表对应的兼容视图。
pub struct DocxTable {
    /// API 路径里的键，与 `view` 同名不带前缀，便于对照。
    pub key: &'static str,
    pub view: &'static str,
    /// docx 章节号（如 `5.1.1`）。
    pub section: &'static str,
    /// docx 表名原文。
    pub title: &'static str,
    /// docx 正文段落范围。
    pub paragraphs: &'static str,
    /// 物理来源（表 / 泛型表 ID）。
    pub origin: &'static str,
    /// FROM 子句（不含 `SELECT`）。
    pub from: &'static str,
    /// 口径：哪些列是 `NULL`、为什么。
    pub caliber: &'static str,
    /// docx 写「预留接口8-10个」的表挂上预留列（没有的表给空切片）。
    pub reserved: &'static [DocxColumn],
    pub columns: &'static [DocxColumn],
}

/// docx 参数库表写「预留接口8-10个」：V1 参数表正好有 reserved_01~reserved_10。
const RESERVED_JSON: &[DocxColumn] = &[
    DocxColumn { name: "预留接口1", kind: DocxKind::Text, expr: "{json:reserved_01}", unit: "", source: "V1 参数表 reserved_01" },
    DocxColumn { name: "预留接口2", kind: DocxKind::Text, expr: "{json:reserved_02}", unit: "", source: "V1 参数表 reserved_02" },
    DocxColumn { name: "预留接口3", kind: DocxKind::Text, expr: "{json:reserved_03}", unit: "", source: "V1 参数表 reserved_03" },
    DocxColumn { name: "预留接口4", kind: DocxKind::Text, expr: "{json:reserved_04}", unit: "", source: "V1 参数表 reserved_04" },
    DocxColumn { name: "预留接口5", kind: DocxKind::Text, expr: "{json:reserved_05}", unit: "", source: "V1 参数表 reserved_05" },
    DocxColumn { name: "预留接口6", kind: DocxKind::Text, expr: "{json:reserved_06}", unit: "", source: "V1 参数表 reserved_06" },
    DocxColumn { name: "预留接口7", kind: DocxKind::Text, expr: "{json:reserved_07}", unit: "", source: "V1 参数表 reserved_07" },
    DocxColumn { name: "预留接口8", kind: DocxKind::Text, expr: "{json:reserved_08}", unit: "", source: "V1 参数表 reserved_08" },
    DocxColumn { name: "预留接口9", kind: DocxKind::Text, expr: "{json:reserved_09}", unit: "", source: "V1 参数表 reserved_09" },
    DocxColumn { name: "预留接口10", kind: DocxKind::Text, expr: "{json:reserved_10}", unit: "", source: "V1 参数表 reserved_10" },
];

/// docx 实时库的文件列表也写「预留接口8-10个」，但 `waves` 没有预留字段：给列不给值。
const RESERVED_NULL: &[DocxColumn] = &[
    DocxColumn { name: "预留接口1", kind: DocxKind::Text, expr: "NULL", unit: "", source: "docx 预留槽位，waves 无对应字段（NULL）" },
    DocxColumn { name: "预留接口2", kind: DocxKind::Text, expr: "NULL", unit: "", source: "docx 预留槽位，waves 无对应字段（NULL）" },
    DocxColumn { name: "预留接口3", kind: DocxKind::Text, expr: "NULL", unit: "", source: "docx 预留槽位，waves 无对应字段（NULL）" },
    DocxColumn { name: "预留接口4", kind: DocxKind::Text, expr: "NULL", unit: "", source: "docx 预留槽位，waves 无对应字段（NULL）" },
    DocxColumn { name: "预留接口5", kind: DocxKind::Text, expr: "NULL", unit: "", source: "docx 预留槽位，waves 无对应字段（NULL）" },
    DocxColumn { name: "预留接口6", kind: DocxKind::Text, expr: "NULL", unit: "", source: "docx 预留槽位，waves 无对应字段（NULL）" },
    DocxColumn { name: "预留接口7", kind: DocxKind::Text, expr: "NULL", unit: "", source: "docx 预留槽位，waves 无对应字段（NULL）" },
    DocxColumn { name: "预留接口8", kind: DocxKind::Text, expr: "NULL", unit: "", source: "docx 预留槽位，waves 无对应字段（NULL）" },
    DocxColumn { name: "预留接口9", kind: DocxKind::Text, expr: "NULL", unit: "", source: "docx 预留槽位，waves 无对应字段（NULL）" },
    DocxColumn { name: "预留接口10", kind: DocxKind::Text, expr: "NULL", unit: "", source: "docx 预留槽位，waves 无对应字段（NULL）" },
];

/// 空槽位：docx 要求有这一列，但平台没有对应数据源。
const fn empty_slot(name: &'static str, kind: DocxKind, reason: &'static str) -> DocxColumn {
    DocxColumn { name, kind, expr: "NULL", unit: "", source: reason }
}

/// 装置最新一条通讯日志（`link_comm_logs` 按 `occurred_at` 倒序取第一条）。
const LATEST_COMM: &str = "(SELECT device_id, event, occurred_at FROM (\
     SELECT device_id, event, occurred_at, \
     ROW_NUMBER() OVER (PARTITION BY device_id ORDER BY occurred_at DESC) AS rn \
     FROM link_comm_logs WHERE device_id IS NOT NULL) ranked_comm WHERE rn = 1) latest_comm";

/// 装置最新一条波形（用于对时状态）。
const LATEST_WAVE: &str = "(SELECT device_id, gps_valid, received_at FROM (\
     SELECT device_id, gps_valid, received_at, \
     ROW_NUMBER() OVER (PARTITION BY device_id ORDER BY received_at DESC) AS rn \
     FROM waves) ranked_wave WHERE rn = 1) latest_wave";

/// 装置清单：参数库登记过、或收到过波形、或有过通讯日志、或上报过工况的装置都算。
const DEVICE_LIST: &str = "(\
     SELECT record_key AS device_id FROM generic_records WHERE table_id = 'device_communications' \
     UNION SELECT device_id FROM waves \
     UNION SELECT device_id FROM link_comm_logs WHERE device_id IS NOT NULL \
     UNION SELECT device_id FROM device_working_status) devices";

/// docx 第 6 章 12 张表 → 兼容视图定义。顺序按 docx 原顺序（参数库 4 张、实时库 4 张、历史库 4 张）。
pub const DOCX_TABLES: &[DocxTable] = &[
    DocxTable {
        key: "device_communications",
        reserved: RESERVED_JSON,
        view: "tb_device_communications",
        section: "5.1.1",
        title: "装置通信参数表",
        paragraphs: "117–137",
        origin: "generic_records(table_id='device_communications')，即 V1 /api/v1/parameters/device_communications 的固定字段集",
        from: "generic_records WHERE table_id = 'device_communications'",
        caliber: "「装置通讯延时」平台不采集通信用延时，列给 NULL；「预留接口1~10」对应 V1 的 reserved_01~reserved_10；其余列全部取自参数库真实字段。",
        columns: &[
            DocxColumn { name: "序号", kind: DocxKind::Integer, expr: "{rowno:record_key}", unit: "", source: "按装置 ID 排序的行号" },
            DocxColumn { name: "装置ID", kind: DocxKind::Integer, expr: "{json:device_numeric_id}", unit: "", source: "device_numeric_id" },
            DocxColumn { name: "线路编号", kind: DocxKind::Integer, expr: "{json:line_id}", unit: "", source: "line_id" },
            DocxColumn { name: "线路名称", kind: DocxKind::Text, expr: "{json:line_name}", unit: "", source: "line_name" },
            DocxColumn { name: "装置通讯方式", kind: DocxKind::Text, expr: "{json:communication_method}", unit: "公网/自组网/有线/光纤", source: "communication_method（V1 存 public/self_organized/wired/fiber）" },
            DocxColumn { name: "装置通讯规约", kind: DocxKind::Text, expr: "{json:protocol}", unit: "分布式/测距私有规约", source: "protocol" },
            empty_slot("装置通讯延时", DocxKind::Integer, "平台不采集通信用延时（docx 段 126），列保留、值恒为 NULL"),
            DocxColumn { name: "装置连接方式", kind: DocxKind::Text, expr: "{json:connection_method}", unit: "长/短连接", source: "connection_method" },
            DocxColumn { name: "装置心跳间隔方式", kind: DocxKind::Integer, expr: "{json:heartbeat_interval_s}", unit: "s，1~1200", source: "heartbeat_interval_s" },
            DocxColumn { name: "线路电压等级", kind: DocxKind::Integer, expr: "{json:voltage_level_kv}", unit: "kV，1~1200", source: "voltage_level_kv" },
            DocxColumn { name: "额定电流值", kind: DocxKind::Integer, expr: "{json:rated_current_a}", unit: "A，1~10000", source: "rated_current_a" },
            DocxColumn { name: "装置行波采样频率", kind: DocxKind::Integer, expr: "{json:traveling_wave_sample_mhz}", unit: "MHz，1~100", source: "traveling_wave_sample_mhz" },
            DocxColumn { name: "工频采样频率", kind: DocxKind::Integer, expr: "{json:power_frequency_sample_khz}", unit: "kHz，1~100", source: "power_frequency_sample_khz" },
            DocxColumn { name: "行波数据长度", kind: DocxKind::Integer, expr: "{json:traveling_wave_length_ms}", unit: "ms，1~10", source: "traveling_wave_length_ms" },
            DocxColumn { name: "工频电流数据长度", kind: DocxKind::Integer, expr: "{json:power_frequency_length_ms}", unit: "ms，1~1000", source: "power_frequency_length_ms" },
            DocxColumn { name: "放电信号数据长度", kind: DocxKind::Integer, expr: "{json:discharge_signal_length_ms}", unit: "ms，1~10", source: "discharge_signal_length_ms" },
            DocxColumn { name: "设备投运时间", kind: DocxKind::Text, expr: "{json:commissioned_on}", unit: "年月日", source: "commissioned_on" },
        ],
    },
    DocxTable {
        key: "device_settings",
        reserved: RESERVED_JSON,
        view: "tb_device_settings",
        section: "5.1.2",
        title: "装置定值表",
        paragraphs: "138–153",
        origin: "generic_records(table_id='device_settings')，即 V1 /api/v1/parameters/device_settings 的固定字段集",
        from: "generic_records WHERE table_id = 'device_settings'",
        caliber: "全部 12 列都有源头；「装置左/右元件」docx 标注「待定」，平台以 left_component/right_component 承载；预留接口1~10 对应 reserved_01~10。",
        columns: &[
            DocxColumn { name: "序号", kind: DocxKind::Integer, expr: "{rowno:record_key}", unit: "", source: "按装置 ID 排序的行号" },
            DocxColumn { name: "装置ID", kind: DocxKind::Integer, expr: "{json:device_numeric_id}", unit: "", source: "device_numeric_id" },
            DocxColumn { name: "线路编号", kind: DocxKind::Integer, expr: "{json:line_id}", unit: "", source: "line_id" },
            DocxColumn { name: "线路名称", kind: DocxKind::Text, expr: "{json:line_name}", unit: "", source: "line_name" },
            DocxColumn { name: "装置左元件", kind: DocxKind::Text, expr: "{json:left_component}", unit: "待定", source: "left_component" },
            DocxColumn { name: "装置右元件", kind: DocxKind::Text, expr: "{json:right_component}", unit: "待定", source: "right_component" },
            DocxColumn { name: "行波电流启动值", kind: DocxKind::Float, expr: "{json:traveling_wave_start_a}", unit: "A，0.01~10000", source: "traveling_wave_start_a" },
            DocxColumn { name: "行波电流连续启动数", kind: DocxKind::Integer, expr: "{json:traveling_wave_consecutive_count}", unit: "1~100", source: "traveling_wave_consecutive_count" },
            DocxColumn { name: "工频电流启动值", kind: DocxKind::Float, expr: "{json:power_frequency_start_a}", unit: "A，0.01~10000", source: "power_frequency_start_a" },
            DocxColumn { name: "隐患电流启动值", kind: DocxKind::Float, expr: "{json:hazard_current_start_a}", unit: "A，0.01~10000", source: "hazard_current_start_a" },
            DocxColumn { name: "隐患电流连续启动数", kind: DocxKind::Integer, expr: "{json:hazard_current_consecutive_count}", unit: "1~100", source: "hazard_current_consecutive_count" },
            DocxColumn { name: "电池电压额定值", kind: DocxKind::Float, expr: "{json:rated_battery_voltage_v}", unit: "V，0.01~10000", source: "rated_battery_voltage_v" },
            DocxColumn { name: "GPS丢星告警时间", kind: DocxKind::Integer, expr: "{json:gps_loss_alarm_s}", unit: "s，1~10000", source: "gps_loss_alarm_s" },
            DocxColumn { name: "采样频率", kind: DocxKind::Float, expr: "{json:sampling_rate_hz}", unit: "Hz", source: "sampling_rate_hz（docx 未列，V1 有，随表带出便于核对）" },
        ],
    },
    DocxTable {
        key: "trunks",
        reserved: RESERVED_JSON,
        view: "tb_trunks",
        section: "5.1.3",
        title: "干线参数表",
        paragraphs: "154–166",
        origin: "generic_records(table_id='trunks')，即 V1 /api/v1/parameters/trunks 的固定字段集",
        from: "generic_records WHERE table_id = 'trunks'",
        caliber: "全部 9 列都有源头；预留接口1~10 对应 reserved_01~10。",
        columns: &[
            DocxColumn { name: "序号", kind: DocxKind::Integer, expr: "{rowno:record_key}", unit: "", source: "按干线 ID 排序的行号" },
            DocxColumn { name: "干线ID", kind: DocxKind::Integer, expr: "{json:trunk_numeric_id}", unit: "", source: "trunk_numeric_id" },
            DocxColumn { name: "干线名称", kind: DocxKind::Text, expr: "{json:name}", unit: "", source: "name" },
            DocxColumn { name: "装置数量", kind: DocxKind::Integer, expr: "{json:device_count}", unit: "", source: "device_count" },
            DocxColumn { name: "线路启动计算等待时间", kind: DocxKind::Integer, expr: "{json:calculation_wait_s}", unit: "s，1~1000", source: "calculation_wait_s" },
            DocxColumn { name: "线路组包时间", kind: DocxKind::Integer, expr: "{json:packaging_time_ms}", unit: "ms，1~1000", source: "packaging_time_ms" },
            DocxColumn { name: "线路管理单位", kind: DocxKind::Text, expr: "{json:management_unit}", unit: "", source: "management_unit" },
            DocxColumn { name: "线路联系人1", kind: DocxKind::Text, expr: "{json:contact_1}", unit: "", source: "contact_1" },
            DocxColumn { name: "线路联系人2", kind: DocxKind::Text, expr: "{json:contact_2}", unit: "", source: "contact_2" },
            DocxColumn { name: "线路联系人3", kind: DocxKind::Text, expr: "{json:contact_3}", unit: "", source: "contact_3" },
        ],
    },
    DocxTable {
        key: "branches",
        reserved: RESERVED_JSON,
        view: "tb_branches",
        section: "5.1.4",
        title: "支线参数表",
        paragraphs: "167–176",
        origin: "generic_records(table_id='branches')，即 V1 /api/v1/parameters/branches 的固定字段集",
        from: "generic_records WHERE table_id = 'branches'",
        caliber: "全部 6 列都有源头；支线波速以 km/ms 存数值（docx 写作「电缆/架空线」选项，实际由支线类型给出）；预留接口1~10 对应 reserved_01~10。",
        columns: &[
            DocxColumn { name: "序号", kind: DocxKind::Integer, expr: "{rowno:record_key}", unit: "", source: "按支线 ID 排序的行号" },
            DocxColumn { name: "支线ID", kind: DocxKind::Integer, expr: "{json:branch_numeric_id}", unit: "", source: "branch_numeric_id" },
            DocxColumn { name: "支线名称", kind: DocxKind::Text, expr: "{json:name}", unit: "", source: "name" },
            DocxColumn { name: "支线类型", kind: DocxKind::Text, expr: "{json:branch_type}", unit: "电缆/架空线", source: "branch_type（V1 存 cable/overhead）" },
            DocxColumn { name: "支线波速", kind: DocxKind::Float, expr: "{json:wave_speed_km_per_ms}", unit: "km/ms", source: "wave_speed_km_per_ms" },
            DocxColumn { name: "干线ID", kind: DocxKind::Text, expr: "{json:trunk_id}", unit: "", source: "trunk_id" },
            DocxColumn { name: "干线名称", kind: DocxKind::Text, expr: "{json:trunk_name}", unit: "", source: "trunk_name" },
        ],
    },
    DocxTable {
        key: "traveling_wave_files",
        reserved: RESERVED_NULL,
        view: "tb_traveling_wave_files",
        section: "5.2.1",
        title: "行波数据文件列表",
        paragraphs: "178–187",
        origin: "waves（wave_kind in traveling_wave_current/traveling_wave_voltage）",
        from: "waves WHERE wave_kind IN ('traveling_wave_current', 'traveling_wave_voltage')",
        caliber: "「文件名称」平台按波形摘要 ID 标识，不落地磁盘文件名；「文件启动时间」给装置时钟原文（docx 要求世纪秒+毫秒，平台未做换算，避免臆造时区）；「文件归属干线」waves 表不记干线，列给 NULL（干线在 wave_packets 组包阶段才有）。",
        columns: &[
            DocxColumn { name: "序号", kind: DocxKind::Integer, expr: "{rowno:received_at}", unit: "", source: "按入库时间排序的行号" },
            DocxColumn { name: "文件名称", kind: DocxKind::Text, expr: "wave_id", unit: "", source: "wave_id（SHA-256 摘要标识）" },
            DocxColumn { name: "文件入库时间", kind: DocxKind::Timestamp, expr: "{epoch:received_at}", unit: "世纪秒", source: "received_at" },
            DocxColumn { name: "文件启动时间", kind: DocxKind::Text, expr: "clock_text", unit: "装置时钟原文", source: "clock_text" },
            DocxColumn { name: "文件归属装置", kind: DocxKind::Text, expr: "device_id", unit: "", source: "device_id" },
            empty_slot("文件归属干线", DocxKind::Text, "waves 不记干线（组包后的 wave_packets 才带 line_id/line_name）"),
        ],
    },
    DocxTable {
        key: "power_frequency_files",
        reserved: RESERVED_NULL,
        view: "tb_power_frequency_files",
        section: "5.2.2",
        title: "工频数据文件列表",
        paragraphs: "188–197",
        origin: "waves（wave_kind in power_frequency_current/power_frequency_voltage）",
        from: "waves WHERE wave_kind IN ('power_frequency_current', 'power_frequency_voltage')",
        caliber: "与 5.2.1 同口径，只按波形类型过滤。",
        columns: &[
            DocxColumn { name: "序号", kind: DocxKind::Integer, expr: "{rowno:received_at}", unit: "", source: "按入库时间排序的行号" },
            DocxColumn { name: "文件名称", kind: DocxKind::Text, expr: "wave_id", unit: "", source: "wave_id" },
            DocxColumn { name: "文件入库时间", kind: DocxKind::Timestamp, expr: "{epoch:received_at}", unit: "世纪秒", source: "received_at" },
            DocxColumn { name: "文件启动时间", kind: DocxKind::Text, expr: "clock_text", unit: "装置时钟原文", source: "clock_text" },
            DocxColumn { name: "文件归属装置", kind: DocxKind::Text, expr: "device_id", unit: "", source: "device_id" },
            empty_slot("文件归属干线", DocxKind::Text, "waves 不记干线（组包后的 wave_packets 才带 line_id/line_name）"),
        ],
    },
    DocxTable {
        key: "hazard_current_files",
        reserved: RESERVED_NULL,
        view: "tb_hazard_current_files",
        section: "5.2.3",
        title: "隐患电流数据文件列表",
        paragraphs: "198–207",
        origin: "waves（wave_kind = hazard_current）",
        from: "waves WHERE wave_kind = 'hazard_current'",
        caliber: "与 5.2.1 同口径，只取隐患电流波形。",
        columns: &[
            DocxColumn { name: "序号", kind: DocxKind::Integer, expr: "{rowno:received_at}", unit: "", source: "按入库时间排序的行号" },
            DocxColumn { name: "文件名称", kind: DocxKind::Text, expr: "wave_id", unit: "", source: "wave_id" },
            DocxColumn { name: "文件入库时间", kind: DocxKind::Timestamp, expr: "{epoch:received_at}", unit: "世纪秒", source: "received_at" },
            DocxColumn { name: "文件启动时间", kind: DocxKind::Text, expr: "clock_text", unit: "装置时钟原文", source: "clock_text" },
            DocxColumn { name: "文件归属装置", kind: DocxKind::Text, expr: "device_id", unit: "", source: "device_id" },
            empty_slot("文件归属干线", DocxKind::Text, "waves 不记干线（组包后的 wave_packets 才带 line_id/line_name）"),
        ],
    },
    DocxTable {
        key: "device_statuses",
        reserved: &[],
        view: "tb_device_statuses",
        section: "5.2.4",
        title: "装置实时状态及量测列表",
        paragraphs: "208–216",
        origin: "device_communications 台账 + waves 最新一帧（对时）+ link_comm_logs 最新一条（通讯状态）+ device_working_status（工频电流）",
        from: "DEVICE_LIST LEFT JOIN LATEST_WAVE ON latest_wave.device_id = devices.device_id LEFT JOIN LATEST_COMM ON latest_comm.device_id = devices.device_id LEFT JOIN device_working_status latest_status ON latest_status.device_id = devices.device_id",
        caliber: "「装置对时状态」取该装置最新一帧波形的 gps_valid；「装置通讯状态/上一次通讯时间」取该装置最新一条通讯日志；「装置工频电流值」取工况上报（段 39、表 G.30）解出的 current_a，单位 A；「装置隐患电流值」仍**平台无该数据源**（工况上报只给线路工频电流，隐患电流是录波通道量），列给 NULL——不做假量测。电池电压/电源/机箱温度不在 docx 本表列里，走实时库接口 `GET /api/v2/realtime/device-statuses`。",
        columns: &[
            DocxColumn { name: "序号", kind: DocxKind::Integer, expr: "{rowno:devices.device_id}", unit: "", source: "按装置 ID 排序的行号" },
            DocxColumn { name: "装置ID", kind: DocxKind::Text, expr: "devices.device_id", unit: "", source: "参数库/波形/通讯日志/工况上报的装置并集" },
            DocxColumn { name: "装置对时状态", kind: DocxKind::Text, expr: "CASE WHEN latest_wave.device_id IS NULL THEN '未知' WHEN latest_wave.gps_valid <> 0 THEN '对时正常' ELSE '对时丢失' END", unit: "", source: "waves.gps_valid（最新一帧）" },
            DocxColumn { name: "装置通讯状态", kind: DocxKind::Text, expr: "CASE WHEN latest_comm.device_id IS NULL THEN '未知' WHEN latest_comm.event IN ('connected', 'reconnect_succeeded') THEN '在线' ELSE '离线' END", unit: "", source: "link_comm_logs.event（最新一条）" },
            DocxColumn { name: "装置上一次通讯时间", kind: DocxKind::DateTime, expr: "{datetime:COALESCE(latest_comm.occurred_at, latest_wave.received_at)}", unit: "日期时间", source: "最新通讯日志时间，退化到最新波形入库时间" },
            DocxColumn { name: "装置工频电流值", kind: DocxKind::Float, expr: "latest_status.current_a", unit: "A", source: "device_working_status.current_a（工况上报，表 G.30）" },
            empty_slot("装置隐患电流值", DocxKind::Float, "工况上报只给线路工频电流；隐患电流是录波通道量，平台无该数据源"),
        ],
    },
    DocxTable {
        key: "fault_result",
        reserved: &[],
        view: "tb_fault_result",
        section: "5.3.1",
        title: "故障诊断结果表",
        paragraphs: "218–219",
        origin: "fault_records + fault_spans（定位区间/杆塔）+ fault_type_judgements（诊断依据）",
        from: "fault_records f LEFT JOIN fault_spans s ON s.record_id = f.record_id LEFT JOIN fault_type_judgements j ON j.record_id = f.record_id",
        caliber: "「故障等级」「推送状态」「数据组包编号」在平台里各有归属表（告警/推送队列/组包），诊断结果行本身不存，列给 NULL 并在来源列写明去哪查；其余 8 列全部有源头。",
        columns: &[
            DocxColumn { name: "结果ID", kind: DocxKind::Text, expr: "f.record_id", unit: "", source: "fault_records.record_id" },
            DocxColumn { name: "线路编号", kind: DocxKind::Text, expr: "f.line_id", unit: "", source: "fault_records.line_id" },
            DocxColumn { name: "杆塔编号", kind: DocxKind::Integer, expr: "s.from_tower", unit: "", source: "fault_spans.from_tower（区间起点杆塔）" },
            DocxColumn { name: "故障发生时间", kind: DocxKind::DateTime, expr: "{datetime:f.occurred_at}", unit: "日期时间", source: "fault_records.occurred_at" },
            DocxColumn { name: "故障类型", kind: DocxKind::Text, expr: "f.fault_type", unit: "", source: "fault_records.fault_type" },
            DocxColumn { name: "故障定位区间", kind: DocxKind::Text, expr: "s.label", unit: "", source: "fault_spans.label" },
            empty_slot("故障等级", DocxKind::Text, "故障等级在 alarm_records（按 alarm_policies 分级后才产生）"),
            DocxColumn { name: "诊断依据", kind: DocxKind::Text, expr: "j.evidence_json", unit: "JSON", source: "fault_type_judgements.evidence_json" },
            empty_slot("数据组包编号", DocxKind::Text, "组包编号在 wave_packets.pack_key，fault_records 只存波形 ID 列表"),
            DocxColumn { name: "计算时间", kind: DocxKind::DateTime, expr: "{datetime:s.computed_at}", unit: "日期时间", source: "fault_spans.computed_at" },
            empty_slot("推送状态", DocxKind::Text, "推送状态在 notifications（按故障入队/发送记录）"),
        ],
    },
    DocxTable {
        key: "alarm_records",
        reserved: &[],
        view: "tb_alarm_records",
        section: "5.3.2",
        title: "告警记录表",
        paragraphs: "220–221",
        origin: "alarm_records",
        from: "alarm_records",
        caliber: "「关联故障ID」平台不强制告警关联故障（同源告警用 dedup_key/source_key 归并），列给 NULL；「推送方式」在 notifications.channel，告警行本身不存；其余 8 列全部有源头。",
        columns: &[
            DocxColumn { name: "告警ID", kind: DocxKind::Integer, expr: "id", unit: "", source: "alarm_records.id" },
            empty_slot("关联故障ID", DocxKind::Text, "告警与故障无强制外键，同源归并靠 dedup_key/source_key"),
            DocxColumn { name: "告警等级", kind: DocxKind::Text, expr: "level", unit: "", source: "alarm_records.level" },
            DocxColumn { name: "告警内容", kind: DocxKind::Text, expr: "content", unit: "", source: "alarm_records.content" },
            DocxColumn { name: "告警时间", kind: DocxKind::DateTime, expr: "{datetime:occurred_at}", unit: "日期时间", source: "alarm_records.occurred_at" },
            DocxColumn { name: "恢复时间", kind: DocxKind::DateTime, expr: "{datetime:recovered_at}", unit: "日期时间", source: "alarm_records.recovered_at" },
            empty_slot("推送方式", DocxKind::Text, "推送方式在 notifications.channel（web_http/email）"),
            DocxColumn { name: "处置状态", kind: DocxKind::Text, expr: "status", unit: "", source: "alarm_records.status" },
            DocxColumn { name: "处置人", kind: DocxKind::Text, expr: "handled_by", unit: "", source: "alarm_records.handled_by" },
            DocxColumn { name: "处置备注", kind: DocxKind::Text, expr: "handling_note", unit: "", source: "alarm_records.handling_note" },
        ],
    },
    DocxTable {
        key: "audit_log",
        reserved: &[],
        view: "tb_audit_log",
        section: "5.3.3",
        title: "审计日志表",
        paragraphs: "222–223",
        origin: "audit_logs（含 docx 点名的主键形态）",
        from: "audit_logs",
        caliber: "「日志类型」平台按 outcome 区分「异常」（非 success）与「操作」，数据/告警类动作体现在 action 前缀；全部 9 列都有值。",
        columns: &[
            DocxColumn { name: "日志ID", kind: DocxKind::Integer, expr: "id", unit: "", source: "audit_logs.id" },
            DocxColumn { name: "日志类型", kind: DocxKind::Text, expr: "CASE WHEN outcome <> 'success' THEN '异常' ELSE '操作' END", unit: "操作/数据/异常/告警", source: "audit_logs.outcome + action 前缀" },
            DocxColumn { name: "操作人", kind: DocxKind::Text, expr: "display_actor", unit: "", source: "audit_logs.display_actor" },
            DocxColumn { name: "操作IP", kind: DocxKind::Text, expr: "client_ip", unit: "", source: "audit_logs.client_ip（轮 39 补齐）" },
            DocxColumn { name: "操作时间", kind: DocxKind::DateTime, expr: "{datetime:occurred_at}", unit: "日期时间", source: "audit_logs.occurred_at" },
            DocxColumn { name: "操作内容", kind: DocxKind::Text, expr: "action", unit: "", source: "audit_logs.action" },
            DocxColumn { name: "异常信息", kind: DocxKind::Text, expr: "CASE WHEN outcome <> 'success' THEN detail END", unit: "", source: "audit_logs.detail" },
            DocxColumn { name: "关联设备", kind: DocxKind::Text, expr: "resource_id", unit: "", source: "audit_logs.resource_id" },
            DocxColumn { name: "操作结果", kind: DocxKind::Text, expr: "outcome", unit: "", source: "audit_logs.outcome" },
        ],
    },
    DocxTable {
        key: "device_info",
        reserved: &[],
        view: "tb_device_info",
        section: "5.3.4",
        title: "终端设备台账表",
        paragraphs: "224–225",
        origin: "device_communications 台账 + link_comm_logs 最新一条（设备状态）",
        from: "generic_records dc LEFT JOIN LATEST_COMM ON latest_comm.device_id = dc.record_key WHERE dc.table_id = 'device_communications'",
        caliber: "「杆塔编号」「安装位置」平台没有装置级台账（杆塔按线路+编号在 line_towers 管理，安装位置现场未提供），列给 NULL；「额定参数」平台按分项存，这里给额定电流值(A)；其余 5 列有源头。",
        columns: &[
            DocxColumn { name: "设备ID", kind: DocxKind::Text, expr: "dc.record_key", unit: "", source: "generic_records.record_key（装置 ID）" },
            DocxColumn { name: "线路编号", kind: DocxKind::Integer, expr: "{json:line_id}", unit: "", source: "device_communications.line_id" },
            empty_slot("杆塔编号", DocxKind::Integer, "装置台账不登记杆塔编号（杆塔在 line_towers，按线路+编号管理）"),
            DocxColumn { name: "设备类型", kind: DocxKind::Text, expr: "'终端装置'", unit: "", source: "平台只有终端装置一类前置设备" },
            empty_slot("安装位置", DocxKind::Text, "现场未提供装置安装位置台账"),
            DocxColumn { name: "额定参数", kind: DocxKind::Integer, expr: "{json:rated_current_a}", unit: "A", source: "device_communications.rated_current_a（额定参数的分项）" },
            DocxColumn { name: "投运时间", kind: DocxKind::Text, expr: "{json:commissioned_on}", unit: "年月日", source: "device_communications.commissioned_on" },
            DocxColumn { name: "设备状态", kind: DocxKind::Text, expr: "CASE WHEN latest_comm.device_id IS NULL THEN '未知' WHEN latest_comm.event IN ('connected', 'reconnect_succeeded') THEN '在线' ELSE '离线' END", unit: "", source: "link_comm_logs.event（最新一条）" },
            DocxColumn { name: "备注", kind: DocxKind::Text, expr: "''", unit: "", source: "平台不维护自由备注" },
        ],
    },
];

/// 一张表的完整列清单：docx 明的列 + 预留槽位。
pub fn columns_of(table: &DocxTable) -> Vec<DocxColumn> {
    table
        .columns
        .iter()
        .chain(table.reserved.iter())
        .cloned()
        .collect()
}

/// 视图名 → 定义，找不到返回 `None`（API 用）。
pub fn table_by_key(key: &str) -> Option<&'static DocxTable> {
    DOCX_TABLES.iter().find(|table| table.key == key)
}

/// 标识符引号：SQLite 用双引号，MariaDB 用反引号（默认 SQL 模式双引号是字符串）。
fn quote(name: &str, mariadb: bool) -> String {
    if mariadb {
        format!("`{name}`")
    } else {
        format!("\"{name}\"")
    }
}

/// 把模板里的小标记按方言展开。未知标记原样返回，方便写 `NULL`、物理列名和 `CASE`。
fn render_template(template: &str, mariadb: bool) -> String {
    let mut out = String::new();
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        let Some(offset) = rest[start..].find('}') else {
            out.push_str(&rest[start..]);
            return out;
        };
        let token = &rest[start + 1..start + offset];
        out.push_str(&expand_token(token, mariadb));
        rest = &rest[start + offset + 1..];
    }
    out.push_str(rest);
    out
}

fn expand_token(token: &str, mariadb: bool) -> String {
    if let Some(path) = token.strip_prefix("json:") {
        if mariadb {
            format!("JSON_UNQUOTE(JSON_EXTRACT(body, '$.{path}'))")
        } else {
            format!("json_extract(body, '$.{path}')")
        }
    } else if let Some(order) = token.strip_prefix("rowno:") {
        format!("ROW_NUMBER() OVER (ORDER BY {order})")
    } else if let Some(column) = token.strip_prefix("epoch:") {
        if mariadb {
            format!("UNIX_TIMESTAMP({column})")
        } else {
            format!("strftime('%s', {column})")
        }
    } else if let Some(column) = token.strip_prefix("datetime:") {
        if mariadb {
            format!("DATE_FORMAT({column}, '%Y-%m-%d %H:%i:%s')")
        } else {
            format!("strftime('%Y-%m-%d %H:%M:%S', {column})")
        }
    } else {
        token.to_string()
    }
}

/// 单列投影：`CAST(<表达式> AS <方言类型>) AS "<docx 列名>"`。
fn render_column(column: &DocxColumn, mariadb: bool) -> String {
    let expression = render_template(column.expr, mariadb);
    let target = match (column.kind, mariadb) {
        (DocxKind::Integer, true) => "SIGNED",
        (DocxKind::Integer, false) => "INTEGER",
        (DocxKind::Float, true) => "DOUBLE",
        (DocxKind::Float, false) => "REAL",
        (DocxKind::Text, true) => "CHAR",
        (DocxKind::Text, false) => "TEXT",
        (DocxKind::Timestamp, true) => "SIGNED",
        (DocxKind::Timestamp, false) => "INTEGER",
        (DocxKind::DateTime, true) => "CHAR",
        (DocxKind::DateTime, false) => "TEXT",
    };
    format!(
        "CAST({expression} AS {target}) AS {}",
        quote(column.name, mariadb)
    )
}

/// `SELECT` 里的投影列表（不含 `FROM`），测试与取样查询都要用。
pub fn select_list(table: &DocxTable, mariadb: bool) -> String {
    columns_of(table)
        .iter()
        .map(|column| render_column(column, mariadb))
        .collect::<Vec<_>>()
        .join(", ")
}

fn from_clause(table: &DocxTable) -> String {
    table
        .from
        .replace("DEVICE_LIST", DEVICE_LIST)
        .replace("LATEST_WAVE", LATEST_WAVE)
        .replace("LATEST_COMM", LATEST_COMM)
}

/// 一个视图的建视图语句序列：MariaDB 用 `CREATE OR REPLACE`，SQLite 先 `DROP` 再 `CREATE`。
pub fn view_statements(table: &DocxTable, mariadb: bool) -> Vec<String> {
    let select = select_list(table, mariadb);
    let from = from_clause(table);
    let create = format!(
        "CREATE {}VIEW {} AS SELECT {select} FROM {from}",
        if mariadb { "OR REPLACE " } else { "" },
        quote(table.view, mariadb)
    );
    if mariadb {
        vec![create]
    } else {
        vec![
            format!("DROP VIEW IF EXISTS {}", quote(table.view, mariadb)),
            create,
        ]
    }
}

/// 全量 DDL（按 docx 顺序），供测试与手工执行。
pub fn ddl(mariadb: bool) -> Vec<String> {
    DOCX_TABLES
        .iter()
        .flat_map(|table| view_statements(table, mariadb))
        .collect()
}

/// 取样查询：所有列一律转文本，避免 `sqlx::Any` 在两种方言下的类型差异。
///
/// 注意：取样查询跑在**视图**上，表达式直接用 docx 列名取值；
/// `column.expr` 的模板只用于建视图（模板里可能引用了底层表的列，视图上没有）。
pub fn sample_sql(table: &DocxTable, mariadb: bool) -> String {
    let columns = columns_of(table)
        .iter()
        .map(|column| {
            let expression = quote(column.name, mariadb);
            let target = if mariadb { "CHAR" } else { "TEXT" };
            format!(
                "CAST({expression} AS {target}) AS {}",
                quote(column.name, mariadb)
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "SELECT {columns} FROM {} LIMIT ?",
        quote(table.view, mariadb)
    )
}

/// 单张表的元数据（表名、出处、列清单、口径），API 与文档共用。
pub fn table_json(table: &DocxTable) -> Value {
    json!({
        "key": table.key,
        "view": table.view,
        "section": table.section,
        "title": table.title,
        "paragraphs": table.paragraphs,
        "origin": table.origin,
        "caliber": table.caliber,
        "read_only": true,
        "columns": columns_of(table).iter().map(|column| json!({
            "name": column.name,
            "kind": column.kind.label(),
            "unit": column.unit,
            "source": column.source,
            // 这一列是否「平台无数据源」（建视图时直接投影 NULL）。
            // 前端据此统计缺口，不必去猜 source 里的措辞。
            "empty": column.expr.trim().eq_ignore_ascii_case("NULL"),
        })).collect::<Vec<_>>(),
    })
}

/// 表格目录（不含行数）：API 列表与文档生成共用。
pub fn catalog_json() -> Value {
    let tables: Vec<Value> = DOCX_TABLES.iter().map(table_json).collect();
    json!({
        "tables": tables,
        "total": DOCX_TABLES.len(),
        "read_only": true,
        "caliber": "docx 第 6 章 12 张表的只读兼容视图：列名按 docx 原文，值从物理表投影；平台没有的数据源给 NULL 并在 columns[].source 写明，不伪造。",
    })
}

/// 分页查询条件（需求⑤ 数据库浏览用，只读）。
///
/// 列名**必须**由调用方先按 `columns_of(table)` 校验过：这个结构体本身不做白名单检查，
/// 它只负责把「校验过的列名」拼进 SQL（标识符用方言引号，值一律走绑定参数）。
#[derive(Clone, Debug, Default)]
pub struct DocxPageQuery {
    pub offset: i64,
    pub limit: i64,
    pub order_by: Option<String>,
    pub descending: bool,
    pub filter_column: Option<String>,
    pub filter_value: Option<String>,
    /// true 用 `LIKE '%值%'`（模糊），false 用 `=`（精确，按文本比较）。
    pub filter_contains: bool,
}

/// 所有列转文本的 `SELECT` 列表：分页查询与取样查询同口径，避免 `sqlx::Any` 的方言类型差异。
pub fn text_select_list(table: &DocxTable, mariadb: bool) -> String {
    columns_of(table)
        .iter()
        .map(|column| {
            let expression = quote(column.name, mariadb);
            format!(
                "CAST({expression} AS {}) AS {}",
                if mariadb { "CHAR" } else { "TEXT" },
                quote(column.name, mariadb)
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// 把用户输入的筛选值转成安全的 `LIKE` 模式：转义 `\`、`%`、`_`，配合 `ESCAPE '\'`。
fn like_pattern(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len() + 2);
    for ch in value.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    format!("%{escaped}%")
}

impl Store {
    /// 建/重建 12 个兼容视图。`init-schema` 与普通启动都会走到，重复执行幂等。
    pub async fn ensure_docx_views(&self) -> StoreResult<usize> {
        let mut created = 0usize;
        for table in DOCX_TABLES {
            for statement in view_statements(table, self.is_mariadb()) {
                self.execute_raw(&statement).await?;
            }
            created += 1;
        }
        Ok(created)
    }

    /// 兼容视图目录 + 每张视图的行数（只读探测用）。
    pub async fn docx_view_catalog(&self) -> StoreResult<Value> {
        let mut catalog = catalog_json();
        let mut counts = serde_json::Map::new();
        for table in DOCX_TABLES {
            let sql = format!("SELECT COUNT(*) AS n FROM {}", quote(table.view, self.is_mariadb()));
            let row = sqlx::query(&sql).fetch_one(&self.pool).await?;
            let count: i64 = sqlx::Row::try_get(&row, "n")?;
            counts.insert(table.key.to_string(), json!(count));
        }
        if let Some(object) = catalog.as_object_mut() {
            object.insert("row_counts".to_string(), Value::Object(counts));
        }
        Ok(catalog)
    }

    /// 取某张兼容视图的前 `limit` 行，全部按文本返回（`sqlx::Any` 的方言差异在外面挡掉）。
    pub async fn docx_view_rows(&self, table: &DocxTable, limit: i64) -> StoreResult<Vec<Value>> {
        let sql = sample_sql(table, self.is_mariadb());
        let rows = sqlx::query(&sql)
            .bind(limit.clamp(1, 500))
            .fetch_all(&self.pool)
            .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let mut object = serde_json::Map::new();
            for column in columns_of(table) {
                let value: Option<String> = sqlx::Row::try_get(&row, column.name).ok().flatten();
                object.insert(column.name.to_string(), json!(value));
            }
            out.push(Value::Object(object));
        }
        Ok(out)
    }

    /// 分页查某张兼容视图：返回「命中的总行数」与「当前页的行」。
    ///
    /// 总行数是**筛选后**的总数（前端分页要它）；不做筛选时就是整张视图的行数。
    /// 只读：这里没有任何写语句，调用方也只暴露 GET。
    pub async fn docx_view_page(
        &self,
        table: &DocxTable,
        query: &DocxPageQuery,
    ) -> StoreResult<(i64, Vec<Value>)> {
        let mariadb = self.is_mariadb();
        let view = quote(table.view, mariadb);
        let empty_filter = query
            .filter_value
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .is_none();
        let filter_column = query.filter_column.as_deref().filter(|_| !empty_filter);
        let filter_value = query.filter_value.as_deref().map(str::trim).filter(|value| !value.is_empty());

        let mut where_sql = String::new();
        let bind_pattern: Option<String> = match (filter_column, filter_value) {
            (Some(column), Some(value)) => {
                let casted = format!(
                    "CAST({} AS {})",
                    quote(column, mariadb),
                    if mariadb { "CHAR" } else { "TEXT" }
                );
                if query.filter_contains {
                    where_sql = format!(" WHERE {casted} LIKE ? ESCAPE '\\'");
                    Some(like_pattern(value))
                } else {
                    where_sql = format!(" WHERE {casted} = ?");
                    Some(value.to_string())
                }
            }
            _ => None,
        };

        let count_sql = format!("SELECT COUNT(*) AS n FROM {view}{where_sql}");
        let mut count_query = sqlx::query(&count_sql);
        if let Some(pattern) = bind_pattern.as_ref() {
            count_query = count_query.bind(pattern.clone());
        }
        let count_row = count_query.fetch_one(&self.pool).await?;
        let total: i64 = sqlx::Row::try_get(&count_row, "n")?;

        let mut rows_sql = format!("SELECT {} FROM {view}{where_sql}", text_select_list(table, mariadb));
        if let Some(column) = query.order_by.as_deref() {
            rows_sql.push_str(&format!(
                " ORDER BY {} {}",
                quote(column, mariadb),
                if query.descending { "DESC" } else { "ASC" }
            ));
        }
        rows_sql.push_str(" LIMIT ? OFFSET ?");
        let mut rows_query = sqlx::query(&rows_sql);
        if let Some(pattern) = bind_pattern {
            rows_query = rows_query.bind(pattern);
        }
        let rows = rows_query
            .bind(query.limit.clamp(1, 500))
            .bind(query.offset.max(0))
            .fetch_all(&self.pool)
            .await?;

        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let mut object = serde_json::Map::new();
            for column in columns_of(table) {
                let value: Option<String> = sqlx::Row::try_get(&row, column.name).ok().flatten();
                object.insert(column.name.to_string(), json!(value));
            }
            out.push(Value::Object(object));
        }
        Ok((total, out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_docx_table_has_columns_and_unique_view_names() {
        assert_eq!(DOCX_TABLES.len(), 12, "docx 第 6 章正好 12 张表");
        let mut views = std::collections::HashSet::new();
        let mut keys = std::collections::HashSet::new();
        for table in DOCX_TABLES {
            assert!(views.insert(table.view), "视图名重复：{}", table.view);
            assert!(keys.insert(table.key), "键重复：{}", table.key);
            let columns = columns_of(table);
            assert!(!columns.is_empty(), "{} 没有列", table.view);
            assert!(table.view.starts_with("tb_"), "视图名要与 docx 表名同形：{}", table.view);
            let mut names = std::collections::HashSet::new();
            for column in &columns {
                assert!(names.insert(column.name), "{} 列名重复：{}", table.view, column.name);
                assert!(!column.source.is_empty(), "{} 的「{}」缺来源说明", table.view, column.name);
            }
        }
    }

    #[test]
    fn docx_named_tables_keep_their_exact_names() {
        // docx 段 222/224 点名了两张表的表名，不能改名。
        assert!(DOCX_TABLES.iter().any(|t| t.view == "tb_audit_log"));
        assert!(DOCX_TABLES.iter().any(|t| t.view == "tb_device_info"));
    }

    #[test]
    fn select_list_uses_dialect_quoting_and_json_functions() {
        let table = table_by_key("device_communications").expect("参数库表");
        let sqlite = select_list(table, false);
        assert!(sqlite.contains("AS \"装置ID\""), "SQLite 用双引号：{sqlite}");
        assert!(sqlite.contains("json_extract(body, '$.device_numeric_id')"));
        assert!(!sqlite.contains('`'));

        let mariadb = select_list(table, true);
        assert!(mariadb.contains("AS `装置ID`"), "MariaDB 用反引号：{mariadb}");
        assert!(mariadb.contains("JSON_UNQUOTE(JSON_EXTRACT(body, '$.device_numeric_id'))"));
    }

    #[test]
    fn timestamps_are_converted_per_dialect() {
        let table = table_by_key("traveling_wave_files").expect("行波文件表");
        let sqlite = view_statements(table, false).pop().expect("CREATE");
        assert!(sqlite.contains("strftime('%s', received_at)"), "{sqlite}");
        let mariadb = view_statements(table, true).pop().expect("CREATE");
        assert!(mariadb.contains("UNIX_TIMESTAMP(received_at)"), "{mariadb}");
        assert!(mariadb.starts_with("CREATE OR REPLACE VIEW"));
        // docx 只写「时间」的列给日期时间文本，不要把人看的字段塞成秒数。
        let audit = table_by_key("audit_log").expect("审计表");
        let audit_sqlite = view_statements(audit, false).pop().expect("CREATE");
        assert!(audit_sqlite.contains("strftime('%Y-%m-%d %H:%M:%S', occurred_at)"), "{audit_sqlite}");
        let audit_mariadb = view_statements(audit, true).pop().expect("CREATE");
        assert!(audit_mariadb.contains("DATE_FORMAT(occurred_at, '%Y-%m-%d %H:%i:%s')"), "{audit_mariadb}");
    }

    #[test]
    fn empty_slots_are_null_and_documented() {
        // 「不伪造」的硬约束：没有数据源的列必须是 NULL，且 source 里写清原因（不是空字符串）。
        let mut empty = 0;
        for table in DOCX_TABLES {
            for column in columns_of(table).iter().filter(|c| c.expr == "NULL") {
                empty += 1;
                assert!(
                    column.source.chars().count() >= 6,
                    "{} 的空列「{}」要在来源里写清原因：{}",
                    table.view,
                    column.name,
                    column.source
                );
                assert!(
                    !column.source.contains("{"),
                    "{} 的空列「{}」来源残留模板标记：{}",
                    table.view,
                    column.name,
                    column.source
                );
            }
        }
        assert!(empty >= 20, "空槽位应当成规模地标注出来，实际只有 {empty} 个");
    }

    #[test]
    fn parametrised_fragments_are_expanded_not_leaked() {
        for table in DOCX_TABLES {
            let sql = view_statements(table, false).pop().expect("CREATE");
            assert!(!sql.contains("{json:"), "{} 残留模板标记", table.view);
            assert!(!sql.contains("DEVICE_LIST"), "{} 残留占位", table.view);
            assert!(!sql.contains("LATEST_WAVE"), "{} 残留占位", table.view);
            assert!(!sql.contains("LATEST_COMM"), "{} 残留占位", table.view);
        }
    }
}
