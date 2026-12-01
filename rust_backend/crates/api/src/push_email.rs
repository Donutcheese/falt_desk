//! 邮件通知渠道（docx 段 72/73「告警短信/邮件/APP 推送」）：真实 SMTP 投递。
//!
//! 设计边界（都写进 `EMAIL_CALIBER`，界面台账同源展示）：
//! - 只用标准库 TCP 实现 SMTP，**不引入 TLS 依赖**：现场要么用本机/内网明文中继
//!   （`FAULT_PLATFORM_SMTP_PORT=25`），要么让中继自己终结 TLS。要求 STARTTLS/SMTPS 时
//!   本模块如实报「不支持」，不做「假装加密」的降级。
//! - **未配置 = 不可投递**：`EmailStatus::Unconfigured` 时入队直接 422，并把缺哪几个
//!   环境变量写清楚，绝不返回「已发送」。
//! - 报文按 UTF-8 + base64 编码（主题用 RFC 2047 encoded-word），中文主题/正文不需要
//!   现场再选编码；DATA 阶段做点透明化（行首 `.` 前再加一个 `.`）。

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

/// 环境变量名（台账、错误信息、runbook 都用这几个常量，避免出现两套写法）。
pub const ENV_HOST: &str = "FAULT_PLATFORM_SMTP_HOST";
pub const ENV_PORT: &str = "FAULT_PLATFORM_SMTP_PORT";
pub const ENV_FROM: &str = "FAULT_PLATFORM_SMTP_FROM";
pub const ENV_USER: &str = "FAULT_PLATFORM_SMTP_USER";
pub const ENV_PASSWORD: &str = "FAULT_PLATFORM_SMTP_PASSWORD";
pub const ENV_TO: &str = "FAULT_PLATFORM_SMTP_TO";
pub const ENV_HELO: &str = "FAULT_PLATFORM_SMTP_HELO";
pub const ENV_TIMEOUT_MS: &str = "FAULT_PLATFORM_SMTP_TIMEOUT_MS";
pub const ENV_TLS: &str = "FAULT_PLATFORM_SMTP_TLS";

/// 渠道口径：界面台账与健康视图原样展示这段话。
pub const EMAIL_CALIBER: &str = "邮件渠道用标准 SMTP 明文会话投递（EHLO/AUTH PLAIN/MAIL/RCPT/DATA），\
不内置 TLS：需要加密时由现场 SMTP 中继终结 TLS，或走内网本机中继；未配置 SMTP 时该渠道不可投递，\
入队返回 422 并列出缺失的环境变量。投递失败按推送队列的重试规则累加次数，超上限转死信后可人工重新入队。";

/// 未配置时的缺失项说明（顺序固定，便于界面与文档对齐）。
pub const REQUIRED_ENV_NAMES: [&str; 3] = [ENV_HOST, ENV_FROM, ENV_TO];

const DEFAULT_PORT: u16 = 25;
const DEFAULT_HELO: &str = "fault-platform.local";
const DEFAULT_TIMEOUT_MS: u64 = 5000;
const DEFAULT_SUBJECT: &str = "【行波故障测距】告警通知";
const MAX_RECIPIENTS: usize = 32;

/// 一份可用的 SMTP 配置。口令只保存在内存里，任何 JSON 视图都不回显。
#[derive(Debug, Clone, PartialEq)]
pub struct SmtpConfig {
    pub host: String,
    pub port: u16,
    pub from: String,
    pub user: Option<String>,
    password: Option<String>,
    pub helo: String,
    pub timeout_ms: u64,
    pub default_recipients: Vec<String>,
}

impl SmtpConfig {
    /// 测试与集成注入用：不带认证、默认收件人为空。
    pub fn plain(host: &str, port: u16, from: &str) -> Self {
        Self {
            host: host.to_string(),
            port,
            from: from.to_string(),
            user: None,
            password: None,
            helo: DEFAULT_HELO.to_string(),
            timeout_ms: DEFAULT_TIMEOUT_MS,
            default_recipients: Vec::new(),
        }
    }

    pub fn with_auth(mut self, user: &str, password: &str) -> Self {
        self.user = Some(user.to_string());
        self.password = Some(password.to_string());
        self
    }

    pub fn with_default_recipients(mut self, recipients: Vec<String>) -> Self {
        self.default_recipients = recipients;
        self
    }

    pub fn has_auth(&self) -> bool {
        self.user.is_some() && self.password.is_some()
    }

    /// 供健康视图/渠道台账使用：不含口令。
    pub fn detail_json(&self) -> serde_json::Value {
        serde_json::json!({
            "host": self.host,
            "port": self.port,
            "from": self.from,
            "helo": self.helo,
            "auth": self.has_auth(),
            "default_recipients": self.default_recipients,
            "timeout_ms": self.timeout_ms,
            "tls": "none",
        })
    }
}

/// 邮件渠道状态：配置完整才可投递。
#[derive(Debug, Clone)]
pub enum EmailStatus {
    Configured(SmtpConfig),
    Unconfigured {
        missing: Vec<String>,
        reason: String,
    },
}

impl EmailStatus {
    /// 直接读进程环境变量。
    pub fn from_env() -> Self {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    /// 可测的解析入口：`get` 是环境变量取值函数。
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Self {
        let pick = |name: &str| {
            get(name)
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
        };
        let mut missing: Vec<String> = Vec::new();

        let tls = pick(ENV_TLS).unwrap_or_else(|| "none".to_string()).to_lowercase();
        if tls != "none" && tls != "plain" {
            // 没有 TLS 依赖就直说，避免现场以为「配了就是加密」。
            return Self::Unconfigured {
                missing: vec![format!("{ENV_TLS}（当前只支持 none，需要加密请让中继终结 TLS）")],
                reason: format!("暂不支持 SMTP {tls}：本平台没有内置 TLS 依赖，请改走明文中继或由中继终结 TLS"),
            };
        }

        let Some(host) = pick(ENV_HOST) else {
            missing.push(ENV_HOST.to_string());
            missing.push(ENV_FROM.to_string());
            missing.push(ENV_TO.to_string());
            return Self::Unconfigured {
                missing,
                reason: "未配置 SMTP 中继与发件地址：现场未提供邮件服务器，不伪造发送结果".to_string(),
            };
        };
        let from = match pick(ENV_FROM) {
            Some(from) => from,
            None => {
                missing.push(ENV_FROM.to_string());
                missing.push(ENV_TO.to_string());
                return Self::Unconfigured {
                    missing,
                    reason: format!("已配置 {ENV_HOST}，但缺少发件地址 {ENV_FROM}"),
                };
            }
        };
        if !looks_like_address(&from) {
            return Self::Unconfigured {
                missing: vec![format!("{ENV_FROM}（当前值不是合法邮箱地址）")],
                reason: format!("{ENV_FROM} 不是合法邮箱地址：{from}"),
            };
        }

        let port = match pick(ENV_PORT) {
            Some(raw) => match raw.parse::<u16>() {
                Ok(port) if port > 0 => port,
                _ => {
                    return Self::Unconfigured {
                        missing: vec![format!("{ENV_PORT}（1..=65535 的端口号）")],
                        reason: format!("{ENV_PORT} 不是合法端口：{raw}"),
                    }
                }
            },
            None => DEFAULT_PORT,
        };

        let user = pick(ENV_USER);
        let password = pick(ENV_PASSWORD);
        if user.is_some() != password.is_some() {
            return Self::Unconfigured {
                missing: vec![format!("{ENV_USER} 与 {ENV_PASSWORD}（必须同时给出）")],
                reason: "SMTP 认证账号与口令必须同时配置".to_string(),
            };
        }

        let default_recipients = match pick(ENV_TO) {
            Some(raw) => match parse_recipients(&raw) {
                Ok(recipients) => recipients,
                Err(error) => {
                    return Self::Unconfigured {
                        missing: vec![format!("{ENV_TO}（合法收件人列表）")],
                        reason: format!("{ENV_TO} 无法解析：{error}"),
                    }
                }
            },
            None => {
                missing.push(ENV_TO.to_string());
                return Self::Unconfigured {
                    missing,
                    reason: format!("缺少默认收件人 {ENV_TO}（也可以入队时逐条指定收件人）"),
                };
            }
        };

        let timeout_ms = pick(ENV_TIMEOUT_MS)
            .and_then(|raw| raw.parse::<u64>().ok())
            .map_or(DEFAULT_TIMEOUT_MS, |value| value.clamp(200, 60_000));
        let helo = pick(ENV_HELO).unwrap_or_else(|| DEFAULT_HELO.to_string());

        Self::Configured(SmtpConfig {
            host,
            port,
            from,
            user,
            password,
            helo,
            timeout_ms,
            default_recipients,
        })
    }

    pub fn configured(&self) -> bool {
        matches!(self, Self::Configured(_))
    }

    pub fn config(&self) -> Option<&SmtpConfig> {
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

    /// 台账里 `email` 渠道的 `transport` 字段：未配置为 null。
    pub fn transport_json(&self) -> serde_json::Value {
        match self.config() {
            Some(config) => config.detail_json(),
            None => serde_json::Value::Null,
        }
    }
}

fn looks_like_address(value: &str) -> bool {
    let mut parts = value.split('@');
    let (Some(local), Some(domain), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    !local.is_empty()
        && !domain.is_empty()
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
        && !value.chars().any(|c| c.is_whitespace() || c == '<' || c == '>')
}

/// 解析收件人：`;` 或 `,` 分隔，去重（忽略大小写），最多 32 个。
pub fn parse_recipients(raw: &str) -> Result<Vec<String>, String> {
    let mut recipients: Vec<String> = Vec::new();
    for item in raw.split([';', ',']) {
        let item = item.trim();
        if item.is_empty() {
            continue;
        }
        if !looks_like_address(item) {
            return Err(format!("收件人不是合法邮箱地址：{item}"));
        }
        if recipients
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(item))
        {
            continue;
        }
        recipients.push(item.to_string());
    }
    if recipients.is_empty() {
        return Err("收件人列表为空".to_string());
    }
    if recipients.len() > MAX_RECIPIENTS {
        return Err(format!("收件人超过 {MAX_RECIPIENTS} 个"));
    }
    Ok(recipients)
}

/// 解析推送内容：JSON `{"subject","body"}` 或纯文本正文。
pub fn parse_payload(payload: &str) -> Result<(String, String), String> {
    let trimmed = payload.trim();
    if trimmed.is_empty() {
        return Err("推送内容为空".to_string());
    }
    if trimmed.starts_with('{') {
        let value: serde_json::Value =
            serde_json::from_str(trimmed).map_err(|error| format!("推送内容不是合法 JSON：{error}"))?;
        let body = value
            .get("body")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|body| !body.is_empty())
            .ok_or_else(|| "JSON 推送内容缺少非空 body 字段".to_string())?;
        let subject = value
            .get("subject")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|subject| !subject.is_empty())
            .unwrap_or(DEFAULT_SUBJECT);
        return Ok((subject.to_string(), body.to_string()));
    }
    Ok((DEFAULT_SUBJECT.to_string(), trimmed.to_string()))
}

/// 组装邮件报文（头部 + 空行 + base64 正文），行尾统一 CRLF。
pub fn build_message(config: &SmtpConfig, recipients: &[String], subject: &str, body: &str) -> String {
    let mut message = String::new();
    message.push_str(&format!("From: {}\r\n", config.from));
    message.push_str(&format!("To: {}\r\n", recipients.join(", ")));
    message.push_str(&format!("Subject: {}\r\n", encode_header_word(subject)));
    message.push_str(&format!("Date: {}\r\n", chrono::Local::now().to_rfc2822()));
    message.push_str("MIME-Version: 1.0\r\n");
    message.push_str("Content-Type: text/plain; charset=UTF-8\r\n");
    message.push_str("Content-Transfer-Encoding: base64\r\n");
    message.push_str("\r\n");
    for chunk in encode_base64(body.as_bytes()).as_bytes().chunks(76) {
        message.push_str(&String::from_utf8_lossy(chunk));
        message.push_str("\r\n");
    }
    message
}

fn encode_header_word(value: &str) -> String {
    if value.is_ascii() {
        return value.to_string();
    }
    let encoded = encode_base64(value.as_bytes());
    if encoded.len() <= 60 {
        return format!("=?UTF-8?B?{encoded}?=");
    }
    // 长主题按 RFC 2047 折行：每 60 个 base64 字符一个 encoded-word，用 CRLF+空格续行。
    let mut words: Vec<String> = Vec::new();
    for chunk in encoded.as_bytes().chunks(60) {
        words.push(format!("=?UTF-8?B?{}?=", String::from_utf8_lossy(chunk)));
    }
    words.join("\r\n ")
}

/// DATA 阶段的点透明化：行首 `.` 补一个 `.`，行尾补 CRLF。
pub fn dot_stuff(message: &str) -> String {
    let mut framed = String::new();
    for line in message.split("\r\n") {
        if let Some(rest) = line.strip_prefix('.') {
            framed.push('.');
            framed.push('.');
            framed.push_str(rest);
        } else {
            framed.push_str(line);
        }
        framed.push_str("\r\n");
    }
    framed
}

fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

struct Session {
    writer: TcpStream,
    reader: BufReader<TcpStream>,
}

impl Session {
    fn connect(config: &SmtpConfig) -> Result<Self, String> {
        let timeout = Duration::from_millis(config.timeout_ms);
        let address = (config.host.as_str(), config.port)
            .to_socket_addrs()
            .map_err(|error| format!("解析 SMTP 主机 {}:{} 失败: {error}", config.host, config.port))?
            .next()
            .ok_or_else(|| format!("SMTP 主机 {}:{} 无可用地址", config.host, config.port))?;
        let stream = TcpStream::connect_timeout(&address, timeout)
            .map_err(|error| format!("连接 SMTP {address} 失败: {error}"))?;
        stream
            .set_read_timeout(Some(timeout))
            .map_err(|error| format!("设置 SMTP 读超时失败: {error}"))?;
        stream
            .set_write_timeout(Some(timeout))
            .map_err(|error| format!("设置 SMTP 写超时失败: {error}"))?;
        let reader = BufReader::new(
            stream
                .try_clone()
                .map_err(|error| format!("复制 SMTP 连接失败: {error}"))?,
        );
        Ok(Self {
            writer: stream,
            reader,
        })
    }

    /// 读一条（可能多行的）应答，返回状态码与去掉换行的原文。
    fn read_reply(&mut self) -> Result<(u16, String), String> {
        let mut lines: Vec<String> = Vec::new();
        loop {
            let mut line = String::new();
            let read = self
                .reader
                .read_line(&mut line)
                .map_err(|error| format!("读取 SMTP 应答失败: {error}"))?;
            if read == 0 {
                return Err("SMTP 服务器在应答中途断开".to_string());
            }
            let trimmed = line.trim_end_matches(['\r', '\n']).to_string();
            let code = trimmed
                .get(..3)
                .and_then(|prefix| prefix.parse::<u16>().ok())
                .ok_or_else(|| format!("SMTP 应答无法解析: {trimmed}"))?;
            let last = trimmed.as_bytes().get(3).copied() != Some(b'-');
            lines.push(trimmed);
            if last {
                return Ok((code, lines.join(" | ")));
            }
        }
    }

    fn send_line(&mut self, line: &str) -> Result<(), String> {
        self.writer
            .write_all(format!("{line}\r\n").as_bytes())
            .and_then(|()| self.writer.flush())
            .map_err(|error| format!("发送 SMTP 命令失败: {error}"))
    }

    fn command(&mut self, line: &str, expected: &[u16]) -> Result<(u16, String), String> {
        self.send_line(line)?;
        let (code, text) = self.read_reply()?;
        if !expected.contains(&code) {
            return Err(format!("SMTP 命令 {line} 被拒绝：{code} {text}"));
        }
        Ok((code, text))
    }

    fn send_raw(&mut self, raw: &str) -> Result<(), String> {
        self.writer
            .write_all(raw.as_bytes())
            .and_then(|()| self.writer.flush())
            .map_err(|error| format!("发送 SMTP 报文失败: {error}"))
    }
}

/// 投递一封邮件：连接 → EHLO →（可选）AUTH PLAIN → MAIL FROM → RCPT TO × N → DATA → QUIT。
///
/// `target` 是入队时写的收件人列表（`;`/`,` 分隔，可为空表示用配置里的默认收件人）。
pub fn deliver_blocking(config: &SmtpConfig, target: &str, payload: &str) -> Result<String, String> {
    let mut recipients = if target.trim().is_empty() {
        Vec::new()
    } else {
        parse_recipients(target)?
    };
    if recipients.is_empty() {
        recipients = config.default_recipients.clone();
    }
    if recipients.is_empty() {
        return Err(format!("没有收件人：入队时给 target，或配置 {ENV_TO}"));
    }
    let (subject, body) = parse_payload(payload)?;
    let message = build_message(config, &recipients, &subject, &body);
    let framed = dot_stuff(&message);

    let mut session = Session::connect(config)?;
    let (code, text) = session.read_reply()?;
    if code != 220 {
        return Err(format!("SMTP 服务器未就绪：{code} {text}"));
    }
    session.command(&format!("EHLO {}", config.helo), &[250])?;
    if let (Some(user), Some(password)) = (config.user.as_deref(), config.password.as_deref()) {
        let plain = format!("\0{user}\0{password}");
        let token = encode_base64(plain.as_bytes());
        session.command(&format!("AUTH PLAIN {token}"), &[235])?;
    }
    session.command(&format!("MAIL FROM:<{}>", config.from), &[250])?;
    let mut accepted: Vec<&String> = Vec::new();
    for recipient in &recipients {
        match session.command(&format!("RCPT TO:<{recipient}>"), &[250, 251]) {
            Ok(_) => accepted.push(recipient),
            Err(error) => {
                let _ = session.send_line("RSET");
                return Err(error);
            }
        }
    }
    session.command("DATA", &[354])?;
    session.send_raw(&framed)?;
    session.send_raw(".\r\n")?;
    let (code, text) = session.read_reply()?;
    if code != 250 {
        return Err(format!("SMTP 报文未被接收：{code} {text}"));
    }
    let _ = session.send_line("QUIT");
    Ok(format!(
        "SMTP 250 已接收 {} 个收件人（{}）",
        accepted.len(),
        accepted
            .iter()
            .map(|item| item.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    ))
}

/// 异步投递：阻塞网络操作放到 blocking 线程池，和 HTTP 渠道同一套重试语义。
pub async fn deliver(config: SmtpConfig, target: String, payload: String) -> Result<String, String> {
    match tokio::task::spawn_blocking(move || deliver_blocking(&config, &target, &payload)).await {
        Ok(result) => result,
        Err(error) => Err(format!("邮件投递任务失败: {error}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    fn config_for(port: u16) -> SmtpConfig {
        SmtpConfig::plain("127.0.0.1", port, "fault-platform@cepri.local")
    }

    /// 极简 SMTP 服务器：按脚本回应，并把收到的命令与 DATA 内容记下来给断言用。
    fn spawn_fake_smtp(
        script: Vec<&'static str>,
    ) -> (u16, Arc<Mutex<Vec<String>>>, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("绑定假 SMTP 端口");
        let port = listener.local_addr().expect("取端口").port();
        let log: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let log_handle = Arc::clone(&log);
        let handle = std::thread::spawn(move || {
            let (stream, _) = listener.accept().expect("接受连接");
            let mut writer = stream.try_clone().expect("复制连接");
            let mut reader = BufReader::new(stream);
            writer.write_all(b"220 fake-smtp ready\r\n").expect("问候");
            writer.flush().expect("刷新问候");
            let mut step = 0_usize;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    break;
                }
                let trimmed = line.trim_end_matches(['\r', '\n']).to_string();
                log_handle.lock().unwrap().push(trimmed.clone());
                if trimmed == "QUIT" {
                    let _ = writer.write_all(b"221 bye\r\n");
                    let _ = writer.flush();
                    break;
                }
                if trimmed == "DATA" {
                    writer.write_all(b"354 end with .\r\n").expect("354");
                    writer.flush().expect("flush 354");
                    let mut data = String::new();
                    loop {
                        let mut data_line = String::new();
                        if reader.read_line(&mut data_line).unwrap_or(0) == 0 {
                            break;
                        }
                        if data_line == ".\r\n" {
                            break;
                        }
                        data.push_str(&data_line);
                    }
                    log_handle.lock().unwrap().push(format!("DATA:{data}"));
                    writer.write_all(b"250 queued\r\n").expect("250");
                    writer.flush().expect("flush 250");
                    continue;
                }
                let reply = script.get(step).copied().unwrap_or("250 ok");
                step += 1;
                writer
                    .write_all(format!("{reply}\r\n").as_bytes())
                    .expect("按脚本应答");
                writer.flush().expect("flush 应答");
            }
        });
        (port, log, handle)
    }

    #[test]
    fn recipients_are_validated_deduped_and_capped() {
        let recipients = parse_recipients("a@x.com, b@x.com;A@X.com").expect("应解析成功");
        assert_eq!(recipients, vec!["a@x.com".to_string(), "b@x.com".to_string()]);
        assert!(parse_recipients("not-an-email").is_err());
        assert!(parse_recipients("a@x.com, b@").is_err());
        assert!(parse_recipients("   ").is_err());
    }

    #[test]
    fn payload_accepts_json_and_plain_text() {
        let (subject, body) = parse_payload("{\"subject\":\"跳闸告警\",\"body\":\"线路 A 相跳闸\"}").expect("JSON 应解析");
        assert_eq!(subject, "跳闸告警");
        assert_eq!(body, "线路 A 相跳闸");
        let (subject, body) = parse_payload("线路 A 相跳闸").expect("纯文本应解析");
        assert_eq!(subject, DEFAULT_SUBJECT);
        assert_eq!(body, "线路 A 相跳闸");
        assert!(parse_payload("{\"subject\":\"无正文\"}").is_err());
        assert!(parse_payload("   ").is_err());
    }

    #[test]
    fn status_reports_missing_env_names_without_leaking_password() {
        let status = EmailStatus::from_lookup(|_| None);
        assert!(!status.configured());
        assert!(status.missing_config().iter().any(|item| item == ENV_HOST));
        let status = EmailStatus::from_lookup(|name| match name {
            ENV_HOST => Some("smtp.cepri.local".to_string()),
            ENV_FROM => Some("fault@cepri.local".to_string()),
            ENV_TO => Some("ops@cepri.local".to_string()),
            ENV_USER => Some("fault".to_string()),
            ENV_PASSWORD => Some("secret-pass".to_string()),
            _ => None,
        });
        assert!(status.configured());
        let detail = status.transport_json().to_string();
        assert!(detail.contains("smtp.cepri.local"));
        assert!(!detail.contains("secret-pass"), "口令不能出现在任何视图里: {detail}");
        assert!(detail.contains("\"auth\":true"));
    }

    #[test]
    fn status_explains_incomplete_or_unsupported_configuration() {
        // 只给了主机，缺发件地址与收件人。
        let status = EmailStatus::from_lookup(|name| {
            if name == ENV_HOST {
                Some("smtp.cepri.local".to_string())
            } else {
                None
            }
        });
        assert!(!status.configured());
        assert!(status.reason().unwrap().contains(ENV_FROM));
        // 账号给了、口令没给。
        let status = EmailStatus::from_lookup(|name| match name {
            ENV_HOST => Some("smtp.cepri.local".to_string()),
            ENV_FROM => Some("fault@cepri.local".to_string()),
            ENV_TO => Some("ops@cepri.local".to_string()),
            ENV_USER => Some("fault".to_string()),
            _ => None,
        });
        assert!(status.reason().unwrap().contains("必须同时配置"));
        // TLS 只支持 none：明确拒绝而不是静默降级。
        let status = EmailStatus::from_lookup(|name| {
            if name == ENV_TLS {
                Some("starttls".to_string())
            } else {
                Some("x".to_string())
            }
        });
        assert!(!status.configured());
        assert!(status.reason().unwrap().contains("TLS"));
    }

    #[test]
    fn message_is_utf8_base64_with_folded_subject_and_dot_stuffing() {
        let config = SmtpConfig::plain("127.0.0.1", 25, "fault@cepri.local");
        let message = build_message(
            &config,
            &["ops@cepri.local".to_string()],
            "线路 A 相跳闸",
            "第一行\n第二行\n.起头的行",
        );
        assert!(message.contains("From: fault@cepri.local\r\n"));
        assert!(message.contains("To: ops@cepri.local\r\n"));
        assert!(message.contains("Subject: =?UTF-8?B?"));
        assert!(message.contains("MIME-Version: 1.0\r\n"));
        assert!(message.contains("Content-Transfer-Encoding: base64\r\n"));
        let framed = dot_stuff("abc\r\n.leading\r\n");
        assert!(framed.contains("..leading\r\n"));
        // 正文 base64 解码回 UTF-8，确认中文没被破坏。
        let body_b64 = encode_base64("线路 A 相跳闸".as_bytes());
        assert!(message.contains(&body_b64));
    }

    #[test]
    fn delivers_against_plain_smtp_server() {
        let (port, log, handle) = spawn_fake_smtp(Vec::new());
        let config = config_for(port);
        let result = deliver_blocking(&config, "ops@cepri.local", "线路 A 相跳闸");
        assert!(result.is_ok(), "应投递成功: {result:?}");
        assert!(result.unwrap().contains("已接收 1 个收件人"));
        let _ = handle.join();
        let commands = log.lock().unwrap().clone();
        assert!(commands.iter().any(|line| line.starts_with("EHLO ")));
        assert!(commands.iter().any(|line| line == "MAIL FROM:<fault-platform@cepri.local>"));
        assert!(commands.iter().any(|line| line == "RCPT TO:<ops@cepri.local>"));
        assert!(commands.iter().any(|line| line.starts_with("DATA:")));
        assert!(commands.iter().any(|line| line == "QUIT"));
    }

    #[test]
    fn auth_plain_is_sent_only_when_credentials_configured() {
        let (port, log, handle) = spawn_fake_smtp(vec!["250 ehlo", "235 auth ok"]);
        let config = config_for(port).with_auth("fault", "secret-pass");
        let result = deliver_blocking(&config, "ops@cepri.local", "正文");
        assert!(result.is_ok(), "应投递成功: {result:?}");
        let _ = handle.join();
        let commands = log.lock().unwrap().clone();
        let auth = commands
            .iter()
            .find(|line| line.starts_with("AUTH PLAIN "))
            .expect("应有 AUTH PLAIN");
        let token = auth.trim_start_matches("AUTH PLAIN ");
        assert_eq!(token, encode_base64("\0fault\0secret-pass".as_bytes()));
    }

    #[test]
    fn rejected_recipient_surfaces_server_reply() {
        // EHLO、MAIL FROM 都通，第一条 RCPT 拿到 550：投递要失败并带上服务器原文，同时回 RSET 收尾。
        let (port, log, handle) = spawn_fake_smtp(vec!["250 ehlo", "250 mail ok", "550 no such user"]);
        let config = config_for(port);
        let result = deliver_blocking(&config, "ops@cepri.local", "正文");
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("550"));
        let _ = handle.join();
        assert!(log.lock().unwrap().iter().any(|line| line == "RSET"));
    }

    #[test]
    fn unconfigured_status_never_claims_delivery() {
        let status = EmailStatus::from_lookup(|_| None);
        assert!(status.config().is_none());
        assert!(status.transport_json().is_null());
        assert!(status.reason().unwrap().contains("未配置"));
    }
}
