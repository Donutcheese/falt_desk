//! 采集端把「已落盘」的完整波形登记到平台：`save_raw` 成功后经
//! `POST /api/v1/internal/waves`（只认 `X-Gateway-Token`）交给 API 入库。
//!
//! 约定：
//! - 网络失败不删除已落盘的 `{digest}.samples`，调用方记录失败即可；
//! - 重试以设备、类型、时标、编码和样点摘要组成的身份保证幂等，不合并不同端点或不同事件；
//! - 未配置令牌时不伪造成功，`WaveUploadConfig::resolve` 返回 `None` 表示上传未启用。

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::json;
use sha2::{Digest, Sha256};

pub const DEFAULT_API_URL: &str = "http://127.0.0.1:18443";
pub const ENV_API_URL: &str = "FAULT_PLATFORM_API_URL";
/// 开发静态令牌（生产禁用；安装器明确禁止设置该变量）。
pub const ENV_GATEWAY_TOKEN: &str = "GATEWAY_API_TOKEN";
pub const ENV_GATEWAY_TOKEN_PATH: &str = "GATEWAY_TOKEN_PATH";
pub const GATEWAY_TOKEN_FILE: &str = "gateway.token";
const UPLOAD_PATH: &str = "/api/v1/internal/waves";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const IO_TIMEOUT: Duration = Duration::from_secs(15);
const ATTEMPTS: usize = 4;
const RETRY_BACKOFF: Duration = Duration::from_millis(200);
/// 服务端过载时给出的 `retry_after_ms` 上限；超过按上限等，避免被异常响应拖住。
const MAX_RETRY_AFTER_MS: u64 = 10_000;

/// 上传配置。只有解析到非空令牌才构造，未配置时整个上传链路关闭。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaveUploadConfig {
    api_url: String,
    gateway_token: String,
}

/// CLI / 测试显式覆盖；缺省时按与 API 相同的规则回退到环境变量与令牌文件。
#[derive(Debug, Clone, Copy, Default)]
pub struct WaveUploadOverrides<'a> {
    pub api_url: Option<&'a str>,
    pub gateway_token: Option<&'a str>,
    pub gateway_token_file: Option<&'a Path>,
}

impl WaveUploadConfig {
    /// 解析配置：无令牌返回 `Ok(None)`（上传未启用），地址非法返回 `Err`。
    pub fn resolve(overrides: WaveUploadOverrides<'_>) -> Result<Option<Self>, UploadError> {
        let api_url = overrides
            .api_url
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .or_else(|| {
                std::env::var(ENV_API_URL)
                    .ok()
                    .map(|value| value.trim().to_string())
                    .filter(|value| !value.is_empty())
            })
            .unwrap_or_else(|| DEFAULT_API_URL.to_string());
        parse_api_url(&api_url)?;

        let explicit_token = overrides
            .gateway_token
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string);
        let token = match explicit_token {
            Some(token) => Some(token),
            None => token_from_sources(overrides.gateway_token_file)?,
        };
        match token {
            Some(gateway_token) => Ok(Some(Self {
                api_url,
                gateway_token,
            })),
            None => Ok(None),
        }
    }

    pub fn api_url(&self) -> &str {
        &self.api_url
    }

    pub fn gateway_token(&self) -> &str {
        &self.gateway_token
    }

    /// 登记一条已完成波形。成功返回 API 侧波形标识；失败包含最后一次错误。
    pub fn register(&self, wave: &CompletedWave<'_>) -> Result<WaveUploadReceipt, UploadError> {
        let (host, port, prefix) = parse_api_url(&self.api_url)?;
        let path = join_path(&prefix, UPLOAD_PATH);
        let body = json!({
            "device_id": wave.device_id,
            "packet_type": wave.packet_type,
            "encoding": wave.encoding,
            "samples": wave.samples,
            "sample_rate_hz": wave.sample_rate_hz,
            "ratio_u32": wave.ratio_u32,
            "gps_valid": wave.gps_valid,
            "clock_text": wave.clock_text,
            "raw_digest": wave.raw_digest,
            "idempotency_key": wave_idempotency_key(wave),
            "profile": wave.profile,
            // docx 段 237：带上发送时刻，平台据此算出「采集端发送 → 平台可查询」的延迟。
            "sent_at": chrono::Utc::now().to_rfc3339(),
        })
        .to_string();
        let mut last_error = None;
        for attempt in 0..ATTEMPTS {
            // docx 段 231：服务端过载会回 429 + retry_after_ms，这里按它的节奏退避，别硬撞。
            let mut server_delay = None;
            match post_json(&host, port, &path, &self.gateway_token, &body) {
                Ok((status, text)) if (200..300).contains(&status) => {
                    return parse_receipt(&text);
                }
                Ok((status, text)) => {
                    let error = UploadError::Http {
                        status,
                        body: truncate(&text, 512),
                    };
                    if !retriable_status(status) {
                        return Err(error);
                    }
                    server_delay = overload_delay_ms(status, &text);
                    last_error = Some(error);
                }
                Err(error) => last_error = Some(error),
            }
            if attempt + 1 < ATTEMPTS {
                let backoff = RETRY_BACKOFF * (attempt as u32 + 1);
                let delay = server_delay
                    .map(|ms| Duration::from_millis(ms).max(backoff))
                    .unwrap_or(backoff);
                std::thread::sleep(delay);
            }
        }
        Err(last_error.unwrap_or_else(|| UploadError::Transport("未知上传失败".into())))
    }
}

/// 一笔待登记的完整波形。字段来自组包完成的监测帧。
#[derive(Debug, Clone, Copy)]
pub struct CompletedWave<'a> {
    pub device_id: &'a str,
    pub packet_type: u8,
    pub encoding: &'a str,
    pub samples: &'a [i32],
    pub sample_rate_hz: Option<f64>,
    pub ratio_u32: Option<u32>,
    pub gps_valid: bool,
    pub clock_text: Option<&'a str>,
    pub profile: &'a str,
    pub raw_digest: &'a str,
}

/// 样点摘要只描述内容。两端或两次事件可以有完全相同的样点，仍必须各自入库。
fn wave_idempotency_key(wave: &CompletedWave<'_>) -> String {
    let identity = json!([
        wave.device_id, wave.packet_type, wave.encoding, wave.profile,
        wave.clock_text, wave.sample_rate_hz, wave.ratio_u32,
        wave.gps_valid, wave.raw_digest,
    ]);
    hex::encode(Sha256::digest(identity.to_string().as_bytes()))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaveUploadReceipt {
    pub wave_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UploadError {
    Config(String),
    Transport(String),
    Http { status: u16, body: String },
    Parse(String),
}

impl std::fmt::Display for UploadError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Config(message) => write!(formatter, "配置无效: {message}"),
            Self::Transport(message) => write!(formatter, "传输失败: {message}"),
            Self::Http { status, body } => write!(formatter, "接口返回 {status}: {body}"),
            Self::Parse(message) => write!(formatter, "响应无法解析: {message}"),
        }
    }
}

impl std::error::Error for UploadError {}

fn token_from_sources(explicit_file: Option<&Path>) -> Result<Option<String>, UploadError> {
    if let Some(path) = explicit_file {
        return read_token_file(path).map(Some);
    }
    if let Ok(token) = std::env::var(ENV_GATEWAY_TOKEN) {
        let token = token.trim().to_string();
        if !token.is_empty() {
            return Ok(Some(token));
        }
    }
    if let Ok(path) = std::env::var(ENV_GATEWAY_TOKEN_PATH) {
        let path = path.trim().to_string();
        if !path.is_empty() {
            return read_token_file(Path::new(&path)).map(Some);
        }
    }
    let Some(db_path) = std::env::var("FAULT_PLATFORM_DB").ok().map(PathBuf::from) else {
        return Ok(None);
    };
    let token_path = match db_path.parent() {
        Some(parent) => parent.join(GATEWAY_TOKEN_FILE),
        None => PathBuf::from(GATEWAY_TOKEN_FILE),
    };
    if !token_path.is_file() {
        return Ok(None);
    }
    read_token_file(&token_path).map(Some)
}

fn read_token_file(path: &Path) -> Result<String, UploadError> {
    let token = std::fs::read_to_string(path)
        .map_err(|error| UploadError::Config(format!("读取令牌文件失败 {}: {error}", path.display())))?
        .trim()
        .to_string();
    if token.is_empty() {
        return Err(UploadError::Config(format!(
            "令牌文件为空: {}",
            path.display()
        )));
    }
    Ok(token)
}

fn retriable_status(status: u16) -> bool {
    status >= 500 || status == 429
}

/// 解析过载响应里的建议退避时间：优先 `retry_after_ms`（毫秒），没有就返回 `None`。
fn overload_delay_ms(status: u16, body: &str) -> Option<u64> {
    if status != 429 {
        return None;
    }
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    let raw = value.get("retry_after_ms").and_then(serde_json::Value::as_u64)?;
    Some(raw.clamp(1, MAX_RETRY_AFTER_MS))
}

fn truncate(value: &str, limit: usize) -> String {
    if value.chars().count() <= limit {
        return value.to_string();
    }
    value.chars().take(limit).collect()
}

fn parse_receipt(text: &str) -> Result<WaveUploadReceipt, UploadError> {
    let value: serde_json::Value = serde_json::from_str(text)
        .map_err(|error| UploadError::Parse(format!("{error}: {}", truncate(text, 200))))?;
    let wave_id = value
        .get("wave_id")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| UploadError::Parse(format!("缺少 wave_id: {}", truncate(text, 200))))?;
    Ok(WaveUploadReceipt {
        wave_id: wave_id.to_string(),
    })
}

/// 只接受 `http://host[:port][/前缀]`；本模块不实现 TLS。
fn parse_api_url(value: &str) -> Result<(String, u16, String), UploadError> {
    let trimmed = value.trim().trim_end_matches('/');
    let rest = trimmed.strip_prefix("http://").ok_or_else(|| {
        UploadError::Config(format!("API 地址必须以 http:// 开头（不支持 TLS）: {value}"))
    })?;
    let (authority, prefix) = match rest.find('/') {
        Some(index) => (&rest[..index], rest[index..].to_string()),
        None => (rest, String::new()),
    };
    if authority.is_empty() {
        return Err(UploadError::Config(format!("API 地址缺少主机: {value}")));
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) => {
            let port = port
                .parse::<u16>()
                .map_err(|_| UploadError::Config(format!("API 端口无效: {value}")))?;
            (host.to_string(), port)
        }
        None => (authority.to_string(), 80),
    };
    if host.is_empty() {
        return Err(UploadError::Config(format!("API 地址缺少主机: {value}")));
    }
    Ok((host, port, prefix))
}

fn join_path(prefix: &str, path: &str) -> String {
    if prefix.is_empty() {
        return path.to_string();
    }
    format!("{}{}", prefix.trim_end_matches('/'), path)
}

fn resolve_addr(host: &str, port: u16) -> Result<SocketAddr, UploadError> {
    (host, port)
        .to_socket_addrs()
        .map_err(|error| UploadError::Transport(format!("解析 {host}:{port} 失败: {error}")))?
        .next()
        .ok_or_else(|| UploadError::Transport(format!("{host}:{port} 无可用地址")))
}

fn post_json(
    host: &str,
    port: u16,
    path: &str,
    token: &str,
    body: &str,
) -> Result<(u16, String), UploadError> {
    post_json_with_timeout(host, port, path, token, body, IO_TIMEOUT)
}

/// 采集端内部接口通用写入口（docx 段 227 的通讯事件上报复用同一套 HTTP 骨架）。
///
/// 与波形上传不同，这里**不带重试**：事件是时间线，丢了要能立刻看出来；
/// 调用方（上报线程）只记录失败计数，不在驱动循环里等待。
pub fn post_internal_json(
    api_url: &str,
    path: &str,
    token: &str,
    body: &str,
    timeout: Duration,
) -> Result<u16, UploadError> {
    let (host, port, prefix) = parse_api_url(api_url)?;
    let full_path = join_path(&prefix, path);
    let (status, _text) = post_json_with_timeout(&host, port, &full_path, token, body, timeout)?;
    Ok(status)
}

fn post_json_with_timeout(
    host: &str,
    port: u16,
    path: &str,
    token: &str,
    body: &str,
    io_timeout: Duration,
) -> Result<(u16, String), UploadError> {
    let address = resolve_addr(host, port)?;
    let mut stream = TcpStream::connect_timeout(&address, CONNECT_TIMEOUT)
        .map_err(|error| UploadError::Transport(format!("连接 {address} 失败: {error}")))?;
    stream
        .set_read_timeout(Some(io_timeout))
        .map_err(|error| UploadError::Transport(format!("设置读超时失败: {error}")))?;
    stream
        .set_write_timeout(Some(io_timeout))
        .map_err(|error| UploadError::Transport(format!("设置写超时失败: {error}")))?;
    let signature_headers = frame_signature_headers(body);
    let head = format!(
        "POST {path} HTTP/1.1\r\nHost: {host}:{port}\r\nx-gateway-token: {token}\r\ncontent-type: application/json\r\ncontent-length: {}{signature_headers}\r\nconnection: close\r\n\r\n",
        body.len()
    );
    stream
        .write_all(head.as_bytes())
        .and_then(|()| stream.write_all(body.as_bytes()))
        .and_then(|()| stream.flush())
        .map_err(|error| UploadError::Transport(format!("请求写入失败: {error}")))?;
    let mut raw = Vec::new();
    stream
        .read_to_end(&mut raw)
        .map_err(|error| UploadError::Transport(format!("响应读取失败: {error}")))?;
    parse_http_response(&raw)
}

/// docx 段 243「防篡改」：平台配了报文签名密钥时，采集端上报要带时间戳与签名。
///
/// 密钥与平台共用同一个环境变量 `FAULT_PLATFORM_FRAME_SIGNING_KEY`；没配就返回空串，
/// 头里不多出任何字段，保持与历史版本完全一致的请求形状。
/// 签名覆盖「时间戳 + 原始请求体字节」，由 `domain::frame_signature` 统一实现，
/// 避免采集端与平台各写一份 HMAC。
fn frame_signature_headers(body: &str) -> String {
    let signer = match domain::frame_signature::FrameSigner::from_env() {
        Ok(Some(signer)) => signer,
        Ok(None) => return String::new(),
        Err(error) => {
            // 配错了不静默冒签：按未配置处理，平台侧若已开启会给 401，日志里能对上。
            eprintln!("报文签名密钥无效，本次上报不带签名: {error}");
            return String::new();
        }
    };
    let timestamp = domain::frame_signature::now_epoch_seconds();
    signature_headers_for(&signer, timestamp, body)
}

/// 按给定签名器与时间戳拼签名头。抽出来是为了能在测试里直接断言，不依赖进程环境变量。
fn signature_headers_for(
    signer: &domain::frame_signature::FrameSigner,
    timestamp: i64,
    body: &str,
) -> String {
    let signature = signer.sign(timestamp, body.as_bytes());
    format!("x-frame-timestamp: {timestamp}\r\nx-frame-signature: {signature}\r\n")
}

fn parse_http_response(raw: &[u8]) -> Result<(u16, String), UploadError> {
    let split = raw
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .ok_or_else(|| UploadError::Transport("响应缺少头部结束符".into()))?;
    let head = String::from_utf8_lossy(&raw[..split]).to_string();
    let body = &raw[split + 4..];
    let mut lines = head.lines();
    let status_line = lines
        .next()
        .ok_or_else(|| UploadError::Transport("响应缺少状态行".into()))?;
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|value| value.parse::<u16>().ok())
        .ok_or_else(|| UploadError::Transport(format!("状态行无法解析: {status_line}")))?;
    let chunked = lines.any(|line| {
        line.to_ascii_lowercase()
            .starts_with("transfer-encoding:")
            && line.to_ascii_lowercase().contains("chunked")
    });
    let text = if chunked {
        decode_chunked(body)
    } else {
        String::from_utf8_lossy(body).to_string()
    };
    Ok((status, text))
}

fn decode_chunked(body: &[u8]) -> String {
    let mut out = Vec::new();
    let mut rest = body;
    loop {
        let Some(line_end) = rest.windows(2).position(|window| window == b"\r\n") else {
            break;
        };
        let size_text = String::from_utf8_lossy(&rest[..line_end]).to_string();
        let size_text = size_text.split(';').next().unwrap_or("").trim().to_string();
        let Ok(size) = usize::from_str_radix(&size_text, 16) else {
            break;
        };
        rest = &rest[line_end + 2..];
        if size == 0 {
            break;
        }
        if rest.len() < size {
            out.extend_from_slice(rest);
            break;
        }
        out.extend_from_slice(&rest[..size]);
        rest = &rest[(size + 2).min(rest.len())..];
    }
    String::from_utf8_lossy(&out).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_url_accepts_plain_and_prefixed() {
        assert_eq!(
            parse_api_url("http://127.0.0.1:18443").expect("应解析"),
            ("127.0.0.1".to_string(), 18443, String::new())
        );
        assert_eq!(
            parse_api_url("http://api.local:9000/平台/").expect("应解析"),
            ("api.local".to_string(), 9000, "/平台".to_string())
        );
    }

    #[test]
    fn api_url_rejects_tls_and_bad_port() {
        assert!(matches!(
            parse_api_url("https://127.0.0.1:18443"),
            Err(UploadError::Config(_))
        ));
        assert!(matches!(
            parse_api_url("http://127.0.0.1:not-a-port"),
            Err(UploadError::Config(_))
        ));
    }

    #[test]
    fn http_response_parses_content_length_body() {
        let raw = b"HTTP/1.1 201 Created\r\ncontent-type: application/json\r\ncontent-length: 18\r\n\r\n{\"wave_id\":\"w-01\"}";
        let (status, body) = parse_http_response(raw).expect("应解析");
        assert_eq!(status, 201);
        assert_eq!(body, "{\"wave_id\":\"w-01\"}");
    }

    #[test]
    fn http_response_decodes_chunked_body() {
        let raw = b"HTTP/1.1 201 Created\r\ntransfer-encoding: chunked\r\n\r\n12\r\n{\"wave_id\":\"w-02\"}\r\n0\r\n\r\n";
        let (status, body) = parse_http_response(raw).expect("应解析");
        assert_eq!(status, 201);
        assert_eq!(body, "{\"wave_id\":\"w-02\"}");
    }

    #[test]
    fn receipt_requires_wave_id() {
        assert!(parse_receipt("{\"wave_id\":\"w-1\"}").is_ok());
        assert!(matches!(
            parse_receipt("{\"id\":\"w-1\"}"),
            Err(UploadError::Parse(_))
        ));
    }

    #[test]
    fn overload_delay_follows_server_hint_and_caps() {
        let body = r#"{"code":"overload_rejected","retry_after_ms":1200}"#;
        assert_eq!(overload_delay_ms(429, body), Some(1200));
        // 非 429 不看退避提示，避免 500 也按毫秒退避。
        assert_eq!(overload_delay_ms(500, body), None);
        // 缺字段或非法 JSON 返回 None，回落到本地退避。
        assert_eq!(overload_delay_ms(429, "{}"), None);
        assert_eq!(overload_delay_ms(429, "busy"), None);
        // 异常大的提示被压到上限。
        let huge = r#"{"retry_after_ms":99999999}"#;
        assert_eq!(overload_delay_ms(429, huge), Some(MAX_RETRY_AFTER_MS));
    }

    #[test]
    fn signature_headers_carry_timestamp_and_verifiable_hmac() {
        let signer = domain::frame_signature::FrameSigner::from_key("0123456789abcdef0123456789abcdef")
            .expect("密钥应合法");
        let body = r#"{"device_id":"dev-a","samples":[1,2,3,4]}"#;
        let headers = signature_headers_for(&signer, 1_700_000_000, body);

        // 头形状固定为「时间戳一行 + 签名一行」，行尾是 CRLF，能直接拼进 HTTP 头。
        assert_eq!(headers.lines().count(), 2, "{headers}");
        assert!(
            headers.starts_with("x-frame-timestamp: 1700000000\r\n"),
            "{headers}"
        );
        let signature_line = headers
            .lines()
            .find(|line| line.starts_with("x-frame-signature: "))
            .expect("应带签名头");
        let signature = signature_line.trim_start_matches("x-frame-signature: ");
        assert!(signature.starts_with("sha256="), "{signature}");
        assert_eq!(signature.len(), "sha256=".len() + 64);
        // 采出来的头给平台侧校验必须通过——证明两端算法一致，不是各算一套。
        assert!(signer
            .verify(Some("1700000000"), Some(signature), body.as_bytes(), 1_700_000_010)
            .is_ok());
        // 请求体被改一个字就过不去。
        assert!(signer
            .verify(
                Some("1700000000"),
                Some(signature),
                b"{\"device_id\":\"dev-b\"}",
                1_700_000_010
            )
            .is_err());
    }

    #[test]
    fn signature_headers_are_empty_without_configured_key() {
        // 没配密钥时请求形状与历史版本完全一致：头里不能多出签名与时间戳。
        assert!(std::env::var(domain::frame_signature::FRAME_SIGNATURE_ENV).is_err());
        assert_eq!(frame_signature_headers("{}"), "");
    }
}
