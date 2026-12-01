//! 严格参数控制应答解码（P01-A 已实现；监督层消费待 T03-R03B/P03，本模块不接 pending）。
//! 真源：`flutter_client/lib/parameters/parameter_codec.dart`（只读对照）。

use std::collections::BTreeMap;

use crate::frame::ParsedFrame;

/// 参数读取应答报文类型（Flutter `controlParamRead`）。
pub const PARAM_READ_PACKET: u8 = 0x05;
/// 参数设置应答报文类型（Flutter `controlParamSet`）。
pub const PARAM_SET_PACKET: u8 = 0x03;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParameterAck {
    pub device_id: String,
    pub device_raw: [u8; 17],
    pub packet_type: u8,
    pub status: u8,
    pub values: BTreeMap<u16, u32>,
}

impl ParameterAck {
    pub fn success(&self) -> bool {
        self.status == 0x00
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParameterAckDecodeError {
    /// 与 Dart `FormatException` 文案逐项对齐的协议拒绝。
    Format(String),
    /// probe 显式输入非默认 profile。
    UnsupportedProfile(String),
}

impl ParameterAckDecodeError {
    pub fn error_type(&self) -> &'static str {
        match self {
            ParameterAckDecodeError::Format(_) => "FormatException",
            ParameterAckDecodeError::UnsupportedProfile(_) => "UnsupportedProfile",
        }
    }

    pub fn message(&self) -> &str {
        match self {
            ParameterAckDecodeError::Format(message) => message,
            ParameterAckDecodeError::UnsupportedProfile(message) => message,
        }
    }
}

/// 固定十项参数编号 0x0001..=0x000A（表 G.21）。
pub const PARAMETER_IDS: [u16; 10] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10];

fn is_param_packet(packet: u8) -> bool {
    packet == PARAM_READ_PACKET || packet == PARAM_SET_PACKET
}

/// 分发器识别器：类型/packet 正确且（非零单状态 或 零状态 63 字节）。
/// 仅识别，不等于严格业务合法（63 字节重复/未知 ID 仍由解码拒绝）。
pub fn is_parameter_ack_envelope(frame: &ParsedFrame) -> bool {
    if frame.frame_type != crate::constants::FRAME_CONTROL_ACK
        || !is_param_packet(frame.packet_type)
        || frame.payload.is_empty()
    {
        return false;
    }
    let status = frame.payload[0];
    (status != 0x00 && frame.payload.len() == 1) || (status == 0x00 && frame.payload.len() == 63)
}

/// 严格解码 `0x04/0x03` 或 `0x04/0x05` 参数控制应答，逐条对齐
/// `parameter_codec.dart::decodeParameterAck` 的拒绝顺序与中文文案。
/// 非零单字节状态是合法设备失败事件（`Ok` 且 `success=false`、values 空），不是解码错误。
pub fn decode_parameter_ack(frame: &ParsedFrame) -> Result<ParameterAck, ParameterAckDecodeError> {
    let format = |message: String| ParameterAckDecodeError::Format(message);
    if frame.frame_type != crate::constants::FRAME_CONTROL_ACK
        || !is_param_packet(frame.packet_type)
    {
        return Err(format("不是参数读取或参数设置应答".into()));
    }
    let payload = &frame.payload;
    if payload.is_empty() {
        return Err(format("参数应答缺少状态字节".into()));
    }
    let status = payload[0];
    if status != 0x00 {
        if payload.len() != 1 {
            return Err(format("失败参数应答只能包含状态字节".into()));
        }
        return Ok(ParameterAck {
            device_id: frame.device_id.clone(),
            device_raw: frame.device_raw,
            packet_type: frame.packet_type,
            status,
            values: BTreeMap::new(),
        });
    }
    if payload.len() < 3 {
        return Err(format("成功参数应答缺少数量字段".into()));
    }
    let count = u16::from_be_bytes([payload[1], payload[2]]);
    let expected_length = 3usize + usize::from(count) * 6;
    if payload.len() != expected_length {
        return Err(format(format!(
            "参数应答长度不匹配: 数量={}，实际={}，期望={}",
            count,
            payload.len(),
            expected_length
        )));
    }
    if count as usize != PARAMETER_IDS.len() {
        return Err(format(format!(
            "参数应答必须返回 {} 项，实际={}",
            PARAMETER_IDS.len(),
            count
        )));
    }
    // 先验长度已保证最多十项；按线序读取，集合校验在插入时完成。
    let mut values: BTreeMap<u16, u32> = BTreeMap::new();
    for index in 0..usize::from(count) {
        let offset = 3 + index * 6;
        let code = u16::from_be_bytes([payload[offset], payload[offset + 1]]);
        if !PARAMETER_IDS.contains(&code) {
            return Err(format(format!("未知参数编号: 0x{code:04X}")));
        }
        if values.contains_key(&code) {
            return Err(format(format!("参数编号重复: 0x{code:04X}")));
        }
        let value = u32::from_be_bytes([
            payload[offset + 2],
            payload[offset + 3],
            payload[offset + 4],
            payload[offset + 5],
        ]);
        values.insert(code, value);
    }
    if values.len() != PARAMETER_IDS.len()
        || !PARAMETER_IDS.iter().all(|id| values.contains_key(id))
    {
        return Err(format("参数应答未完整覆盖固定十项参数".into()));
    }
    Ok(ParameterAck {
        device_id: frame.device_id.clone(),
        device_raw: frame.device_raw,
        packet_type: frame.packet_type,
        status,
        values,
    })
}
