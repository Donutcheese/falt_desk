//! 链路与命令的数据形状，字段名对齐 `contracts/openapi-v2.yaml`
//! （LinkConfig :3296、LinkView :3437、LinkPort :3497、CommandReceipt :4023）。
//!
//! 时间字段在内核里用毫秒整数（`*_ms`），序列化成 RFC3339 由 API 层负责。
//! 这些类型暂放在 ingest：放进 domain 需要 ingest 依赖 domain，会改动共享
//! Cargo.lock（版本经理持有），留作后续交接项。

use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkTransport {
    Serial,
    Tcp,
}

impl LinkTransport {
    /// 与 OpenAPI `transport` 字段同名的字符串，也用于通讯日志上报。
    pub fn as_str(&self) -> &'static str {
        match self {
            LinkTransport::Serial => "serial",
            LinkTransport::Tcp => "tcp",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct LinkConfig {
    pub link_id: String,
    pub transport: LinkTransport,
    /// 串口名（与 GET /links/ports 的 name 相同）或 `host:port`。
    pub endpoint: String,
    pub baud_rate: u32,
    /// 业务设备标识，命令请求的 device_id 必须与它相同。
    pub device_id: String,
    pub auto_reconnect: bool,
    pub profile: String,
    pub encoding: String,
    pub manual_rate_hz: Option<f64>,
    pub data_bits: u8,
    pub parity: String,
    pub stop_bits: u8,
    pub flow_control: String,
}

impl LinkConfig {
    pub fn serial(link_id: &str, endpoint: &str, device_id: &str) -> Self {
        Self {
            link_id: link_id.to_string(),
            transport: LinkTransport::Serial,
            endpoint: endpoint.to_string(),
            baud_rate: 115_200,
            device_id: device_id.to_string(),
            auto_reconnect: true,
            profile: crate::profile_name().to_string(),
            encoding: "by_packet_type".into(),
            manual_rate_hz: None,
            data_bits: 8,
            parity: "none".into(),
            stop_bits: 1,
            flow_control: "none".into(),
        }
    }

    pub fn tcp(link_id: &str, endpoint: &str, device_id: &str) -> Self {
        Self {
            transport: LinkTransport::Tcp,
            ..Self::serial(link_id, endpoint, device_id)
        }
    }
}

/// OpenAPI getLink：configured、opening、transport_open、disconnected、fault；
/// closing 表示关闭已接受。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkPhase {
    Configured,
    Opening,
    TransportOpen,
    Disconnected,
    Fault,
    Closing,
}

impl LinkPhase {
    pub fn as_str(&self) -> &'static str {
        match self {
            LinkPhase::Configured => "configured",
            LinkPhase::Opening => "opening",
            LinkPhase::TransportOpen => "transport_open",
            LinkPhase::Disconnected => "disconnected",
            LinkPhase::Fault => "fault",
            LinkPhase::Closing => "closing",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReconnectState {
    Idle,
    Scheduled,
    BackingOff,
}

/// LinkView 的运行观察部分。未观察到的值保持 `None`，不填假值。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkSnapshot {
    pub link_id: String,
    pub phase: LinkPhase,
    pub auto_reconnect: bool,
    pub device_online: Option<bool>,
    pub device_online_evidence: Option<String>,
    pub protocol_confirmed: Option<bool>,
    pub protocol_evidence: Option<String>,
    pub reconnect: Option<ReconnectState>,
    pub last_error: Option<String>,
    pub configured_at_ms: i64,
    pub phase_changed_at_ms: Option<i64>,
    pub last_error_at_ms: Option<i64>,
    pub close_accepted_at_ms: Option<i64>,
    pub transport_closed_at_ms: Option<i64>,
    pub resources_released_at_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkError {
    pub code: &'static str,
    pub message: String,
}

/// 运行时链路管理的错误码。HTTP 状态码映射由 API 层负责。
pub mod link_error_code {
    pub const INVALID_CONFIG: &str = "invalid_config";
    pub const UNSUPPORTED_SERIAL_OPTION: &str = "unsupported_serial_option";
    pub const DUPLICATE_ENDPOINT: &str = "duplicate_endpoint";
    pub const LINK_CAPACITY_EXHAUSTED: &str = "link_capacity_exhausted";
    pub const LINK_NOT_FOUND: &str = "link_not_found";
    pub const LINK_CLOSING: &str = "link_closing";
    pub const CONFIG_CONFLICT: &str = "config_conflict";
    pub const CONTROL_QUEUE_FULL: &str = "control_queue_full";
    pub const SUPERVISOR_STOPPED: &str = "supervisor_stopped";
    /// 该传输在当前运行模式下无法隔离读取，不能登记。
    pub const TRANSPORT_UNSUPPORTED: &str = "transport_unsupported";
}

impl LinkError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

/// OpenAPI SerialLinkConfig.baud_rate 的枚举。
pub const SERIAL_BAUD_RATES: [u32; 13] = [
    300, 600, 1200, 2400, 4800, 9600, 14400, 19200, 38400, 57600, 115200, 230400, 460800,
];

/// 串口帧格式。OpenAPI 允许更多取值，但生产串口适配目前固定 8N1、无流控。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SerialFraming {
    pub data_bits: u8,
    pub parity: String,
    pub stop_bits: u8,
    pub flow_control: String,
}

impl Default for SerialFraming {
    fn default() -> Self {
        Self {
            data_bits: 8,
            parity: "none".into(),
            stop_bits: 1,
            flow_control: "none".into(),
        }
    }
}

impl SerialFraming {
    /// 只接受 8/none/1/none。其它值即使在 OpenAPI 枚举里，本适配也不能打开，拒绝而不是静默改成 8N1。
    pub fn validate(&self) -> Result<(), LinkError> {
        if *self == Self::default() {
            return Ok(());
        }
        Err(LinkError::new(
            link_error_code::UNSUPPORTED_SERIAL_OPTION,
            format!(
                "串口适配只支持 8 数据位、无校验、1 停止位、无流控，收到 {}/{}/{}/{}",
                self.data_bits, self.parity, self.stop_bits, self.flow_control
            ),
        ))
    }
}

/// 冻结 `LinkSupervisor::submit` 的参数。冻结签名只有一个参数，链路、主体与幂等键随命令体一起传入。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmitRequest {
    pub link_id: String,
    pub principal: String,
    pub idempotency_key: String,
    pub command: DeviceCommand,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CommandKind {
    Manual,
    ParamRead,
    ParamSet,
    Reset,
    DebugFrame,
}

impl CommandKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            CommandKind::Manual => "manual",
            CommandKind::ParamRead => "param_read",
            CommandKind::ParamSet => "param_set",
            CommandKind::Reset => "reset",
            CommandKind::DebugFrame => "debug_frame",
        }
    }
}

/// OpenAPI CommandStatus：queued、sent、succeeded、failed、timed_out、cancelled。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandStatus {
    Queued,
    Sent,
    Succeeded,
    Failed,
    TimedOut,
    Cancelled,
}

impl CommandStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            CommandStatus::Queued => "queued",
            CommandStatus::Sent => "sent",
            CommandStatus::Succeeded => "succeeded",
            CommandStatus::Failed => "failed",
            CommandStatus::TimedOut => "timed_out",
            CommandStatus::Cancelled => "cancelled",
        }
    }

    pub fn is_terminal(&self) -> bool {
        !matches!(self, CommandStatus::Queued | CommandStatus::Sent)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandConfirmation {
    pub command_id: String,
    pub link_id: String,
    pub device_id: String,
    pub observed_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandReceipt {
    pub command_id: String,
    pub link_id: String,
    pub device_id: String,
    pub kind: CommandKind,
    pub status: CommandStatus,
    pub reason: Option<String>,
    pub created_at_ms: i64,
    pub sent_at_ms: Option<i64>,
    pub finished_at_ms: Option<i64>,
    pub confirmation: Option<CommandConfirmation>,
}

/// LinkCommandRequest（OpenAPI :3816），用 kind 区分。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceCommand {
    ParamRead {
        device_id: String,
        protocol_device_id_hex: String,
    },
    Reset {
        device_id: String,
        protocol_device_id_hex: String,
    },
    ParamSet {
        device_id: String,
        protocol_device_id_hex: String,
        values: BTreeMap<u16, u32>,
    },
    Manual {
        device_id: String,
        protocol_device_id_hex: String,
        packet_type: u8,
    },
    DebugFrame {
        device_id: String,
        protocol_device_id_hex: String,
        frame_hex: String,
    },
}

impl DeviceCommand {
    pub fn kind(&self) -> CommandKind {
        match self {
            DeviceCommand::ParamRead { .. } => CommandKind::ParamRead,
            DeviceCommand::Reset { .. } => CommandKind::Reset,
            DeviceCommand::ParamSet { .. } => CommandKind::ParamSet,
            DeviceCommand::Manual { .. } => CommandKind::Manual,
            DeviceCommand::DebugFrame { .. } => CommandKind::DebugFrame,
        }
    }

    pub fn device_id(&self) -> &str {
        match self {
            DeviceCommand::ParamRead { device_id, .. }
            | DeviceCommand::Reset { device_id, .. }
            | DeviceCommand::ParamSet { device_id, .. }
            | DeviceCommand::Manual { device_id, .. }
            | DeviceCommand::DebugFrame { device_id, .. } => device_id,
        }
    }

    pub fn protocol_device_id_hex(&self) -> &str {
        match self {
            DeviceCommand::ParamRead {
                protocol_device_id_hex,
                ..
            }
            | DeviceCommand::Reset {
                protocol_device_id_hex,
                ..
            }
            | DeviceCommand::ParamSet {
                protocol_device_id_hex,
                ..
            }
            | DeviceCommand::Manual {
                protocol_device_id_hex,
                ..
            }
            | DeviceCommand::DebugFrame {
                protocol_device_id_hex,
                ..
            } => protocol_device_id_hex,
        }
    }
}
