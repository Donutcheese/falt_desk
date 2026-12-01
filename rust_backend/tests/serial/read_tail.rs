use std::collections::VecDeque;
use std::io::{self, Cursor, Write};

use ingest::links::driver::{
    CommandDriveOutcome, LinkDriver, TickStep, Transport, MAX_READS_PER_TICK,
    MAX_READ_BYTES_PER_TICK, MAX_TX_ATTEMPTS_PER_TICK, WATCHDOG_INTERVAL_MS,
};
use ingest::links::model::{CommandStatus, DeviceCommand, LinkConfig, LinkPhase};
use ingest::links::supervisor::CommandSupervisor;
use ingest::links::tx::ACK_QUEUE_CAP;
use ingest::{pump, ByteSource, IngestSession};
use protocol_core::{
    build_frame, build_monitor_payload, DEVICE_ID_LENGTH, FRAME_MONITOR, FRAME_WORK_STATUS,
    MONITOR_HIDDEN_CURRENT, MONITOR_PF_CURRENT, MONITOR_TW_CURRENT, OFF_PACKET_TYPE, OFF_PAYLOAD,
    WS_FAULT_INFO, WS_HEARTBEAT,
};

const DEVICE: &str = "WFL25-20260705001";
const CLOCK: [u8; 12] = [
    0x26, 0x09, 0x30, 0x12, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
];

struct TailSource {
    parts: Vec<Vec<u8>>,
    index: usize,
    reads: usize,
}

impl ByteSource for TailSource {
    fn available(&self) -> usize {
        0
    }
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.reads += 1;
        if self.index >= self.parts.len() {
            return Ok(0);
        }
        let part = &self.parts[self.index];
        let n = part.len().min(buf.len());
        buf[..n].copy_from_slice(&part[..n]);
        if n == part.len() {
            self.index += 1;
        } else {
            self.parts[self.index] = part[n..].to_vec();
        }
        Ok(n)
    }
    fn exhausted(&self) -> bool {
        self.index >= self.parts.len()
    }
}

fn dynamic_4151() -> Vec<u8> {
    let samples = vec![7i16; 2048];
    let payload = build_monitor_payload(
        &samples,
        MONITOR_TW_CURRENT,
        1,
        1,
        2048,
        2,
        1,
        1,
        true,
        &CLOCK,
        &[0x26, 0x09, 0x30, 0, 0, 1],
        None,
    );
    build_frame(DEVICE, FRAME_MONITOR, MONITOR_TW_CURRENT, &payload).unwrap()
}

/// 构造 2048 点多段监控帧。当前驱动用例改用短帧以区分 ACK 字节，此构造保留给对照。
#[allow(dead_code)]
fn multi_seg_frame(clock_sec: u8, seg: u8, total: u8) -> Vec<u8> {
    let clock = [0x26, 0x09, 0x30, 0x12, 0, clock_sec, 0, 0, 0, 0, 0, 0];
    let send_number = [0x26, 0x09, 0x30, 0, 0, 1];
    let payload = build_monitor_payload(
        &vec![7i16; 2048],
        MONITOR_TW_CURRENT,
        seg,
        total,
        2048 * u16::from(total),
        2,
        1,
        1,
        true,
        &clock,
        &send_number,
        None,
    );
    build_frame(DEVICE, FRAME_MONITOR, MONITOR_TW_CURRENT, &payload).unwrap()
}

#[test]
fn read_tail_acks_only_after_delayed_55_bytes() {
    let frame = dynamic_4151();
    assert_eq!(frame.len(), 4151);
    let mut source = TailSource {
        parts: vec![frame[..4096].to_vec(), frame[4096..].to_vec()],
        index: 0,
        reads: 0,
    };
    let mut written = Cursor::new(Vec::new());
    let events = pump(&mut source, &mut written).unwrap();
    assert!(source.reads >= 2);
    assert_eq!(events.len(), 1);
    let ack = events[0].ack.clone().unwrap();
    assert_eq!(ack[OFF_PAYLOAD], 0x00);
    assert_eq!(written.get_ref(), &ack);
    assert!(events[0].ack_written);
    assert!(events[0].completed);
    assert_eq!(events[0].samples.len(), 2048);
    assert_eq!(
        &ack[2..2 + DEVICE_ID_LENGTH],
        &frame[2..2 + DEVICE_ID_LENGTH]
    );
}

#[test]
fn session_keeps_half_frame_across_reads_and_acks_repeat_identically() {
    let frame = dynamic_4151();
    let mut session = IngestSession::new("COM-test");
    let mut written = Cursor::new(Vec::new());

    let head = session.on_bytes(&frame[..4096], 10, &mut written).unwrap();
    assert!(head.is_empty());
    assert!(written.get_ref().is_empty());

    let tail = session.on_bytes(&frame[4096..], 20, &mut written).unwrap();
    assert_eq!(tail.len(), 1);
    assert!(tail[0].completed);
    assert_eq!(tail[0].frame_len, 4151);
    assert_eq!(tail[0].segment_no, Some(1));
    assert!(tail[0].ack_latency_us.is_some());
    let first_ack = written.get_ref().clone();

    // Flutter `_completeSinglePacket`：单包波形无在途会话时每次都完成，去重由内容哈希登记负责。
    let repeat = session.on_bytes(&frame, 30, &mut written).unwrap();
    assert_eq!(repeat.len(), 1);
    assert!(repeat[0].completed);
    assert_eq!(repeat[0].samples, tail[0].samples);
    assert_eq!(repeat[0].ack.as_deref(), Some(first_ack.as_slice()));
    assert_eq!(written.get_ref().len(), first_ack.len() * 2);
}

// ---------------------------------------------------------------------------
// T03 红批（2026-10-06）。计划：donut/t00-env@159743b
// docs/superpowers/plans/2026-10-06-grok-team-completion.md:185-192。
// 时间只用假时钟（support::FakeClock），不 sleep、不读墙钟。
// ---------------------------------------------------------------------------

#[path = "support/mod.rs"]
mod support;

use support::{
    count_occurrences, device_hex, device_raw, load_case, unhex, ChunkWriter, FailingWriter,
    FakeClock, FakeTransport, PROBE_DEVICE,
};

/// dart-v1 `dynamic_4151.split_4096_55`：同一 4151 字节帧按 4096 + 55 送达，
/// 期望在尾部 55 字节到达后恰好写出一次 ACK（夹具 output.frames[0].ack_hex）。
#[test]
fn t03_driver_acks_once_after_late_55_byte_tail_fake_clock() {
    let case = load_case("dart-v1", "dynamic_4151.split_4096_55");
    let chunks: Vec<Vec<u8>> = case["input"]["chunks_hex"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| unhex(c.as_str().unwrap()))
        .collect();
    assert_eq!(chunks[0].len(), 4096);
    assert_eq!(chunks[1].len(), 55);
    let ack = unhex(case["output"]["frames"][0]["ack_hex"].as_str().unwrap());

    let clock = FakeClock::new("read_tail.late_tail", 0);
    let transport = FakeTransport::new(&clock)
        .arrive_at(0, chunks[0].clone())
        .arrive_at(300, chunks[1].clone());
    let written = transport.written.clone();
    let mut driver = LinkDriver::new("COM-fake", transport);

    let mut acked_at = None;
    while clock.now() <= 600 {
        driver.tick(clock.now()).unwrap();
        if clock.now() < 300 {
            assert!(
                written.borrow().is_empty(),
                "尾部未到达前不得写 ACK（t={}ms）",
                clock.now()
            );
        }
        if acked_at.is_none() && !written.borrow().is_empty() {
            acked_at = Some(clock.now());
        }
        clock.advance(50);
    }
    assert_eq!(acked_at, Some(300), "ACK 应在 55 字节尾部到达的那一拍写出");
    assert_eq!(
        written.borrow().as_slice(),
        ack.as_slice(),
        "ACK 字节须与夹具 ack_hex 一致且只写一次"
    );
}

/// 半帧永不 ACK：只到达 4096 字节，看门狗跑满 10 个周期仍不得写出任何字节，半帧保留在分帧缓存。
#[test]
fn t03_half_frame_never_acked_while_watchdog_runs() {
    let case = load_case("dart-v1", "dynamic_4151.split_4096_55");
    let head = unhex(case["input"]["chunks_hex"][0].as_str().unwrap());
    let clock = FakeClock::new("read_tail.half_frame", 0);
    let transport = FakeTransport::new(&clock).arrive_at(0, head);
    let written = transport.written.clone();
    let mut driver = LinkDriver::new("COM-fake", transport);

    driver.tick(clock.now()).unwrap();
    for _ in 0..10 {
        clock.advance(WATCHDOG_INTERVAL_MS);
        driver.tick(clock.now()).unwrap();
    }
    assert!(written.borrow().is_empty(), "半帧不得触发任何 ACK");
    assert_eq!(driver.buffered_bytes(), 4096, "半帧应完整保留在分帧缓存");
    assert!(
        driver.watchdog_runs() >= 10,
        "看门狗应至少运行 10 次，实际 {}",
        driver.watchdog_runs()
    );
}

/// 回归护栏：底层每次只接受 7 字节时，ACK 仍须完整写出（write_all 语义）。
#[test]
fn t03_short_writes_still_deliver_whole_ack() {
    let frame = dynamic_4151();
    let mut session = IngestSession::new("COM-short");
    let mut writer = ChunkWriter::new(7);
    let events = session.on_bytes(&frame, 1, &mut writer).unwrap();
    assert_eq!(events.len(), 1);
    let ack = events[0].ack.clone().unwrap();
    assert_eq!(writer.bytes, ack);
    assert!(writer.calls >= ack.len().div_ceil(7));
    assert!(events[0].ack_written && events[0].completed);
}

/// ACK 写失败：返回事件而不是丢掉整批；该帧 ack_written=false、不组包，错误码 ack_write_failed。
#[test]
fn t03_ack_write_failure_returns_event_and_skips_assembly() {
    let frame = dynamic_4151();
    let mut session = IngestSession::new("COM-fail");
    let result = session.on_bytes(&frame, 1, &mut FailingWriter);
    assert!(
        result.is_ok(),
        "ACK 写失败应以事件报告，而不是 Err 丢弃整批: {:?}",
        result.as_ref().err()
    );
    let events = result.unwrap();
    assert_eq!(events.len(), 1);
    assert!(!events[0].ack_written);
    assert!(!events[0].completed, "ACK 未写成功的帧不得组包");
    assert_eq!(events[0].error_code, Some("ack_write_failed"));
}

/// 首 write 即 BrokenPipe：单帧 ACK 写失败，事件可见，不丢整批。
#[test]
fn t03_r04a01_first_write_broken_pipe() {
    let frame = dynamic_4151();
    let mut session = IngestSession::new("COM-broken");
    let mut writer = BrokenPipeOnFirst::new();
    let result = session.on_bytes(&frame, 1, &mut writer);
    assert!(result.is_ok());
    let events = result.unwrap();
    assert_eq!(events.len(), 1);
    assert!(!events[0].ack_written);
    assert_eq!(events[0].error_code, Some("ack_write_failed"));
    assert_eq!(writer.write_calls, 1);
}

/// 部分短写后错误：已写前缀保留，该帧 ack_written=false，不组包。
#[test]
fn t03_r04a01_partial_short_write_then_error() {
    let frame = dynamic_4151();
    let mut session = IngestSession::new("COM-short");
    let mut writer = ShortThenFail::new(7);
    let result = session.on_bytes(&frame, 1, &mut writer);
    assert!(result.is_ok());
    let events = result.unwrap();
    assert_eq!(events.len(), 1);
    assert!(!events[0].ack_written);
    assert_eq!(events[0].error_code, Some("ack_write_failed"));
    assert!(!writer.bytes.is_empty(), "已写前缀保留");
}

/// flush 失败：write_all 成功但 flush 失败，该帧 ack_written=false。
#[test]
fn t03_r04a01_flush_failure() {
    let frame = dynamic_4151();
    let mut session = IngestSession::new("COM-flush");
    let mut writer = FlushFailWriter::new();
    let result = session.on_bytes(&frame, 1, &mut writer);
    assert!(result.is_ok());
    let events = result.unwrap();
    assert_eq!(events.len(), 1);
    assert!(!events[0].ack_written);
    assert_eq!(events[0].error_code, Some("ack_write_failed"));
}

/// write 返回 0：无法推进，ack_written=false。
#[test]
fn t03_r04a01_write_returns_zero() {
    let frame = dynamic_4151();
    let mut session = IngestSession::new("COM-zero");
    let mut writer = WriteZeroWriter::new();
    let result = session.on_bytes(&frame, 1, &mut writer);
    assert!(result.is_ok());
    let events = result.unwrap();
    assert_eq!(events.len(), 1);
    assert!(!events[0].ack_written);
    assert_eq!(events[0].error_code, Some("ack_write_failed"));
}

/// 短写最终成功：完整写出后 ack_written=true，组包正常。
#[test]
fn t03_r04a01_short_write_eventually_succeeds() {
    let frame = dynamic_4151();
    let mut session = IngestSession::new("COM-short-ok");
    let mut writer = ShortThenOk::new(7);
    let result = session.on_bytes(&frame, 1, &mut writer);
    assert!(result.is_ok());
    let events = result.unwrap();
    assert_eq!(events.len(), 1);
    assert!(events[0].ack_written, "短写补齐后应成功");
    assert!(events[0].completed, "成功 ACK 应组包");
    assert_eq!(events[0].error_code, None);
}

/// Interrupted 后 write_all 正常恢复：成功 ACK，组包正常。
#[test]
fn t03_r04a01_interrupted_then_recovers() {
    let frame = dynamic_4151();
    let mut session = IngestSession::new("COM-interrupted");
    let mut writer = InterruptedThenOk::new();
    let result = session.on_bytes(&frame, 1, &mut writer);
    assert!(result.is_ok());
    let events = result.unwrap();
    assert_eq!(events.len(), 1);
    assert!(events[0].ack_written);
    assert!(events[0].completed);
}

/// 同 read 多帧：成功帧→写失败帧→后续帧。保留前面成功帧事件，
/// 首次故障后本批后续 ACK 不得继续调用 writer，使用 ack_not_attempted_after_write_failure。
#[test]
fn t03_r04a01_multi_frame_with_mid_batch_failure() {
    let frame1 = dynamic_4151();
    let frame2 = dynamic_4151();
    let frame3 = dynamic_4151();
    let mut chunk = frame1.clone();
    chunk.extend_from_slice(&frame2);
    chunk.extend_from_slice(&frame3);
    let mut session = IngestSession::new("COM-multi");
    let mut writer = FailOnSecondFlush::new();
    let result = session.on_bytes(&chunk, 1, &mut writer);
    assert!(result.is_ok());
    let events = result.unwrap();
    assert_eq!(events.len(), 3);
    // 第一帧成功
    assert!(events[0].ack_written, "第一帧 ACK 应写成功");
    assert_eq!(events[0].error_code, None, "第一帧无错误码");
    // 第二帧写失败
    assert!(!events[1].ack_written, "第二帧 ACK 未写成功");
    assert_eq!(
        events[1].error_code,
        Some("ack_write_failed"),
        "第二帧错误码"
    );
    // 第三帧未尝试（故障后本批不继续调用 writer）
    assert!(!events[2].ack_written, "第三帧 ACK 未尝试");
    assert_eq!(
        events[2].error_code,
        Some("ack_not_attempted_after_write_failure"),
        "第三帧错误码"
    );
}

/// 失败后外部恢复：显式提供恢复后的 writer 并重新送入原始输入，可正常 ACK。
#[test]
fn t03_r04a01_recovery_after_failure() {
    let frame = dynamic_4151();
    let mut session = IngestSession::new("COM-recovery");
    // 首次失败
    let mut fail_writer = FailingWriter;
    let result = session.on_bytes(&frame, 1, &mut fail_writer);
    assert!(result.is_ok());
    let events = result.unwrap();
    assert!(!events[0].ack_written);
    // 恢复后重新送入，正常 ACK
    let mut ok_writer = Cursor::new(Vec::new());
    let result = session.on_bytes(&frame, 2, &mut ok_writer);
    assert!(result.is_ok());
    let events = result.unwrap();
    assert!(events[0].ack_written);
    assert!(events[0].completed);
}

// ---------------------------------------------------------------- 有状态测试写入器

struct BrokenPipeOnFirst {
    write_calls: usize,
}

impl BrokenPipeOnFirst {
    fn new() -> Self {
        Self { write_calls: 0 }
    }
}

impl Write for BrokenPipeOnFirst {
    fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
        self.write_calls += 1;
        Err(io::Error::new(
            io::ErrorKind::BrokenPipe,
            "first write broken",
        ))
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct ShortThenFail {
    chunk: usize,
    bytes: Vec<u8>,
}

impl ShortThenFail {
    fn new(chunk: usize) -> Self {
        Self {
            chunk,
            bytes: Vec::new(),
        }
    }
}

impl Write for ShortThenFail {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if !self.bytes.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "after short write",
            ));
        }
        let n = buf.len().min(self.chunk);
        self.bytes.extend_from_slice(&buf[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct FlushFailWriter {
    bytes: Vec<u8>,
}

impl FlushFailWriter {
    fn new() -> Self {
        Self { bytes: Vec::new() }
    }
}

impl Write for FlushFailWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.bytes.extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Err(io::Error::new(io::ErrorKind::BrokenPipe, "flush failure"))
    }
}

struct WriteZeroWriter;

impl WriteZeroWriter {
    fn new() -> Self {
        Self
    }
}

impl Write for WriteZeroWriter {
    fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
        Ok(0)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct ShortThenOk {
    chunk: usize,
    bytes: Vec<u8>,
}

impl ShortThenOk {
    fn new(chunk: usize) -> Self {
        Self {
            chunk,
            bytes: Vec::new(),
        }
    }
}

impl Write for ShortThenOk {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = buf.len().min(self.chunk);
        self.bytes.extend_from_slice(&buf[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct InterruptedThenOk {
    interrupted: bool,
}

impl InterruptedThenOk {
    fn new() -> Self {
        Self { interrupted: true }
    }
}

impl Write for InterruptedThenOk {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.interrupted {
            self.interrupted = false;
            return Err(io::Error::new(io::ErrorKind::Interrupted, "transient"));
        }
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// 第二帧写入时失败（按帧长度边界）。红批保留，当前用例不构造它。
#[allow(dead_code)]
struct FailOnSecondFrame {
    first_frame_len: usize,
    bytes_written: usize,
    failed: bool,
}

#[allow(dead_code)]
impl FailOnSecondFrame {
    fn new(first_frame_len: usize) -> Self {
        Self {
            first_frame_len,
            bytes_written: 0,
            failed: false,
        }
    }
}

impl Write for FailOnSecondFrame {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.failed {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "second frame failed",
            ));
        }
        self.bytes_written += buf.len();
        // 第一帧写完后，第二次 write 调用时失败
        if self.bytes_written > self.first_frame_len {
            self.failed = true;
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "second frame failed",
            ));
        }
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// 第二次 flush 时失败（用于多帧测试）
struct FailOnSecondFlush {
    flush_count: usize,
    write_calls: usize,
    bytes: Vec<u8>,
}

impl FailOnSecondFlush {
    fn new() -> Self {
        Self {
            flush_count: 0,
            write_calls: 0,
            bytes: Vec::new(),
        }
    }
}

impl Write for FailOnSecondFlush {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.write_calls += 1;
        self.bytes.extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        self.flush_count += 1;
        if self.flush_count == 2 {
            Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "second flush failed",
            ))
        } else {
            Ok(())
        }
    }
}

/// dart-v1 `sequence.disconnect_clear`：断开时清空分帧缓存与序列上下文，
/// 并把该端口未完成组包标为等待续传（WaveformAssembler::mark_port_disconnected）。
#[test]
fn t03_disconnect_clears_parser_and_sequence_and_marks_waiting() {
    let case = load_case("dart-v1", "sequence.disconnect_clear");
    let step = &case["input"]["steps"][0];
    let chunk = unhex(step["chunks_hex"][0].as_str().unwrap());
    let expected_after_feed = case["output"]["steps"][0]["active_sequences"]
        .as_u64()
        .unwrap();
    let expected_after_clear = case["output"]["steps"][1]["active_sequences"]
        .as_u64()
        .unwrap();

    let mut session = IngestSession::new("COM-disc");
    let mut written = Cursor::new(Vec::new());
    let events = session
        .on_bytes(&chunk, 1_786_536_001_000, &mut written)
        .unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(session.sequence_count() as u64, expected_after_feed);
    // 再喂入半帧，制造非空分帧缓存。
    let half = dynamic_4151();
    session
        .on_bytes(&half[..100], 1_786_536_001_010, &mut written)
        .unwrap();
    assert_eq!(session.buffered_bytes(), 100);

    session.on_disconnect();
    assert_eq!(session.buffered_bytes(), 0, "断开后分帧缓存应清空");
    assert_eq!(
        session.sequence_count() as u64,
        expected_after_clear,
        "断开后序列上下文应清空"
    );
    assert_eq!(
        session.waiting_for_resume_count(),
        1,
        "未完成组包应标为等待续传"
    );
}

// ---------------------------------------------------------------- T03-R04A-02 sequence_probe 固化

/// 失败首段不推进 active；重传后完成 4096 样点。
#[test]
fn t03_r04a02_first_segment_failure_no_advance_then_retransmit_completes() {
    // 构造 2 段帧（seg=1,total=2），每段 2048 样点，完成时 4096 样点
    let clock = [0x26, 0x09, 0x30, 0x12, 0, 0, 0, 0, 0, 0, 0, 0];
    let send_number = [0x26, 0x09, 0x30, 0, 0, 1];
    let payload = build_monitor_payload(
        &vec![7i16; 2048],
        MONITOR_TW_CURRENT,
        1,
        2,
        4096,
        2,
        1,
        1,
        true,
        &clock,
        &send_number,
        None,
    );
    let frame = build_frame(DEVICE, FRAME_MONITOR, MONITOR_TW_CURRENT, &payload).unwrap();

    let mut session = IngestSession::new("COM-seq");
    // 首次 ACK 写失败
    let mut fail_writer = FailingWriter;
    let result = session.on_bytes(&frame, 1, &mut fail_writer);
    assert!(result.is_ok());
    let events = result.unwrap();
    assert_eq!(events.len(), 1);
    assert!(!events[0].ack_written);
    assert_eq!(events[0].error_code, Some("ack_write_failed"));
    assert_eq!(session.sequence_count(), 0, "失败首段不推进 active");

    // 重传相同首段，应成功
    let mut ok_writer = Cursor::new(Vec::new());
    let result = session.on_bytes(&frame, 2, &mut ok_writer);
    assert!(result.is_ok());
    let events = result.unwrap();
    assert!(events[0].ack_written);
    assert_eq!(session.sequence_count(), 1, "重传后序列应推进");

    // 发送第二段，应完成 4096 样点
    let payload2 = build_monitor_payload(
        &vec![7i16; 2048],
        MONITOR_TW_CURRENT,
        2,
        2,
        4096,
        2,
        1,
        1,
        true,
        &clock,
        &send_number,
        None,
    );
    let frame2 = build_frame(DEVICE, FRAME_MONITOR, MONITOR_TW_CURRENT, &payload2).unwrap();
    let result = session.on_bytes(&frame2, 3, &mut ok_writer);
    assert!(result.is_ok());
    let events = result.unwrap();
    assert!(events[0].completed);
    assert_eq!(events[0].samples.len(), 4096, "完成 4096 样点");
}

/// 失败完成帧不留墓碑（同 clock 变更声明随后可接受）。
#[test]
fn t03_r04a02_failed_completion_leaves_no_tombstone() {
    let clock = [0x26, 0x09, 0x30, 0x12, 0, 0, 0, 0, 0, 0, 0, 0];
    let send_number = [0x26, 0x09, 0x30, 0, 0, 1];

    // 单段帧（seg=1,total=1）ACK 失败
    let payload = build_monitor_payload(
        &vec![7i16; 2048],
        MONITOR_TW_CURRENT,
        1,
        1,
        2048,
        2,
        1,
        1,
        true,
        &clock,
        &send_number,
        None,
    );
    let frame = build_frame(DEVICE, FRAME_MONITOR, MONITOR_TW_CURRENT, &payload).unwrap();

    let mut session = IngestSession::new("COM-tomb");
    let mut fail_writer = FailingWriter;
    session.on_bytes(&frame, 1, &mut fail_writer).unwrap();

    // 同 clock 但不同声明（2 段帧）应可正常处理（无墓碑阻塞）
    let payload2 = build_monitor_payload(
        &vec![7i16; 2048],
        MONITOR_TW_CURRENT,
        1,
        2,
        4096,
        2,
        1,
        1,
        true,
        &clock,
        &send_number,
        None,
    );
    let frame2 = build_frame(DEVICE, FRAME_MONITOR, MONITOR_TW_CURRENT, &payload2).unwrap();
    let mut ok_writer = Cursor::new(Vec::new());
    let result = session.on_bytes(&frame2, 2, &mut ok_writer);
    assert!(result.is_ok());
    let events = result.unwrap();
    assert!(events[0].ack_written);
    assert_eq!(events[0].error_code, None);
    assert_eq!(session.sequence_count(), 1, "合法 ACK 后 active_count=1");
}

/// 不同 clock 三序列：成功/失败/未尝试分段，writer 调用数/flush 数明确，早先成功组包不回滚。
#[test]
fn t03_r04a02_three_distinct_clocks_sequence_isolation() {
    let send_number = [0x26, 0x09, 0x30, 0, 0, 1];

    // 三个不同 clock 的首段帧
    let make_frame = |sec: u8| -> Vec<u8> {
        let clock = [0x26, 0x09, 0x30, 0x12, 0, sec, 0, 0, 0, 0, 0, 0];
        let payload = build_monitor_payload(
            &vec![7i16; 2048],
            MONITOR_TW_CURRENT,
            1,
            2,
            4096,
            2,
            1,
            1,
            true,
            &clock,
            &send_number,
            None,
        );
        build_frame(DEVICE, FRAME_MONITOR, MONITOR_TW_CURRENT, &payload).unwrap()
    };

    let frame1 = make_frame(0);
    let frame2 = make_frame(1);
    let frame3 = make_frame(2);

    let mut chunk = frame1.clone();
    chunk.extend_from_slice(&frame2);
    chunk.extend_from_slice(&frame3);

    let mut session = IngestSession::new("COM-3seq");
    // 第二次 flush 失败（第一帧成功，第二帧失败，第三帧不尝试）
    let mut writer = FailOnSecondFlush::new();
    let result = session.on_bytes(&chunk, 1, &mut writer);
    assert!(result.is_ok());
    let events = result.unwrap();
    assert_eq!(events.len(), 3);

    // 第一帧成功
    assert!(events[0].ack_written);
    assert!(!events[0].completed, "首段不完成");
    assert_eq!(events[0].error_code, None);

    // 第二帧失败
    assert!(!events[1].ack_written);
    assert_eq!(events[1].error_code, Some("ack_write_failed"));
    assert!(!events[1].completed);

    // 第三帧未尝试
    assert!(!events[2].ack_written);
    assert_eq!(
        events[2].error_code,
        Some("ack_not_attempted_after_write_failure")
    );
    assert!(!events[2].completed);

    // writer 调用：第一帧 write+flush，第二帧 write+flush(失败)，第三帧不调用
    assert_eq!(writer.flush_count, 2, "仅两次 flush 调用");
    assert_eq!(writer.write_calls, 2, "仅两次 write 调用");
    // 精确字节断言：writer.bytes 必须等于前两帧 ACK 串联
    let ack0 = events[0].ack.as_ref().expect("第一帧有 ACK");
    let ack1 = events[1].ack.as_ref().expect("第二帧有 ACK");
    let mut expected = ack0.clone();
    expected.extend_from_slice(ack1);
    assert_eq!(writer.bytes, expected, "writer 字节精确等于前两帧 ACK 串联");

    // 序列隔离：第一帧已提交，第二/三帧未推进
    assert_eq!(session.sequence_count(), 1);

    // 重传第一帧的第二段，应完成 4096 样点
    let clock1 = [0x26, 0x09, 0x30, 0x12, 0, 0, 0, 0, 0, 0, 0, 0];
    let payload_tail = build_monitor_payload(
        &vec![7i16; 2048],
        MONITOR_TW_CURRENT,
        2,
        2,
        4096,
        2,
        1,
        1,
        true,
        &clock1,
        &send_number,
        None,
    );
    let frame_tail = build_frame(DEVICE, FRAME_MONITOR, MONITOR_TW_CURRENT, &payload_tail).unwrap();
    let mut ok_writer = Cursor::new(Vec::new());
    let result = session.on_bytes(&frame_tail, 2, &mut ok_writer);
    assert!(result.is_ok());
    let events = result.unwrap();
    assert!(events[0].completed);
    assert_eq!(events[0].samples.len(), 4096, "早先成功组包完成 4096 样点");
}

// ---------------------------------------------------------------- T03-R04A-02 断口回归（disconnect_probe 覆盖）

/// 空会话 disconnect 幂等：buffered/sequence/waiting 均 0
#[test]
fn t03_r04a02_empty_session_disconnect_idempotent() {
    let mut session = IngestSession::new("COM-empty");
    assert_eq!(session.buffered_bytes(), 0);
    assert_eq!(session.sequence_count(), 0);
    assert_eq!(session.waiting_for_resume_count(), 0);
    session.on_disconnect();
    session.on_disconnect();
    assert_eq!(session.buffered_bytes(), 0);
    assert_eq!(session.sequence_count(), 0);
    assert_eq!(session.waiting_for_resume_count(), 0);
}

/// 重复 disconnect 幂等：waiting 状态不变
#[test]
fn t03_r04a02_repeated_disconnect_idempotent() {
    let clock = [0x26, 0x09, 0x30, 0x12, 0, 0, 0, 0, 0, 0, 0, 0];
    let send_number = [0x26, 0x09, 0x30, 0, 0, 1];
    let payload = build_monitor_payload(
        &vec![7i16; 2048],
        MONITOR_TW_CURRENT,
        1,
        2,
        4096,
        2,
        1,
        1,
        true,
        &clock,
        &send_number,
        None,
    );
    let frame = build_frame(DEVICE, FRAME_MONITOR, MONITOR_TW_CURRENT, &payload).unwrap();
    let mut session = IngestSession::new("COM-repeat-disc");
    let mut writer = Cursor::new(Vec::new());
    session.on_bytes(&frame, 1, &mut writer).unwrap();
    assert_eq!(session.sequence_count(), 1);
    assert_eq!(session.waiting_for_resume_count(), 0);
    session.on_disconnect();
    assert_eq!(session.sequence_count(), 0);
    assert_eq!(session.waiting_for_resume_count(), 1);
    session.on_disconnect();
    assert_eq!(session.sequence_count(), 0);
    assert_eq!(
        session.waiting_for_resume_count(),
        1,
        "重复 disconnect 幂等"
    );
}

/// 半帧清空后残尾无 ACK，新完整帧正常
#[test]
fn t03_r04a02_half_frame_cleared_residual_tail_no_ack() {
    let clock = [0x26, 0x09, 0x30, 0x12, 0, 0, 0, 0, 0, 0, 0, 0];
    let send_number = [0x26, 0x09, 0x30, 0, 0, 1];
    let payload = build_monitor_payload(
        &vec![7i16; 2048],
        MONITOR_TW_CURRENT,
        1,
        2,
        4096,
        2,
        1,
        1,
        true,
        &clock,
        &send_number,
        None,
    );
    let frame = build_frame(DEVICE, FRAME_MONITOR, MONITOR_TW_CURRENT, &payload).unwrap();
    let mut session = IngestSession::new("COM-half-clear");
    let mut writer = Cursor::new(Vec::new());
    session.on_bytes(&frame[..100], 1, &mut writer).unwrap();
    assert_eq!(session.buffered_bytes(), 100, "半帧缓存 100 字节");
    session.on_disconnect();
    assert_eq!(session.buffered_bytes(), 0, "断口后缓存清空");
    let result = session.on_bytes(&frame[100..], 2, &mut writer);
    assert!(result.is_ok());
    let events = result.unwrap();
    assert!(events.is_empty() || !events[0].ack_written, "残尾无 ACK");
    assert!(writer.get_ref().is_empty(), "writer 无字节");
    let result = session.on_bytes(&frame, 3, &mut writer);
    assert!(result.is_ok());
    let events = result.unwrap();
    assert!(!events.is_empty(), "新帧产生事件");
    assert!(events[0].ack_written, "新帧正常产生 ACK");
}

/// 成功首段等待续传，断口后完整第二段完成 4096 样点
#[test]
fn t03_r04a02_successful_first_segment_waits_for_resume_complete_second_finishes_4096() {
    let clock = [0x26, 0x09, 0x30, 0x12, 0, 0, 0, 0, 0, 0, 0, 0];
    let send_number = [0x26, 0x09, 0x30, 0, 0, 1];
    let payload1 = build_monitor_payload(
        &vec![7i16; 2048],
        MONITOR_TW_CURRENT,
        1,
        2,
        4096,
        2,
        1,
        1,
        true,
        &clock,
        &send_number,
        None,
    );
    let frame1 = build_frame(DEVICE, FRAME_MONITOR, MONITOR_TW_CURRENT, &payload1).unwrap();
    let mut session = IngestSession::new("COM-wait-resume");
    let mut writer = Cursor::new(Vec::new());
    session.on_bytes(&frame1, 1, &mut writer).unwrap();
    assert_eq!(session.sequence_count(), 1, "首段等待续传");
    assert_eq!(session.waiting_for_resume_count(), 0, "未断口无等待");
    session.on_disconnect();
    assert_eq!(session.sequence_count(), 0, "断口后序列清空");
    assert_eq!(session.waiting_for_resume_count(), 1, "断口后等待续传");
    session.on_disconnect();
    assert_eq!(session.waiting_for_resume_count(), 1, "重复断口幂等");
    let payload2 = build_monitor_payload(
        &vec![7i16; 2048],
        MONITOR_TW_CURRENT,
        2,
        2,
        4096,
        2,
        1,
        1,
        true,
        &clock,
        &send_number,
        None,
    );
    let frame2 = build_frame(DEVICE, FRAME_MONITOR, MONITOR_TW_CURRENT, &payload2).unwrap();
    let result = session.on_bytes(&frame2, 2, &mut writer);
    assert!(result.is_ok());
    let events = result.unwrap();
    assert!(events[0].completed, "第二段完成");
    assert_eq!(events[0].samples.len(), 4096, "完成 4096 样点");
    assert_eq!(session.waiting_for_resume_count(), 0, "完成后等待归零");
}

/// 完成后断口不等待
#[test]
fn t03_r04a02_completed_assembly_disconnect_no_wait() {
    let clock = [0x26, 0x09, 0x30, 0x12, 0, 0, 0, 0, 0, 0, 0, 0];
    let send_number = [0x26, 0x09, 0x30, 0, 0, 1];
    let payload = build_monitor_payload(
        &vec![7i16; 4096],
        MONITOR_TW_CURRENT,
        1,
        1,
        4096,
        1,
        1,
        1,
        true,
        &clock,
        &send_number,
        None,
    );
    let frame = build_frame(DEVICE, FRAME_MONITOR, MONITOR_TW_CURRENT, &payload).unwrap();
    let mut session = IngestSession::new("COM-no-wait");
    let mut writer = Cursor::new(Vec::new());
    let result = session.on_bytes(&frame, 1, &mut writer);
    assert!(result.is_ok());
    let events = result.unwrap();
    assert!(events[0].completed);
    assert_eq!(session.sequence_count(), 0, "完成后不等待");
    assert_eq!(session.waiting_for_resume_count(), 0);
    session.on_disconnect();
    session.on_disconnect();
    assert_eq!(session.waiting_for_resume_count(), 0, "完成后断口不等待");
}

/// 两个 session 互不影响
#[test]
fn t03_r04a02_two_sessions_do_not_affect_each_other() {
    let clock = [0x26, 0x09, 0x30, 0x12, 0, 0, 0, 0, 0, 0, 0, 0];
    let send_number = [0x26, 0x09, 0x30, 0, 0, 1];
    let payload = build_monitor_payload(
        &vec![7i16; 2048],
        MONITOR_TW_CURRENT,
        1,
        2,
        4096,
        2,
        1,
        1,
        true,
        &clock,
        &send_number,
        None,
    );
    let frame = build_frame(DEVICE, FRAME_MONITOR, MONITOR_TW_CURRENT, &payload).unwrap();
    let mut session1 = IngestSession::new("COM-s1");
    let mut session2 = IngestSession::new("COM-s2");
    let mut writer1 = Cursor::new(Vec::new());
    let mut writer2 = Cursor::new(Vec::new());
    session1.on_bytes(&frame, 1, &mut writer1).unwrap();
    assert_eq!(session1.sequence_count(), 1);
    assert_eq!(session2.sequence_count(), 0);
    session2.on_bytes(&frame, 1, &mut writer2).unwrap();
    assert_eq!(session1.sequence_count(), 1);
    assert_eq!(session2.sequence_count(), 1);
    session1.on_disconnect();
    assert_eq!(session1.sequence_count(), 0);
    assert_eq!(session2.sequence_count(), 1, "另一 session 不受影响");
    let payload2 = build_monitor_payload(
        &vec![7i16; 2048],
        MONITOR_TW_CURRENT,
        2,
        2,
        4096,
        2,
        1,
        1,
        true,
        &clock,
        &send_number,
        None,
    );
    let frame2 = build_frame(DEVICE, FRAME_MONITOR, MONITOR_TW_CURRENT, &payload2).unwrap();
    let result = session2.on_bytes(&frame2, 2, &mut writer2);
    assert!(result.is_ok());
    let events = result.unwrap();
    assert!(events[0].completed, "session2 独立完成");
}

// ---------------------------------------------------------------- T03-R04A-03 真实 LinkDriver tick 测试（红阶段）

/// watchdog 999ms 不触发检查，但完整帧仍正常 ACK
#[test]
fn t03_r04a03_watchdog_999ms_no_check() {
    let clock = FakeClock::new("watchdog.999", 0);
    let frame = dynamic_4151();
    let transport = FakeTransport::new(&clock).arrive_at(0, frame);
    let mut driver = LinkDriver::new("COM-watchdog-999", transport);

    // tick 在 999ms，小于 WATCHDOG_INTERVAL_MS=1000
    clock.set(999);
    let events = driver.tick(clock.now()).unwrap();
    assert_eq!(driver.watchdog_runs(), 0, "999ms 不触发看门狗");
    assert_eq!(events.len(), 1, "999ms 完整帧应产生事件");
    assert!(events[0].ack_written, "看门狗未到期时完整帧仍应写出 ACK");
}

/// watchdog 1000ms 触发检查（红：tick 空桩，watchdog_runs 应为 1）
#[test]
fn t03_r04a03_watchdog_1000ms_triggers_check() {
    let clock = FakeClock::new("watchdog.1000", 0);
    let frame = dynamic_4151();
    let transport = FakeTransport::new(&clock).arrive_at(0, frame);
    let mut driver = LinkDriver::new("COM-watchdog-1000", transport);

    // tick 在 1000ms，等于 WATCHDOG_INTERVAL_MS
    clock.set(1000);
    let _events = driver.tick(clock.now()).unwrap();
    // 红：tick 空桩，实际实现后 watchdog_runs 应>=1
    assert!(driver.watchdog_runs() >= 1, "watchdog 应触发");
}

/// watchdog 1001ms 已触发，幂等
#[test]
fn t03_r04a03_watchdog_1001ms_already_triggered() {
    let clock = FakeClock::new("watchdog.1001", 0);
    let frame = dynamic_4151();
    let transport = FakeTransport::new(&clock).arrive_at(0, frame);
    let mut driver = LinkDriver::new("COM-watchdog-1001", transport);

    clock.set(1000);
    let first = driver.tick(clock.now()).unwrap();
    let runs_at_1000 = driver.watchdog_runs();
    assert!(runs_at_1000 >= 1, "1000ms 应已触发看门狗");
    assert_eq!(first.len(), 1, "1000ms 同时到达的完整帧应 ACK");
    assert!(first[0].ack_written);

    clock.set(1001);
    let events = driver.tick(clock.now()).unwrap();
    assert!(events.is_empty(), "1001ms 无新事件");
    assert_eq!(driver.watchdog_runs(), runs_at_1000, "同一周期内看门狗幂等");
}

/// 完整有效帧真实 ACK 字节（红：tick 空桩，应有 1 个事件且 ack_written=true）
#[test]
fn t03_r04a03_complete_frame_real_ack_bytes() {
    let clock = FakeClock::new("real-ack", 0);
    let frame = dynamic_4151();
    let transport = FakeTransport::new(&clock).arrive_at(0, frame);
    let mut driver = LinkDriver::new("COM-real-ack", transport);

    // tick 驱动真实读+ACK
    let events = driver.tick(1).unwrap();
    // 红：tick 空桩，实际实现后应有 1 个事件且 ack_written=true
    assert_eq!(events.len(), 1, "应产生 1 个事件");
    assert!(events[0].ack_written, "ACK 已写出");
    assert!(
        !driver.transport().written.borrow().is_empty(),
        "transport 有写入字节"
    );
}

/// 可脚本化 Transport：支持注入 flush/write 错误并跟踪调用次数
struct ScriptedTransport {
    read_buf: Vec<u8>,
    read_pos: usize,
    pub write_bytes: Vec<u8>,
    pub write_calls: usize,
    pub flush_calls: usize,
    pub read_calls: usize,
    fail_flush_at: Option<usize>,
    fail_write_at: Option<usize>,
    /// 下一次 `write` 先接受这么多字节，再让随后的 `write` 失败。`None` 表示整段成功。
    short_then_fail: Option<usize>,
    write_zero: bool,
    short_sent: usize,
}

impl ScriptedTransport {
    fn new(data: Vec<u8>) -> Self {
        Self {
            read_buf: data,
            read_pos: 0,
            write_bytes: Vec::new(),
            write_calls: 0,
            flush_calls: 0,
            read_calls: 0,
            fail_flush_at: None,
            fail_write_at: None,
            short_then_fail: None,
            write_zero: false,
            short_sent: 0,
        }
    }

    fn push_rx(&mut self, bytes: &[u8]) {
        self.read_buf.extend_from_slice(bytes);
    }

    fn with_flush_failure(mut self, at: usize) -> Self {
        self.fail_flush_at = Some(at);
        self
    }

    fn with_write_failure(mut self, at: usize) -> Self {
        self.fail_write_at = Some(at);
        self
    }

    fn with_short_then_fail(mut self, accepted: usize) -> Self {
        self.short_then_fail = Some(accepted);
        self
    }

    fn with_write_zero(mut self) -> Self {
        self.write_zero = true;
        self
    }
}

impl Transport for ScriptedTransport {
    fn read_available(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.read_calls += 1;
        if self.read_pos >= self.read_buf.len() {
            return Ok(0);
        }
        let n = buf.len().min(self.read_buf.len() - self.read_pos);
        buf[..n].copy_from_slice(&self.read_buf[self.read_pos..self.read_pos + n]);
        self.read_pos += n;
        Ok(n)
    }

    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.write_calls += 1;
        if self.write_zero {
            return Ok(0);
        }
        if let Some(at) = self.fail_write_at {
            if self.write_calls == at {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "scripted write failure",
                ));
            }
        }
        if let Some(limit) = self.short_then_fail {
            if self.short_sent >= limit {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "scripted short write failure",
                ));
            }
            let n = buf.len().min(limit - self.short_sent);
            self.short_sent += n;
            self.write_bytes.extend_from_slice(&buf[..n]);
            return Ok(n);
        }
        self.write_bytes.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flush_calls += 1;
        if let Some(at) = self.fail_flush_at {
            if self.flush_calls == at {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "scripted flush failure",
                ));
            }
        }
        Ok(())
    }
}

/// ACK flush 故障不提交也不盲重发（使用 ScriptedTransport 注入 flush 错误）
#[test]
fn t03_r04a03_ack_flush_failure_no_commit_no_blind_resend() {
    let _clock = FakeClock::new("ack-fail", 0);
    let frame = dynamic_4151();
    // 看门狗不写、不 flush。第一次 flush 就是 ACK，必须失败。
    let transport = ScriptedTransport::new(frame).with_flush_failure(1);
    let mut driver = LinkDriver::new("COM-ack-fail", transport);

    let events = driver.tick(1).unwrap();
    assert_eq!(events.len(), 1, "应产生 1 个事件");
    assert!(!events[0].ack_written, "ACK 未写出（flush 故障）");
    assert_eq!(events[0].error_code, Some("ack_write_failed"));
    assert!(!events[0].completed, "flush 失败不得组包");
    assert_eq!(driver.session().sequence_count(), 0, "序列未推进");
    assert!(driver.tx().is_faulted(), "flush 失败进入可见故障态");
    let writes = driver.transport().write_calls;
    let flushes = driver.transport().flush_calls;
    let again = driver.tick(2).unwrap();
    assert!(again.is_empty() || again.iter().all(|event| !event.ack_written));
    assert_eq!(driver.transport().write_calls, writes, "故障后不得盲重发");
    assert_eq!(
        driver.transport().flush_calls,
        flushes,
        "故障后不得再 flush"
    );
    assert_eq!(driver.session().sequence_count(), 0, "重试拍不得提交序列");
}

/// 读预算最多 16 次调用（使用 ScriptedTransport 跟踪 read 调用）
#[test]
fn t03_r04a03_read_budget_max_16_calls() {
    let _clock = FakeClock::new("budget-16", 0);
    let frame = dynamic_4151();
    let transport = ScriptedTransport::new(frame);
    let mut driver = LinkDriver::new("COM-budget-16", transport);

    driver.tick(1).unwrap();
    assert!(
        driver.transport().read_calls <= MAX_READS_PER_TICK,
        "read 调用不超过 16 次，实际 {}",
        driver.transport().read_calls
    );
    assert!(
        driver.transport().read_calls >= 1,
        "应真实调用 read_available"
    );
}

/// 无数据时退出（WouldBlock）
#[test]
fn t03_r04a03_no_data_would_block_exits() {
    let _clock = FakeClock::new("would-block", 0);
    let transport = ScriptedTransport::new(Vec::new());
    let mut driver = LinkDriver::new("COM-would-block", transport);

    let events = driver.tick(1).unwrap();
    assert!(events.is_empty(), "无数据时无事件");
}

/// 完整 4151 帧分 4096+55 跨 tick 输入，精确冻结 ACK 字节
#[test]
fn t03_r04a03_cross_tick_4096_plus_55_exact_ack_bytes() {
    let case = load_case("dart-v1", "dynamic_4151.split_4096_55");
    let chunks: Vec<Vec<u8>> = case["input"]["chunks_hex"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| unhex(c.as_str().unwrap()))
        .collect();
    assert_eq!(chunks[0].len(), 4096);
    assert_eq!(chunks[1].len(), 55);
    let expected_ack = unhex(case["output"]["frames"][0]["ack_hex"].as_str().unwrap());

    let _clock = FakeClock::new("cross-tick", 0);
    let transport = ScriptedTransport::new(Vec::new());
    let mut driver = LinkDriver::new("COM-cross-tick", transport);
    driver.transport_mut().push_rx(&chunks[0]);

    let events1 = driver.tick(1).unwrap();
    assert!(events1.is_empty(), "首 tick 半帧无 ACK");
    assert!(driver.transport().write_bytes.is_empty(), "半帧不得写 ACK");
    assert_eq!(driver.buffered_bytes(), 4096, "4096 字节跨 tick 保留");

    driver.transport_mut().push_rx(&chunks[1]);
    let events2 = driver.tick(2).unwrap();
    assert_eq!(events2.len(), 1, "尾 tick 产生 1 个事件");
    assert!(events2[0].ack_written, "ACK 已写出");
    assert_eq!(
        events2[0].ack.as_ref().unwrap(),
        &expected_ack,
        "ACK 字节精确匹配冻结 fixture"
    );
    assert_eq!(driver.transport().write_bytes, expected_ack);
}

fn fault_info(tag: u8) -> Vec<u8> {
    let mut payload = vec![0u8; 12];
    payload[11] = tag;
    build_frame(DEVICE, FRAME_WORK_STATUS, WS_FAULT_INFO, &payload).unwrap()
}

fn heartbeat() -> Vec<u8> {
    build_frame(DEVICE, FRAME_WORK_STATUS, WS_HEARTBEAT, &[]).unwrap()
}

fn short_open_segment(sec: u8) -> Vec<u8> {
    short_monitor(sec, MONITOR_TW_CURRENT, 1, 2)
}

fn short_monitor(sec: u8, packet: u8, segment: u8, total: u8) -> Vec<u8> {
    let clock = [0x26, 0x09, 0x30, 0x12, 0, sec, 0, 0, 0, 0, 0, 0];
    let send_number = [0x26, 0x09, 0x30, 0, 0, 1];
    let payload = build_monitor_payload(
        &[7i16],
        packet,
        segment,
        total,
        u16::from(total),
        2,
        1,
        1,
        true,
        &clock,
        &send_number,
        None,
    );
    build_frame(DEVICE, FRAME_MONITOR, packet, &payload).unwrap()
}

#[test]
fn t03_driver_watchdog_same_time_rewind_and_span_are_bounded() {
    let mut driver = LinkDriver::new("COM-wd-time", ScriptedTransport::new(Vec::new()));
    driver.tick(0).unwrap();
    assert_eq!(driver.watchdog_runs(), 0, "原点不触发");
    driver.tick(1_000).unwrap();
    assert_eq!(driver.watchdog_runs(), 1);
    driver.tick(1_000).unwrap();
    assert_eq!(driver.watchdog_runs(), 1, "相同时间幂等");
    driver.tick(400).unwrap();
    assert_eq!(driver.watchdog_runs(), 1, "时间回退不提前到期");
    driver.tick(50_000).unwrap();
    assert_eq!(
        driver.watchdog_runs(),
        2,
        "大跨度只检查一次，不补跑历史周期"
    );
    driver.tick(10_000).unwrap();
    assert_eq!(driver.watchdog_runs(), 2, "回到过去的 10 秒不重复触发");
    assert!(!driver.tx().is_faulted());
    assert!(driver.session().sequence_count() == 0);
    assert!(driver.last_io_error().is_none());
}

#[test]
fn t03_driver_watchdog_does_not_expire_manual_pending() {
    let mut driver = LinkDriver::new("COM-wd-manual", ScriptedTransport::new(Vec::new()));
    driver.tick(9_999).unwrap();
    assert_eq!(driver.watchdog_runs(), 1, "9999ms 只是越过 1000ms 周期一次");
    let events = driver.tick(10_000).unwrap();
    assert!(events.is_empty());
    assert_eq!(
        driver.watchdog_runs(),
        1,
        "10000ms 不是驱动看门狗的第二次到期，也不是手动命令超时"
    );
    assert!(!driver.tx().is_faulted(), "周期检查不得伪造断线或故障");
}

#[test]
fn t03_driver_zero_would_block_timeout_and_interrupted_stay_connected() {
    let frame = dynamic_4151();
    let mut steps = VecDeque::new();
    steps.push_back(IoStep::WouldBlock);
    steps.push_back(IoStep::TimedOut);
    for _ in 0..20 {
        steps.push_back(IoStep::Interrupted);
    }
    steps.push_back(IoStep::Zero);
    steps.push_back(IoStep::Data(frame));
    let mut driver = LinkDriver::new("COM-io", IoScript::new(steps));

    let blocked = driver.tick(1).unwrap();
    assert!(blocked.is_empty());
    assert_eq!(driver.transport().calls, 1);
    assert!(!driver.tx().is_faulted(), "WouldBlock 不是断线");

    let timed_out = driver.tick(2).unwrap();
    assert!(timed_out.is_empty());
    assert_eq!(driver.transport().calls, 2, "TimedOut 结束本轮读取");

    let spun = driver.tick(3).unwrap();
    assert!(spun.is_empty());
    assert_eq!(
        driver.transport().calls,
        2 + MAX_READS_PER_TICK,
        "连续 Interrupted 必须在 16 次内返回"
    );

    let tail = driver.tick(4).unwrap();
    assert!(tail.is_empty(), "读返回 0 只表示当前无数据");
    assert!(!driver.tx().is_faulted());

    let events = driver.tick(5).unwrap();
    assert_eq!(events.len(), 1);
    assert!(events[0].ack_written, "上述读状态之后链路仍可 ACK");
    assert_eq!(events[0].samples.len(), 2048);
}

#[test]
fn t03_driver_read_budget_stops_at_16_calls_and_64kib() {
    assert_eq!(MAX_READS_PER_TICK, 16);
    assert_eq!(MAX_READ_BYTES_PER_TICK, 64 * 1024);
    assert_eq!(MAX_TX_ATTEMPTS_PER_TICK, 16);

    let mut drip = LinkDriver::new("COM-drip", FillSource::new(1, 100_000, 0x11));
    drip.tick(1).unwrap();
    assert_eq!(drip.transport().calls, 16, "持续 1 字节供数也只能读 16 次");
    assert_eq!(drip.transport().taken, 16);
    assert_eq!(drip.transport().offered.len(), 16);
    for (index, offer) in drip.transport().offered.iter().enumerate() {
        let already = index;
        assert!(
            *offer <= MAX_READ_BYTES_PER_TICK - already,
            "第 {index} 次提供的缓冲 {offer} 超过剩余预算"
        );
    }

    let mut bulk = LinkDriver::new("COM-64k", FillSource::new(usize::MAX, 70_000, 0x11));
    bulk.tick(1).unwrap();
    assert_eq!(bulk.transport().calls, 1, "单次读取不得越过 64KiB 后再丢弃");
    assert_eq!(bulk.transport().taken, MAX_READ_BYTES_PER_TICK);
    assert_eq!(bulk.transport().offered, vec![MAX_READ_BYTES_PER_TICK]);
    bulk.tick(2).unwrap();
    assert_eq!(bulk.transport().taken, 70_000, "余下字节在下一拍继续读取");
    assert!(bulk.transport().calls <= 1 + MAX_READS_PER_TICK);

    let frames: Vec<Vec<u8>> = (0..40).map(fault_info).collect();
    let mut paced = LinkDriver::new("COM-paced", OneChunk::new(frames));
    let first = paced.tick(1).unwrap();
    assert_eq!(paced.transport().read_calls, 16);
    assert_eq!(
        first.iter().filter(|event| event.ack_written).count(),
        16,
        "持续供数时本拍事件也有界"
    );
    assert_eq!(paced.transport().flush_calls, 16);
    let second = paced.tick(2).unwrap();
    assert_eq!(second.iter().filter(|event| event.ack_written).count(), 16);
    assert_eq!(paced.transport().read_calls, 32);
}

#[test]
fn t03_driver_sticky_frames_keep_ack_order_and_prior_sequence() {
    let first = short_monitor(10, MONITOR_TW_CURRENT, 1, 2);
    let second = short_monitor(11, MONITOR_PF_CURRENT, 1, 2);
    let mut blob = first.clone();
    blob.extend_from_slice(&second);
    let mut driver = LinkDriver::new("COM-sticky", ScriptedTransport::new(blob));
    let events = driver.tick(1).unwrap();
    assert_eq!(events.len(), 2);
    assert!(events.iter().all(|event| event.ack_written));
    assert_eq!(
        driver.session().sequence_count(),
        2,
        "后一帧必须看见前一帧已准入的序列"
    );
    let ack0 = events[0].ack.clone().unwrap();
    let ack1 = events[1].ack.clone().unwrap();
    let mut expected = ack0.clone();
    expected.extend_from_slice(&ack1);
    assert_eq!(
        driver.transport().write_bytes,
        expected,
        "粘包 ACK 按帧顺序整帧写出"
    );
    assert_eq!(
        &ack0[2..2 + DEVICE_ID_LENGTH],
        &first[2..2 + DEVICE_ID_LENGTH]
    );
    assert_eq!(
        &ack1[2..2 + DEVICE_ID_LENGTH],
        &second[2..2 + DEVICE_ID_LENGTH]
    );
    assert_eq!(ack0[OFF_PACKET_TYPE], MONITOR_TW_CURRENT);
    assert_eq!(ack1[OFF_PACKET_TYPE], MONITOR_PF_CURRENT);
    assert_ne!(ack0, ack1, "不同报文类型的 ACK 字节必须不同且按序排列");
}

#[test]
fn t03_driver_heartbeat_is_not_acked_or_dropped() {
    let mut driver = LinkDriver::new("COM-hb", ScriptedTransport::new(heartbeat()));
    let events = driver.tick(1).unwrap();
    assert_eq!(events.len(), 1, "无 ACK 帧必须留下可观察事件");
    assert!(events[0].ack.is_none());
    assert!(!events[0].ack_written);
    assert!(driver.transport().write_bytes.is_empty(), "不得误送 ACK");
    assert_eq!(driver.pending_len(), 0);
}

#[test]
fn t03_driver_partial_write_and_write_zero_do_not_commit() {
    let frame = dynamic_4151();
    let mut partial = LinkDriver::new(
        "COM-partial",
        ScriptedTransport::new(frame.clone()).with_short_then_fail(7),
    );
    let events = partial.tick(1).unwrap();
    assert_eq!(events.len(), 1);
    assert!(!events[0].ack_written);
    assert_eq!(events[0].error_code, Some("ack_write_failed"));
    assert!(events[0].samples.is_empty());
    assert!(!partial.transport().write_bytes.is_empty(), "已写前缀保留");
    assert!(partial.tx().is_faulted());
    let writes = partial.transport().write_calls;
    partial.tick(2).unwrap();
    assert_eq!(
        partial.transport().write_calls,
        writes,
        "部分写失败后不盲重发"
    );
    assert_eq!(partial.session().sequence_count(), 0);

    let mut broken = LinkDriver::new(
        "COM-write-broken",
        ScriptedTransport::new(frame.clone()).with_write_failure(1),
    );
    let broken_events = broken.tick(1).unwrap();
    assert_eq!(broken_events.len(), 1);
    assert!(!broken_events[0].ack_written);
    assert_eq!(broken_events[0].error_code, Some("ack_write_failed"));
    assert!(broken_events[0].samples.is_empty());
    assert!(broken.tx().is_faulted());
    let broken_writes = broken.transport().write_calls;
    broken.tick(2).unwrap();
    assert_eq!(
        broken.transport().write_calls,
        broken_writes,
        "首写失败后不再调用 writer"
    );
    assert_eq!(broken.session().sequence_count(), 0);

    let mut zero = LinkDriver::new(
        "COM-write-zero",
        ScriptedTransport::new(frame).with_write_zero(),
    );
    let events = zero.tick(1).unwrap();
    assert_eq!(events.len(), 1);
    assert!(!events[0].ack_written);
    assert_eq!(events[0].error_code, Some("ack_write_failed"));
    assert!(zero.tx().is_faulted());
    assert!(zero.transport().write_bytes.is_empty());
    let calls = zero.transport().write_calls;
    assert!(calls >= 1);
    zero.tick(2).unwrap();
    assert_eq!(
        zero.transport().write_calls,
        calls,
        "WriteZero 后不再调用 writer"
    );
    assert_eq!(zero.session().sequence_count(), 0);
}

#[test]
fn t03_driver_later_frames_stay_uncommitted_after_flush_failure() {
    let frames = [
        short_monitor(1, MONITOR_TW_CURRENT, 1, 1),
        short_monitor(2, MONITOR_PF_CURRENT, 1, 1),
        short_monitor(3, MONITOR_HIDDEN_CURRENT, 1, 1),
    ];
    let mut blob = frames[0].clone();
    blob.extend_from_slice(&frames[1]);
    blob.extend_from_slice(&frames[2]);
    let mut driver = LinkDriver::new(
        "COM-mid",
        ScriptedTransport::new(blob).with_flush_failure(2),
    );
    let events = driver.tick(1).unwrap();
    assert_eq!(events.len(), 3);
    assert!(events[0].ack_written && events[0].completed);
    assert_eq!(events[0].samples.len(), 1);
    assert!(!events[1].ack_written);
    assert_eq!(events[1].error_code, Some("ack_write_failed"));
    assert!(events[1].samples.is_empty());
    assert!(!events[2].ack_written);
    assert_eq!(
        events[2].error_code,
        Some("ack_not_attempted_after_write_failure")
    );
    assert!(events[2].samples.is_empty());
    let ack0 = events[0].ack.clone().unwrap();
    let ack1 = events[1].ack.clone().unwrap();
    let ack2 = events[2].ack.clone().unwrap();
    let bytes = driver.transport().write_bytes.clone();
    assert_eq!(count_occurrences(&bytes, &ack0), 1);
    assert_eq!(count_occurrences(&bytes, &ack1), 1);
    assert_eq!(
        count_occurrences(&bytes, &ack2),
        0,
        "未写出的后续帧不得出现在线上"
    );
    assert_eq!(driver.transport().flush_calls, 2);
    let flushes = driver.transport().flush_calls;
    driver.tick(2).unwrap();
    assert_eq!(driver.transport().flush_calls, flushes);
    assert_eq!(driver.session().sequence_count(), 0);
}

#[test]
fn t03_driver_ack_queue_rejects_129th_then_accepts_retransmit() {
    let frames: Vec<Vec<u8>> = (0..129).map(|index| fault_info(index as u8)).collect();
    let mut blob = Vec::new();
    for frame in &frames {
        blob.extend_from_slice(frame);
    }
    let mut driver = LinkDriver::new("COM-q128", ScriptedTransport::new(blob));
    let events = driver.tick(1).unwrap();
    assert_eq!(
        driver.tx().stats().ack_full_rejects(),
        1,
        "第 129 个 ACK 被拒绝"
    );
    assert_eq!(
        events.iter().filter(|event| event.ack_written).count(),
        MAX_TX_ATTEMPTS_PER_TICK
    );
    assert!(events.iter().any(|event| {
        event.error_code == Some("ack_queue_full") && !event.ack_written && event.samples.is_empty()
    }));
    assert_eq!(
        driver.pending_len(),
        ACK_QUEUE_CAP - MAX_TX_ATTEMPTS_PER_TICK
    );
    assert_eq!(
        driver.session().sequence_count(),
        0,
        "工况帧拒绝不得推进监测序列"
    );

    let mut guard = 0;
    while driver.pending_len() > 0 {
        guard += 1;
        assert!(guard < 20, "排空 ACK 不应无限循环");
        driver.tick(1_000 + guard).unwrap();
    }
    assert!(!driver.tx().is_faulted());
    assert_eq!(driver.tx().ack_len(), 0);

    driver.transport_mut().push_rx(&frames[128]);
    let again = driver.tick(2_000).unwrap();
    assert!(
        again.iter().any(|event| event.ack_written),
        "队列恢复后的重传应能写出 ACK"
    );
    assert_eq!(
        driver.tx().stats().ack_full_rejects(),
        1,
        "重传不再被容量拒绝"
    );
    assert_eq!(driver.session().sequence_count(), 0);
}

#[test]
fn t03_driver_disconnect_drops_unsent_and_old_generation_cannot_commit() {
    let frames: Vec<Vec<u8>> = (0..20).map(short_open_segment).collect();
    let mut blob = Vec::new();
    for frame in &frames {
        blob.extend_from_slice(frame);
    }
    let mut driver = LinkDriver::new("COM-gen", ScriptedTransport::new(blob));
    let first = driver.tick(1).unwrap();
    assert_eq!(first.iter().filter(|event| event.ack_written).count(), 16);
    assert_eq!(driver.session().sequence_count(), 16);
    assert_eq!(driver.pending_len(), 4);
    let writes = driver.transport().write_calls;
    let generation = driver.generation();

    driver.disconnect();
    assert_eq!(driver.generation(), generation + 1);
    assert_eq!(driver.buffered_bytes(), 0);
    assert_eq!(driver.session().sequence_count(), 0);
    assert_eq!(driver.pending_len(), 0);
    assert_eq!(driver.tx().ack_len(), 0);

    let stale = driver.tick(2).unwrap();
    assert_eq!(stale.len(), 4, "未写出的旧提交必须在下一拍可见");
    assert!(stale.iter().all(|event| {
        !event.ack_written
            && event.samples.is_empty()
            && event.error_code == Some("stale_link_generation")
    }));
    assert_eq!(
        driver.transport().write_calls,
        writes,
        "断线后不得写出旧 ACK"
    );
    assert_eq!(
        driver.session().sequence_count(),
        0,
        "旧回调不得提交到新连接"
    );

    driver.transport_mut().push_rx(&short_open_segment(21));
    let fresh = driver.tick(3).unwrap();
    assert_eq!(fresh.len(), 1);
    assert!(fresh[0].ack_written);
    assert_eq!(driver.session().sequence_count(), 1, "新连接只接受新帧");
    assert_eq!(driver.generation(), generation + 1);
}

#[test]
fn t03_driver_command_frame_bytes_do_not_interleave_with_ack() {
    let clock = FakeClock::new("cmd-mix", 0);
    let frame = dynamic_4151();
    let mut transport = FakeTransport::new(&clock).arrive_at(0, frame);
    transport.max_write = 3;
    let written = transport.written.clone();
    let mut driver = LinkDriver::new("COM-mix", transport);
    let command = vec![0xABu8; 11];
    driver
        .tx_mut()
        .push_command("cmd-1", command.clone())
        .unwrap();
    let events = driver.tick(1).unwrap();
    assert_eq!(events.len(), 1);
    assert!(events[0].ack_written);
    let ack = events[0].ack.clone().unwrap();
    let mut expected = ack.clone();
    expected.extend_from_slice(&command);
    assert_eq!(written.borrow().as_slice(), expected.as_slice());
    assert!(
        ack.windows(command.len())
            .all(|window| window != command.as_slice())
            || command.len() > ack.len()
    );
    assert_eq!(&written.borrow()[..ack.len()], ack.as_slice());
    assert_eq!(&written.borrow()[ack.len()..], command.as_slice());
    assert_eq!(driver.tx().ack_len(), 0);
    assert_eq!(driver.tx().command_len(), 0);
}

#[test]
fn t03_driver_retransmit_after_recover_assembles_once() {
    let frame = dynamic_4151();
    let mut driver = LinkDriver::new(
        "COM-recover",
        ScriptedTransport::new(frame.clone()).with_flush_failure(1),
    );
    let failed = driver.tick(1).unwrap();
    assert_eq!(failed.len(), 1);
    assert!(!failed[0].ack_written);
    assert!(failed[0].samples.is_empty());
    assert!(driver.tx().is_faulted());

    driver.recover_link();
    assert!(!driver.tx().is_faulted());
    let idle_writes = driver.transport().write_calls;
    let idle = driver.tick(2).unwrap();
    assert!(idle.is_empty(), "恢复后没有新帧时不得重发失败 ACK");
    assert_eq!(driver.transport().write_calls, idle_writes);
    assert_eq!(driver.session().sequence_count(), 0);

    driver.transport_mut().push_rx(&frame);
    let ok = driver.tick(3).unwrap();
    assert_eq!(ok.len(), 1);
    assert!(ok[0].ack_written && ok[0].completed);
    assert_eq!(ok[0].samples.len(), 2048, "重传只组包一次，样点不翻倍");
    assert_eq!(driver.session().sequence_count(), 0);
}

fn open_supervisor(link_id: &str) -> CommandSupervisor {
    let mut supervisor = CommandSupervisor::new();
    supervisor.upsert_link(
        LinkConfig::serial(link_id, "COM7", PROBE_DEVICE),
        LinkPhase::TransportOpen,
    );
    supervisor.set_protocol_evidence(link_id, device_raw(PROBE_DEVICE));
    supervisor
}

fn manual_command() -> DeviceCommand {
    manual_packet(0x09)
}

fn manual_packet(packet_type: u8) -> DeviceCommand {
    DeviceCommand::Manual {
        device_id: PROBE_DEVICE.into(),
        protocol_device_id_hex: device_hex(PROBE_DEVICE),
        packet_type,
    }
}

/// R1：驱动是唯一写者。flush 成功才让命令所有者登记 Sent/pending；失败和未尝试作废逐条 Failed，且不再写第二遍。
#[test]
fn t03_driver_command_outcomes_update_supervisor_without_resend() {
    let mut owner = open_supervisor("link-1");
    let (receipt, _) = owner
        .submit("user:alice", "link-1", "k-ok", manual_command(), 10)
        .unwrap();
    let command_id = receipt.command_id.clone();
    assert_eq!(receipt.status, CommandStatus::Queued);
    assert!(
        owner.pending().is_empty(),
        "排队还不是 Sent，不得登记 pending"
    );
    let (taken_id, frame) = owner.take_queued_command("link-1").unwrap();
    assert_eq!(taken_id, command_id);

    let mut driver = LinkDriver::new("COM7", ScriptedTransport::new(Vec::new()));
    driver.tx_mut().push_command(&command_id, frame).unwrap();
    assert!(driver.tick(10).unwrap().is_empty());
    let outcomes = driver.take_command_outcomes();
    assert_eq!(
        outcomes,
        vec![CommandDriveOutcome::Flushed {
            command_id: command_id.clone(),
            at_ms: 10,
        }]
    );
    owner.apply_driver_command_outcomes(&outcomes, 10);
    let sent = owner.receipt(&command_id).unwrap();
    assert_eq!(sent.status, CommandStatus::Sent);
    assert_eq!(sent.sent_at_ms, Some(10));
    assert!(sent.confirmation.is_none());
    assert!(owner.pending().is_pending(&command_id));
    let mut sink = Cursor::new(Vec::new());
    assert_eq!(owner.pump_tx("link-1", &mut sink, 11).unwrap(), 0);
    assert!(sink.get_ref().is_empty(), "所有者不得再写一遍");
    assert_eq!(owner.frames_written(), 1);

    let mut failed_owner = open_supervisor("link-a");
    failed_owner.upsert_link(
        LinkConfig::serial("link-b", "COM7", PROBE_DEVICE),
        LinkPhase::TransportOpen,
    );
    failed_owner.set_protocol_evidence("link-b", device_raw(PROBE_DEVICE));
    let (first, _) = failed_owner
        .submit("user:alice", "link-a", "k-fail", manual_command(), 20)
        .unwrap();
    let (second, _) = failed_owner
        .submit("user:alice", "link-b", "k-drop", manual_command(), 20)
        .unwrap();
    let (first_id, first_frame) = failed_owner.take_queued_command("link-a").unwrap();
    let (second_id, second_frame) = failed_owner.take_queued_command("link-b").unwrap();
    assert_eq!(first_id, first.command_id);
    assert_eq!(second_id, second.command_id);
    let mut failing = LinkDriver::new(
        "COM7",
        ScriptedTransport::new(Vec::new()).with_flush_failure(1),
    );
    failing
        .tx_mut()
        .push_command(&first_id, first_frame.clone())
        .unwrap();
    failing
        .tx_mut()
        .push_command(&second_id, second_frame)
        .unwrap();
    failing.tick(20).unwrap();
    let failed = failing.take_command_outcomes();
    assert_eq!(failed.len(), 2);
    assert!(matches!(
        &failed[0],
        CommandDriveOutcome::WriteFailed { command_id, .. } if command_id == &first_id
    ));
    assert_eq!(
        failed[1],
        CommandDriveOutcome::Discarded {
            command_id: second_id.clone(),
            at_ms: 20,
            reason: "command_not_attempted_after_write_failure".into(),
        }
    );
    assert_eq!(failing.transport().write_bytes, first_frame);
    failed_owner.apply_driver_command_outcomes(&failed, 21);
    for id in [&first_id, &second_id] {
        let receipt = failed_owner.receipt(id).unwrap();
        assert_eq!(receipt.status, CommandStatus::Failed);
        assert_eq!(receipt.sent_at_ms, None);
        assert!(receipt.finished_at_ms.is_some());
        assert!(!failed_owner.pending().is_pending(id));
    }
    let mut sink = Cursor::new(Vec::new());
    assert_eq!(failed_owner.pump_tx("link-a", &mut sink, 22).unwrap(), 0);
    assert_eq!(failed_owner.pump_tx("link-b", &mut sink, 22).unwrap(), 0);
    assert!(sink.get_ref().is_empty());
}

/// R2：跨 tick 仍排在队列里的 ACK，延迟从入队时钟算到成功 flush，不从下一拍的新原点起算。
#[test]
fn t03_driver_ack_latency_includes_queue_wait_across_ticks() {
    let frames: Vec<Vec<u8>> = (0..17).map(fault_info).collect();
    let mut blob = Vec::new();
    for frame in &frames {
        blob.extend_from_slice(frame);
    }
    let mut driver = LinkDriver::new("COM-latency", ScriptedTransport::new(blob));
    driver.set_latency_clock_us(0);
    let first = driver.tick(0).unwrap();
    assert_eq!(first.len(), 16);
    assert!(
        first.iter().all(|event| event.ack_latency_us == Some(0)),
        "同一时钟入队并写出的延迟为 0"
    );
    assert_eq!(driver.pending_len(), 1);
    driver.set_latency_clock_us(120_000);
    let second = driver.tick(120).unwrap();
    assert_eq!(second.len(), 1);
    assert!(second[0].ack_written);
    assert_eq!(
        second[0].ack_latency_us,
        Some(120_000),
        "排队等到 120ms 后才 flush，延迟必须含这段等待"
    );
}

/// R3：token 0 的无跟踪 ACK 与受跟踪 ACK 按 FIFO 混合时，不得产生伪故障，也不得提交错帧。
#[test]
fn t03_driver_untracked_ack_does_not_fake_fault_or_commit_other_frame() {
    let frame = short_open_segment(4);
    let mut driver = LinkDriver::new("COM-untracked", ScriptedTransport::new(frame));
    let untracked = vec![0xEEu8; 4];
    driver.tx_mut().push_ack(untracked.clone()).unwrap();
    let events = driver.tick(1).unwrap();
    assert_eq!(events.len(), 1);
    assert!(events[0].ack_written);
    assert_eq!(driver.session().sequence_count(), 1);
    assert_eq!(driver.last_io_error(), None, "无跟踪 ACK 不是传输故障");
    let written = driver.transport().write_bytes.clone();
    let ack = events[0].ack.clone().unwrap();
    let mut expected = untracked.clone();
    expected.extend_from_slice(&ack);
    assert_eq!(written, expected, "无跟踪帧在前，受跟踪 ACK 整帧在后");

    let mut mismatch = LinkDriver::new("COM-mismatch", ScriptedTransport::new(Vec::new()));
    mismatch
        .tx_mut()
        .push_ack_with_token(vec![0xAB; 4], 99)
        .unwrap();
    let missed = mismatch.tick(2).unwrap();
    assert!(missed.is_empty(), "对不上的标识不得提交其他帧");
    assert_eq!(mismatch.session().sequence_count(), 0);
    assert!(
        mismatch
            .last_io_error()
            .unwrap_or("")
            .contains("ACK 标识 99"),
        "非零标识不匹配必须可见，实际 {:?}",
        mismatch.last_io_error()
    );
}

fn handoff(owner: &mut CommandSupervisor, link_id: &str) -> (String, Vec<u8>) {
    owner.take_queued_command(link_id).unwrap()
}

/// R1-A：转交后、首次写之前，取消、离开 open、改绑、重配都不得写出；另一条链路不受影响。
#[test]
fn t03_driver_handoff_rechecks_cancel_phase_evidence_and_generation() {
    let mut owner = open_supervisor("link-1");
    let (receipt, _) = owner
        .submit("user:alice", "link-1", "k-cancel", manual_command(), 0)
        .unwrap();
    let (id, frame) = handoff(&mut owner, "link-1");
    assert_eq!(id, receipt.command_id);
    let mut driver = LinkDriver::new("COM7", ScriptedTransport::new(Vec::new()));
    driver.tx_mut().push_command(&id, frame).unwrap();
    owner.cancel(&id, 1).unwrap();
    driver.tick(2).unwrap();
    assert!(
        driver.transport().write_bytes.is_empty(),
        "取消发生在首次写之前必须是 0 字节"
    );
    let blocked = driver.take_command_outcomes();
    assert!(matches!(
        &blocked[..],
        [CommandDriveOutcome::Discarded { command_id, reason, .. }]
            if command_id == &id && reason == "command_cancelled_before_send"
    ));
    owner.apply_driver_command_outcomes(&blocked, 3);
    assert_eq!(owner.receipt(&id).unwrap().status, CommandStatus::Cancelled);
    assert!(
        owner
            .pump_tx("link-1", &mut Cursor::new(Vec::new()), 4)
            .unwrap()
            == 0
    );

    let mut phase_owner = open_supervisor("link-phase");
    let (_, _) = phase_owner
        .submit("user:alice", "link-phase", "k-phase", manual_command(), 0)
        .unwrap();
    let (phase_id, phase_frame) = handoff(&mut phase_owner, "link-phase");
    let mut phase_driver = LinkDriver::new("COM7", ScriptedTransport::new(Vec::new()));
    phase_driver
        .tx_mut()
        .push_command(&phase_id, phase_frame)
        .unwrap();
    phase_owner.set_link_phase("link-phase", LinkPhase::Disconnected);
    phase_driver.tick(5).unwrap();
    assert!(phase_driver.transport().write_bytes.is_empty());

    let mut evidence_owner = open_supervisor("link-evidence");
    evidence_owner
        .submit("user:alice", "link-evidence", "k-ev", manual_command(), 0)
        .unwrap();
    let (evidence_id, evidence_frame) = handoff(&mut evidence_owner, "link-evidence");
    let mut evidence_driver = LinkDriver::new("COM7", ScriptedTransport::new(Vec::new()));
    evidence_driver
        .tx_mut()
        .push_command(&evidence_id, evidence_frame)
        .unwrap();
    evidence_owner.set_protocol_evidence("link-evidence", device_raw("DEV-PROBE-0000002"));
    evidence_driver.tick(6).unwrap();
    assert!(evidence_driver.transport().write_bytes.is_empty());

    let mut rebuilt = open_supervisor("link-rebuild");
    rebuilt
        .submit(
            "user:alice",
            "link-rebuild",
            "k-rebuild",
            manual_command(),
            0,
        )
        .unwrap();
    let (rebuild_id, rebuild_frame) = handoff(&mut rebuilt, "link-rebuild");
    let mut rebuild_driver = LinkDriver::new("COM7", ScriptedTransport::new(Vec::new()));
    rebuild_driver
        .tx_mut()
        .push_command(&rebuild_id, rebuild_frame)
        .unwrap();
    rebuilt.upsert_link(
        LinkConfig::serial("link-rebuild", "COM7", PROBE_DEVICE),
        LinkPhase::TransportOpen,
    );
    rebuilt.set_protocol_evidence("link-rebuild", device_raw(PROBE_DEVICE));
    rebuild_driver.tick(7).unwrap();
    assert!(rebuild_driver.transport().write_bytes.is_empty());

    let mut isolated = open_supervisor("link-a");
    isolated.upsert_link(
        LinkConfig::serial("link-b", "COM8", PROBE_DEVICE),
        LinkPhase::TransportOpen,
    );
    isolated.set_protocol_evidence("link-b", device_raw(PROBE_DEVICE));
    isolated
        .submit("user:alice", "link-a", "k-a", manual_packet(0x09), 0)
        .unwrap();
    isolated
        .submit("user:alice", "link-b", "k-b", manual_packet(0x0A), 0)
        .unwrap();
    let (id_a, frame_a) = handoff(&mut isolated, "link-a");
    let (id_b, frame_b) = handoff(&mut isolated, "link-b");
    let mut driver_a = LinkDriver::new("COM7", ScriptedTransport::new(Vec::new()));
    let mut driver_b = LinkDriver::new("COM8", ScriptedTransport::new(Vec::new()));
    driver_a.tx_mut().push_command(&id_a, frame_a).unwrap();
    driver_b
        .tx_mut()
        .push_command(&id_b, frame_b.clone())
        .unwrap();
    isolated.cancel(&id_a, 1).unwrap();
    driver_a.tick(8).unwrap();
    driver_b.tick(8).unwrap();
    assert!(driver_a.transport().write_bytes.is_empty());
    assert_eq!(driver_b.transport().write_bytes, frame_b);
    let mut mixed = driver_a.take_command_outcomes();
    mixed.extend(driver_b.take_command_outcomes());
    assert!(mixed.iter().any(|item| matches!(
        item,
        CommandDriveOutcome::Discarded { command_id, .. } if command_id == &id_a
    )));
    assert!(mixed.iter().any(|item| matches!(
        item,
        CommandDriveOutcome::Flushed { command_id, at_ms: 8, .. } if command_id == &id_b
    )));
}

/// R1-B：sent_at/pending 用写出时刻。延后消费会按该时刻计算 10 秒期限。
#[test]
fn t03_driver_command_result_keeps_send_time_across_late_apply() {
    let mut owner = open_supervisor("link-1");
    owner
        .submit("user:alice", "link-1", "k-late", manual_command(), 0)
        .unwrap();
    let (id, frame) = handoff(&mut owner, "link-1");
    let mut driver = LinkDriver::new("COM7", ScriptedTransport::new(Vec::new()));
    driver.tx_mut().push_command(&id, frame).unwrap();
    driver.tick(0).unwrap();
    let flushed = driver.take_command_outcomes();
    assert_eq!(
        flushed,
        vec![CommandDriveOutcome::Flushed {
            command_id: id.clone(),
            at_ms: 0,
        }]
    );
    owner.apply_driver_command_outcomes(&flushed, 5_000);
    assert_eq!(owner.receipt(&id).unwrap().sent_at_ms, Some(0));
    assert_eq!(owner.receipt(&id).unwrap().status, CommandStatus::Sent);
    owner.tick(9_999);
    assert_eq!(
        owner.receipt(&id).unwrap().status,
        CommandStatus::Sent,
        "发送后 9999ms 尚未满 10 秒"
    );
    owner.tick(10_000);
    assert_eq!(owner.receipt(&id).unwrap().status, CommandStatus::TimedOut);
    assert_eq!(owner.receipt(&id).unwrap().sent_at_ms, Some(0));

    let mut batch = open_supervisor("link-batch");
    batch.upsert_link(
        LinkConfig::serial("link-batch-b", "COM8", PROBE_DEVICE),
        LinkPhase::TransportOpen,
    );
    batch.set_protocol_evidence("link-batch-b", device_raw(PROBE_DEVICE));
    batch
        .submit("user:alice", "link-batch", "k0", manual_packet(0x09), 0)
        .unwrap();
    batch
        .submit("user:alice", "link-batch-b", "k1", manual_packet(0x0A), 0)
        .unwrap();
    let (early_id, early_frame) = handoff(&mut batch, "link-batch");
    let (late_id, late_frame) = handoff(&mut batch, "link-batch-b");
    let mut early = LinkDriver::new("COM7", ScriptedTransport::new(Vec::new()));
    let mut late = LinkDriver::new("COM8", ScriptedTransport::new(Vec::new()));
    early.tx_mut().push_command(&early_id, early_frame).unwrap();
    early.tick(0).unwrap();
    late.tx_mut().push_command(&late_id, late_frame).unwrap();
    late.tick(40).unwrap();
    let mut outcomes = early.take_command_outcomes();
    outcomes.extend(late.take_command_outcomes());
    batch.apply_driver_command_outcomes(&outcomes, 8_000);
    assert_eq!(batch.receipt(&early_id).unwrap().sent_at_ms, Some(0));
    assert_eq!(batch.receipt(&late_id).unwrap().sent_at_ms, Some(40));
    assert_eq!(
        batch.receipt(&early_id).unwrap().status,
        CommandStatus::Sent
    );
    batch.apply_driver_command_outcomes(&outcomes, 8_000);
    assert!(
        batch.pending().is_pending(&early_id),
        "重复消费不得重复登记"
    );
    assert_eq!(batch.frames_written(), 2);
    batch.tick(10_000);
    assert_eq!(
        batch.receipt(&early_id).unwrap().status,
        CommandStatus::TimedOut
    );
    assert_eq!(
        batch.receipt(&late_id).unwrap().status,
        CommandStatus::Sent,
        "40ms 发出的命令在 10000ms 还差 40ms 到期"
    );
}

/// R1-C：结果槽满时停止普通命令，ACK 仍可写出；消费后命令恢复。作废也逐条留结果。
#[test]
fn t03_driver_command_outcomes_backpressure_before_send() {
    let mut driver = LinkDriver::new("COM-cap", ScriptedTransport::new(Vec::new()));
    let mut accepted = 0usize;
    for tick in 0..26 {
        for index in 0..16 {
            let id = format!("{tick}-{index}");
            if driver.tx_mut().push_command(&id, vec![1]).is_ok() {
                accepted += 1;
            }
        }
        driver.tick(tick).unwrap();
    }
    let writes = driver.tx().stats().command_writes_ok();
    assert_eq!(accepted, 400, "义务满 400 后不得再接受命令");
    assert_eq!(writes, 400);
    assert_eq!(driver.tx().command_len(), 0);
    let mut admitted_after_full = Vec::new();
    for round in 0..2 {
        for index in 0..200 {
            let id = format!("void-{round}-{index}");
            if driver.tx_mut().push_command(&id, vec![2]).is_ok() {
                admitted_after_full.push(id);
            }
        }
        driver.disconnect_at(40 + round);
    }
    assert!(
        admitted_after_full.is_empty(),
        "结果未消费时不得再接受会丢掉作废回执的命令"
    );
    let outcomes = driver.take_command_outcomes();
    assert_eq!(outcomes.len(), 400);
    assert!(driver.take_command_outcomes().is_empty());
    for index in 0..16 {
        driver
            .tx_mut()
            .push_command(&format!("more-{index}"), vec![1])
            .unwrap();
    }
    driver.tick(26).unwrap();
    assert_eq!(driver.tx().stats().command_writes_ok(), 416);

    let mut blocked = LinkDriver::new("COM-ack", ScriptedTransport::new(Vec::new()));
    for tick in 0..25 {
        for index in 0..16 {
            blocked
                .tx_mut()
                .push_command(&format!("b{tick}-{index}"), vec![2])
                .unwrap();
        }
        blocked.tick(tick).unwrap();
    }
    assert_eq!(blocked.tx().stats().command_writes_ok(), 400);
    let ack = vec![0xA5u8; 5];
    blocked.tx_mut().push_ack(ack.clone()).unwrap();
    assert!(blocked
        .tx_mut()
        .push_command("after-full", vec![9, 9, 9])
        .is_err());
    let command_before = blocked.tx().stats().command_writes_ok();
    let before = blocked.transport().write_bytes.len();
    blocked.tick(25).unwrap();
    assert_eq!(&blocked.transport().write_bytes[before..], ack.as_slice());
    assert_eq!(blocked.tx().stats().command_writes_ok(), command_before);
    assert_eq!(blocked.tx().command_len(), 0);

    let mut owner = open_supervisor("link-drop");
    owner
        .submit("user:alice", "link-drop", "k-drop", manual_packet(0x09), 0)
        .unwrap();
    let (drop_id, drop_frame) = handoff(&mut owner, "link-drop");
    let mut dropping = LinkDriver::new("COM7", ScriptedTransport::new(Vec::new()));
    dropping
        .tx_mut()
        .push_command(&drop_id, drop_frame)
        .unwrap();
    dropping.disconnect_at(15);
    dropping.tick(16).unwrap();
    assert!(dropping.transport().write_bytes.is_empty());
    let dropped = dropping.take_command_outcomes();
    assert_eq!(dropped.len(), 1);
    assert!(matches!(
        &dropped[0],
        CommandDriveOutcome::Discarded { command_id, at_ms: 15, .. } if command_id == &drop_id
    ));
    assert!(dropping.take_command_outcomes().is_empty());
    owner.apply_driver_command_outcomes(&dropped, 15);
    assert_eq!(
        owner.receipt(&drop_id).unwrap().status,
        CommandStatus::Failed
    );
    assert!(!owner.pending().is_pending(&drop_id));
}

/// A/B/C：错误目标零字节，正确目标可写；Default/new/Clone/Drop 不串许可；连续断线不丢已接受命令。
#[test]
fn t03_driver_permit_target_identity_and_disconnect_accounting() {
    let mut owner = open_supervisor("link-7");
    owner
        .submit("user:alice", "link-7", "k-route", manual_command(), 0)
        .unwrap();
    let (id, frame) = handoff(&mut owner, "link-7");
    let mut wrong = LinkDriver::new("COM8", ScriptedTransport::new(Vec::new()));
    wrong.tx_mut().push_command(&id, frame.clone()).unwrap();
    wrong.tick(1).unwrap();
    assert!(
        wrong.transport().write_bytes.is_empty(),
        "COM7 的许可不能授权 COM8"
    );
    assert!(matches!(
        wrong.take_command_outcomes().as_slice(),
        [CommandDriveOutcome::Discarded { reason, .. }] if reason == "command_target_mismatch"
    ));

    let mut right_owner = open_supervisor("link-ok");
    right_owner
        .submit("user:alice", "link-ok", "k-ok2", manual_command(), 0)
        .unwrap();
    let (right_id, right_frame) = handoff(&mut right_owner, "link-ok");
    let mut right = LinkDriver::new("COM7", ScriptedTransport::new(Vec::new()));
    right
        .tx_mut()
        .push_command(&right_id, right_frame.clone())
        .unwrap();
    right.tick(2).unwrap();
    assert_eq!(right.transport().write_bytes, right_frame);

    let mut first = CommandSupervisor::default();
    let mut second = CommandSupervisor::default();
    first.upsert_link(
        LinkConfig::serial("a", "COM7", PROBE_DEVICE),
        LinkPhase::TransportOpen,
    );
    second.upsert_link(
        LinkConfig::serial("b", "COM7", PROBE_DEVICE),
        LinkPhase::TransportOpen,
    );
    first.set_protocol_evidence("a", device_raw(PROBE_DEVICE));
    second.set_protocol_evidence("b", device_raw(PROBE_DEVICE));
    let id_a = first
        .submit("user:alice", "a", "ka", manual_command(), 0)
        .unwrap()
        .0
        .command_id;
    let id_b = second
        .submit("user:alice", "b", "kb", manual_command(), 0)
        .unwrap()
        .0
        .command_id;
    assert_ne!(id_a, id_b, "两个 Default 不能生成同一个命令 ID");
    let _taken_a = handoff(&mut first, "a");
    let (taken_b, frame_b) = handoff(&mut second, "b");
    first.cancel(&id_a, 1).unwrap();
    let mut driver_b = LinkDriver::new("COM7", ScriptedTransport::new(Vec::new()));
    driver_b
        .tx_mut()
        .push_command(&taken_b, frame_b.clone())
        .unwrap();
    driver_b.tick(3).unwrap();
    assert_eq!(driver_b.transport().write_bytes, frame_b);

    let mut origin = open_supervisor("link-clone");
    origin
        .submit("user:alice", "link-clone", "k-clone", manual_command(), 0)
        .unwrap();
    let (clone_id, clone_frame) = handoff(&mut origin, "link-clone");
    let mut cloned = origin.clone();
    let mut clone_driver = LinkDriver::new("COM7", ScriptedTransport::new(Vec::new()));
    clone_driver
        .tx_mut()
        .push_command(&clone_id, clone_frame.clone())
        .unwrap();
    cloned.cancel(&clone_id, 1).unwrap();
    clone_driver.tick(4).unwrap();
    assert_eq!(
        clone_driver.transport().write_bytes,
        clone_frame,
        "克隆体的取消不能撤销原体的许可"
    );

    let mut dropped = LinkDriver::new("COM7", ScriptedTransport::new(Vec::new()));
    {
        let mut ephemeral = open_supervisor("link-drop-owner");
        ephemeral
            .submit(
                "user:alice",
                "link-drop-owner",
                "k-ephemeral",
                manual_command(),
                0,
            )
            .unwrap();
        let (drop_id, drop_frame) = handoff(&mut ephemeral, "link-drop-owner");
        dropped.tx_mut().push_command(&drop_id, drop_frame).unwrap();
    }
    dropped.tick(5).unwrap();
    assert!(
        dropped.transport().write_bytes.is_empty(),
        "所有者结束时尚未写出的许可必须作废"
    );

    let mut cycles = LinkDriver::new("COM-cycles", ScriptedTransport::new(Vec::new()));
    let mut accepted = Vec::new();
    for round in 0..2 {
        for index in 0..100 {
            let id = format!("keep-{round}-{index}");
            cycles.tx_mut().push_command(&id, vec![2]).unwrap();
            accepted.push(id);
        }
        cycles.disconnect_at(20 + round);
    }
    let mut discarded = Vec::new();
    for _ in 0..4 {
        for outcome in cycles.take_command_outcomes() {
            if let CommandDriveOutcome::Discarded { command_id, .. } = outcome {
                discarded.push(command_id);
            }
        }
    }
    discarded.sort();
    accepted.sort();
    assert_eq!(discarded, accepted, "连续断线不能丢失已接受命令的作废结果");
    assert_ne!(cycles.last_io_error(), Some("命令作废结果无法暂存"));
}

/// B-recover：恢复前后共用 400 笔义务。未消费时反复恢复/断线不能再准入，消费后释放，满额时 ACK 仍可写。
#[test]
fn t03_driver_recover_keeps_obligation_until_consume() {
    let mut driver = LinkDriver::new("COM-recover-budget", ScriptedTransport::new(Vec::new()));
    driver.recover_link();
    let mut accepted = Vec::new();
    for tick in 0..25 {
        for index in 0..16 {
            let id = format!("写-{tick}-{index}");
            if driver.tx_mut().push_command(&id, vec![1]).is_ok() {
                accepted.push(id);
            }
        }
        driver.tick(tick).unwrap();
    }
    assert_eq!(accepted.len(), 400, "恢复后的新队列仍受 400 笔义务约束");
    assert_eq!(driver.tx().stats().command_writes_ok(), 400);
    for round in 0..2 {
        for index in 0..200 {
            assert!(
                driver
                    .tx_mut()
                    .push_command(&format!("拒-{round}-{index}"), vec![2])
                    .is_err(),
                "结果未取走时，恢复路径不得再接受命令"
            );
        }
        driver.disconnect_at(30 + round);
        driver.recover_link();
    }
    let ack = vec![0xA5u8; 4];
    driver.tx_mut().push_ack(ack.clone()).unwrap();
    let before = driver.transport().write_bytes.len();
    driver.tick(40).unwrap();
    assert_eq!(&driver.transport().write_bytes[before..], ack.as_slice());
    assert!(driver.tx_mut().push_command("ack-full", vec![9]).is_err());

    let mut reported = Vec::new();
    for _ in 0..4 {
        for outcome in driver.take_command_outcomes() {
            match outcome {
                CommandDriveOutcome::Flushed { command_id, .. }
                | CommandDriveOutcome::Discarded { command_id, .. }
                | CommandDriveOutcome::WriteFailed { command_id, .. } => {
                    reported.push(command_id);
                }
            }
        }
    }
    reported.sort();
    accepted.sort();
    assert_eq!(reported, accepted, "已接受命令在恢复和断线后仍一一对应");

    driver.tx_mut().push_command("released", vec![7]).unwrap();
    driver.tick(41).unwrap();
    assert_eq!(
        driver.tx().stats().command_writes_ok(),
        1,
        "消费释放后，重建队列可以再接受并写出一条命令"
    );
    assert_eq!(driver.transport().write_bytes.last().copied(), Some(7));

    let mut queued = LinkDriver::new("COM-recover-queued", ScriptedTransport::new(Vec::new()));
    let mut held = Vec::new();
    for index in 0..200 {
        let id = format!("队-{index}");
        queued.tx_mut().push_command(&id, vec![3]).unwrap();
        held.push(id);
    }
    queued.recover_link();
    assert_eq!(queued.tx().command_len(), 0, "恢复不得留下旧排队帧");
    for index in 0..200 {
        let id = format!("再-{index}");
        queued.tx_mut().push_command(&id, vec![3]).unwrap();
        held.push(id);
    }
    assert!(queued.tx_mut().push_command("超额", vec![3]).is_err());
    queued.recover_link();
    queued.disconnect_at(7);
    queued.recover_link();
    assert!(queued.tx_mut().push_command("仍满", vec![3]).is_err());
    let mut discarded = Vec::new();
    for _ in 0..3 {
        for outcome in queued.take_command_outcomes() {
            match outcome {
                CommandDriveOutcome::Discarded { command_id, .. } => discarded.push(command_id),
                other => panic!("未写出的命令只能作废，实际 {other:?}"),
            }
        }
    }
    discarded.sort();
    held.sort();
    assert_eq!(discarded, held);
    queued.tx_mut().push_command("空出", vec![8]).unwrap();
    queued.tick(8).unwrap();
    assert_eq!(queued.transport().write_bytes, vec![8]);
}

/// C-clone：先克隆再分别取帧。旧排队帧不能由快照转交或泵出；取消和 Drop 双向都不串许可。
#[test]
fn t03_driver_clone_snapshot_does_not_resend_or_cross_cancel() {
    let mut origin = open_supervisor("link-snap");
    let (receipt, _) = origin
        .submit("user:alice", "link-snap", "k-old", manual_command(), 0)
        .unwrap();
    let old_id = receipt.command_id;
    let mut snapshot = origin.clone();

    let mut sink = Vec::new();
    assert_eq!(snapshot.pump_tx("link-snap", &mut sink, 1).unwrap(), 0);
    assert!(sink.is_empty(), "克隆不得泵出旧排队帧");
    assert!(snapshot.take_queued_command("link-snap").is_none());
    let (taken, frame) = origin.take_queued_command("link-snap").unwrap();
    assert_eq!(taken, old_id);
    assert!(
        snapshot.take_queued_command("link-snap").is_none(),
        "克隆再次取帧不得覆盖原体许可"
    );

    snapshot.cancel(&old_id, 2).unwrap();
    let mut kept = LinkDriver::new("COM7", ScriptedTransport::new(Vec::new()));
    kept.tx_mut().push_command(&old_id, frame.clone()).unwrap();
    kept.tick(3).unwrap();
    assert_eq!(
        kept.transport().write_bytes,
        frame,
        "克隆取消不能撤销原体许可"
    );

    let mut origin_cancel = open_supervisor("link-cancel");
    origin_cancel
        .submit("user:alice", "link-cancel", "k-cancel", manual_command(), 0)
        .unwrap();
    let mut other = origin_cancel.clone();
    let (cancel_id, cancel_frame) = origin_cancel.take_queued_command("link-cancel").unwrap();
    assert!(other.take_queued_command("link-cancel").is_none());
    origin_cancel.cancel(&cancel_id, 4).unwrap();
    let mut blocked = LinkDriver::new("COM7", ScriptedTransport::new(Vec::new()));
    blocked
        .tx_mut()
        .push_command(&cancel_id, cancel_frame)
        .unwrap();
    blocked.tick(5).unwrap();
    assert!(
        blocked.transport().write_bytes.is_empty(),
        "原体取消后，克隆取帧不得让命令写出"
    );
    drop(other);

    let mut origin_drop = open_supervisor("link-drop-origin");
    origin_drop
        .submit(
            "user:alice",
            "link-drop-origin",
            "k-drop-origin",
            manual_command(),
            0,
        )
        .unwrap();
    let mut survivor = origin_drop.clone();
    let (drop_id, drop_frame) = origin_drop.take_queued_command("link-drop-origin").unwrap();
    drop(origin_drop);
    assert!(survivor.take_queued_command("link-drop-origin").is_none());
    let mut after_drop = LinkDriver::new("COM7", ScriptedTransport::new(Vec::new()));
    after_drop
        .tx_mut()
        .push_command(&drop_id, drop_frame)
        .unwrap();
    after_drop.tick(6).unwrap();
    assert!(
        after_drop.transport().write_bytes.is_empty(),
        "原体 Drop 必须作废自己的许可，克隆不能恢复它"
    );

    let mut origin_live = open_supervisor("link-live");
    origin_live
        .submit("user:alice", "link-live", "k-live", manual_command(), 0)
        .unwrap();
    let mut ephemeral = origin_live.clone();
    ephemeral.upsert_link(
        LinkConfig::serial("link-own", "COM7", PROBE_DEVICE),
        LinkPhase::TransportOpen,
    );
    ephemeral.set_protocol_evidence("link-own", device_raw(PROBE_DEVICE));
    let (own_receipt, replay) = ephemeral
        .submit("user:alice", "link-own", "k-own", manual_command(), 7)
        .unwrap();
    assert!(!replay);
    assert_ne!(own_receipt.command_id, old_id);
    let (own_id, own_frame) = ephemeral.take_queued_command("link-own").unwrap();
    assert!(origin_live.cancel(&own_id, 8).is_err());
    drop(origin_live);
    let mut own_driver = LinkDriver::new("COM7", ScriptedTransport::new(Vec::new()));
    own_driver
        .tx_mut()
        .push_command(&own_id, own_frame.clone())
        .unwrap();
    own_driver.tick(9).unwrap();
    assert_eq!(
        own_driver.transport().write_bytes,
        own_frame,
        "克隆自己的新命令不随原体 Drop 作废"
    );

    let mut origin_keep = open_supervisor("link-keep");
    origin_keep
        .submit("user:alice", "link-keep", "k-keep", manual_command(), 0)
        .unwrap();
    let (keep_id, keep_frame) = {
        let mut gone = origin_keep.clone();
        gone.upsert_link(
            LinkConfig::serial("link-gone", "COM8", PROBE_DEVICE),
            LinkPhase::TransportOpen,
        );
        gone.set_protocol_evidence("link-gone", device_raw(PROBE_DEVICE));
        let (gone_id, gone_frame) = {
            gone.submit("user:alice", "link-gone", "k-gone", manual_command(), 10)
                .unwrap();
            gone.take_queued_command("link-gone").unwrap()
        };
        let mut gone_driver = LinkDriver::new("COM8", ScriptedTransport::new(Vec::new()));
        gone_driver
            .tx_mut()
            .push_command(&gone_id, gone_frame)
            .unwrap();
        drop(gone);
        gone_driver.tick(11).unwrap();
        assert!(
            gone_driver.transport().write_bytes.is_empty(),
            "克隆 Drop 只作废自己转交的命令"
        );
        origin_keep.take_queued_command("link-keep").unwrap()
    };
    let mut keep_driver = LinkDriver::new("COM7", ScriptedTransport::new(Vec::new()));
    keep_driver
        .tx_mut()
        .push_command(&keep_id, keep_frame.clone())
        .unwrap();
    keep_driver.tick(12).unwrap();
    assert_eq!(keep_driver.transport().write_bytes, keep_frame);
}

enum IoStep {
    WouldBlock,
    TimedOut,
    Interrupted,
    Zero,
    Data(Vec<u8>),
}

struct IoScript {
    steps: VecDeque<IoStep>,
    pub calls: usize,
    pub write_bytes: Vec<u8>,
}

impl IoScript {
    fn new(steps: VecDeque<IoStep>) -> Self {
        Self {
            steps,
            calls: 0,
            write_bytes: Vec::new(),
        }
    }
}

impl Transport for IoScript {
    fn read_available(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.calls += 1;
        let Some(step) = self.steps.pop_front() else {
            return Ok(0);
        };
        match step {
            IoStep::WouldBlock => Err(io::Error::new(io::ErrorKind::WouldBlock, "would block")),
            IoStep::TimedOut => Err(io::Error::new(io::ErrorKind::TimedOut, "timed out")),
            IoStep::Interrupted => Err(io::Error::new(io::ErrorKind::Interrupted, "interrupted")),
            IoStep::Zero => Ok(0),
            IoStep::Data(bytes) => {
                let n = bytes.len().min(buf.len());
                buf[..n].copy_from_slice(&bytes[..n]);
                if n < bytes.len() {
                    self.steps.push_front(IoStep::Data(bytes[n..].to_vec()));
                }
                Ok(n)
            }
        }
    }

    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.write_bytes.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct FillSource {
    each: usize,
    left: usize,
    payload: u8,
    pub calls: usize,
    pub offered: Vec<usize>,
    pub taken: usize,
}

impl FillSource {
    fn new(each: usize, left: usize, payload: u8) -> Self {
        Self {
            each,
            left,
            payload,
            calls: 0,
            offered: Vec::new(),
            taken: 0,
        }
    }
}

impl Transport for FillSource {
    fn read_available(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.calls += 1;
        self.offered.push(buf.len());
        if self.left == 0 || buf.is_empty() {
            return Ok(0);
        }
        let n = self.each.min(buf.len()).min(self.left);
        buf[..n].fill(self.payload);
        self.left -= n;
        self.taken += n;
        Ok(n)
    }

    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct OneChunk {
    chunks: VecDeque<Vec<u8>>,
    pub read_calls: usize,
    pub write_calls: usize,
    pub flush_calls: usize,
}

impl OneChunk {
    fn new(chunks: Vec<Vec<u8>>) -> Self {
        Self {
            chunks: chunks.into(),
            read_calls: 0,
            write_calls: 0,
            flush_calls: 0,
        }
    }
}

impl Transport for OneChunk {
    fn read_available(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.read_calls += 1;
        let Some(chunk) = self.chunks.pop_front() else {
            return Ok(0);
        };
        let n = chunk.len().min(buf.len());
        buf[..n].copy_from_slice(&chunk[..n]);
        if n < chunk.len() {
            self.chunks.push_front(chunk[n..].to_vec());
        }
        Ok(n)
    }

    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.write_calls += 1;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flush_calls += 1;
        Ok(())
    }
}

fn outcome_steps(steps: &[TickStep]) -> usize {
    steps
        .iter()
        .filter(|step| matches!(step, TickStep::Outcome(_)))
        .count()
}

/// 未消费的写出结果跨拍保留；两套入口各自取走后，另一套不得再交付或释放。
#[test]
fn 命令结果跨拍保留且两套入口只消费一次() {
    let mut kept = LinkDriver::new("COM7", ScriptedTransport::new(Vec::new()));
    kept.tx_mut()
        .push_command("raw-keep", vec![1, 2, 3])
        .unwrap();
    kept.tick(1).unwrap();
    assert_eq!(kept.outstanding_obligations(), 1);
    kept.tick(2).unwrap();
    let steps = kept.take_tick_steps();
    assert_eq!(outcome_steps(&steps), 1);
    assert!(matches!(
        &steps[0],
        TickStep::Outcome(CommandDriveOutcome::Flushed { command_id, at_ms: 1 })
            if command_id == "raw-keep"
    ));
    assert_eq!(kept.outstanding_obligations(), 0);
    assert_eq!(outcome_steps(&kept.take_tick_steps()), 0);
    assert!(kept.take_command_outcomes().is_empty());

    let mut old_first = LinkDriver::new("COM7", ScriptedTransport::new(Vec::new()));
    old_first.tx_mut().push_command("raw-old", vec![1]).unwrap();
    old_first.tick(1).unwrap();
    assert_eq!(old_first.take_command_outcomes().len(), 1);
    assert_eq!(outcome_steps(&old_first.take_tick_steps()), 0);
    assert_eq!(old_first.outstanding_obligations(), 0);

    let mut new_first = LinkDriver::new("COM7", ScriptedTransport::new(Vec::new()));
    new_first.tx_mut().push_command("raw-new", vec![1]).unwrap();
    new_first.tick(1).unwrap();
    assert_eq!(outcome_steps(&new_first.take_tick_steps()), 1);
    assert!(new_first.take_command_outcomes().is_empty());
    assert_eq!(new_first.outstanding_obligations(), 0);
}

/// 取走一条已写出结果时，仍排在发送队列里的命令继续占用义务。
#[test]
fn 消费已写出结果时排队命令的义务仍然占用() {
    let mut driver = LinkDriver::new("COM7", ScriptedTransport::new(Vec::new()));
    driver.tx_mut().push_command("done", vec![1]).unwrap();
    driver.tick(1).unwrap();
    driver.tx_mut().push_command("queued", vec![2]).unwrap();
    assert_eq!(driver.outstanding_obligations(), 2);
    assert_eq!(outcome_steps(&driver.take_tick_steps()), 1);
    assert_eq!(driver.outstanding_obligations(), 1);
    assert_eq!(driver.tx().command_len(), 1);
    assert!(driver.take_command_outcomes().is_empty());
    assert_eq!(driver.outstanding_obligations(), 1);
    driver.tick(2).unwrap();
    assert_eq!(driver.take_command_outcomes().len(), 1);
    assert_eq!(outcome_steps(&driver.take_tick_steps()), 0);
    assert_eq!(driver.outstanding_obligations(), 0);
}

/// 断线和恢复都不清掉尚未取走的结果；作废记录与旧结果一起只交付一次。
#[test]
fn 断线与恢复后未消费结果仍只交付一次() {
    let mut disconnected = LinkDriver::new("COM7", ScriptedTransport::new(Vec::new()));
    disconnected
        .tx_mut()
        .push_command("flushed", vec![1])
        .unwrap();
    disconnected.tick(1).unwrap();
    disconnected
        .tx_mut()
        .push_command("pending", vec![2])
        .unwrap();
    disconnected.disconnect_at(3);
    assert_eq!(disconnected.outstanding_obligations(), 2);
    disconnected.tick(4).unwrap();
    assert_eq!(outcome_steps(&disconnected.take_tick_steps()), 2);
    assert_eq!(disconnected.outstanding_obligations(), 0);
    assert!(disconnected.take_command_outcomes().is_empty());

    let mut recovered = LinkDriver::new("COM7", ScriptedTransport::new(Vec::new()));
    recovered.tx_mut().push_command("kept", vec![1]).unwrap();
    recovered.tick(5).unwrap();
    recovered.tx_mut().push_command("dropped", vec![2]).unwrap();
    recovered.recover_link();
    assert_eq!(recovered.outstanding_obligations(), 2);
    recovered.tick(6).unwrap();
    assert_eq!(recovered.take_command_outcomes().len(), 2);
    assert_eq!(outcome_steps(&recovered.take_tick_steps()), 0);
    assert_eq!(recovered.outstanding_obligations(), 0);
    recovered.tx_mut().push_command("after", vec![3]).unwrap();
    recovered.tick(7).unwrap();
    assert_eq!(recovered.outstanding_obligations(), 1);
}
