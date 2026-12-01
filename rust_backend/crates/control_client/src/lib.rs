//! api → ingest 127.0.0.1:18444 JSON 行控制客户端。不依赖 ingest / serialport。

mod config;

use std::fmt;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::time::Duration;

use config::{read_control_listen, read_control_secret, SecretError};
use serde_json::{json, Value};

pub use config::{CONFIG_KEY_PATH, CONFIG_LISTEN, DEFAULT_CONTROL_LISTEN};

#[derive(Clone)]
pub struct ControlClient {
    pub bind: String,
    pub secret: String,
}

impl fmt::Debug for ControlClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ControlClient")
            .field("bind", &self.bind)
            .field("secret", &"<redacted>")
            .finish()
    }
}

#[derive(Debug)]
pub enum ControlError {
    Config(String),
    Transport(String),
    Protocol(String),
    Remote { code: String, message: String },
}

impl std::fmt::Display for ControlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Config(message) | Self::Transport(message) | Self::Protocol(message) => {
                write!(f, "{message}")
            }
            Self::Remote { code, message } => write!(f, "{code}: {message}"),
        }
    }
}

impl ControlClient {
    pub fn from_env() -> Result<Self, ControlError> {
        let bind = read_control_listen().map_err(ControlError::Config)?;
        let secret = read_control_secret().map_err(|error| match error {
            SecretError::Io(err) => ControlError::Config(err.to_string()),
            SecretError::Invalid(message) => ControlError::Config(message),
        })?;
        Ok(Self { bind, secret })
    }

    pub fn call(&self, method: &str, params: Value) -> Result<Value, ControlError> {
        let request_id = uuid::Uuid::new_v4().to_string();
        let mut stream = TcpStream::connect(&self.bind)
            .map_err(|error| ControlError::Transport(format!("无法连接 ingest 控制面 {error}")))?;
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .map_err(|error| ControlError::Transport(error.to_string()))?;
        stream
            .set_write_timeout(Some(Duration::from_secs(30)))
            .map_err(|error| ControlError::Transport(error.to_string()))?;
        let hello = json!({"type":"control_hello","auth": self.secret});
        write_line(&mut stream, &hello.to_string())?;
        let body = json!({
            "type": "control_request",
            "request_id": request_id,
            "method": method,
            "params": params,
        });
        write_line(&mut stream, &body.to_string())?;
        let mut reader = BufReader::new(stream);
        let line = read_line(&mut reader)?;
        parse_response(&line, &request_id)
    }
}

fn write_line(stream: &mut TcpStream, text: &str) -> Result<(), ControlError> {
    let mut bytes = text.as_bytes().to_vec();
    bytes.push(b'\n');
    stream
        .write_all(&bytes)
        .map_err(|error| ControlError::Transport(error.to_string()))?;
    stream
        .flush()
        .map_err(|error| ControlError::Transport(error.to_string()))
}

fn read_line(reader: &mut BufReader<TcpStream>) -> Result<String, ControlError> {
    let mut line = String::new();
    reader
        .read_line(&mut line)
        .map_err(|error| ControlError::Transport(error.to_string()))?;
    if line.trim().is_empty() {
        return Err(ControlError::Protocol("控制面空响应".into()));
    }
    Ok(line.trim_end_matches(['\r', '\n']).to_string())
}

fn parse_response(text: &str, request_id: &str) -> Result<Value, ControlError> {
    let value: Value =
        serde_json::from_str(text).map_err(|_| ControlError::Protocol("响应不是 JSON".into()))?;
    if value.get("type").and_then(Value::as_str) != Some("control_response") {
        return Err(ControlError::Protocol("响应 type 不是 control_response".into()));
    }
    if value.get("request_id").and_then(Value::as_str) != Some(request_id) {
        return Err(ControlError::Protocol("响应 request_id 不匹配".into()));
    }
    if value.get("ok").and_then(Value::as_bool) != Some(true) {
        let code = value
            .pointer("/error/code")
            .and_then(Value::as_str)
            .unwrap_or("link_unavailable")
            .to_string();
        let message = value
            .pointer("/error/message")
            .and_then(Value::as_str)
            .unwrap_or("ingest 控制面拒绝请求")
            .to_string();
        return Err(ControlError::Remote { code, message });
    }
    Ok(value.get("result").cloned().unwrap_or(Value::Null))
}
