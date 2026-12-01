//! 127.0.0.1:18444 JSON 行控制面。首行 hello 鉴权，之后 control_request 封套。
//!
//! 连接级错误码含 `unauthorized`（hello 超时、密钥不匹配，或 C-02：首行非 hello 直接发请求）。
//! hello 形状：`{"type":"control_hello","auth":...}`。首行若是 `control_request` 等，立刻回
//! `unauthorized` 并断开，不等 5 秒 hello 读超时。

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use serde_json::{Map, Value};

use crate::links::control_config::read_control_listen;
use crate::links::control_secret::auth_matches;
use crate::links::control_stdio::{
    self, parse_runtime_request_line, Incoming, LineRead, INPUT_QUEUE_CAP, MAX_LINE_BYTES,
    OUTPUT_DRAIN_DEADLINE,
};

const MAX_CONTROL_CONNECTIONS: usize = 8;
const REPLIES_QUEUE_CAP: usize = 256;
const HELLO_READ_TIMEOUT: Duration = Duration::from_secs(5);
const CONTROL_RESPONSE_TIMEOUT: Duration = Duration::from_secs(30);

pub struct ControlTcpHub {
    inner: Arc<HubInner>,
    acceptor: Option<thread::JoinHandle<()>>,
}

struct HubInner {
    queue: Mutex<VecDeque<(String, Incoming)>>,
    queue_cv: Condvar,
    replies: Mutex<VecDeque<(String, String)>>,
    replies_cv: Condvar,
    active_connections: Mutex<usize>,
    secret: String,
    stop: std::sync::atomic::AtomicBool,
}

impl ControlTcpHub {
    pub fn start(secret: String) -> std::io::Result<Self> {
        let bind = read_control_listen().map_err(std::io::Error::other)?;
        let listener = TcpListener::bind(&bind)?;
        listener.set_nonblocking(true)?;
        let inner = Arc::new(HubInner {
            queue: Mutex::new(VecDeque::new()),
            queue_cv: Condvar::new(),
            replies: Mutex::new(VecDeque::new()),
            replies_cv: Condvar::new(),
            active_connections: Mutex::new(0),
            secret,
            stop: std::sync::atomic::AtomicBool::new(false),
        });
        let accept_inner = Arc::clone(&inner);
        let acceptor = thread::spawn(move || accept_loop(listener, accept_inner));
        Ok(Self {
            inner,
            acceptor: Some(acceptor),
        })
    }

    pub fn poll_action(&self) -> Option<(String, Incoming)> {
        let mut queue = self.inner.queue.lock().unwrap_or_else(|e| e.into_inner());
        let item = queue.pop_front();
        if item.is_some() {
            self.inner.queue_cv.notify_all();
        }
        item
    }

    pub fn push_response(&self, connection_id: &str, line: String) {
        let mut replies = self.inner.replies.lock().unwrap_or_else(|e| e.into_inner());
        while replies.len() >= REPLIES_QUEUE_CAP {
            replies.pop_front();
        }
        replies.push_back((connection_id.to_string(), line));
        self.inner.replies_cv.notify_all();
    }

    pub fn push_event(&self, line: String) {
        let _ = line;
        // 事件行由运行时日志另行处理；TCP 控制面不广播 event 行。
    }

    pub fn dropped_events(&self) -> u64 {
        0
    }

    pub fn merged_events(&self) -> u64 {
        0
    }

    pub fn try_drain(&self, _deadline: Duration) -> Result<(), usize> {
        Ok(())
    }
}

impl Drop for ControlTcpHub {
    fn drop(&mut self) {
        self.inner.stop.store(true, std::sync::atomic::Ordering::Release);
        self.inner.queue_cv.notify_all();
        if let Some(handle) = self.acceptor.take() {
            let _ = handle.join();
        }
    }
}

fn accept_loop(listener: TcpListener, inner: Arc<HubInner>) {
    while !inner.stop.load(std::sync::atomic::Ordering::Acquire) {
        match listener.accept() {
            Ok((stream, addr)) => {
                if !addr.ip().is_loopback() {
                    let _ = stream.shutdown(std::net::Shutdown::Both);
                    continue;
                }
                let slot = {
                    let mut active = inner
                        .active_connections
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    if *active >= MAX_CONTROL_CONNECTIONS {
                        None
                    } else {
                        *active += 1;
                        Some(*active)
                    }
                };
                let Some(_slot) = slot else {
                    let _ = stream.shutdown(std::net::Shutdown::Both);
                    continue;
                };
                let _ = stream.set_read_timeout(Some(HELLO_READ_TIMEOUT));
                let hub = Arc::clone(&inner);
                thread::spawn(move || {
                    let _guard = ConnectionGuard::new(Arc::clone(&hub));
                    serve_connection(stream, addr, hub);
                });
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(20));
            }
            Err(error) => {
                eprintln!("控制面 accept 失败: {error}");
                thread::sleep(Duration::from_millis(200));
            }
        }
    }
}

struct ConnectionGuard {
    inner: Arc<HubInner>,
}

impl ConnectionGuard {
    fn new(inner: Arc<HubInner>) -> Self {
        Self { inner }
    }
}

impl Drop for ConnectionGuard {
    fn drop(&mut self) {
        let mut active = self
            .inner
            .active_connections
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *active = active.saturating_sub(1);
    }
}

fn serve_connection(mut stream: TcpStream, addr: SocketAddr, inner: Arc<HubInner>) {
    let _ = stream.set_read_timeout(Some(HELLO_READ_TIMEOUT));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let mut reader = BufReader::new(stream.try_clone().expect("clone tcp"));
    match read_first_hello_line(&mut reader) {
        FirstLineRead::Text(hello_text) => {
            if evaluate_first_line(&hello_text, &inner.secret) != HelloOutcome::Ok {
                reject_unauthorized(&mut stream);
                return;
            }
        }
        FirstLineRead::RejectUnauthorized => {
            reject_unauthorized(&mut stream);
            return;
        }
        FirstLineRead::Closed => return,
    }
    let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
    let connection_id = format!("{addr}");
    loop {
        if inner.stop.load(std::sync::atomic::Ordering::Acquire) {
            break;
        }
        let incoming = match read_limited_line(&mut reader) {
            Ok(LineRead::Eof) => break,
            Ok(LineRead::TooLong) => Incoming::Rejected {
                request_id: None,
                code: "line_too_long",
                message: "控制行超过 256KiB".into(),
            },
            Ok(LineRead::Line(bytes)) => match std::str::from_utf8(&bytes) {
                Ok("") => continue,
                Ok(text) => parse_tcp_request(text),
                Err(_) => Incoming::Rejected {
                    request_id: None,
                    code: "invalid_json",
                    message: "控制行不是 UTF-8".into(),
                },
            },
            Err(_) => break,
        };
        if let Incoming::Rejected {
            request_id: None,
            code,
            message,
        } = &incoming
        {
            let line =
                control_stdio::response_line(None, false, None, Some(*code), Some(message.as_str()));
            if write_response(&mut stream, line).is_err() {
                break;
            }
            continue;
        }
        let request_id = match &incoming {
            Incoming::Request { request_id, .. } => request_id.clone(),
            Incoming::Rejected {
                request_id: Some(id),
                ..
            } => id.clone(),
            Incoming::Rejected { .. } => String::new(),
        };
        if request_id.is_empty() {
            let line = control_stdio::response_line(
                None,
                false,
                None,
                Some("invalid_request"),
                Some("缺少 request_id"),
            );
            if write_response(&mut stream, line).is_err() {
                break;
            }
            continue;
        }
        {
            let mut queue = inner.queue.lock().unwrap_or_else(|e| e.into_inner());
            if queue.len() >= INPUT_QUEUE_CAP {
                drop(queue);
                let line = control_stdio::response_line(
                    Some(&request_id),
                    false,
                    None,
                    Some("command_queue_full"),
                    Some("控制请求队列已满"),
                );
                if write_response(&mut stream, line).is_err() {
                    break;
                }
                continue;
            }
            queue.push_back((connection_id.clone(), incoming));
            inner.queue_cv.notify_all();
        }
        let response = wait_response(&inner, &connection_id, &request_id);
        if write_response(&mut stream, response).is_err() {
            break;
        }
    }
}

fn wait_response(inner: &HubInner, connection_id: &str, request_id: &str) -> String {
    let started = std::time::Instant::now();
    loop {
        let mut replies = inner.replies.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pos) = replies.iter().position(|(id, line)| {
            id == connection_id
                && (line_contains_request_id(line, request_id)
                    || orphan_error_line(line, request_id))
        }) {
            let (_, line) = replies.remove(pos).unwrap_or_default();
            drop(replies);
            purge_replies_for_request(inner, connection_id, request_id);
            return line;
        }
        if started.elapsed() >= CONTROL_RESPONSE_TIMEOUT {
            purge_replies_for_request(inner, connection_id, request_id);
            return control_stdio::response_line(
                Some(request_id),
                false,
                None,
                Some("timeout"),
                Some("控制响应超时"),
            );
        }
        replies = inner
            .replies_cv
            .wait_timeout(replies, Duration::from_millis(50))
            .unwrap_or_else(|e| e.into_inner())
            .0;
    }
}

/// 丢弃指定连接上已结束等待的响应行，避免超时后迟到的回复长期占用内存。
fn purge_replies_for_request(inner: &HubInner, connection_id: &str, request_id: &str) {
    let mut replies = inner.replies.lock().unwrap_or_else(|e| e.into_inner());
    replies.retain(|(id, line)| {
        !(id == connection_id
            && (line_contains_request_id(line, request_id) || orphan_error_line(line, request_id)))
    });
}

fn line_contains_request_id(line: &str, request_id: &str) -> bool {
    serde_json::from_str::<Value>(line)
        .ok()
        .and_then(|value| value.get("request_id").and_then(Value::as_str).map(str::to_string))
        .is_some_and(|id| id == request_id)
}

fn orphan_error_line(line: &str, request_id: &str) -> bool {
    if request_id.is_empty() {
        return false;
    }
    let Ok(value) = serde_json::from_str::<Value>(line) else {
        return false;
    };
    if value.get("ok").and_then(Value::as_bool) != Some(false) {
        return false;
    }
    match value.get("request_id") {
        None | Some(Value::Null) => true,
        Some(Value::String(text)) => text.is_empty(),
        _ => false,
    }
}

enum FirstLineRead {
    Text(String),
    /// 首行可读但不是合法 hello（含直接请求、非法 UTF-8、超长行）。
    RejectUnauthorized,
    /// 对端关闭或 hello 阶段读超时（尚未收到完整首行）。
    Closed,
}

fn read_first_hello_line(reader: &mut impl BufRead) -> FirstLineRead {
    loop {
        match read_limited_line(reader) {
            Ok(LineRead::Line(bytes)) => {
                let Ok(text) = std::str::from_utf8(&bytes) else {
                    return FirstLineRead::RejectUnauthorized;
                };
                if text.trim().is_empty() {
                    continue;
                }
                return FirstLineRead::Text(text.trim().to_string());
            }
            Ok(LineRead::TooLong) => return FirstLineRead::RejectUnauthorized,
            Ok(LineRead::Eof) | Err(_) => return FirstLineRead::Closed,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HelloOutcome {
    Ok,
    RejectUnauthorized,
}

/// 首行必须是 `control_hello`。直接 `control_request` 或其它 JSON 一律拒绝（C-02）。
fn evaluate_first_line(text: &str, secret: &str) -> HelloOutcome {
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        return HelloOutcome::RejectUnauthorized;
    };
    let Some(object) = value.as_object() else {
        return HelloOutcome::RejectUnauthorized;
    };
    match object.get("type").and_then(Value::as_str) {
        Some("control_hello") => {
            let Some(auth) = object.get("auth").and_then(Value::as_str) else {
                return HelloOutcome::RejectUnauthorized;
            };
            if auth_matches(secret, auth) {
                HelloOutcome::Ok
            } else {
                HelloOutcome::RejectUnauthorized
            }
        }
        Some("control_request") => HelloOutcome::RejectUnauthorized,
        _ => HelloOutcome::RejectUnauthorized,
    }
}

fn reject_unauthorized(stream: &mut TcpStream) {
    let _ = write_unauthorized(stream);
    let _ = stream.shutdown(std::net::Shutdown::Both);
}

fn write_unauthorized(stream: &mut TcpStream) -> std::io::Result<()> {
    write_response(
        stream,
        control_stdio::response_line(
            None,
            false,
            None,
            Some("unauthorized"),
            Some("控制面鉴权失败"),
        ),
    )
}

fn write_response(stream: &mut TcpStream, line: String) -> std::io::Result<()> {
    let mut bytes = line.into_bytes();
    bytes.push(b'\n');
    stream.write_all(&bytes)?;
    stream.flush()
}

fn parse_tcp_request(text: &str) -> Incoming {
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        return Incoming::Rejected {
            request_id: None,
            code: "invalid_json",
            message: "控制请求不是合法 JSON".into(),
        };
    };
    let Some(object) = value.as_object() else {
        return Incoming::Rejected {
            request_id: None,
            code: "invalid_json",
            message: "控制请求不是 JSON 对象".into(),
        };
    };
    if object.get("type").and_then(Value::as_str) != Some("control_request") {
        return Incoming::Rejected {
            request_id: None,
            code: "invalid_request",
            message: "缺少 type=control_request".into(),
        };
    }
    let request_id = object
        .get("request_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let method = object
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let params = object
        .get("params")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_else(Map::new);
    let inner = serde_json::json!({
        "request_id": request_id,
        "method": method,
        "params": params,
    });
    parse_runtime_request_line(&inner.to_string())
}

fn read_limited_line(reader: &mut impl BufRead) -> std::io::Result<LineRead> {
    control_stdio::read_limited_line(reader)
}

pub const OUTPUT_DRAIN: Duration = OUTPUT_DRAIN_DEADLINE;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_line_control_request_is_immediate_reject() {
        let secret = "test-secret";
        let line = r#"{"type":"control_request","request_id":"1","method":"list_links","params":{}}"#;
        assert_eq!(
            evaluate_first_line(line, secret),
            HelloOutcome::RejectUnauthorized
        );
    }

    #[test]
    fn first_line_valid_hello_ok() {
        let secret = "test-secret";
        let line = r#"{"type":"control_hello","auth":"test-secret"}"#;
        assert_eq!(evaluate_first_line(line, secret), HelloOutcome::Ok);
    }

    #[test]
    fn first_line_runtime_envelope_without_hello_rejected() {
        let secret = "test-secret";
        let line = r#"{"request_id":"1","method":"list_links","params":{}}"#;
        assert_eq!(
            evaluate_first_line(line, secret),
            HelloOutcome::RejectUnauthorized
        );
    }
}
