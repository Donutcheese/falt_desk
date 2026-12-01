use crate::checksum::calc_checksum;
use crate::constants::*;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceiveBufferLimitExceeded {
    pub limit_bytes: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedFrame {
    pub raw: Vec<u8>,
    /// 去掉 0x00 后 trim 的显示 ID。序列键使用该字符串，与 Flutter 一致。
    pub device_id: String,
    /// 帧头中未经重编码的 17 字节装置标识。ACK 必须原样回写。
    pub device_raw: [u8; DEVICE_ID_LENGTH],
    pub frame_type: u8,
    pub packet_type: u8,
    pub payload: Vec<u8>,
    pub checksum: u16,
}

/// 分帧器累计计数（docx 段 42：帧头过滤、校验码过滤要可统计）。
///
/// 口径：只统计「这一层能看见的」过滤事件——找不到帧头而丢弃的字节、校验码不符而
/// 单字节重同步的次数、接收缓冲超限清空的次数。终端 ID / 线路 ID 过滤发生在业务层，
/// 不在这里计数，调用方不应把它们算进 `checksum_failures`。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FrameStats {
    /// 进入分帧器的原始字节数。
    pub bytes_in: u64,
    /// 成功成帧（校验码已验证）的帧数。
    pub frames_ok: u64,
    /// 校验码不符的次数；每次计数后按 1 字节重同步。
    pub checksum_failures: u64,
    /// 重同步次数（含校验失败后的单字节跳过与帧头丢失后的重新对齐）。
    pub resyncs: u64,
    /// 因找不到帧头 / 校验失败 / 重新对齐而丢弃的字节数。
    pub desync_bytes: u64,
    /// 接收缓冲超限被清空的次数（清空的字节同时计入 `desync_bytes`）。
    pub overflows: u64,
}

impl FrameStats {
    /// 已判定为错误或被丢弃的帧数（校验失败计 1，重同步字节按帧不折算）。
    pub fn discarded_frames(&self) -> u64 {
        self.checksum_failures
    }

    /// 帧级错误率：错误帧 /（正常帧 + 错误帧）；没有收到任何帧时为 `None`，
    /// 避免把「没有数据」显示成 0% 或 100%。
    pub fn error_rate(&self) -> Option<f64> {
        let judged = self.frames_ok + self.checksum_failures;
        (judged > 0).then(|| self.checksum_failures as f64 / judged as f64)
    }
}

#[derive(Debug, Clone)]
pub struct FrameParser {
    max_buffer_bytes: usize,
    buffer: Vec<u8>,
    stats: FrameStats,
}

impl FrameParser {
    pub fn new() -> Self {
        Self::with_limit(MAX_SERIAL_RECEIVE_BUFFER_BYTES)
    }

    pub fn with_limit(max_buffer_bytes: usize) -> Self {
        assert!(max_buffer_bytes > 0);
        Self {
            max_buffer_bytes,
            buffer: Vec::new(),
            stats: FrameStats::default(),
        }
    }

    /// 累计分帧计数。清空缓冲不清计数，便于一次连接生命周期内累计。
    pub fn stats(&self) -> FrameStats {
        self.stats
    }

    pub fn buffered_byte_count(&self) -> usize {
        self.buffer.len()
    }

    pub fn clear(&mut self) {
        self.buffer.clear();
    }

    pub fn feed(&mut self, chunk: &[u8]) -> Result<Vec<ParsedFrame>, ReceiveBufferLimitExceeded> {
        if chunk.is_empty() {
            return Ok(Vec::new());
        }
        self.stats.bytes_in += chunk.len() as u64;
        if chunk.len() > self.max_buffer_bytes
            || self.buffer.len() + chunk.len() > self.max_buffer_bytes
        {
            self.stats.overflows += 1;
            self.stats.desync_bytes += (self.buffer.len() + chunk.len()) as u64;
            self.buffer.clear();
            return Err(ReceiveBufferLimitExceeded {
                limit_bytes: self.max_buffer_bytes,
            });
        }
        self.buffer.extend_from_slice(chunk);
        let mut frames = Vec::new();
        while let Some(frame) = self.try_extract_one() {
            frames.push(frame);
        }
        self.stats.frames_ok += frames.len() as u64;
        Ok(frames)
    }

    fn try_extract_one(&mut self) -> Option<ParsedFrame> {
        loop {
            if self.buffer.len() < MIN_FRAME_LEN {
                return None;
            }
            let head_idx = find_header(&self.buffer);
            if head_idx < 0 {
                self.stats.resyncs += 1;
                self.stats.desync_bytes += self.buffer.len() as u64;
                self.buffer.clear();
                return None;
            }
            if head_idx > 0 {
                self.stats.resyncs += 1;
                self.stats.desync_bytes += head_idx as u64;
                self.buffer.drain(..head_idx as usize);
            }
            if self.buffer.len() < MIN_FRAME_LEN {
                return None;
            }
            let payload_len = usize::from(read_u16_be(&self.buffer, OFF_PAYLOAD_LEN));
            let total_len = FIXED_HEADER_LEN + payload_len + 2;
            if let Some(frame) = self.try_extract_fixed_monitor_wave_frame() {
                return Some(frame);
            }
            if let Some(frame) = self.try_extract_header_inclusive_monitor_frame(payload_len) {
                return Some(frame);
            }
            if let Some(frame) = self.try_extract_body_span_monitor_frame(payload_len) {
                return Some(frame);
            }
            if self.buffer.len() < total_len {
                if !self.is_plausible_header_at(0) {
                    let recovered = self.find_complete_valid_header(2);
                    if recovered >= 0 {
                        self.stats.resyncs += 1;
                        self.stats.desync_bytes += recovered as u64;
                        self.buffer.drain(..recovered as usize);
                        continue;
                    }
                }
                return None;
            }
            let frame_bytes = self.buffer[..total_len].to_vec();
            let body_end = FIXED_HEADER_LEN + payload_len;
            let expected = calc_checksum(&frame_bytes[..body_end]);
            let actual = read_u16_be(&frame_bytes, body_end);
            if expected != actual {
                self.stats.checksum_failures += 1;
                self.stats.resyncs += 1;
                self.stats.desync_bytes += 1;
                self.buffer.drain(..1);
                continue;
            }
            if self.buffer.len() == total_len {
                self.buffer.clear();
            } else {
                self.buffer.drain(..total_len);
            }
            return Some(parse_frame(&frame_bytes, payload_len, actual));
        }
    }

    fn try_extract_fixed_monitor_wave_frame(&mut self) -> Option<ParsedFrame> {
        if self.buffer.len() < MONITOR_FIXED_PACKET_LEN {
            return None;
        }
        if self.buffer[OFF_FRAME_TYPE] != FRAME_MONITOR {
            return None;
        }
        if !is_fixed_monitor_wave_packet(self.buffer[OFF_PACKET_TYPE]) {
            return None;
        }
        let checksum_offset = MONITOR_FIXED_PACKET_LEN - 2;
        let expected = calc_checksum(&self.buffer[..checksum_offset]);
        let actual = read_u16_be(&self.buffer, checksum_offset);
        if expected != actual {
            return None;
        }
        let frame_bytes = self.buffer[..MONITOR_FIXED_PACKET_LEN].to_vec();
        if self.buffer.len() == MONITOR_FIXED_PACKET_LEN {
            self.buffer.clear();
        } else {
            self.buffer.drain(..MONITOR_FIXED_PACKET_LEN);
        }
        Some(parse_frame(&frame_bytes, MONITOR_FIXED_PAYLOAD_LEN, actual))
    }

    fn try_extract_header_inclusive_monitor_frame(
        &mut self,
        declared_payload_len: usize,
    ) -> Option<ParsedFrame> {
        if self.buffer[OFF_FRAME_TYPE] != FRAME_MONITOR
            || !is_fixed_monitor_wave_packet(self.buffer[OFF_PACKET_TYPE])
            || self.buffer.len() < OFF_PAYLOAD + 2
        {
            return None;
        }
        let segment_byte_len = usize::from(read_u16_be(&self.buffer, OFF_PAYLOAD));
        for tail_len in [MONITOR_WAVEFORM_TAIL_LEN, MONITOR_WAVEFORM_TAIL_LEN + 1] {
            let corrected_payload_len = 2 + segment_byte_len + tail_len;
            if declared_payload_len != corrected_payload_len + FIXED_HEADER_LEN {
                continue;
            }
            let corrected_total_len = FIXED_HEADER_LEN + corrected_payload_len + 2;
            if self.buffer.len() < corrected_total_len {
                return None;
            }
            let frame_bytes = self.buffer[..corrected_total_len].to_vec();
            let checksum_offset = FIXED_HEADER_LEN + corrected_payload_len;
            let expected = calc_checksum(&frame_bytes[..checksum_offset]);
            let actual = read_u16_be(&frame_bytes, checksum_offset);
            if expected != actual {
                continue;
            }
            if self.buffer.len() == corrected_total_len {
                self.buffer.clear();
            } else {
                self.buffer.drain(..corrected_total_len);
            }
            return Some(parse_frame(&frame_bytes, corrected_payload_len, actual));
        }
        None
    }

    fn try_extract_body_span_monitor_frame(
        &mut self,
        declared_payload_len: usize,
    ) -> Option<ParsedFrame> {
        if self.buffer[OFF_FRAME_TYPE] != FRAME_MONITOR
            || !is_fixed_monitor_wave_packet(self.buffer[OFF_PACKET_TYPE])
            || declared_payload_len < FIXED_HEADER_LEN
        {
            return None;
        }
        let content_payload_len = declared_payload_len - FIXED_HEADER_LEN;
        let total_len = declared_payload_len + 2;
        let standard_total_len = FIXED_HEADER_LEN + declared_payload_len + 2;
        if self.buffer.len() < total_len || self.buffer.len() >= standard_total_len {
            return None;
        }
        let frame_bytes = self.buffer[..total_len].to_vec();
        let checksum_offset = total_len - 2;
        let expected = calc_checksum(&frame_bytes[..checksum_offset]);
        let actual = read_u16_be(&frame_bytes, checksum_offset);
        if expected != actual {
            return None;
        }
        if self.buffer.len() == total_len {
            self.buffer.clear();
        } else {
            self.buffer.drain(..total_len);
        }
        Some(parse_frame(&frame_bytes, content_payload_len, actual))
    }

    fn is_plausible_header_at(&self, index: usize) -> bool {
        if index + MIN_FRAME_LEN > self.buffer.len() {
            return false;
        }
        let frame_type = self.buffer[index + OFF_FRAME_TYPE];
        let packet_type = self.buffer[index + OFF_PACKET_TYPE];
        match frame_type {
            FRAME_MONITOR | FRAME_MONITOR_ACK => is_monitor_packet(packet_type),
            FRAME_CONTROL => is_control_packet(packet_type),
            FRAME_CONTROL_ACK => {
                is_control_packet(packet_type) || packet_type == CONTROL_MANUAL_RANGING_RESPONSE
            }
            FRAME_WORK_STATUS | FRAME_WORK_STATUS_ACK => is_work_status_packet(packet_type),
            _ => false,
        }
    }

    fn find_complete_valid_header(&self, start: usize) -> i32 {
        let mut index = start;
        while index + MIN_FRAME_LEN <= self.buffer.len() {
            if self.buffer[index] == FRAME_HEADER[0] && self.buffer[index + 1] == FRAME_HEADER[1] {
                let payload_len = usize::from(read_u16_be(&self.buffer, index + OFF_PAYLOAD_LEN));
                let mut candidates = vec![FIXED_HEADER_LEN + payload_len + 2];
                if payload_len >= FIXED_HEADER_LEN {
                    candidates.push(payload_len + 2);
                }
                if index + OFF_PAYLOAD + 2 <= self.buffer.len()
                    && self.buffer[index + OFF_FRAME_TYPE] == FRAME_MONITOR
                    && is_fixed_monitor_wave_packet(self.buffer[index + OFF_PACKET_TYPE])
                {
                    let segment_byte_len =
                        usize::from(read_u16_be(&self.buffer, index + OFF_PAYLOAD));
                    for tail_len in [MONITOR_WAVEFORM_TAIL_LEN, MONITOR_WAVEFORM_TAIL_LEN + 1] {
                        let corrected = 2 + segment_byte_len + tail_len;
                        if payload_len == corrected + FIXED_HEADER_LEN {
                            candidates.push(FIXED_HEADER_LEN + corrected + 2);
                        }
                    }
                }
                candidates.sort_unstable();
                candidates.dedup();
                for total_len in candidates {
                    if index + total_len > self.buffer.len() {
                        continue;
                    }
                    let checksum_offset = total_len - 2;
                    let expected = calc_checksum(&self.buffer[index..index + checksum_offset]);
                    let actual = read_u16_be(&self.buffer, index + checksum_offset);
                    if expected == actual {
                        return index as i32;
                    }
                }
            }
            index += 1;
        }
        -1
    }
}

impl Default for FrameParser {
    fn default() -> Self {
        Self::new()
    }
}

fn find_header(buffer: &[u8]) -> i32 {
    if buffer.len() < 2 {
        return -1;
    }
    for index in 0..buffer.len() - 1 {
        if buffer[index] == FRAME_HEADER[0] && buffer[index + 1] == FRAME_HEADER[1] {
            return index as i32;
        }
    }
    -1
}

fn parse_frame(raw: &[u8], payload_len: usize, checksum: u16) -> ParsedFrame {
    let mut device_raw = [0u8; DEVICE_ID_LENGTH];
    device_raw.copy_from_slice(&raw[OFF_DEVICE_ID..OFF_DEVICE_ID + DEVICE_ID_LENGTH]);
    let filtered: Vec<u8> = device_raw
        .iter()
        .copied()
        .filter(|byte| *byte != 0)
        .collect();
    let device_id = String::from_utf8_lossy(&filtered).trim().to_string();
    let payload = raw[OFF_PAYLOAD..OFF_PAYLOAD + payload_len].to_vec();
    ParsedFrame {
        raw: raw.to_vec(),
        device_id,
        device_raw,
        frame_type: raw[OFF_FRAME_TYPE],
        packet_type: raw[OFF_PACKET_TYPE],
        payload,
        checksum,
    }
}

/// raw17 成帧唯一共享 builder：保留原始高字节（≥0x80），供 Flutter 严格兼容
/// 入口（`device_id::normalize_device_id_flutter` 产出）与自动 ACK 复用。
pub fn build_frame_raw17(
    raw: &[u8; DEVICE_ID_LENGTH],
    frame_type: u8,
    packet_type: u8,
    payload: &[u8],
) -> Vec<u8> {
    let mut body = Vec::with_capacity(FIXED_HEADER_LEN + payload.len() + 2);
    body.extend_from_slice(&FRAME_HEADER);
    body.extend_from_slice(raw);
    body.push(frame_type);
    body.push(packet_type);
    body.extend_from_slice(&write_u16_be(payload.len() as u16));
    body.extend_from_slice(payload);
    let sum = calc_checksum(&body);
    body.extend_from_slice(&write_u16_be(sum));
    body
}

/// 旧字符串接口：经 `normalize_device_id`（UTF-8 历史行为）。**不是 Flutter 严格
/// 兼容入口**：非 ASCII 按 UTF-8 字节、无 Verilog/hex 三路径。生产设置（R03B）
/// 必须调用 `device_id::normalize_device_id_flutter` + `build_frame_raw17`；
/// 旧控制入口的全面迁移需后续票裁定，本轮保持历史行为与冻结 expected 不变。
pub fn build_frame(
    device_id: &str,
    frame_type: u8,
    packet_type: u8,
    payload: &[u8],
) -> Result<Vec<u8>, String> {
    let raw = normalize_device_id(device_id)?;
    Ok(build_frame_raw17(&raw, frame_type, packet_type, payload))
}

pub fn build_automatic_ack(frame: &ParsedFrame, status: u8) -> Option<Vec<u8>> {
    let ack_frame_type = match frame.frame_type {
        FRAME_MONITOR => FRAME_MONITOR_ACK,
        FRAME_WORK_STATUS => FRAME_WORK_STATUS_ACK,
        _ => return None,
    };
    let mut body = Vec::with_capacity(FIXED_HEADER_LEN + 1);
    body.extend_from_slice(&FRAME_HEADER);
    if frame.raw.len() < OFF_DEVICE_ID + DEVICE_ID_LENGTH {
        return build_frame(
            &frame.device_id,
            ack_frame_type,
            frame.packet_type,
            &[status],
        )
        .ok();
    }
    body.extend_from_slice(&frame.raw[OFF_DEVICE_ID..OFF_DEVICE_ID + DEVICE_ID_LENGTH]);
    body.push(ack_frame_type);
    body.push(frame.packet_type);
    body.extend_from_slice(&write_u16_be(1));
    body.push(status);
    let sum = calc_checksum(&body);
    body.extend_from_slice(&write_u16_be(sum));
    Some(body)
}

/// 旧接口（历史行为保留）：Rust `trim` + UTF-8 字节，无 Verilog/hex 三路径、
/// 非 ASCII 不拒绝。**不是 Flutter 严格兼容入口**；严格入口见
/// `device_id::normalize_device_id_flutter`。全面迁移待后续票裁定。
pub fn normalize_device_id(device_id: &str) -> Result<[u8; DEVICE_ID_LENGTH], String> {
    let normalized = device_id.trim();
    let bytes = parse_device_id_bytes(normalized);
    if bytes.is_empty() {
        return Err("终端 ID 不能为空".to_string());
    }
    if bytes.len() > DEVICE_ID_LENGTH {
        return Err("终端 ID 不能超过 17 字节".to_string());
    }
    let mut out = [0u8; DEVICE_ID_LENGTH];
    out[..bytes.len()].copy_from_slice(&bytes);
    Ok(out)
}

fn parse_device_id_bytes(value: &str) -> Vec<u8> {
    value.as_bytes().to_vec()
}
