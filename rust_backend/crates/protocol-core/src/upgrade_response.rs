//! 升级应答（0x04/0x07）类型化诊断事件（P01-C：只解析应答并按 0x00/0xFF/未知归类，不 todo!/panic）。
//! 真源对照：原表 3/14、Flutter `validation.dart` 默认分支（无专用升级业务 decoder）。
//! 本模块只产诊断事件：不含 command_id/pending/receipt/升级进度/版本应用判定；
//! ReportedSuccess 仅表示设备报了 0x00，不证明固件发送/校验/安装/重启/权限成功（P05 未实现）。

use crate::frame::ParsedFrame;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpgradeReportedStatus {
    ReportedSuccess,
    ReportedFailure,
    UnknownStatus,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpgradeAckEvent {
    pub device_id: String,
    pub device_raw: [u8; 17],
    pub packet_type: u8,
    pub status: u8,
    pub raw: Vec<u8>,
    /// 仅 0x00/0xFF 为已知状态。
    pub recognized_status: bool,
    pub reported: UpgradeReportedStatus,
    /// 未知状态为 None，不提供可误当成功的 bool。
    pub success: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpgradeAckEnvelopeError {
    /// 非升级应答信封（方向/报文类型/载荷长度不符）；调用者 raw 帧不被吞掉。
    NotUpgradeAck(&'static str),
}

impl UpgradeAckEnvelopeError {
    pub fn message(&self) -> &'static str {
        match self {
            UpgradeAckEnvelopeError::NotUpgradeAck(message) => message,
        }
    }
}

/// 升级应答报文类型（Flutter `controlProgramUpgrade`）。
pub const UPGRADE_ACK_PACKET: u8 = 0x07;

/// 类型化入口契约：仅 `frame_type=0x04`、`packet_type=0x07`、载荷恰 1 字节可解码。
/// 0x00→ReportedSuccess、0xFF→ReportedFailure、其它单字节→UnknownStatus（保留诊断
/// 事件与 raw，recognized_status=false、success=None）。错方向/错 packet/空或多字节载荷
/// 拒绝类型化解码；不吞调用者 raw 帧；不声称 Dart FrameParser 拒绝这些帧。
pub fn decode_upgrade_ack(frame: &ParsedFrame) -> Result<UpgradeAckEvent, UpgradeAckEnvelopeError> {
    if frame.frame_type != crate::constants::FRAME_CONTROL_ACK {
        return Err(UpgradeAckEnvelopeError::NotUpgradeAck(
            "帧方向不是控制应答 0x04",
        ));
    }
    if frame.packet_type != UPGRADE_ACK_PACKET {
        return Err(UpgradeAckEnvelopeError::NotUpgradeAck(
            "报文类型不是升级应答 0x07",
        ));
    }
    if frame.payload.len() != 1 {
        return Err(UpgradeAckEnvelopeError::NotUpgradeAck(
            "升级应答载荷必须恰 1 字节状态",
        ));
    }
    let status = frame.payload[0];
    let (reported, recognized, success) = match status {
        0x00 => (UpgradeReportedStatus::ReportedSuccess, true, Some(true)),
        0xFF => (UpgradeReportedStatus::ReportedFailure, true, Some(false)),
        _ => (UpgradeReportedStatus::UnknownStatus, false, None),
    };
    Ok(UpgradeAckEvent {
        device_id: frame.device_id.clone(),
        device_raw: frame.device_raw,
        packet_type: frame.packet_type,
        status,
        raw: frame.raw.clone(),
        recognized_status: recognized,
        reported,
        success,
    })
}
