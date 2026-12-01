//! 需求②：远程接入（frp 隧道）的 Windows 侧诊断。
//!
//! 口径先说清楚（与前端、运维手册、契约保持一致）：
//!
//! - 本接口只**读**本机 frp 目录、`frpc` 配置与日志，输出「目录 / 可执行文件 / 配置 / 服务 / 隧道」五段状态；
//! - 配置里的 `auth.token` 只回报「已配置 / 未配置」，绝不回传明文，也不提供改 token 的接口；
//! - 本接口不启停隧道：启停走进程管理 `POST /api/v2/ops/processes/FaultLocation-FRPC/restart`，
//!   未安装该服务时如实返回 `not_installed`；
//! - 远端 `frps` 的 `allowPorts` 与云安全组放行属于 ECS 侧配置，本机无法自行放行；
//!   遇到 `start error: port not allowed` 只如实报告并给出下一步，不假装隧道已通。
//!
//! 配置解析只覆盖 frpc 真正用到的那几个键（serverAddr / serverPort / auth.* / transport.tls.enable /
//! `[[proxies]]`），不引第三方 TOML 依赖：解析出来的字段全部回给前端与契约测试，解析不了的键直接忽略。

use std::path::{Path, PathBuf};

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use serde_json::{json, Value};

use crate::auth;
use crate::ops_processes::{current_probe, ProbeError, FRPC_SERVICE_NAME};
use crate::AppState;

/// 页面上直接展示的口径，避免前端与后端各写一份。
pub const REMOTE_ACCESS_CALIBER: &str = "只读诊断本机 frp 客户端：目录、frpc.exe、配置摘要（token 只报是否配置）、\
FaultLocation-FRPC 服务状态、frpc 日志里最后一段结果。配置里没有把 token 打进接口，也没有改 token 的入口；\
启停隧道走进程管理里的 FaultLocation-FRPC 重启。远端 frps 的 allowPorts 与云安全组放行属于 ECS 侧，\
本机无法自行放行——日志出现「port not allowed」就说明卡在那里，需要 ECS 侧放行后再重启隧道。";

/// 默认的 frp 目录（上位机 Flutter 侧也固定用这个目录）。
pub const DEFAULT_FRPC_DIR: &str = r"C:\frp";

/// 平台自用的 frpc 配置文件名：与上位机的 frpc.toml 分开，避免争用同一个 proxy 名与远端端口。
pub const ADMIN_CONFIG_NAME: &str = "frpc-admin.toml";

/// 平台自用的 frpc 日志文件名（配置里 log.to 指向它）。
pub const ADMIN_LOG_NAME: &str = "frpc-admin.log";

/// 日志回传的最大行数：够定位，不把整份日志塞进响应。
pub const LOG_TAIL_LINES: usize = 20;

/// 9000 分流的后台出口：在本机落地的原始帧监听服务名。
pub const LEGACY_SERVICE_NAME: &str = "FaultLocation-Ingest-Legacy";

/// 9002 出口的默认绑定地址（ingest `--legacy-tcp-server` 读同名环境变量）。
pub const DEFAULT_LEGACY_BIND: &str = "127.0.0.1:18445";

/// 探测监听用的超时：本机回环，200ms 足够，不让诊断接口被拖慢。
pub const LISTEN_PROBE_TIMEOUT_MS: u64 = 200;

/// 9002 出口的边界说明：它只解析原始帧并回包，不落盘不入库。
pub const LEGACY_EXIT_NOTE: &str = "9002 出口是 ECS 分流中继抄送给后台的那一路：本机用 `fault-platform-ingest --legacy-tcp-server` 只监听 127.0.0.1:18445，收到原始帧后解析并回包，不落盘、不入库；波形入库仍走 18443 的 API。监听状态由本接口现探，服务启停走进程管理里的 FaultLocation-Ingest-Legacy 重启。";

/// 一条 frpc 代理（对应 `[[proxies]]`）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ProxyEntry {
    /// 代理名，frps 侧按名字区分。
    pub name: String,
    /// 代理类型，常见为 tcp。
    #[serde(rename = "type")]
    pub kind: String,
    /// 本地监听地址。
    pub local_ip: String,
    /// 本地端口。
    pub local_port: u16,
    /// 远端（ECS）端口。
    pub remote_port: u16,
}

/// 从 frpc 配置里解析出来的摘要（不含 token 明文）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct FrpcConfig {
    /// frps 地址。
    pub server_addr: String,
    /// frps 控制端口。
    pub server_port: u16,
    /// 是否开启 frp 自带的 TLS。
    pub tls: bool,
    /// 认证方式（如 token）。
    pub auth_method: String,
    /// token 是否已配置（不保存值本身）。
    pub token_configured: bool,
    /// 代理清单。
    pub proxies: Vec<ProxyEntry>,
}

/// 日志里最后一段可判断的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TunnelStatus {
    /// 还没有日志。
    NoLog,
    /// 登录成功且代理已添加。
    Connected,
    /// 登录成功但远端端口没放行（ECS 侧 allowPorts / 安全组）。
    PortRejected,
    /// 登录成功但代理启动失败（其它原因）。
    ProxyError,
    /// 连不上 frps 或认证失败。
    LoginFailed,
    /// 日志里没有能识别的行。
    Unknown,
}

impl TunnelStatus {
    /// 契约里的状态字符串。
    pub fn as_str(self) -> &'static str {
        match self {
            TunnelStatus::NoLog => "no_log",
            TunnelStatus::Connected => "connected",
            TunnelStatus::PortRejected => "port_rejected",
            TunnelStatus::ProxyError => "proxy_error",
            TunnelStatus::LoginFailed => "login_failed",
            TunnelStatus::Unknown => "unknown",
        }
    }

    /// 中文标签。
    pub fn label_cn(self) -> &'static str {
        match self {
            TunnelStatus::NoLog => "暂无日志",
            TunnelStatus::Connected => "隧道已建立",
            TunnelStatus::PortRejected => "远端端口未放行",
            TunnelStatus::ProxyError => "代理启动失败",
            TunnelStatus::LoginFailed => "连不上 frps",
            TunnelStatus::Unknown => "状态未知",
        }
    }

    /// 下一步提示：空字符串表示没有额外提示。
    pub fn hint(self) -> &'static str {
        match self {
            TunnelStatus::PortRejected => {
                "ECS 侧 frps 的 allowPorts 没放行这个 remotePort（或安全组没放行），需要改 ECS 配置后重启隧道；本机无法自行放行。"
            }
            TunnelStatus::LoginFailed => "检查 serverAddr / serverPort 是否可达、token 是否正确。",
            TunnelStatus::ProxyError => "看日志里的 start error 原文，多数是本地端口没监听或远端端口被占用。",
            TunnelStatus::Connected => "远端端口已通；对外访问请在 ECS 侧做 TLS 终结，避免口令与 token 明文过公网。",
            TunnelStatus::NoLog | TunnelStatus::Unknown => "等隧道跑起来后再刷新；日志路径见本区块。",
        }
    }
}

/// 去掉 TOML 值两端的引号与行尾注释。
fn unquote(value: &str) -> String {
    let trimmed = value.trim();
    let without_comment = match trimmed.find(" #") {
        Some(index) => &trimmed[..index],
        None => trimmed,
    };
    without_comment
        .trim()
        .trim_matches('"')
        .trim_matches('\'')
        .to_string()
}

/// 解析 frpc 配置：支持 `[auth]` / `[transport.tls]` 表，也支持 `auth.method = "token"` 这类点号键。
pub fn parse_config(text: &str) -> FrpcConfig {
    let mut config = FrpcConfig::default();
    let mut section = String::new();
    let mut current: Option<ProxyEntry> = None;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(name) = line.strip_prefix("[[").and_then(|rest| rest.strip_suffix("]]")) {
            if let Some(proxy) = current.take() {
                config.proxies.push(proxy);
            }
            section = name.trim().to_string();
            current = Some(ProxyEntry::default());
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|rest| rest.strip_suffix(']')) {
            section = name.trim().to_string();
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let mut key = key.trim().to_string();
        let mut section = section.clone();
        // 点号键：`auth.method = "token"` 等价于 `[auth]` 表里的 `method`。
        if let Some((prefix, leaf)) = key.clone().rsplit_once('.') {
            section = prefix.to_string();
            key = leaf.to_string();
        }
        let value = unquote(value);
        match section.as_str() {
            "" => match key.as_str() {
                "serverAddr" => config.server_addr = value,
                "serverPort" => config.server_port = value.parse().unwrap_or(0),
                _ => {}
            },
            "auth" => match key.as_str() {
                "method" => config.auth_method = value,
                "token" => config.token_configured = !value.is_empty(),
                _ => {}
            },
            "transport.tls" => {
                if key == "enable" {
                    config.tls = value.eq_ignore_ascii_case("true");
                }
            }
            other => {
                if other.starts_with("proxies") {
                    if let Some(proxy) = current.as_mut() {
                        match key.as_str() {
                            "name" => proxy.name = value,
                            "type" => proxy.kind = value,
                            "localIP" => proxy.local_ip = value,
                            "localPort" => proxy.local_port = value.parse().unwrap_or(0),
                            "remotePort" => proxy.remote_port = value.parse().unwrap_or(0),
                            _ => {}
                        }
                    }
                }
            }
        }
    }
    if let Some(proxy) = current.take() {
        config.proxies.push(proxy);
    }
    config
}

/// 从日志尾部认隧道状态；最后出现的判定行优先。
pub fn classify_log(lines: &[String]) -> (TunnelStatus, Option<String>) {
    let mut status = TunnelStatus::NoLog;
    let mut detail = None;
    for line in lines {
        let lowered = line.to_ascii_lowercase();
        let matched = if lowered.contains("port not allowed") {
            Some(TunnelStatus::PortRejected)
        } else if lowered.contains("start error:") {
            Some(TunnelStatus::ProxyError)
        } else if lowered.contains("login to server failed")
            || lowered.contains("connect to server error")
            || lowered.contains("auth failed")
            || lowered.contains("authentication failed")
        {
            Some(TunnelStatus::LoginFailed)
        } else if lowered.contains("login to server success") || lowered.contains("proxy added") {
            Some(TunnelStatus::Connected)
        } else {
            None
        };
        if let Some(next) = matched {
            status = next;
            detail = Some(line.trim().to_string());
        }
    }
    if status == TunnelStatus::NoLog && !lines.is_empty() {
        status = TunnelStatus::Unknown;
    }
    (status, detail)
}

/// frp 相关的本机路径。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrpPaths {
    /// frp 目录。
    pub dir: PathBuf,
    /// frpc 可执行文件。
    pub executable: PathBuf,
    /// 平台自用的 frpc 配置。
    pub config: PathBuf,
    /// 平台自用的 frpc 日志。
    pub log: PathBuf,
}

/// 目录解析：显式传入优先，否则回落到默认目录（纯函数，便于单测）。
pub fn resolve_dir(explicit: Option<&str>, fallback: &Path) -> PathBuf {
    match explicit.map(str::trim) {
        Some(value) if !value.is_empty() => PathBuf::from(value),
        _ => fallback.to_path_buf(),
    }
}

/// 读环境变量得到的路径。
pub fn paths_from_env() -> FrpPaths {
    let dir = resolve_dir(
        std::env::var("FAULT_PLATFORM_FRPC_DIR").ok().as_deref(),
        Path::new(DEFAULT_FRPC_DIR),
    );
    let config_name = std::env::var("FAULT_PLATFORM_FRPC_CONFIG")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| ADMIN_CONFIG_NAME.to_string());
    let log_name = std::env::var("FAULT_PLATFORM_FRPC_LOG")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| ADMIN_LOG_NAME.to_string());
    FrpPaths {
        executable: dir.join("frpc.exe"),
        config: dir.join(config_name),
        log: dir.join(log_name),
        dir,
    }
}

/// 读文件尾部若干行；文件不存在返回空。
fn tail_lines(path: &Path, limit: usize) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut lines: Vec<String> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| line.to_string())
        .collect();
    if lines.len() > limit {
        lines = lines.split_off(lines.len() - limit);
    }
    lines
}

fn file_bytes(path: &Path) -> Option<u64> {
    std::fs::metadata(path).ok().map(|meta| meta.len())
}

/// 解析 9002 出口的绑定地址：环境变量优先，空值与缺省都回落到默认。
pub fn resolve_legacy_bind(explicit: Option<&str>) -> String {
    match explicit.map(str::trim) {
        Some(value) if !value.is_empty() => value.to_string(),
        _ => DEFAULT_LEGACY_BIND.to_string(),
    }
}

/// 现探本机端口是否在监听；返回（是否在听，失败原因）。只连不发，不触发业务。
pub async fn probe_listen(addr: &str) -> (bool, Option<String>) {
    let attempt = tokio::time::timeout(
        std::time::Duration::from_millis(LISTEN_PROBE_TIMEOUT_MS),
        tokio::net::TcpStream::connect(addr),
    )
    .await;
    match attempt {
        Ok(Ok(_stream)) => (true, None),
        Ok(Err(error)) => (false, Some(format!("连不上本机端口：{error}"))),
        Err(_) => (
            false,
            Some(format!("{LISTEN_PROBE_TIMEOUT_MS} 毫秒内没连上本机端口")),
        ),
    }
}

/// 服务段的快照：未安装时 installed=false，state=not_installed。
fn service_snapshot() -> Value {
    service_snapshot_of(FRPC_SERVICE_NAME)
}

/// 指定服务的快照（FRPC 与 9002 出口共用同一套查询与口径）。
fn service_snapshot_of(name: &'static str) -> Value {
    match current_probe().query(name) {
        Ok(snapshot) => json!({
            "name": name,
            "installed": true,
            "state": snapshot.state.as_str(),
            "state_label": snapshot.state.label_cn(),
            "pid": snapshot.pid,
        }),
        Err(ProbeError::NotInstalled) => json!({
            "name": name,
            "installed": false,
            "state": "not_installed",
            "state_label": "未安装",
            "pid": Value::Null,
        }),
        Err(ProbeError::Failed(reason)) => json!({
            "name": name,
            "installed": false,
            "state": "unknown",
            "state_label": "未知",
            "pid": Value::Null,
            "reason": reason,
        }),
    }
}

/// `GET /api/v2/ops/frp`：只读诊断，权限沿用进程管理。
pub async fn remote_access(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(response) = auth::require_v2(&state, &headers, "ops.manage").await {
        return response;
    }
    (StatusCode::OK, axum::Json(snapshot().await)).into_response()
}

/// 共享只读快照；各路由在调用前分别验证权限。
pub async fn snapshot() -> Value {
    let paths = paths_from_env();
    let dir_exists = paths.dir.is_dir();
    let executable_bytes = file_bytes(&paths.executable);
    let config_text = std::fs::read_to_string(&paths.config).ok();
    let config = config_text.as_deref().map(parse_config);
    let log_lines = tail_lines(&paths.log, LOG_TAIL_LINES);
    let (status, detail) = classify_log(&log_lines);
    let legacy_bind = resolve_legacy_bind(
        std::env::var("FAULT_PLATFORM_LEGACY_TCP_BIND")
            .ok()
            .as_deref(),
    );
    let (legacy_listening, legacy_reason) = probe_listen(&legacy_bind).await;
    let mut proxy_listeners = Vec::new();
    if let Some(config) = &config {
        for proxy in config.proxies.iter().take(32) {
            let ip = if proxy.local_ip.is_empty() || proxy.local_ip == "0.0.0.0" { "127.0.0.1" } else { &proxy.local_ip };
            let address = if ip.contains(':') { format!("[{ip}]:{}", proxy.local_port) } else { format!("{ip}:{}", proxy.local_port) };
            // 仅探测本机回环，不对配置里的任意远端地址发起探测。
            let loopback = ip.parse::<std::net::IpAddr>().map(|ip| ip.is_loopback()).unwrap_or(false);
            let listening = if loopback { Some(probe_listen(&address).await.0) } else { None };
            proxy_listeners.push(json!({"name": proxy.name, "address": address, "listening": listening, "remote_port": proxy.remote_port}));
        }
    }
    json!({
        "dir": paths.dir.display().to_string(),
        "dir_exists": dir_exists,
        "executable": {
            "path": paths.executable.display().to_string(),
            "present": executable_bytes.is_some(),
            "bytes": executable_bytes,
        },
        "config": {
            "path": paths.config.display().to_string(),
            "present": config.is_some(),
            "server_addr": config.as_ref().map(|value| value.server_addr.clone()),
            "server_port": config.as_ref().map(|value| value.server_port),
            "tls": config.as_ref().map(|value| value.tls),
            "auth_method": config.as_ref().map(|value| value.auth_method.clone()),
            "token_configured": config.as_ref().map(|value| value.token_configured),
            "proxies": config.as_ref().map(|value| value.proxies.clone()).unwrap_or_default(),
        },
        "service": service_snapshot(),
        "proxy_listeners": proxy_listeners,
        "log": {
            "path": paths.log.display().to_string(),
            "present": !log_lines.is_empty(),
            "status": status.as_str(),
            "status_label": status.label_cn(),
            "detail": detail,
            "hint": status.hint(),
            "lines": log_lines,
        },
        "legacy_exit": {
            "service": service_snapshot_of(LEGACY_SERVICE_NAME),
            "listen": legacy_bind,
            "listening": legacy_listening,
            "reason": legacy_reason,
            "note": LEGACY_EXIT_NOTE,
        },
        "generated_at": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        "caliber": REMOTE_ACCESS_CALIBER,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn admin_config() -> &'static str {
        "serverAddr = \"47.97.60.48\"\n\
         serverPort = 7000\n\
         auth.method = \"token\"\n\
         auth.token = \"deadbeef\"\n\
         transport.tls.enable = true\n\
         \n\
         [[proxies]]\n\
         name = \"fault18443\"\n\
         type = \"tcp\"\n\
         localIP = \"127.0.0.1\"\n\
         localPort = 18443\n\
         remotePort = 19443\n"
    }

    #[test]
    fn parses_admin_config_summary_without_token_value() {
        let config = parse_config(admin_config());
        assert_eq!(config.server_addr, "47.97.60.48");
        assert_eq!(config.server_port, 7000);
        assert!(config.tls);
        assert_eq!(config.auth_method, "token");
        assert!(config.token_configured);
        assert_eq!(config.proxies.len(), 1);
        let proxy = &config.proxies[0];
        assert_eq!(proxy.name, "fault18443");
        assert_eq!(proxy.kind, "tcp");
        assert_eq!(proxy.local_ip, "127.0.0.1");
        assert_eq!(proxy.local_port, 18443);
        assert_eq!(proxy.remote_port, 19443);
        // 摘要序列化里不能出现 token 明文。
        let text = serde_json::to_string(&config).unwrap();
        assert!(!text.contains("deadbeef"), "摘要里不许出现 token 明文：{text}");
    }

    #[test]
    fn parses_table_sections_and_ignores_unknown_keys() {
        let text = "[auth]\n\
                    method = 'token'\n\
                    token = \"abc\"\n\
                    \n\
                    [transport.tls]\n\
                    enable = false\n\
                    \n\
                    [[proxies]]\n\
                    name = \"gbt9000\"\n\
                    type = \"tcp\"\n\
                    localPort = 9000\n\
                    remotePort = 9000\n\
                    unknownKey = 1\n";
        let config = parse_config(text);
        assert_eq!(config.auth_method, "token");
        assert!(config.token_configured);
        assert!(!config.tls);
        assert_eq!(config.proxies.len(), 1);
        assert_eq!(config.proxies[0].name, "gbt9000");
        assert_eq!(config.proxies[0].remote_port, 9000);
    }

    #[test]
    fn classifies_tunnel_log_tail() {
        let connected = vec![
            "2026-10-22 13:09:51.033 [I] [client/service.go:287] login to server success, get run id [abc]"
                .to_string(),
            "2026-10-22 13:09:51.034 [I] [proxy/proxy_manager.go:173] proxy added: [fault18443]"
                .to_string(),
        ];
        assert_eq!(classify_log(&connected).0, TunnelStatus::Connected);

        let rejected = vec![
            "login to server success, get run id [abc]".to_string(),
            "proxy added: [fault18443]".to_string(),
            "[W] [client/control.go:166] [abc] [fault18443] start error: port not allowed".to_string(),
        ];
        let (status, detail) = classify_log(&rejected);
        assert_eq!(status, TunnelStatus::PortRejected);
        assert!(detail.unwrap().contains("port not allowed"));

        let failed = vec!["[E] login to server failed: dial tcp 47.97.60.48:7000: i/o timeout".to_string()];
        assert_eq!(classify_log(&failed).0, TunnelStatus::LoginFailed);

        assert_eq!(classify_log(&[]).0, TunnelStatus::NoLog);
        assert_eq!(classify_log(&["随便一行".to_string()]).0, TunnelStatus::Unknown);
    }

    #[test]
    fn caliber_states_read_only_and_ecs_boundary() {
        assert!(REMOTE_ACCESS_CALIBER.contains("token"));
        assert!(REMOTE_ACCESS_CALIBER.contains("port not allowed"));
        assert!(REMOTE_ACCESS_CALIBER.contains("ECS"));
        assert!(REMOTE_ACCESS_CALIBER.contains("只读"));
    }

    #[test]
    fn resolves_legacy_bind_with_default_and_override() {
        assert_eq!(resolve_legacy_bind(None), DEFAULT_LEGACY_BIND);
        assert_eq!(resolve_legacy_bind(Some("   ")), DEFAULT_LEGACY_BIND);
        assert_eq!(
            resolve_legacy_bind(Some(" 127.0.0.1:19445 ")),
            "127.0.0.1:19445"
        );
    }

    #[tokio::test]
    async fn probe_listen_reports_closed_port_with_reason() {
        let (listening, reason) = probe_listen("127.0.0.1:1").await;
        assert!(!listening, "端口 1 不应在监听");
        assert!(reason.is_some(), "连不上时要给原因");
    }

    #[test]
    fn resolves_dir_and_defaults() {
        let fallback = Path::new(DEFAULT_FRPC_DIR);
        assert_eq!(resolve_dir(Some(r"D:\frp-test"), fallback), PathBuf::from(r"D:\frp-test"));
        assert_eq!(resolve_dir(Some("   "), fallback), fallback.to_path_buf());
        assert_eq!(resolve_dir(None, fallback), fallback.to_path_buf());
    }

    #[test]
    fn reads_only_the_log_tail() {
        let dir = std::env::temp_dir().join(format!("frp-log-tail-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("frpc-admin.log");
        let body: String = (1..=30).map(|index| format!("line-{index}\n")).collect();
        std::fs::write(&path, body).unwrap();
        let lines = tail_lines(&path, 5);
        assert_eq!(lines.len(), 5);
        assert_eq!(lines[0], "line-26");
        assert_eq!(lines[4], "line-30");
        assert!(tail_lines(&dir.join("missing.log"), 5).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
