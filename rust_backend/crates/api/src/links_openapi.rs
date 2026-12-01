//! links OpenAPI 校验与 JSON 辅助（不依赖 ingest）。

use chrono::{DateTime, Utc};
use serde_json::{Map, Value};

const SERIAL_BAUD_RATES: [u64; 13] = [
    300, 600, 1200, 2400, 4800, 9600, 14400, 19200, 38400, 57600, 115200, 230400, 460800,
];

const SERIAL_ALLOWED_KEYS: &[&str] = &[
    "transport",
    "endpoint",
    "baud_rate",
    "data_bits",
    "parity",
    "stop_bits",
    "flow_control",
    "device_id",
    "profile",
    "encoding",
    "manual_rate_hz",
    "auto_reconnect",
];

const WAVE_PROFILES: &[&str] = &["flutter_ceju_current_v1", "ceju_abc_extension_v1", "light_legacy_v1"];
const LINK_ENCODINGS: &[&str] = &[
    "by_packet_type",
    "i16_be_single",
    "u16_be_single",
    "packed12_abc",
    "i16_le_abc",
];

const TCP_ALLOWED_KEYS: &[&str] = &[
    "transport",
    "host",
    "port",
    "device_id",
    "profile",
    "encoding",
    "manual_rate_hz",
    "auto_reconnect",
];

pub fn ms_to_rfc3339(ms: i64) -> String {
    let secs = ms / 1000;
    let nanos = ((ms % 1000).max(0) as u32) * 1_000_000;
    DateTime::<Utc>::from_timestamp(secs, nanos)
        .map(|dt| dt.to_rfc3339())
        .unwrap_or_else(|| Utc::now().to_rfc3339())
}

pub fn phase_from_query(raw: &str) -> Option<()> {
    match raw {
        "configured" | "opening" | "transport_open" | "closing" | "disconnected" | "fault" => {
            Some(())
        }
        _ => None,
    }
}

pub fn validate_link_config_openapi(body: &Map<String, Value>) -> Result<(), &'static str> {
    let transport = body.get("transport").and_then(Value::as_str).ok_or("transport 缺失")?;
    match transport {
        "serial" => validate_serial_link_config(body),
        "tcp" => validate_tcp_link_config(body),
        _ => Err("transport 无效"),
    }
}

fn validate_serial_link_config(body: &Map<String, Value>) -> Result<(), &'static str> {
    deny_unknown_keys(body, SERIAL_ALLOWED_KEYS)?;
    if body.contains_key("host") || body.contains_key("port") {
        return Err("串口配置不能含 host/port");
    }
    let endpoint = required_nonempty_str(body, "endpoint")?;
    if endpoint.is_empty() {
        return Err("缺少字符串字段");
    }
    let device_id = required_nonempty_str(body, "device_id")?;
    if device_id.len() > 64 {
        return Err("device_id 过长");
    }
    validate_profile_and_encoding(body)?;
    validate_manual_rate_hz(body)?;
    body.get("auto_reconnect")
        .and_then(Value::as_bool)
        .ok_or("auto_reconnect 必须显式给出")?;
    let baud = optional_u64_in_set(body, "baud_rate", 115_200, &SERIAL_BAUD_RATES)?;
    if !SERIAL_BAUD_RATES.contains(&baud) {
        return Err("baud_rate 无效");
    }
    let data_bits = optional_u64_in_set(body, "data_bits", 8, &[5, 6, 7, 8])?;
    if ![5, 6, 7, 8].contains(&data_bits) {
        return Err("data_bits 无效");
    }
    let stop_bits = optional_u64_in_set(body, "stop_bits", 1, &[1, 2])?;
    if stop_bits != 1 && stop_bits != 2 {
        return Err("stop_bits 无效");
    }
    let parity = optional_str_enum(body, "parity", "none", &["none", "odd", "even", "mark", "space"])?;
    if !["none", "odd", "even", "mark", "space"].contains(&parity.as_str()) {
        return Err("parity 无效");
    }
    let flow = optional_str_enum(
        body,
        "flow_control",
        "none",
        &["none", "xon_xoff", "rts_cts", "dtr_dsr"],
    )?;
    if !["none", "xon_xoff", "rts_cts", "dtr_dsr"].contains(&flow.as_str()) {
        return Err("flow_control 无效");
    }
    let _ = (baud, data_bits, stop_bits, parity, flow);
    Ok(())
}

fn validate_tcp_link_config(body: &Map<String, Value>) -> Result<(), &'static str> {
    deny_unknown_keys(body, TCP_ALLOWED_KEYS)?;
    for key in ["endpoint", "baud_rate", "data_bits", "parity", "stop_bits", "flow_control"] {
        if body.contains_key(key) {
            return Err("tcp 不接受串口字段");
        }
    }
    let host = required_nonempty_str(body, "host")?;
    if host.is_empty() {
        return Err("缺少字符串字段");
    }
    let device_id = required_nonempty_str(body, "device_id")?;
    if device_id.len() > 64 {
        return Err("device_id 过长");
    }
    validate_profile_and_encoding(body)?;
    validate_manual_rate_hz(body)?;
    body.get("auto_reconnect")
        .and_then(Value::as_bool)
        .ok_or("auto_reconnect 必须显式给出")?;
    let port = body
        .get("port")
        .and_then(Value::as_u64)
        .ok_or("port 缺失")?;
    if !(1..=65535).contains(&port) {
        return Err("port 越界");
    }
    Ok(())
}

fn validate_profile_and_encoding(body: &Map<String, Value>) -> Result<(), &'static str> {
    let profile = required_str(body, "profile")?;
    if !WAVE_PROFILES.contains(&profile.as_str()) {
        return Err("profile 无效");
    }
    let encoding = required_str(body, "encoding")?;
    if !LINK_ENCODINGS.contains(&encoding.as_str()) {
        return Err("encoding 无效");
    }
    Ok(())
}

fn deny_unknown_keys(body: &Map<String, Value>, allowed: &[&str]) -> Result<(), &'static str> {
    for key in body.keys() {
        if !allowed.iter().any(|item| *item == key.as_str()) {
            return Err("未知字段");
        }
    }
    Ok(())
}

fn validate_manual_rate_hz(body: &Map<String, Value>) -> Result<(), &'static str> {
    match body.get("manual_rate_hz") {
        Some(Value::Null) => Ok(()),
        Some(Value::Number(number)) => {
            let Some(rate) = number.as_f64() else {
                return Err("manual_rate_hz 无效");
            };
            if rate <= 0.0 {
                return Err("manual_rate_hz 无效");
            }
            Ok(())
        }
        None => Err("manual_rate_hz 缺失"),
        _ => Err("manual_rate_hz 无效"),
    }
}

fn optional_u64_in_set(
    body: &Map<String, Value>,
    key: &str,
    default: u64,
    allowed: &[u64],
) -> Result<u64, &'static str> {
    match body.get(key) {
        None => Ok(default),
        Some(value) => {
            let Some(raw) = value.as_u64() else {
                return Err("字段类型无效");
            };
            if !allowed.contains(&raw) {
                return Err("字段越界");
            }
            Ok(raw)
        }
    }
}

fn optional_str_enum(
    body: &Map<String, Value>,
    key: &str,
    default: &str,
    allowed: &[&str],
) -> Result<String, &'static str> {
    match body.get(key) {
        None => Ok(default.to_string()),
        Some(value) => {
            let Some(raw) = value.as_str() else {
                return Err("字段类型无效");
            };
            if !allowed.contains(&raw) {
                return Err("字段越界");
            }
            Ok(raw.to_string())
        }
    }
}

fn required_str(map: &Map<String, Value>, key: &str) -> Result<String, &'static str> {
    map.get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or("缺少字符串字段")
}

fn required_nonempty_str(map: &Map<String, Value>, key: &str) -> Result<String, &'static str> {
    required_str(map, key).and_then(|value| {
        if value.is_empty() {
            Err("缺少字符串字段")
        } else {
            Ok(value)
        }
    })
}
