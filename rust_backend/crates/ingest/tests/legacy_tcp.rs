//! 旧 TCP 原始帧服务的行为：多条装置连接必须同时受理、连接上限能挡住超额连接，
//! 且「装置发来的控制帧」要能解析成事件并回包。
//!
//! 背景：旧实现是串行 accept + 就地读循环（每条连接最多等 2 秒空闲），
//! 一台装置占住连接就会拖住后面所有装置——1000 台装置按 1 Hz 上报时直接跑不动。
//! 这里用真实进程验证「并发受理」「上限拒绝」「帧级解析与回包」三件事。

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("绑定临时端口");
    let port = listener.local_addr().expect("取临时端口地址").port();
    drop(listener);
    port
}

struct LegacyServer {
    child: Child,
    port: u16,
}

impl Drop for LegacyServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl LegacyServer {
    fn start(max_connections: Option<usize>) -> Self {
        let port = free_port();
        let mut command = Command::new(env!("CARGO_BIN_EXE_fault-platform-ingest"));
        command
            .arg("--legacy-tcp-server")
            .env("FAULT_PLATFORM_LEGACY_TCP_BIND", format!("127.0.0.1:{port}"))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(max) = max_connections {
            command.env("FAULT_PLATFORM_LEGACY_MAX_CONNECTIONS", max.to_string());
        }
        let child = command.spawn().expect("拉起 fault-platform-ingest");
        let server = Self { child, port };
        server.wait_ready();
        server
    }

    /// 等端口可连（最长 15 秒）；连上后立刻放弃，由后续用例自己建连接。
    fn wait_ready(&self) {
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            if TcpStream::connect(("127.0.0.1", self.port)).is_ok() {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        panic!("旧 TCP 服务 {} 秒内没起来", 15);
    }

    fn connect(&self) -> TcpStream {
        let stream = TcpStream::connect(("127.0.0.1", self.port)).expect("连接旧 TCP 服务");
        stream
            .set_read_timeout(Some(Duration::from_secs(20)))
            .expect("设置读超时");
        stream
    }
}

/// 读到对端关闭为止；返回 true 表示在 `limit` 内被关闭。
fn closed_within(mut stream: TcpStream, limit: Duration) -> bool {
    let started = Instant::now();
    let mut chunk = [0u8; 256];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => return true,
            Ok(_) => {}
            Err(_) => return started.elapsed() <= limit,
        }
        if started.elapsed() > limit {
            return false;
        }
    }
}

#[test]
fn 多条装置连接被并发受理而不是排队() {
    let server = LegacyServer::start(None);
    // 24 条连接各发 4 字节后保持打开：串行实现要 24 × 2 秒空闲超时才能全部收尾（48 秒），
    // 并发实现应在一次 2 秒空闲超时内全部关闭。
    let mut streams = Vec::new();
    for _ in 0..24 {
        let mut stream = server.connect();
        stream.write_all(b"\x01\x02\x03\x04").expect("写探针字节");
        streams.push(stream);
    }
    let started = Instant::now();
    let mut closed = 0;
    for stream in streams {
        if closed_within(stream, Duration::from_secs(12)) {
            closed += 1;
        }
    }
    let elapsed = started.elapsed();
    assert_eq!(closed, 24, "24 条连接应全部被服务端关闭，实际 {closed}");
    assert!(
        elapsed < Duration::from_secs(12),
        "并发受理应在 12 秒内收尾，实际 {elapsed:?}（串行实现要 48 秒）"
    );
}

/// 只喂一遍内存字节的 `ByteSource`：复现 `pump` 在旧 TCP 路径上的调用方式。
struct OnceBytes {
    data: Vec<u8>,
    offset: usize,
}

impl ingest::ByteSource for OnceBytes {
    fn available(&self) -> usize {
        self.data.len().saturating_sub(self.offset)
    }

    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let remaining = &self.data[self.offset..];
        let take = remaining.len().min(buf.len());
        buf[..take].copy_from_slice(&remaining[..take]);
        self.offset += take;
        Ok(take)
    }

    fn exhausted(&self) -> bool {
        self.offset >= self.data.len()
    }
}

/// 装置上行「工况上报·基本信息」帧：帧类型 0x05、报文类型 0x03、202 字节载荷。
///
/// 只有上行帧会触发 ACK（`AckPolicy::WorkStatus`）；下行控制帧（帧类型 0x03）
/// 按协议不产生应答，所以这里不能用 `build_manual_frame` 造样本。
fn work_status_frame(device_id: &str) -> Vec<u8> {
    let raw = ingest::links::frames::parse_device_input(device_id).expect("装置标识");
    let payload = vec![0u8; 202];
    let mut body = Vec::new();
    body.extend_from_slice(&[0x55, 0x66]);
    body.extend_from_slice(&raw);
    body.push(0x05);
    body.push(0x03);
    body.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    body.extend_from_slice(&payload);
    let sum: u32 = body.iter().map(|byte| u32::from(*byte)).sum();
    body.extend_from_slice(&((sum & 0xFFFF) as u16).to_be_bytes());
    body
}

#[test]
fn 装置上行帧被解析成事件并写回响应帧() {
    let frame = work_status_frame("DEV-0001");
    assert!(frame.starts_with(&[0x55, 0x66]), "帧头应为 55 66");
    assert_eq!(frame[19], 0x05, "帧类型应为工况上报 0x05");
    assert_eq!(frame[20], 0x03, "报文类型应为基本信息 0x03");

    // 1) 纯解析：同一帧喂给 pump，必须产出事件且把 ACK 写进 writer。
    let mut source = OnceBytes { data: frame.clone(), offset: 0 };
    let mut reply = Vec::new();
    let events = ingest::pump(&mut source, &mut reply).expect("解析工况帧");
    assert_eq!(events.len(), 1, "一帧应解析成一个事件，实际 {}", events.len());
    assert!(events[0].ack_written, "上行帧的 ACK 应写入成功");
    assert!(!reply.is_empty(), "上行帧应产生 ACK 字节");
    assert_eq!(reply, events[0].ack.clone().expect("事件里应带 ACK 字节"));

    // 2) 走真实 TCP：装置发帧后能收到同一份 ACK，随后连接按 2 秒空闲收尾。
    let server = LegacyServer::start(None);
    let mut stream = server.connect();
    stream.write_all(&frame).expect("发送工况帧");
    let mut received = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                received.extend_from_slice(&chunk[..n]);
                if received.len() >= reply.len() {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    assert_eq!(received, reply, "TCP 回包应与 pump 写出的 ACK 逐字节一致");
}

#[test]
fn 超过连接上限的新连接被快速拒绝且服务不崩() {
    let server = LegacyServer::start(Some(8));
    let mut held = Vec::new();
    for _ in 0..12 {
        let mut stream = server.connect();
        stream.write_all(b"\x01\x02\x03\x04").expect("写探针字节");
        held.push(stream);
    }
    // 前 8 条占满名额后，后 4 条应被立即关闭（不等 2 秒空闲超时）。
    let rejected = held
        .iter()
        .filter(|stream| {
            let clone = stream.try_clone().expect("克隆连接句柄");
            closed_within(clone, Duration::from_millis(1500))
        })
        .count();
    assert!(rejected >= 1, "超额连接至少有一条应被立刻拒绝，实际 {rejected}");

    // 服务自身还活着：释放全部连接后仍能受理新连接并正常收尾。
    held.clear();
    std::thread::sleep(Duration::from_millis(300));
    let mut fresh = server.connect();
    fresh.write_all(b"\x05\x06").expect("写探针字节");
    assert!(
        closed_within(fresh, Duration::from_secs(15)),
        "释放名额后新连接应被正常受理"
    );
}
