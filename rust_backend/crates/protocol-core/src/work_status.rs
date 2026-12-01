//! 工作状态/故障/基本信息上报载荷解码（P01-B 已实现；业务接线/设置/迁移属 P02/P03）。
//! 真源：`flutter_client/lib/protocol/work_status_packet.dart`、`clock_codec.dart`、
//! `hex_codec.dart::decodeFixedAscii`（只读对照）。时钟复用 `crate::clock::format_clock12`，
//! 不新增同义时钟解码器。

use crate::clock::format_clock12;

/// 单条工况记录长度（表 G.30）。
pub const WORKING_DATA_RECORD_BYTES: usize = 49;
/// 基本信息上报记录长度（表 G.26/G.27 合计 202）。
pub const BASIC_INFO_RECORD_BYTES: usize = 202;

#[derive(Debug, Clone, PartialEq)]
pub struct WorkingDataRecord {
    pub clock: String,
    pub power_source: u8,
    pub battery_mv: u16,
    pub temperature_c: i16,
    pub current_a: u16,
    /// 原 49 字节（含 30 字节保留区），不解释保留字段、不换单位。
    pub raw: [u8; WORKING_DATA_RECORD_BYTES],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FaultInfo {
    pub clock: String,
    pub description: String,
    pub raw: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BasicInfo {
    pub terminal_name: String,
    pub model: String,
    pub info_version: f32,
    /// 原 4 字节位模式保留（非有限值/精度不丢）。
    pub info_version_raw: [u8; 4],
    pub manufacturer: String,
    /// 四字节小写连续 HEX，不重解释年月日。
    pub production_date: String,
    pub serial_number: String,
    pub hardware_version: String,
    pub software_version: String,
    pub raw: [u8; BASIC_INFO_RECORD_BYTES],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkStatusDecodeError {
    Format(String),
}

impl WorkStatusDecodeError {
    pub fn message(&self) -> &str {
        match self {
            WorkStatusDecodeError::Format(message) => message,
        }
    }
}

/// Dart `String.trim()` 空白集（Unicode White_Space + U+FEFF）。
fn is_dart_space(c: char) -> bool {
    c.is_whitespace() || c == '\u{FEFF}'
}

fn dart_trim(s: &str) -> &str {
    s.trim_matches(is_dart_space)
}

/// Dart `HexCodec.decodeFixedAscii`：首 NUL 前截断、非法字节替换 U+FFFD、trim。
fn decode_fixed_ascii(data: &[u8], start: usize, end: usize) -> String {
    let decoded: String = data[start..end]
        .iter()
        .copied()
        .take_while(|b| *b != 0)
        .map(|b| if b <= 0x7F { char::from(b) } else { '\u{FFFD}' })
        .collect();
    dart_trim(&decoded).to_string()
}

fn record_from(chunk: &[u8]) -> WorkingDataRecord {
    let mut raw = [0u8; WORKING_DATA_RECORD_BYTES];
    raw.copy_from_slice(chunk);
    WorkingDataRecord {
        clock: format_clock12(&chunk[0..12]),
        power_source: chunk[12],
        battery_mv: u16::from_be_bytes([chunk[13], chunk[14]]),
        temperature_c: i16::from_be_bytes([chunk[15], chunk[16]]),
        current_a: u16::from_be_bytes([chunk[17], chunk[18]]),
        raw,
    }
}

/// 表 G.30 累积工况：长度至少 49 且为 49 整数倍才产记录，否则空集合（与 Dart 一致）。
pub fn parse_working_data_records(payload: &[u8]) -> Vec<WorkingDataRecord> {
    if payload.len() < WORKING_DATA_RECORD_BYTES || payload.len() % WORKING_DATA_RECORD_BYTES != 0 {
        return Vec::new();
    }
    payload
        .chunks_exact(WORKING_DATA_RECORD_BYTES)
        .map(record_from)
        .collect()
}

/// 单条工况：必须恰 49 字节，否则 FormatException 同文案。
pub fn parse_working_data(payload: &[u8]) -> Result<WorkingDataRecord, WorkStatusDecodeError> {
    if payload.len() != WORKING_DATA_RECORD_BYTES {
        return Err(WorkStatusDecodeError::Format(format!(
            "单条工况数据必须为 {} Byte，实际为 {} Byte",
            WORKING_DATA_RECORD_BYTES,
            payload.len()
        )));
    }
    Ok(record_from(payload))
}

/// 表 G.32 故障信息：小于 12 字节 None；description 删全部 NUL 后 trim。
pub fn parse_fault_info(payload: &[u8]) -> Option<FaultInfo> {
    if payload.len() < 12 {
        return None;
    }
    let description: String = payload[12..]
        .iter()
        .copied()
        .map(|b| if b <= 0x7F { char::from(b) } else { '\u{FFFD}' })
        .collect::<String>()
        .replace('\u{0}', "");
    Some(FaultInfo {
        clock: format_clock12(&payload[0..12]),
        description: dart_trim(&description).to_string(),
        raw: payload.to_vec(),
    })
}

/// 表 G.26/G.27 基本信息上报（仅读取）：非 202 字节 None；infoVersion 为 f32 大端。
pub fn parse_basic_info(payload: &[u8]) -> Option<BasicInfo> {
    if payload.len() != BASIC_INFO_RECORD_BYTES {
        return None;
    }
    let mut raw = [0u8; BASIC_INFO_RECORD_BYTES];
    raw.copy_from_slice(payload);
    let mut info_version_raw = [0u8; 4];
    info_version_raw.copy_from_slice(&payload[60..64]);
    Some(BasicInfo {
        terminal_name: decode_fixed_ascii(payload, 0, 50),
        model: decode_fixed_ascii(payload, 50, 60),
        info_version: f32::from_be_bytes(info_version_raw),
        info_version_raw,
        manufacturer: decode_fixed_ascii(payload, 64, 114),
        production_date: payload[114..118]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect(),
        serial_number: decode_fixed_ascii(payload, 118, 138),
        hardware_version: decode_fixed_ascii(payload, 138, 170),
        software_version: decode_fixed_ascii(payload, 170, 202),
        raw,
    })
}
