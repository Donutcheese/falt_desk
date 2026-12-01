//! 本机 stdio 控制适配。不持有传输，也不调用驱动发送。
//!
//! 错误码：`invalid_json`、`invalid_request`、`line_too_long`、`unknown_method`、
//! `not_found`、`command_finished`、`idempotency_conflict`、`link_busy`、
//! `link_unavailable`、`device_mismatch`、`invalid_command`、`command_queue_full`、
//! `link_not_found`、`unauthorized`（18444 hello / 连接鉴权）。
//!
//! 正常 EOF 不再读取新请求，但已入队的请求必须处理并写出响应后，进程才能以 0 退出。
//! 输出排空期限是 [`OUTPUT_DRAIN_DEADLINE`]（1000ms）。期限内没有交付完时退出码为 4，
//! 并在 stderr 记录剩余条数；不能无限等待，也不能把未交付写成成功。
//! 析构不等待可能堵在操作系统写入上的输出线程。JSON 嵌套深度上限是 [`MAX_JSON_DEPTH`]。

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde::de::{self, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value};

use crate::links::model::{
    CommandKind, CommandReceipt, CommandStatus, DeviceCommand, LinkConfig, LinkTransport,
    SerialFraming,
};
use crate::links::runtime::CloseOutcome;
use crate::links::supervisor::{CancelError, SubmitError};

pub const MAX_LINE_BYTES: usize = 256 * 1024;
pub const INPUT_QUEUE_CAP: usize = 64;
pub const MAX_ACTIONS_PER_TURN: usize = 16;
pub const OUTPUT_QUEUE_CAP: usize = 256;
pub const OUTPUT_BYTE_CAP: usize = 8 * 1024 * 1024;
/// 必须退出时，等待已排队响应写完的上限。测试里的析构观察容差是 500ms，短于这个期限。
pub const OUTPUT_DRAIN_DEADLINE: Duration = Duration::from_millis(1_000);
pub const MAX_JSON_DEPTH: usize = 32;
pub const LOCAL_PRINCIPAL: &str = "ingest-stdio-local";

#[derive(Debug, Clone, PartialEq)]
pub enum ControlMethod {
    Close,
    Submit(DeviceCommand, String),
    Cancel(String),
    GetCommand(String),
    GetLink,
    /// 以下只在 `--runtime` 模式由 [`parse_runtime_request_line`] 产生。
    Create(Box<RuntimeCreate>),
    OpenLink(String),
    CloseLink(String),
    GetLinkById(String),
    ListLinks,
    SubmitTo {
        link_id: String,
        command: DeviceCommand,
        idempotency_key: String,
        principal: String,
    },
    CancelOn {
        link_id: String,
        command_id: String,
    },
    GetCommandOn {
        link_id: String,
        command_id: String,
    },
    ListLinkPorts,
}

/// 运行模式 `create` 的参数。串口帧格式单独带出，由链路管理器前的校验决定是否支持。
#[derive(Debug, Clone, PartialEq)]
pub struct RuntimeCreate {
    pub config: LinkConfig,
    pub framing: SerialFraming,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Incoming {
    Request { request_id: String, method: ControlMethod },
    Rejected {
        request_id: Option<String>,
        code: &'static str,
        message: String,
    },
}

struct OutState {
    lines: VecDeque<String>,
    bytes: usize,
    /// 已经从队列取出、write 与 flush 都还没成功的行。
    in_flight: usize,
    /// 写出或 flush 失败的行。只记条数和原因，不保留载荷，也不因此重发设备命令。
    failed: usize,
    failure: Option<String>,
}

struct Shared {
    incoming: Mutex<VecDeque<Incoming>>,
    incoming_cv: Condvar,
    outgoing: Mutex<OutState>,
    outgoing_cv: Condvar,
    stdin_eof: AtomicBool,
    stdout_broken: AtomicBool,
    stop: AtomicBool,
    dropped_events: AtomicU64,
    merged_events: AtomicU64,
}

pub struct ControlPlane {
    shared: Arc<Shared>,
    reader: Option<JoinHandle<()>>,
    writer: Option<JoinHandle<()>>,
}

#[derive(Debug)]
pub enum LineRead {
    Line(Vec<u8>),
    TooLong,
    Eof,
}

pub fn read_limited_line(reader: &mut impl BufRead) -> io::Result<LineRead> {
    let mut kept = Vec::new();
    let mut discarding = false;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            if kept.is_empty() && !discarding {
                return Ok(LineRead::Eof);
            }
            return Ok(LineRead::TooLong);
        }
        if let Some(pos) = available.iter().position(|byte| *byte == b'\n') {
            let take = pos + 1;
            if discarding || kept.len() + take > MAX_LINE_BYTES {
                reader.consume(take);
                return Ok(LineRead::TooLong);
            }
            kept.extend_from_slice(&available[..take]);
            reader.consume(take);
            if kept.last() == Some(&b'\n') {
                kept.pop();
            }
            if kept.last() == Some(&b'\r') {
                kept.pop();
            }
            return Ok(LineRead::Line(kept));
        }
        let pending = available.len();
        if discarding || kept.len() + pending > MAX_LINE_BYTES {
            discarding = true;
            kept.clear();
            reader.consume(pending);
            continue;
        }
        kept.extend_from_slice(available);
        let n = available.len();
        reader.consume(n);
    }
}

/// 封套检查通过后的三项。重复键、嵌套深度、request_id 与三键封套规则两种模式共用。
fn parse_envelope(text: &str) -> Result<(String, String, Map<String, Value>), Rejection> {
    match check_json(text) {
        JsonCheck::Duplicate => return Err(Rejection(None, "invalid_request", "JSON 对象含重复键")),
        JsonCheck::TooDeep => return Err(Rejection(None, "invalid_request", "JSON 嵌套超过 32 层")),
        JsonCheck::Invalid => return Err(Rejection(None, "invalid_json", "控制请求不是合法 JSON")),
        JsonCheck::Ok => {}
    }
    let value: Value = match serde_json::from_str(text) {
        Ok(value) => value,
        Err(_) => return Err(Rejection(None, "invalid_json", "控制请求不是 JSON 对象")),
    };
    let Some(object) = value.as_object() else {
        return Err(Rejection(None, "invalid_json", "控制请求不是 JSON 对象"));
    };
    let request_id = match object.get("request_id") {
        Some(Value::String(text))
            if (1..=128).contains(&text.len()) && !text.as_bytes().contains(&0) =>
        {
            Some(text.clone())
        }
        _ => None,
    };
    if object.len() != 3 || !object.contains_key("method") || !object.contains_key("params") {
        return Err(Rejection(request_id, "invalid_request", "封套只允许 request_id、method、params"));
    }
    let Some(id) = request_id else {
        return Err(Rejection(None, "invalid_request", "request_id 必须是 1–128 字节的非空字符串"));
    };
    let Some(method) = object.get("method").and_then(Value::as_str) else {
        return Err(Rejection(Some(id), "invalid_request", "method 必须是字符串"));
    };
    let Some(params) = object.get("params").and_then(Value::as_object) else {
        return Err(Rejection(Some(id), "invalid_request", "params 必须是对象"));
    };
    Ok((id, method.to_string(), params.clone()))
}

/// 封套阶段的拒绝：请求标识、错误码、说明。
struct Rejection(Option<String>, &'static str, &'static str);

impl From<Rejection> for Incoming {
    fn from(Rejection(request_id, code, message): Rejection) -> Self {
        reject(request_id, code, message)
    }
}

/// 运行模式的请求。除 `create` 与 `list_links` 外都带 `link_id`。
pub fn parse_runtime_request_line(text: &str) -> Incoming {
    let (id, method, params) = match parse_envelope(text) {
        Ok(parts) => parts,
        Err(rejected) => return rejected.into(),
    };
    let request = |method: ControlMethod| Incoming::Request {
        request_id: id.clone(),
        method,
    };
    match method.as_str() {
        "list_links" => {
            if !params.is_empty() {
                return reject(Some(id), "invalid_request", "该方法不允许参数");
            }
            request(ControlMethod::ListLinks)
        }
        "list_link_ports" => {
            if !params.is_empty() {
                return reject(Some(id), "invalid_request", "list_link_ports 不允许参数");
            }
            request(ControlMethod::ListLinkPorts)
        }
        "create" => match parse_create(&params) {
            Ok(create) => request(ControlMethod::Create(Box::new(create))),
            Err(message) => reject(Some(id), "invalid_request", message),
        },
        "open" | "close" | "get_link" => match only_link_id(&params) {
            Ok(link_id) => request(match method.as_str() {
                "open" => ControlMethod::OpenLink(link_id),
                "close" => ControlMethod::CloseLink(link_id),
                _ => ControlMethod::GetLinkById(link_id),
            }),
            Err(message) => reject(Some(id), "invalid_request", message),
        },
        "get_command" | "cancel" => {
            if params.len() == 1 {
                if let Ok(command_id) = required_string(&params, "command_id") {
                    return request(if method == "cancel" {
                        ControlMethod::Cancel(command_id)
                    } else {
                        ControlMethod::GetCommand(command_id)
                    });
                }
            }
            let ids = (required_string(&params, "link_id"), required_string(&params, "command_id"));
            match ids {
                (Ok(link_id), Ok(command_id)) if params.len() == 2 => request(if method == "cancel" {
                    ControlMethod::CancelOn { link_id, command_id }
                } else {
                    ControlMethod::GetCommandOn { link_id, command_id }
                }),
                _ => reject(Some(id), "invalid_request", "需要 command_id，或 link_id 与 command_id"),
            }
        }
        "submit" => {
            let Ok(link_id) = required_string(&params, "link_id") else {
                return reject(Some(id), "invalid_request", "需要 link_id");
            };
            let mut rest = params.clone();
            rest.remove("link_id");
            let principal = rest
                .remove("principal")
                .and_then(|value| value.as_str().map(str::to_string))
                .filter(|text| !text.is_empty())
                .unwrap_or_else(|| LOCAL_PRINCIPAL.to_string());
            match parse_submit(&rest) {
                Ok((command, key)) => request(ControlMethod::SubmitTo {
                    link_id,
                    command,
                    idempotency_key: key,
                    principal,
                }),
                Err(message) => reject(Some(id), "invalid_request", message),
            }
        }
        _ => reject(Some(id), "unknown_method", "未知控制方法"),
    }
}

fn only_link_id(params: &Map<String, Value>) -> Result<String, &'static str> {
    match required_string(params, "link_id") {
        Ok(link_id) if params.len() == 1 => Ok(link_id),
        _ => Err("需要且只需要 link_id"),
    }
}

fn parse_create(params: &Map<String, Value>) -> Result<RuntimeCreate, &'static str> {
    let config = crate::links::openapi::link_config_from_openapi(params)?;
    let mut framing = SerialFraming {
        data_bits: config.data_bits,
        parity: config.parity.clone(),
        stop_bits: config.stop_bits,
        flow_control: config.flow_control.clone(),
    };
    if config.transport == LinkTransport::Tcp {
        framing = SerialFraming::default();
    }
    Ok(RuntimeCreate { config, framing })
}

pub fn parse_request_line(text: &str) -> Incoming {
    let (id, method, params) = match parse_envelope(text) {
        Ok(parts) => parts,
        Err(rejected) => return rejected.into(),
    };
    let params = &params;
    let method = method.as_str();
    match method {
        "close" | "get_link" => {
            if !params.is_empty() {
                return reject(Some(id), "invalid_request", "该方法不允许参数");
            }
            let parsed = if method == "close" {
                ControlMethod::Close
            } else {
                ControlMethod::GetLink
            };
            Incoming::Request { request_id: id, method: parsed }
        }
        "get_command" | "cancel" => match required_string(params, "command_id") {
            Ok(command_id) if params.len() == 1 => Incoming::Request {
                request_id: id,
                method: if method == "cancel" {
                    ControlMethod::Cancel(command_id)
                } else {
                    ControlMethod::GetCommand(command_id)
                },
            },
            _ => reject(Some(id), "invalid_request", "需要且只需要 command_id"),
        },
        "submit" => match parse_submit(params) {
            Ok((command, key)) => Incoming::Request {
                request_id: id,
                method: ControlMethod::Submit(command, key),
            },
            Err(message) => reject(Some(id), "invalid_request", message),
        },
        _ => reject(Some(id), "unknown_method", "未知控制方法"),
    }
}

fn parse_submit(params: &Map<String, Value>) -> Result<(DeviceCommand, String), &'static str> {
    if params.len() != 2 {
        return Err("submit 只允许 idempotency_key 与 command");
    }
    let key = match params.get("idempotency_key") {
        Some(Value::String(text)) if !text.is_empty() && text.len() <= 128 => text.clone(),
        _ => return Err("idempotency_key 必须是 1–128 字节字符串"),
    };
    let Some(command) = params.get("command").and_then(Value::as_object) else {
        return Err("command 必须是对象");
    };
    Ok((parse_command(command)?, key))
}

fn parse_command(command: &Map<String, Value>) -> Result<DeviceCommand, &'static str> {
    let kind = match command.get("kind").and_then(Value::as_str) {
        Some(kind) => kind,
        None => return Err("command.kind 缺失"),
    };
    let device_id = required_string(command, "device_id")?;
    let protocol_device_id_hex = required_string(command, "protocol_device_id_hex")?;
    match kind {
        "manual" => {
            expect_keys(command, &["kind", "device_id", "protocol_device_id_hex", "packet_type"])?;
            let packet_type = required_u8(command, "packet_type")?;
            if !matches!(packet_type, 9..=11) {
                return Err("manual.packet_type 只允许 9、10、11");
            }
            Ok(DeviceCommand::Manual {
                device_id,
                protocol_device_id_hex,
                packet_type,
            })
        }
        "param_read" => {
            expect_keys(command, &["kind", "device_id", "protocol_device_id_hex"])?;
            Ok(DeviceCommand::ParamRead {
                device_id,
                protocol_device_id_hex,
            })
        }
        "reset" => {
            expect_keys(command, &["kind", "device_id", "protocol_device_id_hex"])?;
            Ok(DeviceCommand::Reset {
                device_id,
                protocol_device_id_hex,
            })
        }
        "param_set" => {
            expect_keys(command, &["kind", "device_id", "protocol_device_id_hex", "parameters"])?;
            Ok(DeviceCommand::ParamSet {
                device_id,
                protocol_device_id_hex,
                values: parse_parameters(command.get("parameters"))?,
            })
        }
        "debug_frame" => {
            expect_keys(command, &["kind", "device_id", "protocol_device_id_hex", "frame_hex"])?;
            let frame_hex = required_string(command, "frame_hex")?;
            Ok(DeviceCommand::DebugFrame {
                device_id,
                protocol_device_id_hex,
                frame_hex,
            })
        }
        _ => Err("未知 command.kind"),
    }
}

fn parse_parameters(value: Option<&Value>) -> Result<BTreeMap<u16, u32>, &'static str> {
    let Some(items) = value.and_then(Value::as_array) else {
        return Err("parameters 必须是数组");
    };
    if items.len() != 10 {
        return Err("parameters 必须恰好包含 1 到 10 十项");
    }
    let mut values = BTreeMap::new();
    for item in items {
        let Some(object) = item.as_object() else {
            return Err("parameters 项必须是对象");
        };
        expect_keys(object, &["code", "value"])?;
        let code = required_u64(object, "code")?;
        let number = required_u64(object, "value")?;
        if !(1..=10).contains(&code) || number > u64::from(u32::MAX) {
            return Err("parameters 的 code 或 value 越界");
        }
        if values.insert(code as u16, number as u32).is_some() {
            return Err("parameters 的 code 重复");
        }
    }
    if values.len() != 10 {
        return Err("parameters 必须覆盖 1 到 10");
    }
    Ok(values)
}

fn expect_keys(object: &Map<String, Value>, keys: &[&str]) -> Result<(), &'static str> {
    if object.len() != keys.len() || keys.iter().any(|key| !object.contains_key(*key)) {
        return Err("命令字段与 kind 不匹配");
    }
    Ok(())
}

fn required_string(object: &Map<String, Value>, key: &str) -> Result<String, &'static str> {
    match object.get(key) {
        Some(Value::String(text)) if !text.is_empty() => Ok(text.clone()),
        _ => Err("缺少字符串字段"),
    }
}

fn required_u8(object: &Map<String, Value>, key: &str) -> Result<u8, &'static str> {
    let number = required_u64(object, key)?;
    u8::try_from(number).map_err(|_| "整数超出范围")
}

fn required_u64(object: &Map<String, Value>, key: &str) -> Result<u64, &'static str> {
    match object.get(key) {
        Some(Value::Number(number)) => number.as_u64().ok_or("整数必须是非负整数"),
        _ => Err("缺少整数字段"),
    }
}

fn reject(request_id: Option<String>, code: &'static str, message: &str) -> Incoming {
    Incoming::Rejected {
        request_id,
        code,
        message: message.to_string(),
    }
}

impl ControlPlane {
    pub fn start(input: impl Read + Send + 'static, output: impl Write + Send + 'static) -> Self {
        Self::start_with(input, output, parse_request_line)
    }

    /// 运行模式：封套、行长、队列与交付规则不变，只换方法解析。
    pub fn start_runtime(input: impl Read + Send + 'static, output: impl Write + Send + 'static) -> Self {
        Self::start_with(input, output, parse_runtime_request_line)
    }

    fn start_with(
        input: impl Read + Send + 'static,
        output: impl Write + Send + 'static,
        parser: fn(&str) -> Incoming,
    ) -> Self {
        let shared = Arc::new(Shared {
            incoming: Mutex::new(VecDeque::new()),
            incoming_cv: Condvar::new(),
            outgoing: Mutex::new(OutState {
                lines: VecDeque::new(),
                bytes: 0,
                in_flight: 0,
                failed: 0,
                failure: None,
            }),
            outgoing_cv: Condvar::new(),
            stdin_eof: AtomicBool::new(false),
            stdout_broken: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            dropped_events: AtomicU64::new(0),
            merged_events: AtomicU64::new(0),
        });
        let reader_shared = Arc::clone(&shared);
        let writer_shared = Arc::clone(&shared);
        let reader = thread::spawn(move || reader_loop(reader_shared, input, parser));
        let writer = thread::spawn(move || writer_loop(writer_shared, output));
        Self { shared, reader: Some(reader), writer: Some(writer) }
    }

    pub fn stdin_eof(&self) -> bool {
        self.shared.stdin_eof.load(Ordering::Acquire)
    }

    pub fn stdout_broken(&self) -> bool {
        self.shared.stdout_broken.load(Ordering::Acquire)
    }

    pub fn dropped_events(&self) -> u64 {
        self.shared.dropped_events.load(Ordering::Acquire)
    }

    pub fn merged_events(&self) -> u64 {
        self.shared.merged_events.load(Ordering::Acquire)
    }

    pub fn pending_inputs(&self) -> usize {
        self.shared.incoming.lock().unwrap_or_else(|err| err.into_inner()).len()
    }

    /// 排队、正在写、以及写失败都算未交付。失败条数不会被下一次排空清掉。
    pub fn pending_outputs(&self) -> usize {
        let out = self.shared.outgoing.lock().unwrap_or_else(|err| err.into_inner());
        out.lines.len() + out.in_flight + out.failed
    }

    pub fn undelivered_failures(&self) -> usize {
        self.shared.outgoing.lock().unwrap_or_else(|err| err.into_inner()).failed
    }

    /// 只有排队和在途都为空、且没有写失败时才成功。失败立即返回，不清除失败记录。
    pub fn try_drain(&self, deadline: Duration) -> Result<(), usize> {
        let started = Instant::now();
        loop {
            let (open, failed) = {
                let out = self.shared.outgoing.lock().unwrap_or_else(|err| err.into_inner());
                (out.lines.len() + out.in_flight, out.failed)
            };
            if failed > 0 {
                return Err(open + failed);
            }
            if open == 0 {
                return Ok(());
            }
            if started.elapsed() >= deadline {
                return Err(open + failed);
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    pub fn poll_action(&self) -> Option<Incoming> {
        if self.stdout_broken() || !self.output_has_room() {
            return None;
        }
        let mut queue = self.shared.incoming.lock().unwrap_or_else(|err| err.into_inner());
        let item = queue.pop_front();
        if item.is_some() {
            self.shared.incoming_cv.notify_all();
        }
        item
    }

    pub fn push_response(&self, line: String) {
        self.push_line(line, false);
    }

    pub fn push_event(&self, mut line: String) {
        if !line.contains("\"type\"") {
            if let Ok(mut value) = serde_json::from_str::<Value>(&line) {
                if let Some(object) = value.as_object_mut() {
                    object.insert("type".into(), Value::String("event".into()));
                    line = value.to_string();
                }
            }
        }
        if !self.push_line(line, true) {
            self.shared.dropped_events.fetch_add(1, Ordering::AcqRel);
        }
    }

    fn output_has_room(&self) -> bool {
        let out = self.shared.outgoing.lock().unwrap_or_else(|err| err.into_inner());
        out.lines.len() < OUTPUT_QUEUE_CAP && out.bytes.saturating_add(MAX_LINE_BYTES) <= OUTPUT_BYTE_CAP
    }

    fn push_line(&self, line: String, merge_event: bool) -> bool {
        if self.stdout_broken() || line.len() > MAX_LINE_BYTES {
            return false;
        }
        let mut out = self.shared.outgoing.lock().unwrap_or_else(|err| err.into_inner());
        if merge_event {
            let replace = out
                .lines
                .back()
                .is_some_and(|last| last.contains("\"type\":\"event\"") || last.contains("\"type\": \"event\""));
            if replace {
                let previous = out.lines.pop_back().unwrap_or_default();
                out.bytes = out.bytes.saturating_sub(previous.len()).saturating_add(line.len());
                out.lines.push_back(line);
                self.shared.merged_events.fetch_add(1, Ordering::AcqRel);
                self.shared.outgoing_cv.notify_one();
                return true;
            }
        }
        if out.lines.len() >= OUTPUT_QUEUE_CAP || out.bytes.saturating_add(line.len()) > OUTPUT_BYTE_CAP {
            return false;
        }
        out.bytes += line.len();
        out.lines.push_back(line);
        self.shared.outgoing_cv.notify_one();
        true
    }
}

impl Drop for ControlPlane {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        self.shared.incoming_cv.notify_all();
        self.shared.outgoing_cv.notify_all();
        // 输出线程可能停在 writeln/flush。通知不能打断这次操作系统写入，因此不 join。
        drop(self.writer.take());
        drop(self.reader.take());
    }
}

fn reader_loop(shared: Arc<Shared>, input: impl Read, parser: fn(&str) -> Incoming) {
    let mut reader = BufReader::new(input);
    loop {
        if shared.stop.load(Ordering::Acquire) || shared.stdout_broken.load(Ordering::Acquire) {
            break;
        }
        let incoming = match read_limited_line(&mut reader) {
            Ok(LineRead::Eof) => {
                shared.stdin_eof.store(true, Ordering::Release);
                break;
            }
            Ok(LineRead::TooLong) => Incoming::Rejected {
                request_id: None,
                code: "line_too_long",
                message: "控制行超过 256KiB".into(),
            },
            Ok(LineRead::Line(bytes)) => match std::str::from_utf8(&bytes) {
                Ok("") => continue,
                Ok(text) => parser(text),
                Err(_) => Incoming::Rejected {
                    request_id: None,
                    code: "invalid_json",
                    message: "控制行不是 UTF-8".into(),
                },
            },
            Err(_) => break,
        };
        let mut queue = shared.incoming.lock().unwrap_or_else(|err| err.into_inner());
        while queue.len() >= INPUT_QUEUE_CAP && !shared.stop.load(Ordering::Acquire) {
            queue = shared.incoming_cv.wait(queue).unwrap_or_else(|err| err.into_inner());
        }
        if shared.stop.load(Ordering::Acquire) {
            break;
        }
        queue.push_back(incoming);
    }
}

fn writer_loop(shared: Arc<Shared>, mut output: impl Write) {
    loop {
        let mut out = shared.outgoing.lock().unwrap_or_else(|err| err.into_inner());
        while out.lines.is_empty() && !shared.stop.load(Ordering::Acquire) {
            let (guard, timeout) = shared
                .outgoing_cv
                .wait_timeout(out, Duration::from_millis(200))
                .unwrap_or_else(|err| err.into_inner());
            out = guard;
            if timeout.timed_out() && shared.stop.load(Ordering::Acquire) {
                break;
            }
        }
        let Some(line) = out.lines.pop_front() else {
            if shared.stop.load(Ordering::Acquire) {
                break;
            }
            continue;
        };
        out.bytes = out.bytes.saturating_sub(line.len());
        out.in_flight += 1;
        drop(out);
        let mut bytes = line.into_bytes();
        bytes.push(b'\n');
        let write_result = output.write_all(&bytes).and_then(|_| output.flush());
        let mut settled = shared.outgoing.lock().unwrap_or_else(|err| err.into_inner());
        settled.in_flight = settled.in_flight.saturating_sub(1);
        if let Err(error) = write_result {
            settled.failed += 1;
            if settled.failure.is_none() {
                settled.failure = Some(error.to_string());
            }
            drop(settled);
            shared.stdout_broken.store(true, Ordering::Release);
            break;
        }
    }
}

pub fn response_line(request_id: Option<&str>, ok: bool, result: Option<Value>, code: Option<&str>, message: Option<&str>) -> String {
    let error = match (code, message) {
        (Some(code), Some(message)) => Some(serde_json::json!({"code": code, "message": message})),
        _ => None,
    };
    serde_json::json!({
        "type": "control_response",
        "request_id": request_id,
        "ok": ok,
        "result": if ok { result } else { None },
        "error": error,
    })
    .to_string()
}

pub fn submit_error(error: &SubmitError) -> (&'static str, String) {
    let message = match error {
        SubmitError::LinkUnavailable(reason) => (*reason).to_string(),
        SubmitError::Invalid(text) => text.clone(),
        SubmitError::IdempotencyConflict => "同一幂等键的命令体不同".into(),
        SubmitError::LinkBusy => "链路已有未完成命令".into(),
        SubmitError::DeviceMismatch => "设备标识与当前证据或配置不一致".into(),
        SubmitError::QueueFull => "命令队列已满".into(),
        SubmitError::LinkNotFound => "链路不存在".into(),
    };
    (error.code(), message)
}

pub fn cancel_error(error: &CancelError) -> (&'static str, String) {
    match error {
        CancelError::NotFound => ("not_found", "命令不存在".into()),
        CancelError::Finished(status) => (
            "command_finished",
            format!("命令已处于终态 {}", status.as_str()),
        ),
    }
}

pub fn receipt_json(receipt: &CommandReceipt, replayed: bool, wall_anchor_ms: Option<i64>) -> Value {
    let mut value = serde_json::json!({
        "command_id": receipt.command_id,
        "link_id": receipt.link_id,
        "device_id": receipt.device_id,
        "kind": receipt.kind.as_str(),
        "status": receipt.status.as_str(),
        "reason": receipt.reason,
        "replayed": replayed,
    });
    let Some(anchor) = wall_anchor_ms else {
        if let Some(item) = receipt.confirmation.as_ref() {
            value["confirmation"] = serde_json::json!({
                "command_id": item.command_id,
                "link_id": item.link_id,
                "device_id": item.device_id,
            });
        } else {
            value["confirmation"] = Value::Null;
        }
        return value;
    };
    let wall = |mono: i64| anchor.saturating_add(mono);
    value["created_at_ms"] = serde_json::json!(wall(receipt.created_at_ms));
    value["sent_at_ms"] = match receipt.sent_at_ms {
        Some(mono) => serde_json::json!(wall(mono)),
        None => Value::Null,
    };
    value["finished_at_ms"] = match receipt.finished_at_ms {
        Some(mono) => serde_json::json!(wall(mono)),
        None => Value::Null,
    };
    value["confirmation"] = match receipt.confirmation.as_ref() {
        Some(item) => serde_json::json!({
            "command_id": item.command_id,
            "link_id": item.link_id,
            "device_id": item.device_id,
            "observed_at_ms": wall(item.observed_at_ms),
        }),
        None => Value::Null,
    };
    value
}

pub fn close_outcome_name(outcome: CloseOutcome) -> &'static str {
    match outcome {
        CloseOutcome::Accepted => "accepted",
        CloseOutcome::AlreadyClosing => "already_closing",
        CloseOutcome::AlreadyDisconnected => "already_disconnected",
    }
}

pub fn kind_name(kind: CommandKind) -> &'static str {
    kind.as_str()
}

pub fn status_name(status: CommandStatus) -> &'static str {
    status.as_str()
}

enum JsonCheck {
    Ok,
    Duplicate,
    TooDeep,
    Invalid,
}

fn check_json(text: &str) -> JsonCheck {
    let mut deserializer = serde_json::Deserializer::from_str(text);
    match deserializer.deserialize_any(JsonVisitor { depth: 0 }) {
        Ok(()) => {
            if deserializer.end().is_ok() {
                JsonCheck::Ok
            } else {
                JsonCheck::Invalid
            }
        }
        Err(error) => {
            let message = error.to_string();
            if message.contains("duplicate") {
                JsonCheck::Duplicate
            } else if message.contains("depth") {
                JsonCheck::TooDeep
            } else {
                JsonCheck::Invalid
            }
        }
    }
}

struct JsonSeed {
    depth: usize,
}

impl<'de> DeserializeSeed<'de> for JsonSeed {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_any(JsonVisitor { depth: self.depth })
    }
}

struct JsonVisitor {
    depth: usize,
}

impl<'de> Visitor<'de> for JsonVisitor {
    type Value = ();

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("json")
    }

    fn visit_bool<E: de::Error>(self, _value: bool) -> Result<(), E> {
        Ok(())
    }

    fn visit_i64<E: de::Error>(self, _value: i64) -> Result<(), E> {
        Ok(())
    }

    fn visit_u64<E: de::Error>(self, _value: u64) -> Result<(), E> {
        Ok(())
    }

    fn visit_f64<E: de::Error>(self, _value: f64) -> Result<(), E> {
        Ok(())
    }

    fn visit_str<E: de::Error>(self, _value: &str) -> Result<(), E> {
        Ok(())
    }

    fn visit_string<E: de::Error>(self, _value: String) -> Result<(), E> {
        Ok(())
    }

    fn visit_unit<E: de::Error>(self) -> Result<(), E> {
        Ok(())
    }

    fn visit_none<E: de::Error>(self) -> Result<(), E> {
        Ok(())
    }

    fn visit_some<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        JsonSeed { depth: self.depth }.deserialize(deserializer)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        if self.depth >= MAX_JSON_DEPTH {
            return Err(de::Error::custom("depth"));
        }
        while seq.next_element_seed(JsonSeed { depth: self.depth + 1 })?.is_some() {}
        Ok(())
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        if self.depth >= MAX_JSON_DEPTH {
            return Err(de::Error::custom("depth"));
        }
        let mut seen = BTreeSet::new();
        while let Some(key) = map.next_key::<String>()? {
            if !seen.insert(key) {
                return Err(de::Error::custom("duplicate"));
            }
            map.next_value_seed(JsonSeed { depth: self.depth + 1 })?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::time::{Duration, Instant};

    #[test]
    fn 重复键与超长行被拒绝且下一行仍可解析() {
        let rejected = parse_request_line(r#"{"request_id":"q","request_id":"q2","method":"get_link","params":{}}"#);
        assert!(matches!(rejected, Incoming::Rejected { code: "invalid_request", .. }));
        let mut raw = vec![b'x'; MAX_LINE_BYTES];
        raw.push(b'\n');
        raw.extend_from_slice(br#"{"request_id":"ok","method":"get_link","params":{}}"#);
        raw.push(b'\n');
        let mut cursor = Cursor::new(raw);
        assert!(matches!(read_limited_line(&mut cursor).unwrap(), LineRead::TooLong));
        match read_limited_line(&mut cursor).unwrap() {
            LineRead::Line(bytes) => {
                let parsed = parse_request_line(std::str::from_utf8(&bytes).unwrap());
                assert!(matches!(parsed, Incoming::Request { method: ControlMethod::GetLink, .. }));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn 五种命令都能严格解析() {
        let manual = parse_request_line(r#"{"request_id":"m","method":"submit","params":{"idempotency_key":"k","command":{"kind":"manual","device_id":"DEV-PROBE-0000001","protocol_device_id_hex":"4141414141414141414141414141414141","packet_type":11}}}"#);
        assert!(matches!(manual, Incoming::Request { method: ControlMethod::Submit(DeviceCommand::Manual { packet_type: 11, .. }, _), .. }));
        for kind in ["param_read", "reset"] {
            let line = format!(r#"{{"request_id":"p","method":"submit","params":{{"idempotency_key":"k","command":{{"kind":"{kind}","device_id":"DEV-PROBE-0000001","protocol_device_id_hex":"4141414141414141414141414141414141"}}}}}}"#);
            assert!(matches!(parse_request_line(&line), Incoming::Request { .. }));
        }
        let set = parse_request_line(r#"{"request_id":"s","method":"submit","params":{"idempotency_key":"k","command":{"kind":"param_set","device_id":"D","protocol_device_id_hex":"4141414141414141414141414141414141","parameters":[{"code":1,"value":1},{"code":2,"value":2},{"code":3,"value":3},{"code":4,"value":4},{"code":5,"value":5},{"code":6,"value":6},{"code":7,"value":7},{"code":8,"value":8},{"code":9,"value":9},{"code":10,"value":10}]}}}"#);
        assert!(matches!(set, Incoming::Request { method: ControlMethod::Submit(DeviceCommand::ParamSet { .. }, _), .. }));
        let debug = parse_request_line(r#"{"request_id":"d","method":"submit","params":{"idempotency_key":"k","command":{"kind":"debug_frame","device_id":"D","protocol_device_id_hex":"4141414141414141414141414141414141","frame_hex":"0011"}}}"#);
        assert!(matches!(debug, Incoming::Request { method: ControlMethod::Submit(DeviceCommand::DebugFrame { .. }, _), .. }));
    }

    #[test]
    fn 转义后的重复键按解码结果拒绝() {
        let escaped = parse_request_line(r#"{"request_id":"q","method":"close","m\u0065thod":"get_link","params":{}}"#);
        assert!(matches!(escaped, Incoming::Rejected { code: "invalid_request", .. }));
        let nested = parse_request_line(r#"{"request_id":"q","method":"submit","params":{"idempotency_key":"k","command":{"kind":"reset","device_id":"D","protocol_device_id_hex":"41","\u0064evice_id":"E"}}}"#);
        assert!(matches!(nested, Incoming::Rejected { code: "invalid_request", .. }));
        let legal = parse_request_line(r#"{"request_id":"\u0071","method":"get_link","params":{}}"#);
        assert!(matches!(legal, Incoming::Request { request_id, method: ControlMethod::GetLink } if request_id == "q"));
        let bad_escape = parse_request_line(r#"{"request_id":"q","method":"get_\q","params":{}}"#);
        assert!(matches!(bad_escape, Incoming::Rejected { code: "invalid_json", .. }));
        let mut deep = String::new();
        for _ in 0..MAX_JSON_DEPTH + 2 {
            deep.push('[');
        }
        for _ in 0..MAX_JSON_DEPTH + 2 {
            deep.push(']');
        }
        assert!(matches!(parse_request_line(&deep), Incoming::Rejected { code: "invalid_request", .. }));
    }

    #[test]
    fn 输出写入阻塞时析构在五百毫秒内返回() {
        use std::sync::mpsc;
        struct Blocked {
            release: Arc<(Mutex<bool>, Condvar)>,
            entered: mpsc::Sender<()>,
        }
        impl Write for Blocked {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                let _ = self.entered.send(());
                let (lock, cv) = &*self.release;
                let mut ready = lock.lock().unwrap();
                while !*ready {
                    ready = cv.wait(ready).unwrap();
                }
                Ok(bytes.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let release = Arc::new((Mutex::new(false), Condvar::new()));
        let (entered_tx, entered_rx) = mpsc::channel();
        let plane = ControlPlane::start(
            Cursor::new(Vec::<u8>::new()),
            Blocked { release: Arc::clone(&release), entered: entered_tx },
        );
        plane.push_response("{}".into());
        entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let (done_tx, done_rx) = mpsc::channel();
        let worker = thread::spawn(move || {
            drop(plane);
            done_tx.send(()).unwrap();
        });
        let bounded = done_rx.recv_timeout(Duration::from_millis(500)).is_ok();
        *release.0.lock().unwrap() = true;
        release.1.notify_all();
        if !bounded {
            let _ = done_rx.recv_timeout(Duration::from_secs(2));
        }
        worker.join().unwrap();
        assert!(bounded, "析构不能等待被阻塞的输出线程");
    }

    fn wait_broken(plane: &ControlPlane) {
        let until = Instant::now() + Duration::from_secs(2);
        while !plane.stdout_broken() && Instant::now() < until {
            thread::sleep(Duration::from_millis(1));
        }
        assert!(plane.stdout_broken());
    }

    #[test]
    fn 写失败的响应保持未交付且排空不能把它算成功() {
        struct Broken;
        impl Write for Broken {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::ErrorKind::BrokenPipe.into())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let plane = ControlPlane::start(Cursor::new(Vec::<u8>::new()), Broken);
        plane.push_response(r#"{"type":"control_response","request_id":"q"}"#.into());
        wait_broken(&plane);
        let first = plane.try_drain(Duration::from_millis(50));
        assert!(matches!(first, Err(left) if left >= 1), "{first:?} pending={}", plane.pending_outputs());
        let again = plane.try_drain(Duration::from_millis(20));
        assert_eq!(again.unwrap_err(), first.unwrap_err());
        assert!(plane.undelivered_failures() >= 1);
    }

    #[test]
    fn 部分写入失败和_flush_失败都留下未交付() {
        struct PartialThenFail { wrote: bool }
        impl Write for PartialThenFail {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                if !self.wrote {
                    self.wrote = true;
                    return Ok(1.min(buf.len()));
                }
                Err(io::Error::new(io::ErrorKind::BrokenPipe, "partial"))
            }
            fn flush(&mut self) -> io::Result<()> { Ok(()) }
        }
        struct FlushFail;
        impl Write for FlushFail {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> { Ok(buf.len()) }
            fn flush(&mut self) -> io::Result<()> {
                Err(io::Error::new(io::ErrorKind::BrokenPipe, "flush"))
            }
        }
        let partial = ControlPlane::start(Cursor::new(Vec::<u8>::new()), PartialThenFail { wrote: false });
        let flush = ControlPlane::start(Cursor::new(Vec::<u8>::new()), FlushFail);
        for plane in [partial, flush] {
            plane.push_response("{\"type\":\"control_response\"}".into());
            wait_broken(&plane);
            assert!(plane.try_drain(Duration::from_millis(50)).is_err());
            assert!(plane.undelivered_failures() >= 1);
            assert!(plane.try_drain(Duration::from_millis(10)).is_err());
        }
    }

    #[test]
    fn 最后一条输出失败后失败计数仍然保留() {
        struct LastFlushFail { flushes: usize }
        impl Write for LastFlushFail {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> { Ok(buf.len()) }
            fn flush(&mut self) -> io::Result<()> {
                self.flushes += 1;
                if self.flushes >= 2 {
                    Err(io::Error::new(io::ErrorKind::BrokenPipe, "last"))
                } else {
                    Ok(())
                }
            }
        }
        let plane = ControlPlane::start(Cursor::new(Vec::<u8>::new()), LastFlushFail { flushes: 0 });
        plane.push_response("{\"type\":\"control_response\",\"request_id\":\"1\"}".into());
        plane.push_response("{\"type\":\"control_response\",\"request_id\":\"2\"}".into());
        wait_broken(&plane);
        let left = plane.try_drain(Duration::from_millis(50)).unwrap_err();
        assert!(left >= 1);
        assert_eq!(plane.try_drain(Duration::from_millis(10)).unwrap_err(), left);
    }

    #[test]
    fn 阻塞期间观察不到零义务且恢复后可以排空() {
        use std::sync::mpsc;
        struct Gate {
            release: Arc<(Mutex<bool>, Condvar)>,
            entered: mpsc::Sender<()>,
        }
        impl Write for Gate {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                let _ = self.entered.send(());
                let (lock, cv) = &*self.release;
                let mut ready = lock.lock().unwrap();
                while !*ready {
                    ready = cv.wait(ready).unwrap();
                }
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> { Ok(()) }
        }
        let release = Arc::new((Mutex::new(false), Condvar::new()));
        let (tx, rx) = mpsc::channel();
        let plane = ControlPlane::start(Cursor::new(Vec::<u8>::new()), Gate { release: Arc::clone(&release), entered: tx });
        plane.push_response("{\"type\":\"control_response\",\"request_id\":\"a\"}".into());
        plane.push_response("{\"type\":\"control_response\",\"request_id\":\"b\"}".into());
        rx.recv_timeout(Duration::from_secs(2)).unwrap();
        for _ in 0..50 {
            assert!(plane.pending_outputs() >= 1, "队列取出到在途之间不能出现零义务");
            thread::sleep(Duration::from_millis(1));
        }
        *release.0.lock().unwrap() = true;
        release.1.notify_all();
        plane.try_drain(Duration::from_secs(2)).unwrap();
        assert_eq!(plane.pending_outputs(), 0);
        assert_eq!(plane.undelivered_failures(), 0);
    }
}
