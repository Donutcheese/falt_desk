//! 独立采集。ACK 在 `write_all` 语义完成前不进入组包；`available()==0` 不代表帧结束。

use std::io::{self, Write};
use std::path::Path;
use std::time::Instant;

use protocol_core::{
    decide_ack, AssemblyStatus, FrameParser, FrameStats, MonitorEvent, MonitorSequenceContext,
    ParsedFrame, WaveEncoding, WaveformAssembler, PROFILE_FLUTTER_CEJU_CURRENT_V1,
};
use sha2::{Digest, Sha256};

pub mod link_events;
pub mod links;
pub mod status_upload;
pub mod upload;

#[derive(Debug, Clone, PartialEq)]
pub struct RxEvent {
    pub frame_type: u8,
    pub packet_type: u8,
    pub frame_len: usize,
    pub ack: Option<Vec<u8>>,
    pub ack_written: bool,
    /// 本块字节交给会话起，到 ACK `write_all + flush` 返回的耗时。
    pub ack_latency_us: Option<u64>,
    pub segment_no: Option<u8>,
    pub total_segments: Option<u8>,
    pub samples: Vec<i32>,
    pub completed: bool,
    pub error_code: Option<&'static str>,
    /// 以下元数据只在帧解析出监测点时存在，用于入库登记（docx 5.2.1/5.3.1 字段来源）。
    pub device_id: Option<String>,
    pub encoding: Option<&'static str>,
    pub sample_rate_hz: Option<f64>,
    pub ratio_u32: Option<u32>,
    pub gps_valid: Option<bool>,
    pub clock_text: Option<String>,
    /// 工况上报（帧类型 0x05 / 报文类型 0x05，表 G.30）解出的记录：线路电流、电池电压、
    /// 电源类型、机箱温度。采集侧据此写实时库（docx 段 39），与波形入库互不影响。
    pub working_data: Vec<protocol_core::WorkingDataRecord>,
}

/// 波形编码的线上名字，与 `waves.encoding` 列同名。
pub fn encoding_name(encoding: WaveEncoding) -> &'static str {
    match encoding {
        WaveEncoding::I16BeSingle => "i16_be_single",
        WaveEncoding::U16BeSingle => "u16_be_single",
    }
}

pub trait ByteSource {
    /// 操作系统缓存字节数。0 只表示当前没有已到达字节，不能当作 EOF。
    fn available(&self) -> usize;
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize>;
    fn exhausted(&self) -> bool;
}

/// 单条链路的协议状态：分帧缓存、监测序列上下文与组包器跨 read 保留。
pub struct IngestSession {
    port_id: String,
    parser: FrameParser,
    sequence: MonitorSequenceContext,
    assembler: WaveformAssembler,
}

impl IngestSession {
    pub fn new(port_id: impl Into<String>) -> Self {
        Self {
            port_id: port_id.into(),
            parser: FrameParser::new(),
            sequence: MonitorSequenceContext::new(),
            assembler: WaveformAssembler::new(),
        }
    }

    /// 分帧缓存里尚未成帧的字节数。
    pub fn buffered_bytes(&self) -> usize {
        self.parser.buffered_byte_count()
    }

    /// 分帧器的累计过滤计数（docx 段 42：帧头/校验码过滤要可统计）。
    pub fn frame_stats(&self) -> FrameStats {
        self.parser.stats()
    }

    /// 监测序列上下文里在途（未完成）的序列数。
    pub fn sequence_count(&self) -> usize {
        self.sequence.sequence_count()
    }

    /// 组包器里因断线等待续传的会话数。
    pub fn waiting_for_resume_count(&self) -> usize {
        self.assembler.store().waiting_for_resume_count()
    }

    /// 传输断开：清空分帧缓存与序列上下文，并把本端口的未完成组包标为等待续传
    /// （对齐 protocol-cli 与 Flutter 关闭时的清理）。
    /// 保留已成功 ACK 接收的分段和已完成成果，不清空整个组包 store、不伪造完成、
    /// 不触发发送。重复断开幂等，空 session 断开无副作用。
    pub fn on_disconnect(&mut self) {
        self.parser.clear();
        self.sequence.clear();
        self.assembler.mark_port_disconnected(&self.port_id);
    }

    /// 只把字节送进分帧器。不写 ACK，不改序列，不组包。
    pub(crate) fn parse_chunk(&mut self, chunk: &[u8]) -> io::Result<Vec<ParsedFrame>> {
        self.parser.feed(chunk).map_err(|error| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("buffer {}", error.limit_bytes),
            )
        })
    }

    pub(crate) fn sequence_snapshot(&self) -> MonitorSequenceContext {
        self.sequence.clone()
    }

    pub(crate) fn install_sequence(&mut self, sequence: MonitorSequenceContext) {
        self.sequence = sequence;
    }

    /// 仅在 ACK 已完整写出并 flush 成功后调用。返回组包样点与是否完成。
    pub(crate) fn assemble_committed(
        &mut self,
        monitor: &MonitorEvent,
        now_ms: i64,
    ) -> (Vec<i32>, bool) {
        let assembled = self.assembler.accept(&self.port_id, monitor, now_ms);
        (
            assembled.samples,
            assembled.status == AssemblyStatus::Completed,
        )
    }

    /// 处理一次 read 得到的字节。每个完整帧先写 ACK 并 flush，写成功后才组包。
    /// ACK 写/flush 失败时：该帧返回事件（ack_written=false、error_code=ack_write_failed、
    /// completed=false、samples 空），不丢整批；首次故障后本批后续帧不得继续调用 writer，
    /// 使用 error_code=ack_not_attempted_after_write_failure。
    /// 序列副作用隔离：decide_ack 修改 MonitorSequenceContext 的变更暂存，只有该帧
    /// ACK 完整写出并 flush 成功才提交；失败帧不推进序列/组包。
    pub fn on_bytes<W: Write>(
        &mut self,
        chunk: &[u8],
        now_ms: i64,
        writer: &mut W,
    ) -> io::Result<Vec<RxEvent>> {
        let started = Instant::now();
        let frames = self.parser.feed(chunk).map_err(|error| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("buffer {}", error.limit_bytes),
            )
        })?;
        let mut events = Vec::with_capacity(frames.len());
        let mut batch_write_failed = false;
        for frame in frames {
            let frame_type = frame.frame_type;
            let packet_type = frame.packet_type;
            let frame_len = frame.raw.len();
            // 克隆序列上下文，隔离 decide_ack 的副作用
            let mut sequence_clone = self.sequence.clone();
            let (validation, decision) = decide_ack(frame, Some(&mut sequence_clone), now_ms);
            let mut ack_written = false;
            let mut ack_latency_us = None;
            let mut error_code = validation.error_code;
            if let Some(ack) = &decision.bytes {
                if batch_write_failed {
                    // 首次故障后本批不继续调用 writer
                    error_code = Some("ack_not_attempted_after_write_failure");
                } else {
                    match write_ack_with_retry(writer, ack) {
                        Ok(()) => {
                            ack_written = true;
                            ack_latency_us = Some(started.elapsed().as_micros() as u64);
                            // ACK 写成功，提交序列上下文变更
                            self.sequence = sequence_clone;
                        }
                        Err(_) => {
                            error_code = Some("ack_write_failed");
                            batch_write_failed = true;
                            // ACK 写失败，不提交序列上下文变更（保持原状）
                        }
                    }
                }
            } else {
                // 无 ACK 字节，提交序列上下文变更（decide_ack 可能已修改）
                self.sequence = sequence_clone;
            }
            let mut samples = Vec::new();
            let mut completed = false;
            let segment_no = validation.monitor.as_ref().map(|m| m.segment_no);
            let total_segments = validation.monitor.as_ref().map(|m| m.total_segments);
            let device_id = validation
                .monitor
                .as_ref()
                .map(|m| m.device_id.clone())
                .filter(|value| !value.is_empty());
            let encoding = validation.monitor.as_ref().map(|m| encoding_name(m.encoding));
            let sample_rate_hz = validation.monitor.as_ref().map(|m| m.sample_rate_hz);
            let ratio_u32 = validation.monitor.as_ref().map(|m| m.ratio_u32);
            let gps_valid = validation.monitor.as_ref().map(|m| m.gps_valid);
            let clock_text = validation
                .monitor
                .as_ref()
                .map(|m| m.clock_text.clone())
                .filter(|value| !value.is_empty());
            let working_data = validation.working_data.clone();
            // 只有 ACK 写成功且无协议错误时才组包
            if ack_written && error_code.is_none() {
                if let Some(monitor) = validation.monitor.as_ref() {
                    let assembled = self.assembler.accept(&self.port_id, monitor, now_ms);
                    completed = assembled.status == AssemblyStatus::Completed;
                    samples = assembled.samples;
                }
            }
            events.push(RxEvent {
                frame_type,
                packet_type,
                frame_len,
                ack: decision.bytes,
                ack_written,
                ack_latency_us,
                segment_no,
                total_segments,
                samples,
                completed,
                error_code,
                device_id,
                encoding,
                sample_rate_hz,
                ratio_u32,
                gps_valid,
                clock_text,
                working_data,
            });
        }
        Ok(events)
    }
}

/// ACK 写入：write_all 语义（短写循环补齐）+ Interrupted 重试 + 0 字节报错 + flush。
fn write_ack_with_retry<W: Write>(writer: &mut W, ack: &[u8]) -> io::Result<()> {
    let mut written = 0;
    while written < ack.len() {
        match writer.write(&ack[written..]) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "writer 接受 0 字节，无法推进整帧",
                ))
            }
            Ok(n) => written += n,
            Err(ref error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
    writer.flush()
}

/// 持续 read。`available()==0` 时仍继续读，直到源明确耗尽且本次 read 返回 0。
pub fn pump<S, W>(source: &mut S, writer: &mut W) -> io::Result<Vec<RxEvent>>
where
    S: ByteSource,
    W: Write,
{
    let mut session = IngestSession::new("link");
    let mut events = Vec::new();
    let mut buf = [0u8; 4096];
    let mut now_ms = 0_i64;
    loop {
        let _queued = source.available();
        let n = source.read(&mut buf)?;
        if n == 0 {
            if source.exhausted() {
                break;
            }
            continue;
        }
        now_ms += 1;
        events.extend(session.on_bytes(&buf[..n], now_ms, writer)?);
    }
    Ok(events)
}

pub fn save_raw(dir: &Path, samples: &[i32]) -> io::Result<(String, std::path::PathBuf)> {
    std::fs::create_dir_all(dir)?;
    let bytes: Vec<u8> = samples
        .iter()
        .flat_map(|value| value.to_be_bytes())
        .collect();
    let digest = hex::encode(Sha256::digest(&bytes));
    let final_path = dir.join(format!("{digest}.samples"));
    let temp = dir.join(format!("{digest}.samples.tmp"));
    std::fs::write(&temp, &bytes)?;
    std::fs::rename(&temp, &final_path)?;
    Ok((digest, final_path))
}

pub fn profile_name() -> &'static str {
    PROFILE_FLUTTER_CEJU_CURRENT_V1
}

/// 由操作系统枚举串口（Windows 为 `COMx`，Linux 为 `/dev/tty*`）。
pub fn list_serial_ports() -> Vec<String> {
    let mut names: Vec<String> = serialport::available_ports()
        .map(|ports| ports.into_iter().map(|port| port.port_name).collect())
        .unwrap_or_default();
    names.sort();
    names
}
