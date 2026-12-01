//! 生产协议核心。行为对齐冻结的 Flutter `Gbt35721FrameParser`、
//! `validateFrameForAck`、`MonitorSequenceContext`、`buildValidatedAck`、
//! `parseMonitorFrame` 与波形会话组包。
//!
//! ACK 决策不读取磁盘、数据库或 UI 状态。组包冲突不会把已决定的成功应答改成 `0xFF`。

mod ack;
mod assembly;
mod basic_info;
mod basic_info_ack;
mod checksum;
mod clock;
mod constants;
mod control_response;
mod decode_file;
mod device_id;
mod frame;
mod monitor;
mod sequence;
mod upgrade_response;
mod work_status;

pub use ack::{
    build_validated_ack, decide_ack, validate_frame_for_ack, AckDecision, AckPolicy,
    BusinessValidation,
};
pub use assembly::{
    AssemblyError, AssemblyEvent, AssemblyStatus, PublishDecision, WaveformAssembler,
    WaveformSessionStore,
};
pub use basic_info::{
    build_device_basic_info_set_frame, build_device_id_set_frame, build_manufacturer_set_frame,
    build_production_date_set_frame, build_serial_number_set_frame, build_terminal_model_set_frame,
    build_terminal_name_set_frame, encode_basic_info_settings_record, BasicInfoEncodeError,
    BasicInfoSettings,
};
pub use basic_info_ack::{
    decode_device_basic_info_set_ack, BasicInfoAckMode, BasicInfoField, BasicInfoSetAckEvent,
    BASIC_INFO_SET_ACK_FULL_PAYLOAD,
};
pub use checksum::calc_checksum;
pub use clock::format_clock12;
pub use constants::*;
pub use control_response::{
    decode_parameter_ack, is_parameter_ack_envelope, ParameterAck, ParameterAckDecodeError,
    PARAM_READ_PACKET, PARAM_SET_PACKET,
};
pub use decode_file::{decode_i16_le_abc, decode_packed12_abc};
pub use device_id::{
    dart_invalid_argument_message, dart_safe_to_string, display_device_id_flutter,
    is_dart_trim_space, normalize_device_id_flutter, DeviceIdEncodeError,
};
pub use frame::{
    build_automatic_ack, build_frame, build_frame_raw17, normalize_device_id, FrameParser,
    FrameStats, ParsedFrame, ReceiveBufferLimitExceeded,
};
pub use monitor::{
    build_monitor_payload, build_unsigned_monitor_payload, parse_monitor_frame, MonitorEvent,
    WaveEncoding,
};
pub use sequence::{MonitorSequenceAcceptance, MonitorSequenceContext, SequenceDeclaration};
pub use upgrade_response::{
    decode_upgrade_ack, UpgradeAckEnvelopeError, UpgradeAckEvent, UpgradeReportedStatus,
};
pub use work_status::{
    parse_basic_info, parse_fault_info, parse_working_data, parse_working_data_records, BasicInfo,
    FaultInfo, WorkStatusDecodeError, WorkingDataRecord, BASIC_INFO_RECORD_BYTES,
    WORKING_DATA_RECORD_BYTES,
};

pub const PROFILE_FLUTTER_CEJU_CURRENT_V1: &str = "flutter_ceju_current_v1";
pub const PROFILE_CEJU_ABC_EXTENSION_V1: &str = "ceju_abc_extension_v1";
pub const PROFILE_LIGHT_LEGACY_V1: &str = "light_legacy_v1";
