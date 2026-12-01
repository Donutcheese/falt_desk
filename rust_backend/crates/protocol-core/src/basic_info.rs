//! 基本信息设置（下行 0x11 整合与 0x13/15/17/19/1B 旧字段）纯构造（P02-A 已实现）。
//! 真源：`flutter_client/lib/protocol/basic_info_settings.dart`、
//! `hex_codec.dart::encodeFixedAscii` 与 `frame.dart::normalizeDeviceId/_parseDeviceIdBytes`
//! （E 盘只读对照，逐字符实测）。
//! 固定 ASCII 设置 codec 严格复刻：Dart trim（Unicode White_Space + U+FEFF）→ 空串拒绝
//! 「设置内容不能为空」→ 任一字符 >0x7F 拒绝「DOCX 规定设置内容必须使用 ASCII 字符」→
//! 超宽拒绝「设置内容不能超过 N 个 ASCII 字节」→ 末尾补 NUL，不默默截断。
//! 设备 ID 归一化与成帧**复用共享严格入口**：`device_id::normalize_device_id_flutter`
//! （Verilog/hex/ascii 三路径与 Dart `ArgumentError` 消息，唯一一份）+
//! `frame::build_frame_raw17`（raw17 唯一共享 builder，保留高字节）；本模块不再保留
//! 设备 ID 解析/转义/成帧的私有复制品。
//! 整合记录 202 字节布局 50/10/4/50/4/20/32/32；设置侧 infoVersion 与 productionDate
//! 为固定 ASCII（区别 P01-B 上报侧 f32/四字节 HEX）。本模块只构造字节：不发送、
//! 不做 ID 迁移、不作生产默认档案。

use crate::constants::FRAME_CONTROL;
use crate::device_id::{is_dart_trim_space, normalize_device_id_flutter, DeviceIdEncodeError};
use crate::frame::build_frame_raw17;

/// 整合设置记录总长。
pub const BASIC_INFO_SETTING_RECORD_BYTES: usize = 202;
/// 0x11 整合设置帧 packet（Flutter `controlDeviceIdSet`）。
pub const PACKET_DEVICE_BASIC_INFO_SET: u8 = 0x11;
/// 旧字段设置 packet（Flutter `controlTerminalNameSet` 等）。
pub const PACKET_TERMINAL_NAME_SET: u8 = 0x13;
pub const PACKET_TERMINAL_MODEL_SET: u8 = 0x15;
pub const PACKET_MANUFACTURER_SET: u8 = 0x17;
pub const PACKET_PRODUCTION_DATE_SET: u8 = 0x19;
pub const PACKET_SERIAL_NUMBER_SET: u8 = 0x1B;

/// 设置编码错误即共享设备 ID 错误类型（Format/ArgumentError 两变体）。
pub type BasicInfoEncodeError = DeviceIdEncodeError;

/// 八个必填设置字段（整合 0x11 记录）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BasicInfoSettings {
    pub terminal_name: String,
    pub model: String,
    pub info_version: String,
    pub manufacturer: String,
    pub production_date: String,
    pub serial_number: String,
    pub hardware_version: String,
    pub software_version: String,
}

/// `HexCodec.encodeFixedAscii` 严格复刻：trim → 空 → 非 ASCII → 超宽 → 补 NUL。
pub fn encode_fixed_ascii(
    value: &str,
    byte_length: usize,
) -> Result<Vec<u8>, BasicInfoEncodeError> {
    let normalized = value.trim_matches(is_dart_trim_space);
    if normalized.is_empty() {
        return Err(BasicInfoEncodeError::Format("设置内容不能为空".into()));
    }
    if normalized.chars().any(|c| c as u32 > 0x7F) {
        return Err(BasicInfoEncodeError::Format(
            "DOCX 规定设置内容必须使用 ASCII 字符".into(),
        ));
    }
    let bytes = normalized.as_bytes();
    if bytes.len() > byte_length {
        return Err(BasicInfoEncodeError::Format(format!(
            "设置内容不能超过 {byte_length} 个 ASCII 字节"
        )));
    }
    let mut out = vec![0u8; byte_length];
    out[..bytes.len()].copy_from_slice(bytes);
    Ok(out)
}

/// 整合 202 字节设置记录：50/10/4/50/4/20/32/32 固定 ASCII 段。
pub fn encode_basic_info_settings_record(
    settings: &BasicInfoSettings,
) -> Result<[u8; BASIC_INFO_SETTING_RECORD_BYTES], BasicInfoEncodeError> {
    let fields: [(&str, usize); 8] = [
        (&settings.terminal_name, 50),
        (&settings.model, 10),
        (&settings.info_version, 4),
        (&settings.manufacturer, 50),
        (&settings.production_date, 4),
        (&settings.serial_number, 20),
        (&settings.hardware_version, 32),
        (&settings.software_version, 32),
    ];
    let mut record = [0u8; BASIC_INFO_SETTING_RECORD_BYTES];
    let mut offset = 0;
    for (value, width) in fields {
        let encoded = encode_fixed_ascii(value, width)?;
        record[offset..offset + width].copy_from_slice(&encoded);
        offset += width;
    }
    Ok(record)
}

/// 0x11 整合设置帧：帧头为原 ID，载荷 = 归一化新 ID 17 字节 + 202 字节记录。
/// 错误顺序与 Dart 一致：新 ID → 字段 → 原 ID。
pub fn build_device_basic_info_set_frame(
    original_id: &str,
    new_id: &str,
    settings: &BasicInfoSettings,
) -> Result<Vec<u8>, BasicInfoEncodeError> {
    let new_raw = normalize_device_id_flutter(new_id)?;
    let record = encode_basic_info_settings_record(settings)?;
    let original_raw = normalize_device_id_flutter(original_id)?;
    let mut payload = Vec::with_capacity(new_raw.len() + BASIC_INFO_SETTING_RECORD_BYTES);
    payload.extend_from_slice(&new_raw);
    payload.extend_from_slice(&record);
    Ok(build_frame_raw17(
        &original_raw,
        FRAME_CONTROL,
        PACKET_DEVICE_BASIC_INFO_SET,
        &payload,
    ))
}

/// Dart `buildDeviceIdSetFrame` 兼容 helper：固定档案值，仅返回字节；
/// 不得作为生产默认档案或自动覆盖用户资料。
pub fn build_device_id_set_frame(
    current_id: &str,
    new_id: &str,
) -> Result<Vec<u8>, BasicInfoEncodeError> {
    build_device_basic_info_set_frame(
        current_id,
        new_id,
        &BasicInfoSettings {
            terminal_name: "LineMonitor-A01".into(),
            model: "WFL35721A".into(),
            info_version: "1.00".into(),
            manufacturer: "ChinaEPRI".into(),
            production_date: "2608".into(),
            serial_number: "SN202608070001".into(),
            hardware_version: "HWVer1_0".into(),
            software_version: "SWVer1_0".into(),
        },
    )
}

/// 旧字段命令成帧：求值顺序与 Dart `_buildFixedAsciiControlFrame` 一致——
/// 先 `encodeFixedAscii(value)`，再 `normalizeDeviceId(device_id)`（value→ID）。
fn build_fixed_ascii_frame(
    device_id: &str,
    packet: u8,
    value: &str,
    width: usize,
) -> Result<Vec<u8>, BasicInfoEncodeError> {
    let payload = encode_fixed_ascii(value, width)?;
    let raw = normalize_device_id_flutter(device_id)?;
    Ok(build_frame_raw17(&raw, FRAME_CONTROL, packet, &payload))
}

pub fn build_terminal_name_set_frame(
    device_id: &str,
    value: &str,
) -> Result<Vec<u8>, BasicInfoEncodeError> {
    build_fixed_ascii_frame(device_id, PACKET_TERMINAL_NAME_SET, value, 50)
}

pub fn build_terminal_model_set_frame(
    device_id: &str,
    value: &str,
) -> Result<Vec<u8>, BasicInfoEncodeError> {
    build_fixed_ascii_frame(device_id, PACKET_TERMINAL_MODEL_SET, value, 10)
}

pub fn build_manufacturer_set_frame(
    device_id: &str,
    value: &str,
) -> Result<Vec<u8>, BasicInfoEncodeError> {
    build_fixed_ascii_frame(device_id, PACKET_MANUFACTURER_SET, value, 50)
}

/// 旧 0x19 生产日期设置为 50 字节（整合记录内日期为 4 字节，不混用）。
pub fn build_production_date_set_frame(
    device_id: &str,
    value: &str,
) -> Result<Vec<u8>, BasicInfoEncodeError> {
    build_fixed_ascii_frame(device_id, PACKET_PRODUCTION_DATE_SET, value, 50)
}

pub fn build_serial_number_set_frame(
    device_id: &str,
    value: &str,
) -> Result<Vec<u8>, BasicInfoEncodeError> {
    build_fixed_ascii_frame(device_id, PACKET_SERIAL_NUMBER_SET, value, 20)
}
