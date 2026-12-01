//! docx 段 72/73「短信通知 / APP 推送」的 HTTP 渠道实现。
//!
//! 现场交付物是「短信平台的 HTTP 接口」和「移动推送的 HTTP 网关」，两者本质一样：
//! 把固定字段 POST 到一个 `http://host:port/path`，返回 2xx 即视为投递成功。
//! 本模块只做这一件事，不引入 TLS/HTTP 客户端依赖（与 `push_outbox` 的 HTTP 外发同源）。
//!
//! 设计口径（与邮件渠道一致）：
//! - **没配置就不投递**：缺哪个环境变量逐项列出来，入队直接 422 `channel_unavailable`；
//! - **不伪造结果**：HTTP 非 2xx 就把服务器原文写进 `last_error`，交给 outbox 的重试/死信逻辑；
//! - **模板可改**：短信平台的字段名各家不同，用 `FAULT_PLATFORM_SMS_BODY` 给一个带占位符的模板，
//!   占位符的值会被 URL 编码后替换，避免现场只能改代码。

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use serde_json::Value;

/// 短信网关地址（`http://host[:port]/path`）。
pub const SMS_ENV_URL: &str = "FAULT_PLATFORM_SMS_URL";
/// 短信平台账号。
pub const SMS_ENV_USER: &str = "FAULT_PLATFORM_SMS_USER";
/// 短信平台口令/密钥。
pub const SMS_ENV_PASSWORD: &str = "FAULT_PLATFORM_SMS_PASSWORD";
/// 短信签名（运营商报备的签名，多数平台必填）。
pub const SMS_ENV_SIGN: &str = "FAULT_PLATFORM_SMS_SIGN";
/// 短信模板编号（模板报备后由平台给出）。
pub const SMS_ENV_TEMPLATE: &str = "FAULT_PLATFORM_SMS_TEMPLATE";
/// 默认接收人（多个用 `;` 或 `,` 分隔）。
pub const SMS_ENV_TO: &str = "FAULT_PLATFORM_SMS_TO";
/// 短信请求超时（毫秒）。
pub const SMS_ENV_TIMEOUT_MS: &str = "FAULT_PLATFORM_SMS_TIMEOUT_MS";
/// 短信表单体模板；占位符 `${mobile}` `${content}` `${user}` `${password}` `${sign}` `${template}`。
pub const SMS_ENV_BODY: &str = "FAULT_PLATFORM_SMS_BODY";

/// APP 推送网关地址（`http://host[:port]/path`）。
pub const APP_ENV_URL: &str = "FAULT_PLATFORM_APP_PUSH_URL";
/// APP 推送网关令牌（可选，配了就带 `Authorization: Bearer <token>`）。
pub const APP_ENV_TOKEN: &str = "FAULT_PLATFORM_APP_PUSH_TOKEN";
/// APP 推送超时（毫秒）。
pub const APP_ENV_TIMEOUT_MS: &str = "FAULT_PLATFORM_APP_PUSH_TIMEOUT_MS";

pub const CHANNEL_SMS: &str = "sms";
pub const CHANNEL_APP: &str = "app";

/// 短信渠道口径：说清楚「怎么发」「凭什么算成功」「没配怎么办」。
pub const SMS_CALIBER: &str = "短信渠道把告警投递到短信平台的 HTTP 接口：POST application/x-www-form-urlencoded，\
字段按 FAULT_PLATFORM_SMS_BODY 模板拼（默认 mobile/content/user/password/sign/template），\
返回 2xx 才算投递成功、非 2xx 原文写进 last_error 交给重试与死信；未配置网关时不投递、入队返回 422 channel_unavailable。";

/// APP 渠道口径：本平台交付不含移动客户端，只对接现场已有的推送网关。
pub const APP_CALIBER: &str = "APP 渠道把告警投递到现场已有推送网关的 HTTP 接口：POST application/json，\
请求体 {title, body, targets}，配置令牌时带 Authorization: Bearer；返回 2xx 才算投递成功。\
本平台不含移动客户端与证书，未配置网关时不投递、入队返回 422 channel_unavailable。";

const DEFAULT_TIMEOUT_MS: u64 = 5000;
const MAX_TARGETS: usize = 64;
const DEFAULT_SMS_BODY: &str =
    "mobile=${mobile}&content=${content}&user=${user}&password=${password}&sign=${sign}&template=${template}";
pub const DEFAULT_APP_TITLE: &str = "【行波故障测距】告警通知";

/// 渠道配置状态：配好了给结构体，没配好给「缺什么 + 为什么」。
#[derive(Debug, Clone)]
pub enum ChannelStatus<C> {
    Configured(C),
    Unconfigured {
        missing: Vec<String>,
        reason: String,
    },
}

impl<C> ChannelStatus<C> {
    pub fn configured(&self) -> bool {
        matches!(self, Self::Configured(_))
    }

    pub fn config(&self) -> Option<&C> {
        match self {
            Self::Configured(config) => Some(config),
            Self::Unconfigured { .. } => None,
        }
    }

    pub fn missing_config(&self) -> &[String] {
        match self {
            Self::Configured(_) => &[],
            Self::Unconfigured { missing, .. } => missing,
        }
    }

    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Configured(_) => None,
            Self::Unconfigured { reason, .. } => Some(reason),
        }
    }
}

/// 解析后的 HTTP 端点。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    pub host: String,
    pub port: u16,
    pub path: String,
}

impl Endpoint {
    /// 只接受 `http://`；没有 TLS 依赖就直说，不假装支持 https。
    pub fn parse(url: &str) -> Result<Self, String> {
        let trimmed = url.trim();
        let rest = match trimmed.strip_prefix("http://") {
            Some(rest) => rest,
            None if trimmed.starts_with("https://") => {
                return Err("暂不支持 https 网关（本平台无 TLS 依赖），请改成 http:// 或由前置代理终结 TLS".to_string())
            }
            None => return Err(format!("网关地址必须以 http:// 开头：{url}")),
        };
        if rest.is_empty() {
            return Err(format!("网关地址缺少主机：{url}"));
        }
        let (authority, path) = match rest.find('/') {
            Some(index) => (&rest[..index], &rest[index..]),
            None => (rest, "/"),
        };
        let (host, port) = match authority.rsplit_once(':') {
            Some((host, port)) => (
                host.to_string(),
                port.parse::<u16>()
                    .map_err(|_| format!("网关端口无法解析：{authority}"))?,
            ),
            None => (authority.to_string(), 80),
        };
        if host.is_empty() {
            return Err(format!("网关地址缺少主机：{url}"));
        }
        Ok(Self {
            host,
            port,
            path: path.to_string(),
        })
    }

    /// 供健康检查/台账展示，不含任何口令。
    pub fn detail_json(&self) -> Value {
        serde_json::json!({
            "url": format!("http://{}:{}{}", self.host, self.port, self.path),
            "host": self.host,
            "port": self.port,
            "path": self.path,
            "tls": "none",
        })
    }
}

/// 短信渠道配置。
#[derive(Debug, Clone)]
pub struct SmsConfig {
    pub endpoint: Endpoint,
    pub user: Option<String>,
    /// 口令不进日志，也不出现在台账里。
    password: Option<String>,
    pub sign: Option<String>,
    pub template: Option<String>,
    pub default_targets: Vec<String>,
    pub timeout_ms: u64,
    pub body_template: String,
}

impl SmsConfig {
    pub fn new(endpoint: Endpoint) -> Self {
        Self {
            endpoint,
            user: None,
            password: None,
            sign: None,
            template: None,
            default_targets: Vec::new(),
            timeout_ms: DEFAULT_TIMEOUT_MS,
            body_template: DEFAULT_SMS_BODY.to_string(),
        }
    }

    pub fn with_credentials(mut self, user: &str, password: &str) -> Self {
        self.user = Some(user.to_string());
        self.password = Some(password.to_string());
        self
    }

    pub fn with_sign(mut self, sign: &str) -> Self {
        self.sign = Some(sign.to_string());
        self
    }

    pub fn with_template(mut self, template: &str) -> Self {
        self.template = Some(template.to_string());
        self
    }

    pub fn with_default_targets(mut self, targets: Vec<String>) -> Self {
        self.default_targets = targets;
        self
    }

    pub fn detail_json(&self) -> Value {
        serde_json::json!({
            "url": self.endpoint.detail_json(),
            "auth": self.user.is_some(),
            "sign": self.sign.is_some(),
            "template": self.template.clone(),
            "default_targets": self.default_targets.len(),
            "timeout_ms": self.timeout_ms,
            "caliber": SMS_CALIBER,
        })
    }
}

/// APP 推送渠道配置。
#[derive(Debug, Clone)]
pub struct AppConfig {
    pub endpoint: Endpoint,
    token: Option<String>,
    pub timeout_ms: u64,
}

impl AppConfig {
    pub fn new(endpoint: Endpoint) -> Self {
        Self {
            endpoint,
            token: None,
            timeout_ms: DEFAULT_TIMEOUT_MS,
        }
    }

    pub fn with_token(mut self, token: &str) -> Self {
        self.token = Some(token.to_string());
        self
    }

    pub fn has_token(&self) -> bool {
        self.token.is_some()
    }

    pub fn detail_json(&self) -> Value {
        serde_json::json!({
            "url": self.endpoint.detail_json(),
            "auth": self.has_token(),
            "timeout_ms": self.timeout_ms,
            "caliber": APP_CALIBER,
        })
    }
}

fn pick(get: &impl Fn(&str) -> Option<String>, name: &str) -> Option<String> {
    get(name)
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// 解析短信渠道配置（可注入取值函数，便于测试）。
pub fn sms_status_from_lookup(
    get: impl Fn(&str) -> Option<String>,
) -> ChannelStatus<SmsConfig> {
    let Some(raw_url) = pick(&get, SMS_ENV_URL) else {
        return ChannelStatus::Unconfigured {
            missing: vec![
                SMS_ENV_URL.to_string(),
                SMS_ENV_TO.to_string(),
            ],
            reason: "未配置短信平台 HTTP 网关：现场未提供短信账号与签名报备，不伪造发送结果".to_string(),
        };
    };
    let endpoint = match Endpoint::parse(&raw_url) {
        Ok(endpoint) => endpoint,
        Err(error) => {
            return ChannelStatus::Unconfigured {
                missing: vec![format!("{SMS_ENV_URL}（http:// 开头的网关地址）")],
                reason: error,
            }
        }
    };

    let mut config = SmsConfig::new(endpoint);
    let user = pick(&get, SMS_ENV_USER);
    let password = pick(&get, SMS_ENV_PASSWORD);
    if user.is_some() != password.is_some() {
        return ChannelStatus::Unconfigured {
            missing: vec![format!("{SMS_ENV_USER} 与 {SMS_ENV_PASSWORD}（必须同时给出）")],
            reason: "短信账号与口令必须同时配置".to_string(),
        };
    }
    if let (Some(user), Some(password)) = (user, password) {
        config = config.with_credentials(&user, &password);
    }
    if let Some(sign) = pick(&get, SMS_ENV_SIGN) {
        config = config.with_sign(&sign);
    }
    if let Some(template) = pick(&get, SMS_ENV_TEMPLATE) {
        config = config.with_template(&template);
    }
    if let Some(body) = pick(&get, SMS_ENV_BODY) {
        config.body_template = body;
    }
    config.timeout_ms = pick(&get, SMS_ENV_TIMEOUT_MS)
        .and_then(|raw| raw.parse::<u64>().ok())
        .map_or(DEFAULT_TIMEOUT_MS, |value| value.clamp(200, 60_000));

    match pick(&get, SMS_ENV_TO) {
        Some(raw) => match parse_targets(&raw) {
            Ok(targets) => config.default_targets = targets,
            Err(error) => {
                return ChannelStatus::Unconfigured {
                    missing: vec![format!("{SMS_ENV_TO}（合法手机号列表）")],
                    reason: format!("{SMS_ENV_TO} 无法解析：{error}"),
                }
            }
        },
        None => {
            return ChannelStatus::Unconfigured {
                missing: vec![SMS_ENV_TO.to_string()],
                reason: format!("缺少默认接收人 {SMS_ENV_TO}（也可以入队时逐条指定手机号）"),
            }
        }
    }

    ChannelStatus::Configured(config)
}

/// 解析 APP 推送渠道配置。
pub fn app_status_from_lookup(
    get: impl Fn(&str) -> Option<String>,
) -> ChannelStatus<AppConfig> {
    let Some(raw_url) = pick(&get, APP_ENV_URL) else {
        return ChannelStatus::Unconfigured {
            missing: vec![APP_ENV_URL.to_string()],
            reason: "未配置 APP 推送网关：本平台不含移动客户端与推送证书，不伪造发送结果".to_string(),
        };
    };
    let endpoint = match Endpoint::parse(&raw_url) {
        Ok(endpoint) => endpoint,
        Err(error) => {
            return ChannelStatus::Unconfigured {
                missing: vec![format!("{APP_ENV_URL}（http:// 开头的网关地址）")],
                reason: error,
            }
        }
    };
    let mut config = AppConfig::new(endpoint);
    if let Some(token) = pick(&get, APP_ENV_TOKEN) {
        config = config.with_token(&token);
    }
    config.timeout_ms = pick(&get, APP_ENV_TIMEOUT_MS)
        .and_then(|raw| raw.parse::<u64>().ok())
        .map_or(DEFAULT_TIMEOUT_MS, |value| value.clamp(200, 60_000));
    ChannelStatus::Configured(config)
}

/// 进程环境变量版本。
pub fn sms_status_from_env() -> ChannelStatus<SmsConfig> {
    sms_status_from_lookup(|name| std::env::var(name).ok())
}

pub fn app_status_from_env() -> ChannelStatus<AppConfig> {
    app_status_from_lookup(|name| std::env::var(name).ok())
}

/// 手机号/设备标识列表：`;` 或 `,` 分隔、去重、有上限。
pub fn parse_targets(raw: &str) -> Result<Vec<String>, String> {
    let mut targets: Vec<String> = Vec::new();
    for item in raw.split([';', ',', ' ', '\n']) {
        let value = item.trim();
        if value.is_empty() {
            continue;
        }
        if !targets.iter().any(|existing| existing == value) {
            targets.push(value.to_string());
        }
    }
    if targets.is_empty() {
        return Err("接收人列表为空".to_string());
    }
    if targets.len() > MAX_TARGETS {
        return Err(format!("接收人超过 {MAX_TARGETS} 个"));
    }
    Ok(targets)
}

pub fn looks_like_mobile(value: &str) -> bool {
    let digits = value.strip_prefix('+').unwrap_or(value);
    (5..=20).contains(&digits.len()) && digits.chars().all(|ch| ch.is_ascii_digit())
}

/// 短信请求体：模板占位符替换 + URL 编码。
pub fn build_sms_body(config: &SmsConfig, targets: &[String], content: &str) -> String {
    let mobile = targets.join(",");
    let user = config.user.clone().unwrap_or_default();
    let password = config.password.clone().unwrap_or_default();
    let sign = config.sign.clone().unwrap_or_default();
    let template = config.template.clone().unwrap_or_default();
    let replacements = [
        ("${mobile}", percent_encode(&mobile)),
        ("${content}", percent_encode(content)),
        ("${user}", percent_encode(&user)),
        ("${password}", percent_encode(&password)),
        ("${sign}", percent_encode(&sign)),
        ("${template}", percent_encode(&template)),
    ];
    let mut body = config.body_template.clone();
    for (token, value) in replacements {
        body = body.replace(token, &value);
    }
    body
}

/// 短信 payload：`{"to":"…","content":"…"}` 或纯文本正文（收件人用默认值）。
pub fn parse_sms_payload(payload: &str) -> Result<(Vec<String>, String), String> {
    let trimmed = payload.trim();
    if trimmed.is_empty() {
        return Err("短信内容为空".to_string());
    }
    if !trimmed.starts_with('{') {
        return Ok((Vec::new(), trimmed.to_string()));
    }
    let value: Value = serde_json::from_str(trimmed).map_err(|error| format!("短信 payload 不是合法 JSON：{error}"))?;
    let content = value
        .get("content")
        .or_else(|| value.get("body"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .ok_or_else(|| "短信 payload 缺少 content/body".to_string())?;
    let mut targets: Vec<String> = Vec::new();
    match value.get("to").or_else(|| value.get("phone")) {
        Some(Value::String(raw)) => targets = parse_targets(raw)?,
        Some(Value::Array(items)) => {
            for item in items {
                let Some(raw) = item.as_str() else {
                    return Err("短信 payload 的 to 数组里必须都是字符串".to_string());
                };
                for target in parse_targets(raw)? {
                    if !targets.iter().any(|existing| existing == &target) {
                        targets.push(target);
                    }
                }
            }
            if targets.len() > MAX_TARGETS {
                return Err(format!("接收人超过 {MAX_TARGETS} 个"));
            }
        }
        Some(_) => return Err("短信 payload 的 to 必须是字符串或字符串数组".to_string()),
        None => {}
    }
    for target in &targets {
        if !looks_like_mobile(target) {
            return Err(format!("手机号不合法：{target}"));
        }
    }
    Ok((targets, content.to_string()))
}

/// APP payload：`{"title":"…","body":"…","targets":["…"]}` 或纯文本正文。
pub fn parse_app_payload(payload: &str) -> Result<(String, String, Vec<String>), String> {
    let trimmed = payload.trim();
    if trimmed.is_empty() {
        return Err("推送内容为空".to_string());
    }
    if !trimmed.starts_with('{') {
        return Ok((DEFAULT_APP_TITLE.to_string(), trimmed.to_string(), Vec::new()));
    }
    let value: Value =
        serde_json::from_str(trimmed).map_err(|error| format!("APP 推送 payload 不是合法 JSON：{error}"))?;
    let body = value
        .get("body")
        .or_else(|| value.get("content"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .ok_or_else(|| "APP 推送 payload 缺少 body/content".to_string())?;
    let title = value
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .unwrap_or(DEFAULT_APP_TITLE);
    let targets = match value.get("targets").or_else(|| value.get("to")) {
        Some(Value::String(raw)) => parse_targets(raw)?,
        Some(Value::Array(items)) => {
            let mut list = Vec::new();
            for item in items {
                let Some(raw) = item.as_str() else {
                    return Err("APP 推送 targets 数组里必须都是字符串".to_string());
                };
                for target in parse_targets(raw)? {
                    if !list.iter().any(|existing| existing == &target) {
                        list.push(target);
                    }
                }
            }
            list
        }
        Some(_) => return Err("APP 推送 targets 必须是字符串或字符串数组".to_string()),
        None => Vec::new(),
    };
    Ok((title.to_string(), body.to_string(), targets))
}

/// APP 推送请求体。
pub fn build_app_body(title: &str, body: &str, targets: &[String]) -> String {
    serde_json::json!({
        "title": title,
        "body": body,
        "targets": targets,
    })
    .to_string()
}

fn percent_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        let keep = byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~');
        if keep {
            out.push(*byte as char);
        } else {
            out.push('%');
            out.push_str(&format!("{byte:02X}"));
        }
    }
    out
}

/// 一次 HTTP POST：返回状态码，非 2xx 带服务器原文。
pub fn post_http(
    endpoint: &Endpoint,
    content_type: &str,
    extra_headers: &[(&str, String)],
    body: &str,
    timeout_ms: u64,
) -> Result<u16, String> {
    let timeout = Duration::from_millis(timeout_ms.max(200));
    let address = (endpoint.host.as_str(), endpoint.port)
        .to_socket_addrs()
        .map_err(|error| format!("解析 {}:{} 失败: {error}", endpoint.host, endpoint.port))?
        .next()
        .ok_or_else(|| format!("{}:{} 无可用地址", endpoint.host, endpoint.port))?;
    let mut stream = TcpStream::connect_timeout(&address, timeout)
        .map_err(|error| format!("连接 {address} 失败: {error}"))?;
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|error| format!("设置读超时失败: {error}"))?;
    stream
        .set_write_timeout(Some(timeout))
        .map_err(|error| format!("设置写超时失败: {error}"))?;
    let mut head = format!(
        "POST {} HTTP/1.1\r\nHost: {}:{}\r\ncontent-type: {}\r\ncontent-length: {}\r\nconnection: close\r\n",
        endpoint.path,
        endpoint.host,
        endpoint.port,
        content_type,
        body.len()
    );
    for (name, value) in extra_headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    stream
        .write_all(head.as_bytes())
        .and_then(|()| stream.write_all(body.as_bytes()))
        .and_then(|()| stream.flush())
        .map_err(|error| format!("请求写入失败: {error}"))?;
    let mut raw = Vec::new();
    stream
        .read_to_end(&mut raw)
        .map_err(|error| format!("响应读取失败: {error}"))?;
    let head_end = raw
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .ok_or_else(|| "响应缺少头部结束符".to_string())?;
    let status_line = String::from_utf8_lossy(&raw[..head_end])
        .lines()
        .next()
        .unwrap_or("")
        .to_string();
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|value| value.parse::<u16>().ok())
        .ok_or_else(|| format!("状态行无法解析: {status_line}"))?;
    if (200..300).contains(&status) {
        return Ok(status);
    }
    let reply = String::from_utf8_lossy(&raw[head_end + 4..]).trim().to_string();
    Err(if reply.is_empty() {
        format!("网关返回 HTTP {status}")
    } else {
        format!("网关返回 HTTP {status}：{reply}")
    })
}

/// 投递一条短信。
pub fn deliver_sms_blocking(
    config: &SmsConfig,
    target: &str,
    payload: &str,
) -> Result<String, String> {
    let (payload_targets, content) = parse_sms_payload(payload)?;
    let targets = if !payload_targets.is_empty() {
        payload_targets
    } else if !target.trim().is_empty() {
        parse_targets(target)?
    } else {
        config.default_targets.clone()
    };
    if targets.is_empty() {
        return Err(format!("短信接收人为空：请在 payload 里写 to，或配置 {SMS_ENV_TO}"));
    }
    for item in &targets {
        if !looks_like_mobile(item) {
            return Err(format!("手机号不合法：{item}"));
        }
    }
    let body = build_sms_body(config, &targets, &content);
    let status = post_http(
        &config.endpoint,
        "application/x-www-form-urlencoded",
        &[],
        &body,
        config.timeout_ms,
    )?;
    Ok(format!("短信网关 HTTP {status}（{} 个接收人）", targets.len()))
}

/// 投递一条 APP 推送。
pub fn deliver_app_blocking(
    config: &AppConfig,
    target: &str,
    payload: &str,
) -> Result<String, String> {
    let (title, body, mut targets) = parse_app_payload(payload)?;
    if targets.is_empty() && !target.trim().is_empty() {
        targets = parse_targets(target)?;
    }
    let body = build_app_body(&title, &body, &targets);
    let headers: Vec<(&str, String)> = match &config.token {
        Some(token) => vec![("authorization", format!("Bearer {token}"))],
        None => Vec::new(),
    };
    let status = post_http(
        &config.endpoint,
        "application/json",
        &headers,
        &body,
        config.timeout_ms,
    )?;
    Ok(format!("APP 网关 HTTP {status}（{} 个目标）", targets.len()))
}

/// 异步投递（把阻塞网络操作放到 blocking 线程池）。
pub async fn deliver_sms(config: SmsConfig, target: String, payload: String) -> Result<String, String> {
    match tokio::task::spawn_blocking(move || deliver_sms_blocking(&config, &target, &payload)).await {
        Ok(result) => result,
        Err(error) => Err(format!("短信投递任务失败: {error}")),
    }
}

pub async fn deliver_app(config: AppConfig, target: String, payload: String) -> Result<String, String> {
    match tokio::task::spawn_blocking(move || deliver_app_blocking(&config, &target, &payload)).await {
        Ok(result) => result,
        Err(error) => Err(format!("APP 推送任务失败: {error}")),
    }
}

/// 三个对外通知渠道打包，挂在 `AppState` 上给台账与投递共用。
///
/// `ftp` 走文件上传（docx 段 71），与 `sms`/`app` 的 HTTP 投递是两种传输，但状态/缺项/口径的形状一致。
#[derive(Debug, Clone)]
pub struct Gateways {
    pub sms: ChannelStatus<SmsConfig>,
    pub app: ChannelStatus<AppConfig>,
    pub ftp: ChannelStatus<crate::push_ftp::FtpConfig>,
}

impl Default for Gateways {
    fn default() -> Self {
        Self::from_lookup(|_: &str| None)
    }
}

impl Gateways {
    pub fn from_env() -> Self {
        Self {
            sms: sms_status_from_env(),
            app: app_status_from_env(),
            ftp: crate::push_ftp::ftp_status_from_env(),
        }
    }

    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Self {
        Self {
            sms: sms_status_from_lookup(&get),
            app: app_status_from_lookup(&get),
            ftp: crate::push_ftp::ftp_status_from_lookup(&get),
        }
    }

    /// 台账里的 `sms`/`app` 详情：configured + 缺项 + 原因 + 口径。
    pub fn detail_json(&self) -> Value {
        serde_json::json!({
            "sms": {
                "channel": CHANNEL_SMS,
                "configured": self.sms.configured(),
                "transport": self.sms.config().map(SmsConfig::detail_json),
                "missing_config": self.sms.missing_config(),
                "reason": self.sms.reason(),
                "caliber": SMS_CALIBER,
            },
            "app": {
                "channel": CHANNEL_APP,
                "configured": self.app.configured(),
                "transport": self.app.config().map(AppConfig::detail_json),
                "missing_config": self.app.missing_config(),
                "reason": self.app.reason(),
                "caliber": APP_CALIBER,
            },
            "ftp": {
                "channel": crate::push_ftp::CHANNEL_FTP,
                "configured": self.ftp.configured(),
                "transport": self.ftp.config().map(crate::push_ftp::FtpConfig::detail_json),
                "missing_config": self.ftp.missing_config(),
                "reason": self.ftp.reason(),
                "caliber": crate::push_ftp::FTP_CALIBER,
            },
        })
    }

    /// 按渠道投递；渠道未配置时如实报错（队列会累加尝试次数并最终转死信）。
    pub async fn deliver(&self, channel: &str, target: String, payload: String) -> Result<String, String> {
        match channel {
            CHANNEL_SMS => match self.sms.config() {
                Some(config) => deliver_sms(config.clone(), target, payload).await,
                None => Err(format!(
                    "短信渠道未配置：{}",
                    self.sms.reason().unwrap_or("缺少短信网关配置")
                )),
            },
            CHANNEL_APP => match self.app.config() {
                Some(config) => deliver_app(config.clone(), target, payload).await,
                None => Err(format!(
                    "APP 渠道未配置：{}",
                    self.app.reason().unwrap_or("缺少推送网关配置")
                )),
            },
            crate::push_ftp::CHANNEL_FTP => match self.ftp.config() {
                Some(config) => crate::push_ftp::deliver_ftp(config.clone(), target, payload).await,
                None => Err(format!(
                    "FTP 渠道未配置：{}",
                    self.ftp.reason().unwrap_or("缺少 FTP 服务器配置")
                )),
            },
            other => Err(format!("未知通知渠道 {other}，未投递")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use std::thread;

    fn getter(values: &[(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        let owned: Vec<(String, String)> = values
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
        move |name: &str| {
            owned
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.clone())
        }
    }

    /// 起一个只收一个请求的假网关，返回端口与「请求行 + 头 + 体」。
    fn spawn_fake_gateway(status: u16, reply: &'static str) -> (u16, Arc<Mutex<Vec<String>>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let captured = Arc::new(Mutex::new(Vec::new()));
        let store = captured.clone();
        thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut raw = Vec::new();
                let mut buffer = [0_u8; 4096];
                while let Ok(read) = stream.read(&mut buffer) {
                    if read == 0 {
                        break;
                    }
                    raw.extend_from_slice(&buffer[..read]);
                    if let Some(index) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&raw[..index]).to_string();
                        let length = head
                            .lines()
                            .find_map(|line| {
                                let (name, value) = line.split_once(':')?;
                                if name.eq_ignore_ascii_case("content-length") {
                                    value.trim().parse::<usize>().ok()
                                } else {
                                    None
                                }
                            })
                            .unwrap_or(0);
                        if raw.len() >= index + 4 + length {
                            break;
                        }
                    }
                }
                *store.lock().expect("lock") = String::from_utf8_lossy(&raw)
                    .split("\r\n")
                    .map(str::to_string)
                    .collect();
                let response = format!(
                    "HTTP/1.1 {status} OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
                    reply.len()
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
        });
        (port, captured)
    }

    #[test]
    fn sms_status_lists_missing_gateway_and_receiver() {
        let status = sms_status_from_lookup(getter(&[]));
        assert!(!status.configured());
        let missing = status.missing_config().join(",");
        assert!(missing.contains(SMS_ENV_URL), "{missing}");
        assert!(missing.contains(SMS_ENV_TO), "{missing}");
        assert!(status.reason().unwrap_or_default().contains("不伪造"));
    }

    #[test]
    fn sms_status_rejects_https_and_unpaired_credentials() {
        let https = sms_status_from_lookup(getter(&[
            (SMS_ENV_URL, "https://sms.example.local/send"),
            (SMS_ENV_TO, "13800138000"),
        ]));
        assert!(!https.configured());
        assert!(https.reason().unwrap_or_default().contains("https"));

        let unpaired = sms_status_from_lookup(getter(&[
            (SMS_ENV_URL, "http://127.0.0.1:8080/send"),
            (SMS_ENV_TO, "13800138000"),
            (SMS_ENV_USER, "cepri"),
        ]));
        assert!(!unpaired.configured());
        assert!(unpaired.reason().unwrap_or_default().contains("同时"));
    }

    #[test]
    fn sms_status_parses_full_configuration_without_leaking_password() {
        let status = sms_status_from_lookup(getter(&[
            (SMS_ENV_URL, "http://127.0.0.1:8080/sms/send"),
            (SMS_ENV_USER, "cepri"),
            (SMS_ENV_PASSWORD, "s3cret"),
            (SMS_ENV_SIGN, "宁夏电网"),
            (SMS_ENV_TEMPLATE, "TPL-01"),
            (SMS_ENV_TO, "13800138000;13800138001"),
            (SMS_ENV_BODY, "mobile=${mobile}&text=${content}"),
        ]));
        assert!(status.configured());
        let config = status.config().expect("config");
        assert_eq!(config.default_targets.len(), 2);
        assert_eq!(config.endpoint.path, "/sms/send");
        assert_eq!(config.timeout_ms, DEFAULT_TIMEOUT_MS);
        let detail = config.detail_json().to_string();
        assert!(!detail.contains("s3cret"), "{detail}");
        assert!(detail.contains("\"auth\":true"), "{detail}");
    }

    #[test]
    fn sms_payload_accepts_json_and_plain_text() {
        let (targets, content) = parse_sms_payload(r#"{"to":"13800138000","content":"线路跳闸"}"#).expect("json");
        assert_eq!(targets, vec!["13800138000".to_string()]);
        assert_eq!(content, "线路跳闸");

        let (targets, content) = parse_sms_payload(r#"{"to":["13800138000","13900139000"],"body":"告警"}"#).expect("array");
        assert_eq!(targets.len(), 2);
        assert_eq!(content, "告警");

        let (targets, content) = parse_sms_payload("纯文本告警").expect("plain");
        assert!(targets.is_empty());
        assert_eq!(content, "纯文本告警");

        assert!(parse_sms_payload(r#"{"to":"13800138000"}"#).is_err());
        assert!(parse_sms_payload(r#"{"to":"abc","content":"x"}"#).is_err());
    }

    #[test]
    fn sms_body_uses_template_with_url_encoded_values() {
        let config = SmsConfig::new(Endpoint::parse("http://127.0.0.1:8080/send").expect("endpoint"))
            .with_credentials("cepri", "p@ss")
            .with_sign("宁夏电网")
            .with_template("TPL-01");
        let body = build_sms_body(&config, &["13800138000".to_string()], "线路 L1 跳闸 & 失压");
        assert!(body.starts_with("mobile=13800138000&content="), "{body}");
        assert!(body.contains("%E5%AE%81%E5%A4%8F"), "{body}");
        assert!(body.contains("password=p%40ss"), "{body}");
        assert!(body.contains("template=TPL-01"), "{body}");
        assert!(body.contains("%26"), "{body}");
    }

    #[test]
    fn app_payload_defaults_title_and_carries_targets() {
        let (title, body, targets) = parse_app_payload("变电站告警").expect("plain");
        assert_eq!(title, DEFAULT_APP_TITLE);
        assert_eq!(body, "变电站告警");
        assert!(targets.is_empty());

        let (title, body, targets) =
            parse_app_payload(r#"{"title":"一级告警","body":"线路 L1","targets":["dev-1","dev-2"]}"#).expect("json");
        assert_eq!(title, "一级告警");
        assert_eq!(body, "线路 L1");
        assert_eq!(targets.len(), 2);

        assert!(parse_app_payload(r#"{"title":"x"}"#).is_err());
    }

    #[test]
    fn sms_delivery_posts_form_body_to_gateway() {
        let (port, captured) = spawn_fake_gateway(200, "ok");
        let config = SmsConfig::new(
            Endpoint::parse(&format!("http://127.0.0.1:{port}/sms/send")).expect("endpoint"),
        )
        .with_default_targets(vec!["13800138000".to_string()]);
        let result = deliver_sms_blocking(&config, "", r#"{"content":"线路跳闸"}"#).expect("deliver");
        assert!(result.contains("200"), "{result}");
        let lines = captured.lock().expect("lock").clone();
        assert!(lines[0].starts_with("POST /sms/send HTTP/1.1"), "{:?}", lines);
        assert!(
            lines
                .iter()
                .any(|line| line.eq_ignore_ascii_case("content-type: application/x-www-form-urlencoded")),
            "{lines:?}"
        );
        let body = lines.iter().find(|line| line.starts_with("mobile=")).expect("body");
        assert!(body.contains("mobile=13800138000"), "{body}");
    }

    #[test]
    fn app_delivery_sends_json_with_bearer_token() {
        let (port, captured) = spawn_fake_gateway(201, "");
        let endpoint = Endpoint::parse(&format!("http://127.0.0.1:{port}/push")).expect("endpoint");
        let config = AppConfig::new(endpoint).with_token("token-1");
        let result = deliver_app_blocking(&config, "dev-9", r#"{"title":"一级告警","body":"线路 L1"}"#).expect("deliver");
        assert!(result.contains("201"), "{result}");
        let lines = captured.lock().expect("lock").clone();
        assert!(lines[0].starts_with("POST /push HTTP/1.1"), "{:?}", lines);
        assert!(lines.iter().any(|line| line.eq_ignore_ascii_case("authorization: Bearer token-1")), "{lines:?}");
        let body = lines.iter().find(|line| line.starts_with('{')).expect("body");
        assert!(body.contains("\"title\":\"一级告警\""), "{body}");
        assert!(body.contains("dev-9"), "{body}");
    }

    #[test]
    fn gateway_errors_are_reported_with_server_text() {
        let (port, _captured) = spawn_fake_gateway(500, "余额不足");
        let config = AppConfig::new(Endpoint::parse(&format!("http://127.0.0.1:{port}/push")).expect("endpoint"));
        let error = deliver_app_blocking(&config, "", "正文").expect_err("应当失败");
        assert!(error.contains("500"), "{error}");
        assert!(error.contains("余额不足"), "{error}");
    }

    #[test]
    fn unconfigured_channels_never_claim_ready() {
        let sms = sms_status_from_lookup(getter(&[(SMS_ENV_URL, "http://127.0.0.1:9/send")]));
        assert!(!sms.configured());
        let app = app_status_from_lookup(getter(&[]));
        assert!(!app.configured());
        assert!(app.missing_config().iter().any(|item| item == APP_ENV_URL));
    }
}
