pub const FRAME_HEADER: [u8; 2] = [0x55, 0x66];
pub const DEVICE_ID_LENGTH: usize = 17;
pub const FIXED_HEADER_LEN: usize = 23;
pub const MIN_FRAME_LEN: usize = FIXED_HEADER_LEN + 2;
pub const OFF_DEVICE_ID: usize = 2;
pub const OFF_FRAME_TYPE: usize = 19;
pub const OFF_PACKET_TYPE: usize = 20;
pub const OFF_PAYLOAD_LEN: usize = 21;
pub const OFF_PAYLOAD: usize = 23;

pub const FRAME_MONITOR: u8 = 0x01;
pub const FRAME_MONITOR_ACK: u8 = 0x02;
pub const FRAME_CONTROL: u8 = 0x03;
pub const FRAME_CONTROL_ACK: u8 = 0x04;
pub const FRAME_WORK_STATUS: u8 = 0x05;
pub const FRAME_WORK_STATUS_ACK: u8 = 0x06;

pub const CONTROL_RESET: u8 = 0x01;
pub const CONTROL_PARAM_SET: u8 = 0x03;
pub const CONTROL_PARAM_READ: u8 = 0x05;
pub const CONTROL_MANUAL_TW_CH1: u8 = 0x09;
pub const CONTROL_MANUAL_HIDDEN_CH2: u8 = 0x0A;
pub const CONTROL_MANUAL_PF_CURRENT: u8 = 0x0B;
pub const CONTROL_MANUAL_RANGING: u8 = 0x35;
pub const CONTROL_MANUAL_RANGING_RESPONSE: u8 = 0x55;

pub const WS_HEARTBEAT: u8 = 0x01;
pub const WS_BASIC_INFO: u8 = 0x03;
pub const WS_WORKING_DATA: u8 = 0x05;
pub const WS_FAULT_INFO: u8 = 0x07;
pub const WS_WORKING_DATA_RECORD_BYTES: usize = 49;
pub const WS_BASIC_INFO_LEN: usize = 202;

pub const MONITOR_TW_CURRENT: u8 = 0x01;
pub const MONITOR_PF_CURRENT: u8 = 0x03;
pub const MONITOR_TW_VOLTAGE: u8 = 0x04;
pub const MONITOR_PF_VOLTAGE: u8 = 0x05;
pub const MONITOR_HIDDEN_CURRENT: u8 = 0x09;

pub const MONITOR_FIXED_PACKET_LEN: usize = 1015;
pub const MONITOR_FIXED_PAYLOAD_LEN: usize = 990;
pub const MONITOR_WAVEFORM_BYTES_PER_PACKET: usize = 960;
pub const MONITOR_WAVEFORM_TAIL_LEN: usize = 28;

pub const MAX_SERIAL_RECEIVE_BUFFER_BYTES: usize = 4 * 1024 * 1024;

pub fn is_monitor_packet(packet_type: u8) -> bool {
    matches!(
        packet_type,
        MONITOR_TW_CURRENT
            | MONITOR_PF_CURRENT
            | MONITOR_TW_VOLTAGE
            | MONITOR_PF_VOLTAGE
            | MONITOR_HIDDEN_CURRENT
    )
}

/// 固定 1015 布局与头含/体跨兼容只覆盖电流 01/03/09。电压走标准动态成帧。
pub fn is_fixed_monitor_wave_packet(packet_type: u8) -> bool {
    matches!(
        packet_type,
        MONITOR_TW_CURRENT | MONITOR_PF_CURRENT | MONITOR_HIDDEN_CURRENT
    )
}

pub fn is_control_packet(packet_type: u8) -> bool {
    matches!(
        packet_type,
        CONTROL_RESET
            | CONTROL_PARAM_SET
            | CONTROL_PARAM_READ
            | 0x07
            | CONTROL_MANUAL_TW_CH1
            | CONTROL_MANUAL_HIDDEN_CH2
            | CONTROL_MANUAL_PF_CURRENT
            | 0x11
            | 0x13
            | 0x15
            | 0x17
            | 0x19
            | 0x1B
            | CONTROL_MANUAL_RANGING
    )
}

pub fn is_work_status_packet(packet_type: u8) -> bool {
    matches!(
        packet_type,
        WS_HEARTBEAT | WS_BASIC_INFO | WS_WORKING_DATA | WS_FAULT_INFO
    )
}

pub fn read_u16_be(buf: &[u8], offset: usize) -> u16 {
    u16::from_be_bytes([buf[offset], buf[offset + 1]])
}

pub fn read_u32_be(buf: &[u8], offset: usize) -> u32 {
    u32::from_be_bytes([
        buf[offset],
        buf[offset + 1],
        buf[offset + 2],
        buf[offset + 3],
    ])
}

pub fn read_i16_be(buf: &[u8], offset: usize) -> i16 {
    i16::from_be_bytes([buf[offset], buf[offset + 1]])
}

pub fn write_u16_be(value: u16) -> [u8; 2] {
    value.to_be_bytes()
}

pub fn write_u32_be(value: u32) -> [u8; 4] {
    value.to_be_bytes()
}
