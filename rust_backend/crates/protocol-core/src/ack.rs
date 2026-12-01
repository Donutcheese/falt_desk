use crate::constants::*;
use crate::frame::{build_automatic_ack, ParsedFrame};
use crate::monitor::{parse_monitor_frame, MonitorEvent};
use crate::work_status::{parse_working_data_records, WorkingDataRecord};
use crate::sequence::{MonitorSequenceAcceptance, MonitorSequenceContext};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AckPolicy {
    None,
    Monitor,
    WorkStatus,
}

#[derive(Debug, Clone)]
pub struct BusinessValidation {
    pub valid: bool,
    pub error_code: Option<&'static str>,
    pub ack_policy: AckPolicy,
    pub frame: ParsedFrame,
    pub monitor: Option<MonitorEvent>,
    /// 工况上报（帧类型 `0x05`、报文类型 `0x05`，表 G.30）解出的记录。
    /// ACK 决策不依赖它；采集侧据此把线路电流、电池电压/电源、机箱温度写实时库（docx 段 39）。
    pub working_data: Vec<WorkingDataRecord>,
}

impl BusinessValidation {
    pub fn ack_status(&self) -> u8 {
        if self.valid {
            0x00
        } else {
            0xFF
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AckDecision {
    pub bytes: Option<Vec<u8>>,
    pub error_code: Option<&'static str>,
}

pub fn validate_frame_for_ack(
    frame: ParsedFrame,
    sequence: Option<&mut MonitorSequenceContext>,
    now_ms: i64,
) -> BusinessValidation {
    match frame.frame_type {
        FRAME_MONITOR => validate_monitor(frame, sequence, now_ms),
        FRAME_WORK_STATUS => validate_work_status(frame),
        _ => BusinessValidation {
            valid: true,
            error_code: None,
            ack_policy: AckPolicy::None,
            frame,
            monitor: None,
            working_data: Vec::new(),
        },
    }
}

pub fn build_validated_ack(
    validation: &BusinessValidation,
    force_failure: bool,
) -> Option<Vec<u8>> {
    if validation.ack_policy == AckPolicy::None {
        return None;
    }
    let status = if force_failure {
        0xFF
    } else {
        validation.ack_status()
    };
    build_automatic_ack(&validation.frame, status)
}

/// 串口路径：完整帧 → 业务/序列校验 → 构造 ACK。组包不得反向修改该结果。
pub fn decide_ack(
    frame: ParsedFrame,
    sequence: Option<&mut MonitorSequenceContext>,
    now_ms: i64,
) -> (BusinessValidation, AckDecision) {
    let validation = validate_frame_for_ack(frame, sequence, now_ms);
    let bytes = build_validated_ack(&validation, false);
    let decision = AckDecision {
        error_code: validation.error_code,
        bytes,
    };
    (validation, decision)
}

fn validate_monitor(
    frame: ParsedFrame,
    mut sequence: Option<&mut MonitorSequenceContext>,
    now_ms: i64,
) -> BusinessValidation {
    if !is_monitor_packet(frame.packet_type) {
        return invalid(frame, "monitor_packet_type", AckPolicy::Monitor, None);
    }
    let fields = match read_monitor_fields(&frame) {
        Some(fields) => fields,
        None => {
            return invalid(frame, "monitor_payload_invalid", AckPolicy::Monitor, None);
        }
    };
    if fields.segment_byte_length % 2 == 1 {
        return invalid(frame, "monitor_waveform_odd", AckPolicy::Monitor, None);
    }
    if fields.total_points == 0 {
        return invalid(frame, "monitor_total_points", AckPolicy::Monitor, None);
    }
    if fields.total_segments == 0 {
        return invalid(frame, "monitor_total_segments", AckPolicy::Monitor, None);
    }
    if fields.segment_no == 0 || fields.segment_no > fields.total_segments {
        return invalid(frame, "monitor_segment_number", AckPolicy::Monitor, None);
    }
    if fields.gps_flag != 0 && fields.gps_flag != 1 {
        return invalid(frame, "monitor_gps_flag", AckPolicy::Monitor, None);
    }
    if fields.is_fixed_layout && frame.payload.len() != MONITOR_FIXED_PAYLOAD_LEN {
        return invalid(
            frame,
            "monitor_fixed_segment_length",
            AckPolicy::Monitor,
            None,
        );
    }
    let monitor = match parse_monitor_frame(&frame) {
        Some(monitor) => monitor,
        None => return invalid(frame, "monitor_payload_invalid", AckPolicy::Monitor, None),
    };
    if monitor.sample_rate == 0 {
        return invalid(
            frame,
            "monitor_sample_rate",
            AckPolicy::Monitor,
            Some(monitor),
        );
    }
    if monitor.ratio <= 0.0 {
        return invalid(frame, "monitor_ratio", AckPolicy::Monitor, Some(monitor));
    }
    if let Some(context) = sequence.as_mut() {
        match context.accept(&frame, &monitor, now_ms) {
            MonitorSequenceAcceptance::Accepted => {}
            MonitorSequenceAcceptance::DeclarationConflict => {
                return invalid(
                    frame,
                    "monitor_sequence_declaration",
                    AckPolicy::Monitor,
                    Some(monitor),
                );
            }
            MonitorSequenceAcceptance::CapacityExceeded => {
                return invalid(
                    frame,
                    "monitor_sequence_capacity",
                    AckPolicy::Monitor,
                    Some(monitor),
                );
            }
        }
    }
    BusinessValidation {
        valid: true,
        error_code: None,
        ack_policy: AckPolicy::Monitor,
        frame,
        monitor: Some(monitor),
        working_data: Vec::new(),
    }
}

fn validate_work_status(frame: ParsedFrame) -> BusinessValidation {
    match frame.packet_type {
        WS_HEARTBEAT => {
            if frame.payload.is_empty() {
                BusinessValidation {
                    valid: true,
                    error_code: None,
                    ack_policy: AckPolicy::None,
                    frame,
                    monitor: None,
                    working_data: Vec::new(),
                }
            } else {
                invalid(frame, "work_status_heartbeat_length", AckPolicy::None, None)
            }
        }
        WS_BASIC_INFO => {
            if frame.payload.len() == WS_BASIC_INFO_LEN {
                ok_work(frame)
            } else {
                invalid(
                    frame,
                    "work_status_basic_info_length",
                    AckPolicy::WorkStatus,
                    None,
                )
            }
        }
        WS_WORKING_DATA => {
            if frame.payload.len() >= WS_WORKING_DATA_RECORD_BYTES
                && frame.payload.len() % WS_WORKING_DATA_RECORD_BYTES == 0
            {
                // 表 G.30：载荷是 49 字节工况记录的整数倍；长度校验通过后逐条解码，
                // 采集侧据此把线路电流、电池电压/电源类型、机箱温度写实时库（docx 段 39）。
                let records = parse_working_data_records(&frame.payload);
                ok_work_with(frame, records)
            } else {
                invalid(
                    frame,
                    "work_status_working_data_length",
                    AckPolicy::WorkStatus,
                    None,
                )
            }
        }
        WS_FAULT_INFO => {
            if frame.payload.len() >= 12 {
                ok_work(frame)
            } else {
                invalid(
                    frame,
                    "work_status_fault_info_length",
                    AckPolicy::WorkStatus,
                    None,
                )
            }
        }
        _ => invalid(
            frame,
            "work_status_packet_type",
            AckPolicy::WorkStatus,
            None,
        ),
    }
}

fn ok_work(frame: ParsedFrame) -> BusinessValidation {
    ok_work_with(frame, Vec::new())
}

fn ok_work_with(frame: ParsedFrame, working_data: Vec<WorkingDataRecord>) -> BusinessValidation {
    BusinessValidation {
        valid: true,
        error_code: None,
        ack_policy: AckPolicy::WorkStatus,
        frame,
        monitor: None,
        working_data,
    }
}

fn invalid(
    frame: ParsedFrame,
    code: &'static str,
    policy: AckPolicy,
    monitor: Option<MonitorEvent>,
) -> BusinessValidation {
    BusinessValidation {
        valid: false,
        error_code: Some(code),
        ack_policy: policy,
        frame,
        monitor,
        working_data: Vec::new(),
    }
}

struct MonitorFields {
    is_fixed_layout: bool,
    segment_byte_length: u16,
    total_points: u16,
    segment_no: u8,
    total_segments: u8,
    gps_flag: u8,
}

fn read_monitor_fields(frame: &ParsedFrame) -> Option<MonitorFields> {
    let payload = &frame.payload;
    if payload.len() < 2 + MONITOR_WAVEFORM_TAIL_LEN {
        return None;
    }
    let segment_byte_length = read_u16_be(payload, 0);
    let is_fixed_layout = frame.raw.len() == MONITOR_FIXED_PACKET_LEN;
    let waveform_region_length = if is_fixed_layout {
        MONITOR_WAVEFORM_BYTES_PER_PACKET
    } else {
        usize::from(segment_byte_length)
    };
    let tail_offset = 2 + waveform_region_length;
    if payload.len() < tail_offset + MONITOR_WAVEFORM_TAIL_LEN {
        return None;
    }
    let mut offset = tail_offset + 12;
    let total_points = read_u16_be(payload, offset);
    offset += 2;
    let segment_no = payload[offset];
    let total_segments = payload[offset + 1];
    offset += 2;
    let extended = payload.len() - offset >= 13;
    offset += if extended { 2 } else { 1 };
    offset += 4;
    if offset + 7 > payload.len() {
        return None;
    }
    Some(MonitorFields {
        is_fixed_layout,
        segment_byte_length,
        total_points,
        segment_no,
        total_segments,
        gps_flag: payload[offset],
    })
}
