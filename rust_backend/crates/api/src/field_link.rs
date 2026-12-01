//! 现场公网中转：只管理本进程拉起的那一个 `frpc`。
//!
//! Flutter 的实际顺序是本机先监听，再执行 `frpc.exe -c frpc.toml`。
//! 设备连的是 ECS 上的 frps，frpc 主动连 frps，再把流量转到本机监听端口。
//! 这里不另开 TCP 监听，避免和采集进程重复应答。

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::ops_frp::parse_config;

struct OwnedLink {
    child: Option<Child>,
    generation: u64,
    phase: &'static str,
    message: String,
    directory: String,
    server_addr: String,
    server_port: u16,
    local_port: u16,
}

impl OwnedLink {
    fn idle() -> Self {
        Self {
            child: None,
            generation: 0,
            phase: "stopped",
            message: "公网中转未启动".into(),
            directory: String::new(),
            server_addr: String::new(),
            server_port: 0,
            local_port: 0,
        }
    }
}

static LINK: Mutex<OwnedLink> = Mutex::new(OwnedLink {
    child: None,
    generation: 0,
    phase: "stopped",
    message: String::new(),
    directory: String::new(),
    server_addr: String::new(),
    server_port: 0,
    local_port: 0,
});

fn lock() -> std::sync::MutexGuard<'static, OwnedLink> {
    LINK.lock().unwrap_or_else(|poison| poison.into_inner())
}

pub fn status() -> Value {
    let link = lock();
    json!({
        "phase": link.phase,
        "message": link.message,
        "directory": link.directory,
        "server_addr": link.server_addr,
        "server_port": link.server_port,
        "local_port": link.local_port,
        "owns_process": link.child.is_some(),
        "caliber": "只启动和停止本进程拉起的 frpc。采集监听仍由 fault-platform-ingest 负责，本接口不绑定设备端口。配置里的 token 不返回。",
    })
}

pub fn inspect(directory: &str) -> Result<Value, String> {
    let (exe, config_path, parsed) = read_flutter_frpc(directory)?;
    Ok(json!({
        "directory": directory,
        "executable": exe.display().to_string(),
        "config": config_path.display().to_string(),
        "server_addr": parsed.server_addr,
        "server_port": parsed.server_port,
        "local_port": parsed.proxies.first().map(|item| item.local_port).unwrap_or(0),
        "proxy_count": parsed.proxies.len(),
        "token_configured": parsed.token_configured,
    }))
}

pub fn start(directory: &str, expected_host: &str, expected_port: u16) -> Result<Value, String> {
    let (exe, config_path, parsed) = read_flutter_frpc(directory)?;
    let host = expected_host.trim();
    if host.is_empty() || expected_port == 0 {
        return Err("要填写 ECS 地址和端口".into());
    }
    if !parsed.server_addr.eq_ignore_ascii_case(host) || parsed.server_port != expected_port {
        return Err(format!(
            "frpc.toml 里的 serverAddr/serverPort 是 {}:{}，与填写的 {}:{} 不一致",
            parsed.server_addr, parsed.server_port, host, expected_port
        ));
    }
    let Some(proxy) = parsed.proxies.first() else {
        return Err("frpc.toml 里没有 proxies，无法确认本地转发端口".into());
    };
    {
        let mut link = lock();
        if link.child.is_some() {
            return Err("本进程已经有一个 frpc，先停止再启动".into());
        }
        link.generation += 1;
        link.phase = "starting";
        link.message = "正在连接公网中转".into();
        link.directory = directory.to_string();
        link.server_addr = parsed.server_addr.clone();
        link.server_port = parsed.server_port;
        link.local_port = proxy.local_port;
    }
    let mut command = Command::new(&exe);
    command
        .arg("-c")
        .arg(&config_path)
        .current_dir(directory)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    let mut child = command.spawn().map_err(|error| {
        remember_failure("frpc 没有启动");
        format!("frpc 没有启动：{error}")
    })?;
    let stdout = child.stdout.take();
    let generation = {
        let mut link = lock();
        link.child = Some(child);
        link.generation
    };
    if let Some(stdout) = stdout {
        std::thread::spawn(move || watch_output(generation, stdout));
    }
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        {
            let link = lock();
            if link.generation != generation {
                return Err("公网中转启动已取消".into());
            }
            if link.phase == "connected" {
                return Ok(status());
            }
            if link.phase == "failed" {
                let message = link.message.clone();
                drop(link);
                let _ = stop();
                return Err(message);
            }
        }
        if Instant::now() >= deadline {
            let _ = stop();
            remember_failure("15 秒内没有看到代理启动成功");
            return Err("15 秒内没有看到代理启动成功".into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

pub fn stop() -> Value {
    let mut link = lock();
    link.generation += 1;
    if let Some(mut child) = link.child.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
    *link = OwnedLink::idle();
    drop(link);
    status()
}

fn watch_output(generation: u64, stdout: impl std::io::Read) {
    let reader = BufReader::new(stdout);
    for line in reader.lines() {
        let Ok(line) = line else {
            break;
        };
        let mut link = lock();
        if link.generation != generation {
            break;
        }
        if line.contains("start proxy success") {
            link.phase = "connected";
            link.message = "公网中转已连接".into();
        } else if line.contains("already exists") {
            link.phase = "failed";
            link.message = "已有同名隧道在线".into();
        } else if line.contains("start error") || line.contains("login to server failed") {
            link.phase = "failed";
            link.message = "公网中转连接失败".into();
        }
    }
}

fn remember_failure(message: &str) {
    let mut link = lock();
    if link.phase != "stopped" {
        link.phase = "failed";
        link.message = message.to_string();
    }
}

fn read_flutter_frpc(directory: &str) -> Result<(PathBuf, PathBuf, crate::ops_frp::FrpcConfig), String> {
    let directory = directory.trim();
    if directory.is_empty() {
        return Err("要填写后台电脑上的 FRP 文件夹".into());
    }
    let root = Path::new(directory);
    if !root.is_absolute() {
        return Err("FRP 文件夹必须是后台电脑上的绝对路径".into());
    }
    let exe = root.join("frpc.exe");
    let config_path = root.join("frpc.toml");
    if !exe.is_file() || !config_path.is_file() {
        return Err("所选文件夹里没有 frpc.exe 和 frpc.toml".into());
    }
    let text = std::fs::read_to_string(&config_path).map_err(|error| format!("读不到 frpc.toml：{error}"))?;
    let parsed = parse_config(&text);
    Ok((exe, config_path, parsed))
}
