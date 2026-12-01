//! FTP 文件投递渠道（docx 段 71「接口对外推送：提供 HTTP 标准接口，支持对接电力运维平台、
//! 调度平台等第三方平台（FTP/61850），实现数据互联互通」）。
//!
//! 用途：告警出队后把正文写成文件，用 FTP 主动上传到调度/运维平台约定的目录——这是电力系统
//! 里最常见的对外交换方式（`STOR` 一个文件就走）。
//!
//! 设计口径：
//! - 只用被动模式（`PASV`）：现场 FTP 大多在防火墙后面，主动模式的数据连接会被挡；
//! - 只认标准的 `USER`/`PASS`/`TYPE I`/`CWD`/`PASV`/`STOR`/`QUIT` 七个命令，不做目录遍历与删除，
//!   平台是「投递方」不是「管理方」；
//! - 上传成功后以 `226`（或 `250`）为成功判据，服务器其它回复原文写进 `last_error` 交给重试与死信；
//! - 口令只进 `PASS` 命令，不进日志、不进台账（`detail_json` 只有 `auth` 布尔值）；
//! - 未配置时不投递、入队返回 422 `channel_unavailable`，绝不伪造「已上传」。

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use serde_json::Value;

use crate::push_gateway::ChannelStatus;

/// FTP 主机（必需）。
pub const FTP_ENV_HOST: &str = "FAULT_PLATFORM_FTP_HOST";
/// FTP 端口（可选，默认 21）。
pub const FTP_ENV_PORT: &str = "FAULT_PLATFORM_FTP_PORT";
/// FTP 账号（可选，默认 `anonymous`）。
pub const FTP_ENV_USER: &str = "FAULT_PLATFORM_FTP_USER";
/// FTP 口令（可选；匿名登录留空即可）。
pub const FTP_ENV_PASSWORD: &str = "FAULT_PLATFORM_FTP_PASSWORD";
/// 上传目录（可选，默认登录后的当前目录）。
pub const FTP_ENV_DIR: &str = "FAULT_PLATFORM_FTP_DIR";
/// 超时毫秒（可选，默认 8000，夹在 500..60000）。
pub const FTP_ENV_TIMEOUT_MS: &str = "FAULT_PLATFORM_FTP_TIMEOUT_MS";
/// 文件名模板（可选，默认 `wave-alarm-${timestamp}.json`，支持 `${timestamp}` / `${date}`）。
pub const FTP_ENV_FILE_NAME: &str = "FAULT_PLATFORM_FTP_FILE_NAME";

pub const CHANNEL_FTP: &str = "ftp";

/// FTP 渠道口径：说清楚「怎么传」「凭什么算成功」「没配怎么办」「为什么留档文件名」。
pub const FTP_CALIBER: &str = "FTP 渠道把告警正文写成文件上传到约定目录：登录 → TYPE I 二进制 → 可选 CWD 目录 → \
PASV 被动模式 → STOR 文件名 → 读取 226/250 才算投递成功；非 2xx 回复原文写进 last_error 交给重试与死信。\
文件内容默认是告警正文（纯文本或 JSON 原样落盘），文件名可用 FAULT_PLATFORM_FTP_FILE_NAME 配模板。\
未配置主机时不投递、入队返回 422 channel_unavailable。";

const DEFAULT_PORT: u16 = 21;
const DEFAULT_TIMEOUT_MS: u64 = 8000;
const DEFAULT_FILE_NAME: &str = "wave-alarm-${timestamp}.json";
/// 单次上传上限：告警正文不会这么大，超过就是配置错了，明确拒绝而不是把内存吃满。
const MAX_FILE_BYTES: usize = 8 * 1024 * 1024;

/// FTP 渠道配置（口令私有，只在 `PASS` 命令里出现一次）。
#[derive(Debug, Clone)]
pub struct FtpConfig {
    pub host: String,
    pub port: u16,
    pub user: String,
    password: Option<String>,
    pub dir: Option<String>,
    pub timeout_ms: u64,
    pub file_name_template: String,
}

impl FtpConfig {
    pub fn new(host: &str, port: u16, user: &str) -> Self {
        Self {
            host: host.trim().to_string(),
            port,
            user: user.trim().to_string(),
            password: None,
            dir: None,
            timeout_ms: DEFAULT_TIMEOUT_MS,
            file_name_template: DEFAULT_FILE_NAME.to_string(),
        }
    }

    pub fn with_password(mut self, password: &str) -> Self {
        let trimmed = password.trim();
        if !trimmed.is_empty() {
            self.password = Some(trimmed.to_string());
        }
        self
    }

    pub fn with_dir(mut self, dir: &str) -> Self {
        let trimmed = dir.trim().trim_end_matches('/');
        if !trimmed.is_empty() {
            self.dir = Some(trimmed.to_string());
        }
        self
    }

    pub fn with_file_name(mut self, template: &str) -> Self {
        let trimmed = template.trim();
        if !trimmed.is_empty() {
            self.file_name_template = trimmed.to_string();
        }
        self
    }

    pub fn has_password(&self) -> bool {
        self.password.is_some()
    }

    /// 供台账/健康检查展示，不含口令。
    pub fn detail_json(&self) -> Value {
        serde_json::json!({
            "host": self.host,
            "port": self.port,
            "user": self.user,
            "auth": self.has_password(),
            "dir": self.dir,
            "timeout_ms": self.timeout_ms,
            "mode": "passive",
            "file_name": self.file_name_template,
            "tls": "none",
        })
    }
}

fn pick(get: &impl Fn(&str) -> Option<String>, name: &str) -> Option<String> {
    let raw = get(name)?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// 从「环境变量查找函数」推导渠道状态：缺主机就是未配置，缺项要点名环境变量。
pub fn ftp_status_from_lookup(get: impl Fn(&str) -> Option<String>) -> ChannelStatus<FtpConfig> {
    let Some(host) = pick(&get, FTP_ENV_HOST) else {
        return ChannelStatus::Unconfigured {
            missing: vec![format!("{FTP_ENV_HOST}（FTP 服务器主机名或 IP）")],
            reason: "未配置 FTP 主机：现场需提供 FTP 地址、账号与目录约定，不伪造投递结果".to_string(),
        };
    };
    let port = match pick(&get, FTP_ENV_PORT) {
        Some(raw) => match raw.parse::<u16>() {
            Ok(port) if port > 0 => port,
            _ => {
                return ChannelStatus::Unconfigured {
                    missing: vec![format!("{FTP_ENV_PORT}（1..65535 的端口）")],
                    reason: format!("FTP 端口无法解析：{raw}"),
                }
            }
        },
        None => DEFAULT_PORT,
    };
    let user = pick(&get, FTP_ENV_USER).unwrap_or_else(|| "anonymous".to_string());
    let mut config = FtpConfig::new(&host, port, &user);
    if let Some(password) = pick(&get, FTP_ENV_PASSWORD) {
        config = config.with_password(&password);
    }
    if let Some(dir) = pick(&get, FTP_ENV_DIR) {
        config = config.with_dir(&dir);
    }
    if let Some(template) = pick(&get, FTP_ENV_FILE_NAME) {
        config = config.with_file_name(&template);
    }
    config.timeout_ms = pick(&get, FTP_ENV_TIMEOUT_MS)
        .and_then(|raw| raw.parse::<u64>().ok())
        .map_or(DEFAULT_TIMEOUT_MS, |value| value.clamp(500, 60_000));
    ChannelStatus::Configured(config)
}

/// 进程环境变量版本。
pub fn ftp_status_from_env() -> ChannelStatus<FtpConfig> {
    ftp_status_from_lookup(|name| std::env::var(name).ok())
}

/// FTP payload：`{"file_name":"…","content":"…","remote_dir":"…"}` 或纯文本正文。
///
/// 返回 `(payload 里的文件名, 正文, payload 里的目录)`。
pub fn parse_ftp_payload(payload: &str) -> Result<(Option<String>, String, Option<String>), String> {
    let trimmed = payload.trim();
    if trimmed.is_empty() {
        return Err("FTP 投递内容为空".to_string());
    }
    if !trimmed.starts_with('{') {
        return Ok((None, trimmed.to_string(), None));
    }
    let value: Value =
        serde_json::from_str(trimmed).map_err(|error| format!("FTP payload 不是合法 JSON：{error}"))?;
    let content = value
        .get("content")
        .or_else(|| value.get("body"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|text| !text.trim().is_empty())
        .ok_or_else(|| "FTP payload 缺少 content/body".to_string())?;
    let file_name = value
        .get("file_name")
        .or_else(|| value.get("name"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string);
    let remote_dir = value
        .get("remote_dir")
        .or_else(|| value.get("dir"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string);
    if content.len() > MAX_FILE_BYTES {
        return Err(format!("FTP 投递内容超过 {MAX_FILE_BYTES} 字节上限"));
    }
    Ok((file_name, content, remote_dir))
}

/// 文件名只能是一段名字：不许带路径分隔符，不许控制字符，长度有上限。
pub fn validate_file_name(name: &str) -> Result<String, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("文件名不能为空".to_string());
    }
    if trimmed.contains('/') || trimmed.contains('\\') {
        return Err(format!("文件名不能带路径分隔符：{trimmed}"));
    }
    if trimmed.chars().any(|ch| ch.is_control()) {
        return Err(format!("文件名含控制字符：{trimmed}"));
    }
    if trimmed.len() > 120 {
        return Err("文件名超过 120 字节".to_string());
    }
    Ok(trimmed.to_string())
}

/// 按模板渲染文件名：`${timestamp}` = `YYYYMMDDHHMMSS`（UTC），`${date}` = `YYYYMMDD`。
pub fn render_file_name(template: &str, now: chrono::DateTime<chrono::Utc>) -> String {
    let timestamp = now.format("%Y%m%d%H%M%S").to_string();
    let date = now.format("%Y%m%d").to_string();
    template
        .replace("${timestamp}", &timestamp)
        .replace("${date}", &date)
}

/// 决定这次上传用什么文件名：payload 指定 > 入队 target（看起来像文件名时）> 模板渲染。
pub fn resolve_file_name(
    config: &FtpConfig,
    payload_name: Option<String>,
    target: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<String, String> {
    if let Some(name) = payload_name {
        return validate_file_name(&name);
    }
    let target = target.trim();
    // target 只有「像个文件名」时才当名字用：带扩展名、无空白、无路径分隔符。
    if !target.is_empty() {
        if let Ok(name) = validate_file_name(target) {
            if name.contains('.') && !name.contains(char::is_whitespace) {
                return Ok(name);
            }
        }
    }
    let rendered = render_file_name(&config.file_name_template, now);
    validate_file_name(&rendered)
}

/// 一条 FTP 回复：代码 + 原文（多行回复拼成一行）。
#[derive(Debug, Clone)]
pub struct Reply {
    pub code: u16,
    pub text: String,
}

/// 带缓冲的 FTP 控制连接。
struct Control {
    stream: TcpStream,
    buffer: Vec<u8>,
    timeout: Duration,
}

impl Control {
    fn connect(host: &str, port: u16, timeout_ms: u64) -> Result<Self, String> {
        let timeout = Duration::from_millis(timeout_ms);
        let address = format!("{host}:{port}");
        let mut last_error = String::new();
        for socket in address
            .to_socket_addrs()
            .map_err(|error| format!("FTP 地址无法解析（{address}）：{error}"))?
        {
            match TcpStream::connect_timeout(&socket, timeout) {
                Ok(stream) => {
                    let _ = stream.set_read_timeout(Some(timeout));
                    let _ = stream.set_write_timeout(Some(timeout));
                    let _ = stream.set_nodelay(true);
                    return Ok(Self {
                        stream,
                        buffer: Vec::new(),
                        timeout,
                    });
                }
                Err(error) => last_error = error.to_string(),
            }
        }
        Err(format!("连接 FTP 失败（{address}）：{last_error}"))
    }

    /// 读一行（`\r\n` 结尾）；超时或对端关闭都给中文错误。
    fn read_line(&mut self) -> Result<String, String> {
        loop {
            if let Some(index) = self.buffer.iter().position(|byte| *byte == b'\n') {
                let mut line: Vec<u8> = self.buffer.drain(..=index).collect();
                while line.last().is_some_and(|byte| *byte == b'\n' || *byte == b'\r') {
                    line.pop();
                }
                return Ok(String::from_utf8_lossy(&line).to_string());
            }
            let mut chunk = [0u8; 1024];
            match self.stream.read(&mut chunk) {
                Ok(0) => return Err("FTP 服务器提前关闭了连接".to_string()),
                Ok(count) => self.buffer.extend_from_slice(&chunk[..count]),
                Err(error) => {
                    return Err(match error.kind() {
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut => {
                            format!("FTP 等待回复超时（{} 毫秒）", self.timeout.as_millis())
                        }
                        _ => format!("FTP 读取失败：{error}"),
                    })
                }
            }
        }
    }

    /// 读一条完整回复：`123-…` 多行要读到 `123 …` 为止。
    fn read_reply(&mut self) -> Result<Reply, String> {
        let first = self.read_line()?;
        if first.len() < 3 {
            return Err(format!("FTP 回复格式不对：{first}"));
        }
        let code: u16 = first[..3]
            .parse()
            .map_err(|_| format!("FTP 回复缺少状态码：{first}"))?;
        let mut text = first[4.min(first.len())..].trim().to_string();
        if first.as_bytes().get(3) == Some(&b'-') {
            loop {
                let line = self.read_line()?;
                let done = line.len() >= 4
                    && line[..3].parse::<u16>().ok() == Some(code)
                    && line.as_bytes().get(3) == Some(&b' ');
                let piece = line[4.min(line.len())..].trim().to_string();
                if !piece.is_empty() {
                    if !text.is_empty() {
                        text.push(' ');
                    }
                    text.push_str(&piece);
                }
                if done {
                    break;
                }
            }
        }
        Ok(Reply { code, text })
    }

    fn send(&mut self, command: &str) -> Result<Reply, String> {
        let line = format!("{command}\r\n");
        self.stream
            .write_all(line.as_bytes())
            .and_then(|_| self.stream.flush())
            .map_err(|error| format!("FTP 发送命令失败（{command}）：{error}"))?;
        self.read_reply()
    }

    /// 期望某个状态码；不匹配就把服务器原文带出去。
    fn expect(&mut self, command: &str, accept: &[u16]) -> Result<Reply, String> {
        let reply = self.send(command)?;
        if accept.contains(&reply.code) {
            Ok(reply)
        } else {
            Err(format!(
                "FTP 命令 {command} 被拒绝：{} {}",
                reply.code, reply.text
            ))
        }
    }
}

/// 解析 `227 Entering Passive Mode (h1,h2,h3,h4,p1,p2)`。
pub fn parse_pasv(text: &str) -> Result<(String, u16), String> {
    let start = text
        .find('(')
        .ok_or_else(|| format!("PASV 回复里没有括号：{text}"))?;
    let end = text[start..]
        .find(')')
        .map(|offset| start + offset)
        .ok_or_else(|| format!("PASV 回复括号不完整：{text}"))?;
    let numbers: Vec<&str> = text[start + 1..end].split(',').map(str::trim).collect();
    if numbers.len() != 6 {
        return Err(format!("PASV 回复应有 6 段数字：{text}"));
    }
    let mut octets = Vec::with_capacity(4);
    for item in &numbers[..4] {
        octets.push(
            item.parse::<u8>()
                .map_err(|_| format!("PASV 回复里的 IP 段无法解析：{text}"))?,
        );
    }
    let high: u16 = numbers[4]
        .parse()
        .map_err(|_| format!("PASV 回复里的端口高位无法解析：{text}"))?;
    let low: u16 = numbers[5]
        .parse()
        .map_err(|_| format!("PASV 回复里的端口低位无法解析：{text}"))?;
    let port = high * 256 + low;
    if port == 0 {
        return Err(format!("PASV 回复里的端口为 0：{text}"));
    }
    Ok((
        format!("{}.{}.{}.{}", octets[0], octets[1], octets[2], octets[3]),
        port,
    ))
}

/// 真正干活：登录 → TYPE I → CWD → PASV → STOR → 写入 → 关数据连接 → 确认码 → QUIT。
///
/// 返回一句中文结果（含最终文件名与字节数），失败时返回服务器原文。
pub fn upload_blocking(
    config: &FtpConfig,
    remote_dir: Option<&str>,
    file_name: &str,
    content: &[u8],
) -> Result<String, String> {
    let file_name = validate_file_name(file_name)?;
    if content.len() > MAX_FILE_BYTES {
        return Err(format!("上传内容超过 {MAX_FILE_BYTES} 字节上限"));
    }
    let mut control = Control::connect(&config.host, config.port, config.timeout_ms)?;
    let banner = control.read_reply()?;
    if banner.code / 100 != 2 {
        return Err(format!("FTP 服务器拒绝了连接：{} {}", banner.code, banner.text));
    }

    let user_reply = control.send(&format!("USER {}", config.user))?;
    match user_reply.code {
        230 => {}
        331 => {
            let password = config.password.clone().unwrap_or_default();
            control.expect(&format!("PASS {password}"), &[202, 230])?;
        }
        other => {
            return Err(format!(
                "FTP 账号 {other} 被拒绝：{} {}",
                user_reply.code, user_reply.text
            ))
        }
    }

    control.expect("TYPE I", &[200])?;

    let directory = remote_dir
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .or_else(|| config.dir.clone());
    if let Some(dir) = &directory {
        control.expect(&format!("CWD {dir}"), &[250])?;
    }

    let pasv = control.expect("PASV", &[227])?;
    let (data_host, data_port) = parse_pasv(&pasv.text)?;
    let timeout = Duration::from_millis(config.timeout_ms);
    let mut data = TcpStream::connect_timeout(
        &format!("{data_host}:{data_port}")
            .to_socket_addrs()
            .map_err(|error| format!("FTP 数据通道地址无法解析：{error}"))?
            .next()
            .ok_or_else(|| "FTP 数据通道地址为空".to_string())?,
        timeout,
    )
    .map_err(|error| format!("连接 FTP 数据通道失败（{data_host}:{data_port}）：{error}"))?;
    let _ = data.set_write_timeout(Some(timeout));
    let _ = data.set_nodelay(true);

    let opened = control.send(&format!("STOR {file_name}"))?;
    if opened.code != 150 && opened.code != 125 {
        return Err(format!(
            "FTP STOR 被拒绝：{} {}",
            opened.code, opened.text
        ));
    }

    data.write_all(content)
        .and_then(|_| data.flush())
        .map_err(|error| format!("FTP 上传内容失败：{error}"))?;
    let _ = data.shutdown(std::net::Shutdown::Write);
    drop(data);

    let done = control.read_reply()?;
    if done.code != 226 && done.code != 250 {
        return Err(format!("FTP 上传未确认：{} {}", done.code, done.text));
    }
    let _ = control.send("QUIT");

    let full = match &directory {
        Some(dir) => format!("{dir}/{file_name}"),
        None => file_name,
    };
    Ok(format!(
        "FTP 已上传 {full}（{} 字节，确认码 {}）",
        content.len(),
        done.code
    ))
}

/// 异步投递（阻塞网络操作放到 blocking 线程池）。
pub async fn deliver_ftp(config: FtpConfig, target: String, payload: String) -> Result<String, String> {
    match tokio::task::spawn_blocking(move || deliver_ftp_blocking(&config, &target, &payload)).await {
        Ok(result) => result,
        Err(error) => Err(format!("FTP 投递任务失败：{error}")),
    }
}

pub fn deliver_ftp_blocking(config: &FtpConfig, target: &str, payload: &str) -> Result<String, String> {
    let (payload_name, content, payload_dir) = parse_ftp_payload(payload)?;
    let file_name = resolve_file_name(config, payload_name, target, chrono::Utc::now())?;
    let dir = payload_dir.or_else(|| config.dir.clone());
    let mut body = content.into_bytes();
    if !body.ends_with(b"\n") {
        body.push(b'\n');
    }
    upload_blocking(config, dir.as_deref(), &file_name, &body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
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

    /// 假 FTP 服务器的返回值：端口 + 收到的命令行 + 落盘的正文。
type FakeFtp = (u16, Arc<Mutex<Vec<String>>>, Arc<Mutex<Vec<u8>>>);

/// 假 FTP 服务器：只实现应答 + PASV + STOR，够覆盖投递链路。
    fn spawn_fake_ftp() -> FakeFtp {
        let listener = TcpListener::bind("127.0.0.1:0").expect("绑定假 FTP 端口");
        let port = listener.local_addr().unwrap().port();
        let commands = Arc::new(Mutex::new(Vec::new()));
        let stored = Arc::new(Mutex::new(Vec::new()));
        let commands_handle = commands.clone();
        let stored_handle = stored.clone();
        thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let _ = stream.write_all(b"220 fake ftp ready\r\n");
            let mut buffer: Vec<u8> = Vec::new();
            let mut file_data: Vec<u8> = Vec::new();
            let mut data_listener: Option<TcpListener> = None;
            loop {
                let mut chunk = [0u8; 512];
                let read = match stream.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(count) => count,
                    Err(_) => break,
                };
                buffer.extend_from_slice(&chunk[..read]);
                while let Some(index) = buffer.iter().position(|byte| *byte == b'\n') {
                    let line: Vec<u8> = buffer.drain(..=index).collect();
                    let command = String::from_utf8_lossy(&line).trim().to_string();
                    if command.is_empty() {
                        continue;
                    }
                    commands_handle.lock().unwrap().push(command.clone());
                    let upper = command.to_uppercase();
                    if upper.starts_with("USER") {
                        let _ = stream.write_all(b"331 need password\r\n");
                    } else if upper.starts_with("PASS") {
                        let _ = stream.write_all(b"230 logged in\r\n");
                    } else if upper.starts_with("TYPE") {
                        let _ = stream.write_all(b"200 type set\r\n");
                    } else if upper.starts_with("CWD") {
                        let _ = stream.write_all(b"250 directory changed\r\n");
                    } else if upper == "PASV" {
                        let data_listener_local =
                            TcpListener::bind("127.0.0.1:0").expect("绑定假数据端口");
                        let data_port = data_listener_local.local_addr().unwrap().port();
                        let reply = format!(
                            "227 Entering Passive Mode (127,0,0,1,{},{}).\r\n",
                            data_port / 256,
                            data_port % 256
                        );
                        let _ = stream.write_all(reply.as_bytes());
                        data_listener = Some(data_listener_local);
                    } else if upper.starts_with("STOR") {
                        let _ = stream.write_all(b"150 opening data connection\r\n");
                        if let Some(listener) = data_listener.take() {
                            if let Ok((mut data, _)) = listener.accept() {
                                let mut collected: Vec<u8> = Vec::new();
                                let mut chunk = [0u8; 1024];
                                while let Ok(count) = data.read(&mut chunk) {
                                    if count == 0 {
                                        break;
                                    }
                                    collected.extend_from_slice(&chunk[..count]);
                                }
                                file_data = collected.clone();
                                *stored_handle.lock().unwrap() = collected;
                            }
                        }
                        let _ = stream.write_all(b"226 transfer complete\r\n");
                    } else if upper == "QUIT" {
                        let _ = stream.write_all(b"221 bye\r\n");
                        return;
                    }
                }
            }
            let _ = file_data;
        });
        (port, commands, stored)
    }

    #[test]
    fn missing_host_is_reported_as_unconfigured_with_env_names() {
        let status = ftp_status_from_lookup(getter(&[]));
        assert!(!status.configured());
        assert!(status.missing_config().iter().any(|item| item.contains(FTP_ENV_HOST)));
        assert!(status.reason().unwrap().contains("未配置 FTP 主机"));
    }

    #[test]
    fn full_configuration_keeps_password_private() {
        let status = ftp_status_from_lookup(getter(&[
            (FTP_ENV_HOST, "ftp.cepri.local"),
            (FTP_ENV_PORT, "2121"),
            (FTP_ENV_USER, "cepri"),
            (FTP_ENV_PASSWORD, "p@ss-round51"),
            (FTP_ENV_DIR, "tide/wave/"),
            (FTP_ENV_FILE_NAME, "alarm-${date}.json"),
            (FTP_ENV_TIMEOUT_MS, "9000"),
        ]));
        let config = status.config().expect("应已配置");
        assert_eq!(config.host, "ftp.cepri.local");
        assert_eq!(config.port, 2121);
        assert_eq!(config.user, "cepri");
        assert_eq!(config.dir.as_deref(), Some("tide/wave"));
        assert_eq!(config.timeout_ms, 9000);
        let detail = config.detail_json();
        assert_eq!(detail["auth"], true);
        assert_eq!(detail["mode"], "passive");
        assert!(detail.get("password").is_none());
        let text = detail.to_string();
        assert!(!text.contains("p@ss-round51"));
    }

    #[test]
    fn anonymous_login_is_allowed_by_default() {
        let status = ftp_status_from_lookup(getter(&[(FTP_ENV_HOST, "ftp.cepri.local")]));
        let config = status.config().expect("配了主机就算已配置");
        assert_eq!(config.user, "anonymous");
        assert!(!config.has_password());
        assert_eq!(config.port, DEFAULT_PORT);
    }

    #[test]
    fn payload_accepts_json_and_plain_text() {
        let (name, content, dir) =
            parse_ftp_payload(r#"{"file_name":"alarm-1.json","content":"线路跳闸","remote_dir":"/tide"}"#)
                .expect("JSON payload 应可解析");
        assert_eq!(name.as_deref(), Some("alarm-1.json"));
        assert_eq!(content, "线路跳闸");
        assert_eq!(dir.as_deref(), Some("/tide"));

        let (name, content, dir) = parse_ftp_payload("线路跳闸\n").expect("纯文本 payload 应可解析");
        assert!(name.is_none());
        assert!(dir.is_none());
        assert_eq!(content, "线路跳闸");

        assert!(parse_ftp_payload("   ").is_err());
        assert!(parse_ftp_payload(r#"{"file_name":"a.json"}"#).is_err());
    }

    #[test]
    fn file_name_validation_rejects_paths_and_control_characters() {
        assert!(validate_file_name("a.json").is_ok());
        assert!(validate_file_name("../a.json").is_err());
        assert!(validate_file_name("a\\b.json").is_err());
        assert!(validate_file_name("a\u{0}b.json").is_err());
        assert!(validate_file_name("  ").is_err());
    }

    #[test]
    fn file_name_prefers_payload_then_target_then_template() {
        let config = FtpConfig::new("127.0.0.1", 21, "anonymous");
        let now = chrono::DateTime::parse_from_rfc3339("2026-10-20T01:02:03Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        assert_eq!(
            resolve_file_name(&config, Some("alarm-custom.json".to_string()), "x", now).unwrap(),
            "alarm-custom.json"
        );
        assert_eq!(
            resolve_file_name(&config, None, "alarm-target.json", now).unwrap(),
            "alarm-target.json"
        );
        assert_eq!(
            resolve_file_name(&config, None, "", now).unwrap(),
            "wave-alarm-20261020010203.json"
        );
        assert_eq!(
            resolve_file_name(&config, None, "some device", now).unwrap(),
            "wave-alarm-20261020010203.json"
        );
    }

    #[test]
    fn pasv_reply_is_parsed_into_host_and_port() {
        let (host, port) = parse_pasv("Entering Passive Mode (127,0,0,1,19,136).").expect("应可解析");
        assert_eq!(host, "127.0.0.1");
        assert_eq!(port, 19 * 256 + 136);
        assert!(parse_pasv("no parens").is_err());
        assert!(parse_pasv("(1,2,3)").is_err());
        assert!(parse_pasv("(1,2,3,4,0,0)").is_err());
    }

    #[test]
    fn upload_sends_standard_command_sequence_and_file_bytes() {
        let (port, commands, stored) = spawn_fake_ftp();
        let config = FtpConfig::new("127.0.0.1", port, "cepri")
            .with_password("p@ss-round51")
            .with_dir("tide/wave");
        let result = upload_blocking(&config, None, "alarm-9.json", b"{\"line\":\"yangma\"}\n")
            .expect("假服务器应完成上传");
        assert!(result.contains("FTP 已上传 tide/wave/alarm-9.json"));
        assert!(result.contains("确认码 226"));
        let commands = commands.lock().unwrap().clone();
        assert!(commands.iter().any(|item| item == "USER cepri"));
        assert!(commands.iter().any(|item| item == "PASS p@ss-round51"));
        assert!(commands.iter().any(|item| item == "TYPE I"));
        assert!(commands.iter().any(|item| item == "CWD tide/wave"));
        assert!(commands.iter().any(|item| item == "PASV"));
        assert!(commands.iter().any(|item| item == "STOR alarm-9.json"));
        let stored = stored.lock().unwrap().clone();
        assert_eq!(stored, b"{\"line\":\"yangma\"}\n");
    }

    #[test]
    fn upload_reports_rejection_with_server_text() {
        // 端口关着：连接就失败，错误信息必须带地址，方便现场定位。
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let config = FtpConfig::new("127.0.0.1", port, "cepri");
        let error = upload_blocking(&config, None, "alarm-1.json", b"x").unwrap_err();
        assert!(error.contains("连接 FTP 失败") || error.contains("FTP 服务器提前关闭了连接"));
    }

    #[tokio::test]
    async fn deliver_ftp_reports_unconfigured_channel_honestly() {
        let status = ftp_status_from_lookup(getter(&[]));
        assert!(!status.configured());
        // 通过 Gateways 的口径：未配置时投递必须报错，不能返回「已上传」。
        let gateways = crate::push_gateway::Gateways::from_lookup(getter(&[]));
        let error = gateways
            .deliver(CHANNEL_FTP, String::new(), "正文".to_string())
            .await
            .unwrap_err();
        assert!(error.contains("FTP 渠道未配置"), "实际错误：{error}");
    }
}
