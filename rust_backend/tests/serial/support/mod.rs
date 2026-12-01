//! T03 测试共用工具：契约夹具读取（带 manifest SHA256 校验）、假时钟、假传输、
//! 短写/失败写入器。时间只由假时钟推进，每次推进都打印，便于复核。
#![allow(dead_code)]

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::io::{self, Write};
use std::path::PathBuf;
use std::rc::Rc;

use ingest::links::driver::Transport;
use protocol_core::{FrameParser, ParsedFrame};
use serde_json::Value;
use sha2::{Digest, Sha256};

pub const PROBE_DEVICE: &str = "DEV-PROBE-0000001";

pub fn contracts_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../contracts")
}

/// 读取 `contracts/fixtures/<suite>/cases/<id>.json`，并核对 manifest 里登记的 sha256。
pub fn load_case(suite: &str, id: &str) -> Value {
    let root = contracts_dir();
    let manifest: Value = serde_json::from_slice(
        &std::fs::read(root.join("fixtures").join(suite).join("manifest.json"))
            .expect("读取 manifest"),
    )
    .expect("manifest JSON");
    let entry = manifest["cases"]
        .as_array()
        .expect("manifest.cases")
        .iter()
        .find(|case| case["id"] == id)
        .unwrap_or_else(|| panic!("manifest 缺少 {suite}/{id}"));
    let rel = entry["path"].as_str().expect("path");
    let bytes = std::fs::read(root.join(rel)).expect("读取夹具");
    let actual = hex::encode(Sha256::digest(&bytes));
    assert_eq!(
        actual,
        entry["sha256"].as_str().expect("sha256"),
        "夹具 {rel} 与 manifest 登记的 sha256 不一致"
    );
    println!("[fixture] {rel} sha256={actual}");
    serde_json::from_slice(&bytes).expect("夹具 JSON")
}

pub fn manifest(suite: &str) -> Value {
    serde_json::from_slice(
        &std::fs::read(
            contracts_dir()
                .join("fixtures")
                .join(suite)
                .join("manifest.json"),
        )
        .expect("读取 manifest"),
    )
    .expect("manifest JSON")
}

pub fn unhex(text: &str) -> Vec<u8> {
    hex::decode(text).expect("hex")
}

pub fn device_raw(device: &str) -> [u8; 17] {
    protocol_core::normalize_device_id(device).expect("device id")
}

pub fn device_hex(device: &str) -> String {
    hex::encode_upper(device_raw(device))
}

/// 把一帧完整字节解析成 ParsedFrame。
pub fn parse_one(bytes: &[u8]) -> ParsedFrame {
    let mut frames = FrameParser::new().feed(bytes).expect("feed");
    assert_eq!(frames.len(), 1, "应恰好解析出一帧");
    frames.remove(0)
}

/// 构造设备上行控制应答帧（frame_type 0x04）。
pub fn control_ack(device: &str, packet_type: u8, payload: &[u8]) -> ParsedFrame {
    let bytes = protocol_core::build_frame(
        device,
        protocol_core::FRAME_CONTROL_ACK,
        packet_type,
        payload,
    )
    .expect("build_frame");
    parse_one(&bytes)
}

/// 参数读取成功应答的 63 字节载荷：状态 0x00 + 计数 0x000A + 十项 (u16 id, u32 value)。
pub fn param_read_ack_payload() -> Vec<u8> {
    let mut payload = vec![0x00, 0x00, 0x0A];
    for id in 1u16..=10 {
        payload.extend_from_slice(&id.to_be_bytes());
        payload.extend_from_slice(&(u32::from(id) * 100).to_be_bytes());
    }
    assert_eq!(payload.len(), 63);
    payload
}

/// 假时钟。所有推进都打印 `[fake-clock <label>] t=..ms (+..)`。
#[derive(Clone)]
pub struct FakeClock {
    label: &'static str,
    now: Rc<Cell<i64>>,
}

impl FakeClock {
    pub fn new(label: &'static str, start_ms: i64) -> Self {
        println!("[fake-clock {label}] start t={start_ms}ms");
        Self {
            label,
            now: Rc::new(Cell::new(start_ms)),
        }
    }

    pub fn now(&self) -> i64 {
        self.now.get()
    }

    pub fn advance(&self, delta_ms: i64) -> i64 {
        let next = self.now.get() + delta_ms;
        self.now.set(next);
        println!("[fake-clock {}] t={}ms (+{})", self.label, next, delta_ms);
        next
    }

    pub fn set(&self, at_ms: i64) -> i64 {
        let delta = at_ms - self.now.get();
        self.advance(delta)
    }
}

/// 假传输：按假时钟到点释放预定字节；写入按 `max_write` 截断（模拟短写）。
pub struct FakeTransport {
    clock: FakeClock,
    arrivals: VecDeque<(i64, Vec<u8>)>,
    pub written: Rc<RefCell<Vec<u8>>>,
    pub write_calls: usize,
    pub flushes: usize,
    pub max_write: usize,
}

impl FakeTransport {
    pub fn new(clock: &FakeClock) -> Self {
        Self {
            clock: clock.clone(),
            arrivals: VecDeque::new(),
            written: Rc::new(RefCell::new(Vec::new())),
            write_calls: 0,
            flushes: 0,
            max_write: usize::MAX,
        }
    }

    pub fn arrive_at(mut self, at_ms: i64, bytes: Vec<u8>) -> Self {
        self.arrivals.push_back((at_ms, bytes));
        self
    }
}

impl Transport for FakeTransport {
    fn read_available(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let now = self.clock.now();
        match self.arrivals.front_mut() {
            Some((at, bytes)) if *at <= now => {
                let n = bytes.len().min(buf.len());
                buf[..n].copy_from_slice(&bytes[..n]);
                bytes.drain(..n);
                if bytes.is_empty() {
                    self.arrivals.pop_front();
                }
                Ok(n)
            }
            _ => Ok(0),
        }
    }

    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.write_calls += 1;
        let n = buf.len().min(self.max_write);
        self.written.borrow_mut().extend_from_slice(&buf[..n]);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flushes += 1;
        Ok(())
    }
}

/// 每次 `write` 最多接受 `chunk` 字节的写入器。
pub struct ChunkWriter {
    pub chunk: usize,
    pub bytes: Vec<u8>,
    pub calls: usize,
}

impl ChunkWriter {
    pub fn new(chunk: usize) -> Self {
        Self {
            chunk,
            bytes: Vec::new(),
            calls: 0,
        }
    }
}

impl Write for ChunkWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.calls += 1;
        let n = buf.len().min(self.chunk);
        self.bytes.extend_from_slice(&buf[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// 总是写失败的写入器。
pub struct FailingWriter;

impl Write for FailingWriter {
    fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
        Err(io::Error::new(
            io::ErrorKind::BrokenPipe,
            "fake write failure",
        ))
    }
    fn flush(&mut self) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::BrokenPipe,
            "fake flush failure",
        ))
    }
}

/// 统计 `haystack` 中 `needle` 出现的次数（不重叠）。
pub fn count_occurrences(haystack: &[u8], needle: &[u8]) -> usize {
    if needle.is_empty() || haystack.len() < needle.len() {
        return 0;
    }
    let mut count = 0;
    let mut i = 0;
    while i + needle.len() <= haystack.len() {
        if &haystack[i..i + needle.len()] == needle {
            count += 1;
            i += needle.len();
        } else {
            i += 1;
        }
    }
    count
}

/// 运行模式 `create` 的 params 与 `/api/v2/links` 的链路配置体是同一份形状：
/// `crates/api/src/links_v2.rs::create_link` 把 HTTP 请求体原样转发给采集端控制面。
/// 因此 tcp 用 `host` + `port`（不接受 `endpoint`），`profile` 与 `encoding` 必须显式给出，
/// `manual_rate_hz` 必须显式出现（可为 null），`auto_reconnect` 必须是布尔。
pub fn tcp_create_params(addr: std::net::SocketAddr) -> Value {
    serde_json::json!({
        "transport": "tcp",
        "host": addr.ip().to_string(),
        "port": addr.port(),
        "device_id": PROBE_DEVICE,
        "profile": "flutter_ceju_current_v1",
        "encoding": "by_packet_type",
        "manual_rate_hz": serde_json::Value::Null,
        "auto_reconnect": true,
    })
}

/// 串口链路配置体：`endpoint` 是设备节点，串口帧格式默认 8n1 无流控。
pub fn serial_create_params(endpoint: &str) -> Value {
    serde_json::json!({
        "transport": "serial",
        "endpoint": endpoint,
        "device_id": PROBE_DEVICE,
        "profile": "flutter_ceju_current_v1",
        "encoding": "by_packet_type",
        "manual_rate_hz": serde_json::Value::Null,
        "auto_reconnect": true,
    })
}
