//! 0x11 基本信息设置 ACK 的纯解码（P02-B）。
//! 真源：E 盘只读 `basic_info_settings.dart::parseDeviceBasicInfoSetAck/
//! parseBasicInfoRecordAscii`、`hex_codec.dart::decodeFixedAscii`、
//! `frame.dart::_parseFrame`（hash 见 docs/reviews/P02-B.md）。
//! 模式分派严格按载荷长度：203（1 状态 + 202 记录）→ 完整档案回显；1 → 仅状态；
//! 其它非空 → 非标准长度；空载荷或非 04/11 帧 → None（对应 Dart `ack:null`）。
//! 纯解码：不发送、不改 pending/台账/档案迁移；`reference_success` 仅是设备报告位。

use crate::constants::FRAME_CONTROL_ACK;
use crate::device_id::{display_device_id_flutter, is_dart_trim_space};
use crate::frame::ParsedFrame;

/// 完整回显载荷长度：1 状态字节 + 202 记录。
pub const BASIC_INFO_SET_ACK_FULL_PAYLOAD: usize = 203;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BasicInfoAckMode {
    FullArchiveEcho,
    StatusOnly,
    NonStandardLength,
}

impl BasicInfoAckMode {
    /// 与 Dart `mode` 字符串完全一致。
    pub fn label(&self) -> &'static str {
        match self {
            BasicInfoAckMode::FullArchiveEcho => "完整档案回显模式",
            BasicInfoAckMode::StatusOnly => "仅状态模式",
            BasicInfoAckMode::NonStandardLength => "非标准长度模式",
        }
    }
}

/// 单个 ASCII 字段的解码结果与诊断质量标记（仅诊断，不影响解码值）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BasicInfoField {
    pub key: &'static str,
    pub value: String,
    /// 段内 ≥0x80 字节数（每字节替换为一个 U+FFFD）。
    pub replaced_count: usize,
    /// 段内首个 NUL 之后仍存在非 NUL 字节（内容被截断丢弃）。
    pub content_after_nul: bool,
    /// ASCII 解码后存在被 trim 剥离的首尾空白。
    pub trimmed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BasicInfoSetAckEvent {
    pub raw: Vec<u8>,
    pub device_raw: [u8; 17],
    pub header_device_id: String,
    pub status: u8,
    pub mode: BasicInfoAckMode,
    /// 设备报告位：仅 status==0 为真；不证明设备保持/读回/迁移。
    pub reference_success: bool,
    /// 0x00/0xFF 为已知状态，其它为未知状态（保留原值）。
    pub recognized_status: bool,
    /// 完整回显模式的八字段；其余模式为空表。
    pub fields: Vec<BasicInfoField>,
}

/// `HexCodec.decodeFixedAscii` 复刻：段内截到首个 NUL → 逐字节 ASCII 解码
/// （≥0x80 每字节替换一个 U+FFFD）→ Dart trim。质量标记仅诊断。
fn decode_fixed_ascii_field(key: &'static str, bytes: &[u8]) -> BasicInfoField {
    let taken = bytes
        .iter()
        .copied()
        .take_while(|b| *b != 0)
        .collect::<Vec<u8>>();
    let content_after_nul = bytes[taken.len()..].iter().any(|b| *b != 0);
    let mut decoded = String::new();
    let mut replaced_count = 0;
    for byte in &taken {
        if *byte < 0x80 {
            decoded.push(*byte as char);
        } else {
            decoded.push('\u{FFFD}');
            replaced_count += 1;
        }
    }
    let trimmed_value = decoded.trim_matches(is_dart_trim_space).to_string();
    let trimmed = trimmed_value != decoded;
    BasicInfoField {
        key,
        value: trimmed_value,
        replaced_count,
        content_after_nul,
        trimmed,
    }
}

/// 202 字节记录 → 八字段（50/10/4/50/4/20/32/32）。短于 202 返回空表（Dart `{}`）。
fn parse_record_ascii(payload: &[u8]) -> Vec<BasicInfoField> {
    const WIDTHS: [(&str, usize); 8] = [
        ("terminalName", 50),
        ("model", 10),
        ("infoVersion", 4),
        ("manufacturer", 50),
        ("productionDate", 4),
        ("serialNumber", 20),
        ("hardwareVersion", 32),
        ("softwareVersion", 32),
    ];
    if payload.len() < crate::basic_info::BASIC_INFO_SETTING_RECORD_BYTES {
        return Vec::new();
    }
    let mut offset = 0;
    let mut fields = Vec::with_capacity(8);
    for (key, width) in WIDTHS {
        fields.push(decode_fixed_ascii_field(
            key,
            &payload[offset..offset + width],
        ));
        offset += width;
    }
    fields
}

/// 解码 0x11 基本信息设置 ACK。非 04/11 或空载荷返回 None（Dart `ack:null`）。
/// 纯解码：不重算信封、不吞调用者 raw、不做发送/迁移副作用。
pub fn decode_device_basic_info_set_ack(frame: &ParsedFrame) -> Option<BasicInfoSetAckEvent> {
    if frame.frame_type != FRAME_CONTROL_ACK || frame.packet_type != 0x11 {
        return None;
    }
    if frame.payload.is_empty() {
        return None;
    }
    let status = frame.payload[0];
    let mode = if frame.payload.len() == BASIC_INFO_SET_ACK_FULL_PAYLOAD {
        BasicInfoAckMode::FullArchiveEcho
    } else if frame.payload.len() == 1 {
        BasicInfoAckMode::StatusOnly
    } else {
        BasicInfoAckMode::NonStandardLength
    };
    let fields = match mode {
        BasicInfoAckMode::FullArchiveEcho => parse_record_ascii(&frame.payload[1..]),
        _ => Vec::new(),
    };
    Some(BasicInfoSetAckEvent {
        raw: frame.raw.clone(),
        device_raw: frame.device_raw,
        header_device_id: display_device_id_flutter(&frame.device_raw),
        status,
        mode,
        reference_success: status == 0,
        recognized_status: status == 0x00 || status == 0xFF,
        fields,
    })
}
