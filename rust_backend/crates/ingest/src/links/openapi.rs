//! 链路与命令的 OpenAPI JSON 形状，供控制面与 HTTP API 共用。

use chrono::{DateTime, Utc};
use serde_json::{json, Map, Value};

use crate::links::host::ControlLinkView;
use crate::links::model::{
    LinkConfig, LinkPhase, LinkTransport, ReconnectState, SERIAL_BAUD_RATES,
};
use crate::links::ports::{LinkPort, PortSource};
use crate::profile_name;

pub fn ms_to_rfc3339(ms: i64) -> String {
    let secs = ms / 1000;
    let nanos = ((ms % 1000).max(0) as u32) * 1_000_000;
    DateTime::<Utc>::from_timestamp(secs, nanos)
        .map(|dt| dt.to_rfc3339())
        .unwrap_or_else(|| Utc::now().to_rfc3339())
}

pub fn link_config_json(config: &LinkConfig) -> Value {
    match config.transport {
        LinkTransport::Serial => json!({
            "transport": "serial",
            "endpoint": config.endpoint,
            "baud_rate": config.baud_rate,
            "data_bits": config.data_bits,
            "parity": config.parity,
            "stop_bits": config.stop_bits,
            "flow_control": config.flow_control,
            "device_id": config.device_id,
            "profile": config.profile,
            "encoding": config.encoding,
            "manual_rate_hz": config.manual_rate_hz,
            "auto_reconnect": config.auto_reconnect,
        }),
        LinkTransport::Tcp => {
            let (host, port) = split_host_port(&config.endpoint);
            json!({
                "transport": "tcp",
                "host": host,
                "port": port,
                "device_id": config.device_id,
                "profile": config.profile,
                "encoding": config.encoding,
                "manual_rate_hz": config.manual_rate_hz,
                "auto_reconnect": config.auto_reconnect,
            })
        }
    }
}

pub fn link_view_json(
    view: &ControlLinkView,
    config: &LinkConfig,
    wall_anchor_ms: Option<i64>,
) -> Value {
    let snap = &view.snapshot;
    let wall = |mono_ms: i64| -> Option<String> {
        wall_anchor_ms
            .map(|anchor| ms_to_rfc3339(anchor.saturating_add(mono_ms)))
    };
    let wall_opt = |mono_ms: Option<i64>| -> Option<String> {
        mono_ms.and_then(wall)
    };
    json!({
        "link_id": snap.link_id,
        "config": link_config_json(config),
        "phase": snap.phase.as_str(),
        "device_online": snap.device_online,
        "device_online_evidence": snap.device_online_evidence,
        "protocol_confirmed": snap.protocol_confirmed,
        "protocol_evidence": snap.protocol_evidence,
        "reconnect": reconnect_json(snap.reconnect),
        "last_error": snap.last_error,
        "configured_at": wall(snap.configured_at_ms),
        "phase_changed_at": wall_opt(snap.phase_changed_at_ms),
        "last_error_at": wall_opt(snap.last_error_at_ms),
        "close_accepted_at": wall_opt(snap.close_accepted_at_ms),
        "transport_closed_at": wall_opt(snap.transport_closed_at_ms),
        "resources_released_at": wall_opt(snap.resources_released_at_ms),
    })
}

fn reconnect_json(state: Option<ReconnectState>) -> Value {
    match state {
        Some(ReconnectState::Idle) => json!("idle"),
        Some(ReconnectState::Scheduled) => json!("scheduled"),
        Some(ReconnectState::BackingOff) => json!("backing_off"),
        None => Value::Null,
    }
}

pub fn port_json(port: &LinkPort, held_by_ingest: bool) -> Value {
    json!({
        "name": port.name,
        "description": port.description,
        "source": match port.source {
            PortSource::System => "system",
            PortSource::WindowsSerialcomm => "windows_serialcomm",
            PortSource::Manual => "manual",
        },
        "available": port.available,
        "held_by_ingest": held_by_ingest,
    })
}

pub fn default_link_config_serial(endpoint: &str, device_id: &str) -> LinkConfig {
    LinkConfig {
        profile: profile_name().to_string(),
        encoding: "by_packet_type".into(),
        manual_rate_hz: None,
        data_bits: 8,
        parity: "none".into(),
        stop_bits: 1,
        flow_control: "none".into(),
        ..LinkConfig::serial("", endpoint, device_id)
    }
}

pub fn link_config_from_openapi(body: &Map<String, Value>) -> Result<LinkConfig, &'static str> {
    let transport = body.get("transport").and_then(Value::as_str).ok_or("transport 缺失")?;
    match transport {
        "serial" => link_config_serial_from_openapi(body),
        "tcp" => link_config_tcp_from_openapi(body),
        _ => Err("transport 无效"),
    }
}

const WAVE_PROFILES: &[&str] = &["flutter_ceju_current_v1", "ceju_abc_extension_v1", "light_legacy_v1"];
const LINK_ENCODINGS: &[&str] = &[
    "by_packet_type",
    "i16_be_single",
    "u16_be_single",
    "packed12_abc",
    "i16_le_abc",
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

fn link_config_serial_from_openapi(body: &Map<String, Value>) -> Result<LinkConfig, &'static str> {
    deny_unknown_keys(body, SERIAL_ALLOWED_KEYS)?;
    if body.contains_key("host") || body.contains_key("port") {
        return Err("串口配置不能含 host/port");
    }
    let endpoint = required_str(body, "endpoint")?;
    let device_id = required_str(body, "device_id")?;
    if device_id.len() > 64 {
        return Err("device_id 过长");
    }
    let profile = parse_profile(body)?;
    let encoding = parse_encoding(body)?;
    let manual_rate_hz = parse_manual_rate_hz(body)?;
    let auto_reconnect = body
        .get("auto_reconnect")
        .and_then(Value::as_bool)
        .ok_or("auto_reconnect 必须显式给出")?;
    let baud_rate = parse_baud_rate(body)?;
    let data_bits = parse_data_bits(body)?;
    let stop_bits = parse_stop_bits(body)?;
    let parity = parse_parity(body)?;
    let flow_control = parse_flow_control(body)?;
    Ok(LinkConfig {
        transport: LinkTransport::Serial,
        endpoint,
        baud_rate,
        device_id,
        profile,
        encoding,
        manual_rate_hz,
        auto_reconnect,
        data_bits,
        parity,
        stop_bits,
        flow_control,
        link_id: String::new(),
    })
}

fn link_config_tcp_from_openapi(body: &Map<String, Value>) -> Result<LinkConfig, &'static str> {
    deny_unknown_keys(body, TCP_ALLOWED_KEYS)?;
    for key in ["endpoint", "baud_rate", "data_bits", "parity", "stop_bits", "flow_control"] {
        if body.contains_key(key) {
            return Err("tcp 不接受串口字段");
        }
    }
    let host = required_str(body, "host")?;
    let device_id = required_str(body, "device_id")?;
    if device_id.len() > 64 {
        return Err("device_id 过长");
    }
    let profile = parse_profile(body)?;
    let encoding = parse_encoding(body)?;
    let manual_rate_hz = parse_manual_rate_hz(body)?;
    let auto_reconnect = body
        .get("auto_reconnect")
        .and_then(Value::as_bool)
        .ok_or("auto_reconnect 必须显式给出")?;
    let port = body
        .get("port")
        .and_then(Value::as_u64)
        .ok_or("port 缺失")?;
    if !(1..=65535).contains(&port) {
        return Err("port 越界");
    }
    Ok(LinkConfig {
        transport: LinkTransport::Tcp,
        endpoint: format!("{host}:{port}"),
        device_id,
        profile,
        encoding,
        manual_rate_hz,
        auto_reconnect,
        ..LinkConfig::tcp("", "", "")
    })
}

fn deny_unknown_keys(body: &Map<String, Value>, allowed: &[&str]) -> Result<(), &'static str> {
    for key in body.keys() {
        if !allowed.iter().any(|item| *item == key.as_str()) {
            return Err("未知字段");
        }
    }
    Ok(())
}

fn parse_manual_rate_hz(body: &Map<String, Value>) -> Result<Option<f64>, &'static str> {
    match body.get("manual_rate_hz") {
        Some(Value::Null) => Ok(None),
        Some(Value::Number(number)) => {
            let Some(rate) = number.as_f64() else {
                return Err("manual_rate_hz 无效");
            };
            if rate <= 0.0 {
                return Err("manual_rate_hz 无效");
            }
            Ok(Some(rate))
        }
        None => Err("manual_rate_hz 缺失"),
        _ => Err("manual_rate_hz 无效"),
    }
}

fn parse_baud_rate(body: &Map<String, Value>) -> Result<u32, &'static str> {
    let raw = match body.get("baud_rate") {
        None => 115_200,
        Some(value) => value.as_u64().ok_or("baud_rate 无效")?,
    };
    let baud = u32::try_from(raw).map_err(|_| "baud_rate 无效")?;
    if !SERIAL_BAUD_RATES.contains(&baud) {
        return Err("baud_rate 无效");
    }
    Ok(baud)
}

fn parse_data_bits(body: &Map<String, Value>) -> Result<u8, &'static str> {
    let raw = match body.get("data_bits") {
        None => 8,
        Some(value) => value.as_u64().ok_or("data_bits 无效")?,
    };
    if ![5, 6, 7, 8].contains(&raw) {
        return Err("data_bits 无效");
    }
    u8::try_from(raw).map_err(|_| "data_bits 无效")
}

fn parse_stop_bits(body: &Map<String, Value>) -> Result<u8, &'static str> {
    let raw = match body.get("stop_bits") {
        None => 1,
        Some(value) => value.as_u64().ok_or("stop_bits 无效")?,
    };
    if raw != 1 && raw != 2 {
        return Err("stop_bits 无效");
    }
    u8::try_from(raw).map_err(|_| "stop_bits 无效")
}

fn parse_parity(body: &Map<String, Value>) -> Result<String, &'static str> {
    let value = match body.get("parity") {
        None => "none",
        Some(value) => value.as_str().ok_or("parity 无效")?,
    };
    if !["none", "odd", "even", "mark", "space"].contains(&value) {
        return Err("parity 无效");
    }
    Ok(value.into())
}

fn parse_flow_control(body: &Map<String, Value>) -> Result<String, &'static str> {
    let value = match body.get("flow_control") {
        None => "none",
        Some(value) => value.as_str().ok_or("flow_control 无效")?,
    };
    if !["none", "xon_xoff", "rts_cts", "dtr_dsr"].contains(&value) {
        return Err("flow_control 无效");
    }
    Ok(value.into())
}

fn parse_profile(body: &Map<String, Value>) -> Result<String, &'static str> {
    let profile = required_str(body, "profile")?;
    if !WAVE_PROFILES.contains(&profile.as_str()) {
        return Err("profile 无效");
    }
    Ok(profile)
}

fn parse_encoding(body: &Map<String, Value>) -> Result<String, &'static str> {
    let encoding = required_str(body, "encoding")?;
    if !LINK_ENCODINGS.contains(&encoding.as_str()) {
        return Err("encoding 无效");
    }
    Ok(encoding)
}

fn required_str(map: &Map<String, Value>, key: &str) -> Result<String, &'static str> {
    map.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .ok_or("缺少字符串字段")
}

fn split_host_port(endpoint: &str) -> (String, u16) {
    if let Some((host, port)) = endpoint.rsplit_once(':') {
        if let Ok(parsed) = port.parse::<u16>() {
            return (host.to_string(), parsed);
        }
    }
    (endpoint.to_string(), 0)
}

pub fn phase_from_query(raw: &str) -> Option<LinkPhase> {
    match raw {
        "configured" => Some(LinkPhase::Configured),
        "opening" => Some(LinkPhase::Opening),
        "transport_open" => Some(LinkPhase::TransportOpen),
        "closing" => Some(LinkPhase::Closing),
        "disconnected" => Some(LinkPhase::Disconnected),
        "fault" => Some(LinkPhase::Fault),
        _ => None,
    }
}
