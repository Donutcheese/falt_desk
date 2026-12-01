//! 生产宿主接线：正式模式选择、LinkHost::drive、命令只写一次、TCP 回环。
//! 不打开真实 COM。

#[path = "support/mod.rs"]
mod support;

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ingest::links::cli::{select_mode, IngestMode};
use ingest::links::driver::Transport;
use ingest::links::host::{store_completed_waveform, LinkHost, WaveformStore};
use ingest::links::model::{CommandStatus, DeviceCommand, LinkConfig, LinkPhase};
use ingest::links::tcp;
use support::{device_hex, device_raw, load_case, unhex, PROBE_DEVICE};

struct Pipe {
    inbound: VecDeque<u8>,
    written: Arc<Mutex<Vec<u8>>>,
    read_error: Option<std::io::ErrorKind>,
    fail_write: bool,
}

impl Transport for Pipe {
    fn read_available(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if let Some(kind) = self.read_error.take() {
            return Err(std::io::Error::new(kind, "pipe"));
        }
        if self.inbound.is_empty() {
            return Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "idle"));
        }
        let n = buf.len().min(self.inbound.len());
        for slot in buf.iter_mut().take(n) {
            *slot = self.inbound.pop_front().unwrap();
        }
        Ok(n)
    }

    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.fail_write {
            return Err(std::io::Error::new(std::io::ErrorKind::BrokenPipe, "write"));
        }
        self.written.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn pipe(data: &[u8]) -> (Pipe, Arc<Mutex<Vec<u8>>>) {
    let written = Arc::new(Mutex::new(Vec::new()));
    (
        Pipe {
            inbound: data.iter().copied().collect(),
            written: Arc::clone(&written),
            read_error: None,
            fail_write: false,
        },
        written,
    )
}

fn manual() -> DeviceCommand {
    DeviceCommand::Manual {
        device_id: PROBE_DEVICE.into(),
        protocol_device_id_hex: device_hex(PROBE_DEVICE),
        packet_type: 0x09,
    }
}

#[test]
fn 正式入口拒绝冲突和缺少端点的配置() {
    let args = |list: &[&str]| {
        list.iter()
            .map(|item| (*item).to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        select_mode(&args(&["--tcp", "127.0.0.1:9"])),
        IngestMode::TcpClient
    );
    assert_eq!(
        select_mode(&args(&["--serial", "COM7"])),
        IngestMode::Serial
    );
    assert_eq!(
        select_mode(&args(&["--tcp", "127.0.0.1:9", "--serial", "COM7"])),
        IngestMode::Rejected("参数冲突")
    );
    assert!(matches!(
        select_mode(&args(&["--tcp"])),
        IngestMode::Rejected(_)
    ));

    let bin = ingest_bin();
    let missing = Command::new(&bin).arg("--tcp").output().unwrap();
    assert_eq!(missing.status.code(), Some(2));
    let text = String::from_utf8_lossy(&missing.stderr);
    assert!(
        text.contains("HOST:PORT") || text.contains("缺少值"),
        "{text}"
    );
    let conflict = Command::new(&bin)
        .args(["--tcp", "127.0.0.1:9", "--serial", "COM7"])
        .output()
        .unwrap();
    assert_eq!(conflict.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&conflict.stderr).contains("参数冲突"));
}

#[test]
fn 生产循环把分片波形送到既有落盘入口且命令只写一次() {
    let case = load_case("dart-v1", "dynamic_4151.split_4096_55");
    let mut frame = unhex(case["input"]["chunks_hex"][0].as_str().unwrap());
    let tail = unhex(case["input"]["chunks_hex"][1].as_str().unwrap());
    frame.extend(tail);
    let (transport, written) = pipe(&frame);
    let mut host = LinkHost::new(LinkConfig::serial("serial", "COM7", PROBE_DEVICE), 0);
    let generation = host.begin_open(0).unwrap();
    assert!(host.attach_open(generation, transport, 0));
    host.bind_device(device_raw(PROBE_DEVICE));
    let (receipt, replay) = host.submit("ingest", "k-once", manual(), 0).unwrap();
    assert!(!replay);
    let events = host.drive(1).unwrap();
    assert!(events.iter().any(|event| event.ack_written));
    let dir = std::env::temp_dir().join(format!("ingest-wire-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut stored = false;
    for event in &events {
        if let WaveformStore::Stored(digest) = store_completed_waveform(event, Some(&dir)) {
            assert!(dir.join(format!("{digest}.samples")).is_file());
            stored = true;
        }
    }
    assert!(stored, "完成的波形必须进入 save_raw，而不是只留在断言里");
    let sent = host.supervisor().receipt(&receipt.command_id).unwrap();
    assert_eq!(sent.status, CommandStatus::Sent);
    assert_eq!(sent.sent_at_ms, Some(1));
    assert!(host.supervisor().pending().is_pending(&receipt.command_id));
    let once = written.lock().unwrap().len();
    assert!(once > 0);
    host.drive(2).unwrap();
    assert_eq!(written.lock().unwrap().len(), once, "命令不得再写一次");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn 生产循环覆盖写失败恢复空读和新故障且连接互不影响() {
    let (mut bad, bad_written) = pipe(&[]);
    bad.read_error = Some(std::io::ErrorKind::BrokenPipe);
    let mut left = LinkHost::new(LinkConfig::serial("left", "COM7", PROBE_DEVICE), 0);
    let opened = left.begin_open(0).unwrap();
    assert!(left.attach_open(opened, bad, 0));
    assert!(left.drive(1).is_err());
    assert_eq!(left.runtime().snapshot().phase, LinkPhase::Fault);

    let (good, _) = pipe(&[]);
    assert!(left.runtime().open_due(1_001));
    let reopened = left.begin_open(1_001).unwrap();
    assert!(left.attach_open(reopened, good, 1_001));
    assert_eq!(left.runtime().snapshot().phase, LinkPhase::TransportOpen);
    let idle = left.drive(1_002).unwrap();
    assert!(idle.is_empty());
    assert_eq!(left.runtime().snapshot().phase, LinkPhase::TransportOpen);

    left.transport_mut().unwrap().read_error = Some(std::io::ErrorKind::ConnectionReset);
    assert!(left.drive(2_000).is_err());
    assert_eq!(left.runtime().snapshot().phase, LinkPhase::Fault);
    let generation = left.runtime().generation();
    left.drive(2_001).ok();
    assert_eq!(left.runtime().generation(), generation);
    assert!(bad_written.lock().unwrap().is_empty());

    let case = load_case("dart-v1", "dynamic_4151.split_4096_55");
    let mut frame = unhex(case["input"]["chunks_hex"][0].as_str().unwrap());
    frame.extend(unhex(case["input"]["chunks_hex"][1].as_str().unwrap()));
    let (right_transport, _) = pipe(&frame);
    let mut right = LinkHost::new(LinkConfig::serial("right", "COM8", PROBE_DEVICE), 0);
    let right_open = right.begin_open(0).unwrap();
    assert!(right.attach_open(right_open, right_transport, 0));
    let events = right.drive(2_000).unwrap();
    assert!(events.iter().any(|event| event.ack_written));
    assert_eq!(right.runtime().snapshot().phase, LinkPhase::TransportOpen);

    let (fail_transport, fail_written) = pipe(&[]);
    let mut failing = LinkHost::new(LinkConfig::serial("fail", "COM9", PROBE_DEVICE), 0);
    let fail_open = failing.begin_open(0).unwrap();
    assert!(failing.attach_open(fail_open, fail_transport, 0));
    failing.bind_device(device_raw(PROBE_DEVICE));
    failing.transport_mut().unwrap().fail_write = true;
    let (receipt, _) = failing.submit("ingest", "k-fail", manual(), 0).unwrap();
    failing.drive(1).unwrap();
    assert_eq!(
        failing
            .supervisor()
            .receipt(&receipt.command_id)
            .unwrap()
            .status,
        CommandStatus::Failed
    );
    assert!(!failing
        .supervisor()
        .pending()
        .is_pending(&receipt.command_id));
    assert!(fail_written.lock().unwrap().is_empty());

    assert_eq!(
        right.shutdown(3),
        ingest::links::runtime::CloseOutcome::Accepted
    );
    assert_eq!(right.runtime().snapshot().phase, LinkPhase::Disconnected);
    assert!(right.runtime().snapshot().transport_closed_at_ms.is_some());
    assert!(right
        .runtime()
        .snapshot()
        .resources_released_at_ms
        .is_some());
}

#[test]
fn 迟到打开不能激活当前连接() {
    let mut host = LinkHost::new(LinkConfig::serial("late", "COM7", PROBE_DEVICE), 0);
    let stale = host.begin_open(0).unwrap();
    let current = host.begin_open(1).unwrap();
    assert!(!host.attach_open(stale, pipe(&[]).0, 2));
    assert_ne!(host.runtime().snapshot().phase, LinkPhase::TransportOpen);
    assert!(host.runtime().snapshot().resources_released_at_ms.is_none());
    assert!(host.attach_open(current, pipe(&[]).0, 3));
    assert_eq!(host.runtime().snapshot().phase, LinkPhase::TransportOpen);
    assert!(host.runtime().snapshot().resources_released_at_ms.is_none());
}

#[test]
fn 生产_tcp_回环按协议字节回_ack() {
    let case = load_case("dart-v1", "dynamic_4151.split_4096_55");
    let head = unhex(case["input"]["chunks_hex"][0].as_str().unwrap());
    let tail = unhex(case["input"]["chunks_hex"][1].as_str().unwrap());
    let ack = unhex(case["output"]["frames"][0]["ack_hex"].as_str().unwrap());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let client = tcp::connect(&address.to_string(), Duration::from_secs(1)).unwrap();
    let (mut device, _) = listener.accept().unwrap();
    device
        .set_read_timeout(Some(Duration::from_millis(30)))
        .unwrap();
    let mut host = LinkHost::new(
        LinkConfig::tcp("tcp", &address.to_string(), PROBE_DEVICE),
        0,
    );
    let generation = host.begin_open(0).unwrap();
    assert!(host.attach_open(generation, client, 0));
    device.write_all(&head).unwrap();
    device.write_all(&tail).unwrap();
    device.flush().unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut received = Vec::new();
    let mut now_ms = 0i64;
    while received.len() < ack.len() && Instant::now() < deadline {
        now_ms += 10;
        host.drive(now_ms).unwrap();
        let mut buf = [0u8; 64];
        if let Ok(n) = device.read(&mut buf) {
            received.extend_from_slice(&buf[..n]);
        }
    }
    assert_eq!(received, ack, "生产 TCP 循环必须回冻结 ACK");
    host.shutdown(now_ms);
}

struct ChunkPipe {
    chunks: VecDeque<Vec<u8>>,
}

impl Transport for ChunkPipe {
    fn read_available(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let Some(chunk) = self.chunks.pop_front() else {
            return Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "idle"));
        };
        let n = buf.len().min(chunk.len());
        buf[..n].copy_from_slice(&chunk[..n]);
        if n < chunk.len() {
            self.chunks.push_front(chunk[n..].to_vec());
        }
        Ok(n)
    }

    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn control_ack(device: &str) -> Vec<u8> {
    protocol_core::build_frame(device, protocol_core::FRAME_CONTROL_ACK, 0x55, &[0u8; 600]).unwrap()
}

fn open_sent(packet: u8) -> (LinkHost<Pipe>, String) {
    let mut host = LinkHost::new(LinkConfig::serial("p", "COM7", PROBE_DEVICE), 0);
    let generation = host.begin_open(0).unwrap();
    assert!(host.attach_open(generation, pipe(&[]).0, 0));
    host.bind_device(device_raw(PROBE_DEVICE));
    let command = DeviceCommand::Manual {
        device_id: PROBE_DEVICE.into(),
        protocol_device_id_hex: device_hex(PROBE_DEVICE),
        packet_type: packet,
    };
    let (receipt, _) = host.submit("ingest", "once", command, 0).unwrap();
    host.drive(0).unwrap();
    assert_eq!(
        host.supervisor()
            .receipt(&receipt.command_id)
            .unwrap()
            .status,
        CommandStatus::Sent
    );
    assert_eq!(
        host.supervisor()
            .receipt(&receipt.command_id)
            .unwrap()
            .sent_at_ms,
        Some(0)
    );
    (host, receipt.command_id)
}

#[test]
fn 先读到的旧应答不能确认随后才写出的命令() {
    let (transport, _) = pipe(&control_ack(PROBE_DEVICE));
    let mut host = LinkHost::new(LinkConfig::serial("p", "COM7", PROBE_DEVICE), 0);
    let generation = host.begin_open(0).unwrap();
    assert!(host.attach_open(generation, transport, 0));
    host.bind_device(device_raw(PROBE_DEVICE));
    let (receipt, _) = host.submit("ingest", "before-send", manual(), 0).unwrap();
    assert_eq!(
        host.supervisor()
            .receipt(&receipt.command_id)
            .unwrap()
            .status,
        CommandStatus::Queued
    );
    host.drive(1).unwrap();
    let after = host.supervisor().receipt(&receipt.command_id).unwrap();
    assert_eq!(after.status, CommandStatus::Sent);
    assert_eq!(after.sent_at_ms, Some(1));
    assert!(after.confirmation.is_none());
    assert!(host.supervisor().pending().is_pending(&receipt.command_id));
}

#[test]
fn 同拍先写出再读到的回复可以确认命令() {
    let case = load_case("dart-v1", "dynamic_4151.split_4096_55");
    let mut monitor = unhex(case["input"]["chunks_hex"][0].as_str().unwrap());
    monitor.extend(unhex(case["input"]["chunks_hex"][1].as_str().unwrap()));
    let mut host = LinkHost::new(LinkConfig::serial("p", "COM7", PROBE_DEVICE), 0);
    let generation = host.begin_open(0).unwrap();
    assert!(host.attach_open(
        generation,
        ChunkPipe {
            chunks: VecDeque::from([monitor, control_ack(PROBE_DEVICE)]),
        },
        0
    ));
    host.bind_device(device_raw(PROBE_DEVICE));
    let (receipt, _) = host.submit("ingest", "after-write", manual(), 0).unwrap();
    host.drive(1).unwrap();
    let after = host.supervisor().receipt(&receipt.command_id).unwrap();
    assert_eq!(after.status, CommandStatus::Succeeded);
    assert_eq!(after.sent_at_ms, Some(1));
    let confirmation = after.confirmation.expect("写出后的回复应确认");
    assert_eq!(confirmation.command_id, receipt.command_id);
    assert_eq!(confirmation.observed_at_ms, 1);
    assert!(!host.supervisor().pending().is_pending(&receipt.command_id));
}

#[test]
fn 生产宿主消费合法应答并拒绝错误设备畸形和迟到回复() {
    let (mut host, id) = open_sent(0x0B);
    host.transport_mut()
        .unwrap()
        .inbound
        .extend(control_ack(PROBE_DEVICE));
    let events = host.drive(2).unwrap();
    assert!(!events.is_empty(), "应答必须先进入驱动");
    let receipt = host.supervisor().receipt(&id).unwrap();
    assert_eq!(receipt.status, CommandStatus::Succeeded);
    assert_eq!(receipt.sent_at_ms, Some(0));
    let confirmation = receipt.confirmation.expect("确认信息");
    assert_eq!(confirmation.command_id, id);
    assert_eq!(confirmation.link_id, "p");
    assert_eq!(confirmation.device_id, PROBE_DEVICE);
    assert_eq!(confirmation.observed_at_ms, 2);
    assert!(!host.supervisor().pending().is_pending(&id));

    let (mut wrong, wrong_id) = open_sent(0x0B);
    wrong
        .transport_mut()
        .unwrap()
        .inbound
        .extend(control_ack("DEV-OTHER-0000002"));
    wrong.drive(2).unwrap();
    assert_eq!(
        wrong.supervisor().receipt(&wrong_id).unwrap().status,
        CommandStatus::Sent
    );
    assert!(wrong.supervisor().pending().is_pending(&wrong_id));
    assert!(wrong
        .supervisor()
        .receipt(&wrong_id)
        .unwrap()
        .confirmation
        .is_none());

    let (mut malformed, malformed_id) = open_sent(0x0B);
    malformed
        .transport_mut()
        .unwrap()
        .inbound
        .extend(vec![0xFFu8; 24]);
    malformed.drive(2).unwrap();
    assert_eq!(
        malformed
            .supervisor()
            .receipt(&malformed_id)
            .unwrap()
            .status,
        CommandStatus::Sent
    );
    assert!(malformed.supervisor().pending().is_pending(&malformed_id));

    let (mut late, late_id) = open_sent(0x0B);
    late.drive(10_000).unwrap();
    assert_eq!(
        late.supervisor().receipt(&late_id).unwrap().status,
        CommandStatus::TimedOut
    );
    late.transport_mut()
        .unwrap()
        .inbound
        .extend(control_ack(PROBE_DEVICE));
    late.drive(10_001).unwrap();
    let late_receipt = late.supervisor().receipt(&late_id).unwrap();
    assert_eq!(late_receipt.status, CommandStatus::TimedOut);
    assert_eq!(late_receipt.sent_at_ms, Some(0));
    assert!(late_receipt.confirmation.is_none());
    assert!(!late.supervisor().pending().is_pending(&late_id));
    late.drive(20_000).unwrap();
    assert_eq!(
        late.supervisor().receipt(&late_id).unwrap().status,
        CommandStatus::TimedOut
    );
}

#[test]
fn 空闲拍推进十秒超时且同拍到期先行() {
    let (mut host, id) = open_sent(0x0B);
    host.drive(9_999).unwrap();
    let early = host.supervisor().receipt(&id).unwrap();
    assert_eq!(early.status, CommandStatus::Sent);
    assert_eq!(early.sent_at_ms, Some(0));
    assert!(host.supervisor().pending().is_pending(&id));
    host.drive(10_000).unwrap();
    let timed = host.supervisor().receipt(&id).unwrap();
    assert_eq!(timed.status, CommandStatus::TimedOut);
    assert_eq!(timed.sent_at_ms, Some(0));
    assert!(timed.confirmation.is_none());
    assert!(!host.supervisor().pending().is_pending(&id));

    let (mut same, same_id) = open_sent(0x0B);
    same.transport_mut()
        .unwrap()
        .inbound
        .extend(control_ack(PROBE_DEVICE));
    same.drive(10_000).unwrap();
    let raced = same.supervisor().receipt(&same_id).unwrap();
    assert_eq!(
        raced.status,
        CommandStatus::TimedOut,
        "到期必须先于同拍回复"
    );
    assert!(raced.confirmation.is_none());
    assert!(!same.supervisor().pending().is_pending(&same_id));
}

#[test]
fn 未配置目录与落盘失败必须区分() {
    let event = ingest::RxEvent {
        frame_type: 0,
        packet_type: 0,
        frame_len: 0,
        ack: None,
        ack_written: true,
        ack_latency_us: None,
        segment_no: None,
        total_segments: None,
        samples: vec![1, 2, 3],
        completed: true,
        error_code: None,
        device_id: Some("dev-1".into()),
        encoding: Some("i16_be_single"),
        sample_rate_hz: Some(1_000_000.0),
        ratio_u32: Some(1000),
        gps_valid: Some(true),
        clock_text: Some("2026-10-19T11:00:00".into()),
        working_data: Vec::new(),
    };
    let blocked = std::env::temp_dir().join(format!("ingest-not-dir-{}", std::process::id()));
    std::fs::write(&blocked, "文件").unwrap();
    let failed = store_completed_waveform(&event, Some(&blocked));
    let absent = store_completed_waveform(&event, None);
    std::fs::remove_file(&blocked).unwrap();
    assert_ne!(failed, absent);
    assert!(matches!(failed, WaveformStore::Failed(_)));
    assert_eq!(absent, WaveformStore::NotConfigured);
}

#[test]
fn 正式二进制回环成功落盘且目录错误失败退出() {
    let case = load_case("dart-v1", "dynamic_4151.split_4096_55");
    let head = unhex(case["input"]["chunks_hex"][0].as_str().unwrap());
    let tail = unhex(case["input"]["chunks_hex"][1].as_str().unwrap());
    let ack = unhex(case["output"]["frames"][0]["ack_hex"].as_str().unwrap());
    let ack_hex = hex::encode_upper(&ack);
    let bin = ingest_bin();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let dir = std::env::temp_dir().join(format!("ingest-raw-ok-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let child = Command::new(&bin)
        .args([
            "--tcp",
            &address.to_string(),
            "--raw-dir",
            dir.to_str().unwrap(),
            "--exit-after-complete",
            "1",
            "--connect-timeout-ms",
            "2000",
        ])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let (mut device, _) = listener.accept().unwrap();
    device
        .set_read_timeout(Some(Duration::from_millis(50)))
        .unwrap();
    device.write_all(&head).unwrap();
    device.write_all(&tail).unwrap();
    device.flush().unwrap();
    let mut received = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(3);
    while received.len() < ack.len() && Instant::now() < deadline {
        let mut buf = [0u8; 64];
        if let Ok(n) = device.read(&mut buf) {
            received.extend_from_slice(&buf[..n]);
        }
    }
    let output = child.wait_with_output().unwrap();
    assert_eq!(received, ack);
    assert_eq!(output.status.code(), Some(0), "成功落盘应以 0 退出");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains(&ack_hex), "{stdout}");
    assert!(String::from_utf8_lossy(&output.stderr).is_empty());
    let saved = std::fs::read_dir(&dir)
        .unwrap()
        .find_map(|entry| entry.ok())
        .expect("应写出 samples 文件");
    let bytes = std::fs::read(saved.path()).unwrap();
    assert_eq!(bytes.len(), 2048 * 4, "2048 个样本的大端字节");
    let _ = std::fs::remove_dir_all(&dir);

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let blocked = std::env::temp_dir().join(format!("ingest-raw-file-{}", std::process::id()));
    // S5 启动校验要求目录初始可写；连接后注入运行期落盘故障，保留 ACK 断言。
    std::fs::create_dir(&blocked).unwrap();
    let child = Command::new(&bin)
        .args([
            "--tcp",
            &address.to_string(),
            "--raw-dir",
            blocked.to_str().unwrap(),
            "--exit-after-complete",
            "1",
            "--connect-timeout-ms",
            "2000",
        ])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let (mut device, _) = listener.accept().unwrap();
    std::fs::remove_dir(&blocked).unwrap();
    std::fs::write(&blocked, "不是目录").unwrap();
    device
        .set_read_timeout(Some(Duration::from_millis(50)))
        .unwrap();
    device.write_all(&head).unwrap();
    device.write_all(&tail).unwrap();
    device.flush().unwrap();
    let mut received = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(3);
    while received.len() < ack.len() && Instant::now() < deadline {
        let mut buf = [0u8; 64];
        if let Ok(n) = device.read(&mut buf) {
            received.extend_from_slice(&buf[..n]);
        }
    }
    let output = child.wait_with_output().unwrap();
    assert_eq!(received, ack, "磁盘失败不得撤销已经写出的 ACK");
    assert_ne!(output.status.code(), Some(0));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("落盘失败"), "{stderr}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains(&ack_hex), "{stdout}");
    assert!(stdout.contains("\"samples_sha256\":null"), "{stdout}");
    let _ = std::fs::remove_file(&blocked);
}

fn ingest_bin() -> std::path::PathBuf {
    let exe = std::env::current_exe().unwrap();
    let bin = exe
        .parent()
        .and_then(|path| path.parent())
        .unwrap()
        .join("fault-platform-ingest.exe");
    assert!(bin.is_file(), "缺少 {}", bin.display());
    bin
}
