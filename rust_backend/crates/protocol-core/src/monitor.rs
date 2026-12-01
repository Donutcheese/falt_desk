use crate::clock::{format_clock12, format_send_number};
use crate::constants::*;
use crate::frame::ParsedFrame;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaveEncoding {
    I16BeSingle,
    U16BeSingle,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MonitorEvent {
    pub device_id: String,
    pub packet_type: u8,
    pub segment_byte_len: u16,
    pub samples: Vec<i32>,
    pub encoding: WaveEncoding,
    pub total_points: u16,
    pub segment_no: u8,
    pub total_segments: u8,
    pub sample_rate: u32,
    pub sample_rate_unit: &'static str,
    pub sample_rate_hz: f64,
    pub ratio: f64,
    pub ratio_u32: u32,
    pub gps_valid: bool,
    pub clock_text: String,
    pub send_number_text: String,
    pub send_number_raw: [u8; 6],
    pub waveform_bytes: Vec<u8>,
    pub channel_count: u8,
}

pub fn parse_monitor_frame(frame: &ParsedFrame) -> Option<MonitorEvent> {
    if frame.frame_type != FRAME_MONITOR || !is_monitor_packet(frame.packet_type) {
        return None;
    }
    let payload = &frame.payload;
    if payload.len() < 2 + MONITOR_WAVEFORM_TAIL_LEN {
        return None;
    }
    let seg_byte_len = read_u16_be(payload, 0);
    if seg_byte_len % 2 == 1 {
        return None;
    }
    let use_fixed = frame.raw.len() == MONITOR_FIXED_PACKET_LEN;
    let waveform_region_len = if use_fixed {
        MONITOR_WAVEFORM_BYTES_PER_PACKET
    } else {
        usize::from(seg_byte_len)
    };
    let need = 2 + waveform_region_len + MONITOR_WAVEFORM_TAIL_LEN;
    if payload.len() < need {
        return None;
    }
    let mut waveform = payload[2..2 + waveform_region_len].to_vec();
    let mut off = 2 + waveform_region_len;
    let clock = &payload[off..off + 12];
    off += 12;
    let total_points = read_u16_be(payload, off);
    off += 2;
    let segment_no = payload[off];
    let total_segments = payload[off + 1];
    off += 2;
    let extended_sample_rate = payload.len() - off >= 13;
    let sample_rate = if extended_sample_rate {
        u32::from(read_u16_be(payload, off))
    } else {
        u32::from(payload[off])
    };
    off += if extended_sample_rate { 2 } else { 1 };
    let ratio_u32 = read_u32_be(payload, off);
    off += 4;
    let gps_valid = payload[off] == 1;
    off += 1;
    let mut send_number_raw = [0u8; 6];
    send_number_raw.copy_from_slice(&payload[off..off + 6]);
    let valid_len = valid_monitor_waveform_byte_len(
        segment_no,
        total_segments,
        total_points,
        seg_byte_len,
        waveform.len(),
        2,
    );
    if valid_len < waveform.len() {
        waveform.truncate(valid_len);
    }
    let (encoding, samples) = match frame.packet_type {
        MONITOR_PF_VOLTAGE => (WaveEncoding::U16BeSingle, decode_u16_be(&waveform)),
        _ => (WaveEncoding::I16BeSingle, decode_i16_be(&waveform)),
    };
    let sample_rate_unit = if extended_sample_rate
        || frame.packet_type == MONITOR_PF_CURRENT
        || frame.packet_type == MONITOR_PF_VOLTAGE
    {
        "kHz"
    } else {
        "MHz"
    };
    let sample_rate_hz = match sample_rate_unit {
        "kHz" => f64::from(sample_rate) * 1_000.0,
        _ => f64::from(sample_rate) * 1_000_000.0,
    };
    Some(MonitorEvent {
        device_id: frame.device_id.clone(),
        packet_type: frame.packet_type,
        segment_byte_len: seg_byte_len,
        samples,
        encoding,
        total_points,
        segment_no,
        total_segments,
        sample_rate,
        sample_rate_unit,
        sample_rate_hz,
        ratio: f64::from(ratio_u32),
        ratio_u32,
        gps_valid,
        clock_text: format_clock12(clock),
        send_number_text: format_send_number(&send_number_raw),
        send_number_raw,
        waveform_bytes: waveform,
        channel_count: 1,
    })
}

fn valid_monitor_waveform_byte_len(
    segment_no: u8,
    total_segments: u8,
    total_points: u16,
    declared_seg_byte_len: u16,
    waveform_region_len: usize,
    bytes_per_point: usize,
) -> usize {
    let mut valid_bytes = waveform_region_len;
    let is_last = total_segments <= 1 || segment_no == total_segments;
    if !is_last {
        return valid_bytes;
    }
    if declared_seg_byte_len > 0 && usize::from(declared_seg_byte_len) < valid_bytes {
        valid_bytes = usize::from(declared_seg_byte_len);
    }
    if total_points == 0 {
        return valid_bytes;
    }
    let previous_points = if total_segments <= 1 {
        0
    } else {
        (waveform_region_len / bytes_per_point) * usize::from(total_segments - 1)
    };
    let remaining = total_points as isize - previous_points as isize;
    if remaining > 0 {
        let remaining_bytes = remaining as usize * bytes_per_point;
        if remaining_bytes < valid_bytes {
            valid_bytes = remaining_bytes;
        }
    }
    valid_bytes - valid_bytes % bytes_per_point
}

fn decode_i16_be(waveform: &[u8]) -> Vec<i32> {
    waveform
        .chunks_exact(2)
        .map(|pair| i32::from(i16::from_be_bytes([pair[0], pair[1]])))
        .collect()
}

fn decode_u16_be(waveform: &[u8]) -> Vec<i32> {
    waveform
        .chunks_exact(2)
        .map(|pair| i32::from(u16::from_be_bytes([pair[0], pair[1]])))
        .collect()
}

/// 测试与采集侧构造监测载荷。`rate_bytes` 为 1 或 2。
#[allow(clippy::too_many_arguments)]
pub fn build_monitor_payload(
    samples: &[i16],
    packet_type: u8,
    segment_no: u8,
    total_segments: u8,
    total_points: u16,
    sample_rate: u16,
    rate_width: usize,
    ratio: u32,
    gps_valid: bool,
    clock: &[u8; 12],
    send_number: &[u8; 6],
    pad_region_to: Option<usize>,
) -> Vec<u8> {
    let _ = packet_type;
    let mut wave = Vec::with_capacity(samples.len() * 2);
    for sample in samples {
        wave.extend_from_slice(&sample.to_be_bytes());
    }
    let declared = wave.len() as u16;
    if let Some(region) = pad_region_to {
        if wave.len() < region {
            wave.resize(region, 0);
        }
    }
    let mut payload = Vec::new();
    payload.extend_from_slice(&declared.to_be_bytes());
    payload.extend_from_slice(&wave);
    payload.extend_from_slice(clock);
    payload.extend_from_slice(&total_points.to_be_bytes());
    payload.push(segment_no);
    payload.push(total_segments);
    if rate_width == 2 {
        payload.extend_from_slice(&sample_rate.to_be_bytes());
    } else {
        payload.push(sample_rate as u8);
    }
    payload.extend_from_slice(&ratio.to_be_bytes());
    payload.push(if gps_valid { 1 } else { 0 });
    payload.extend_from_slice(send_number);
    payload
}

#[allow(clippy::too_many_arguments)]
pub fn build_unsigned_monitor_payload(
    samples: &[u16],
    segment_no: u8,
    total_segments: u8,
    total_points: u16,
    sample_rate: u16,
    ratio: u32,
    gps_valid: bool,
    clock: &[u8; 12],
    send_number: &[u8; 6],
) -> Vec<u8> {
    let signed: Vec<i16> = samples
        .iter()
        .map(|value| i16::from_be_bytes(value.to_be_bytes()))
        .collect();
    build_monitor_payload(
        &signed,
        MONITOR_PF_VOLTAGE,
        segment_no,
        total_segments,
        total_points,
        sample_rate,
        1,
        ratio,
        gps_valid,
        clock,
        send_number,
        None,
    )
}
