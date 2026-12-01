//! 18444 控制面配置键（CTO 2026-10-17 §11）。

use std::path::{Path, PathBuf};

/// 密钥文件名（两平台统一）。
pub const CONTROL_KEY_FILE: &str = "control.key";

/// 监听地址，默认 `127.0.0.1:18444`。主机必须是 `127.0.0.1`。
pub const CONFIG_LISTEN: &str = "control.listen";

/// 密钥文件绝对路径覆盖项（Linux §11 L740/L795：生产应显式配置；未配置时见 [`control_key_path`]）。
pub const CONFIG_KEY_PATH: &str = "control.key_path";

pub const ENV_PLATFORM_DB: &str = "FAULT_PLATFORM_DB";

pub const DEFAULT_CONTROL_LISTEN: &str = "127.0.0.1:18444";

/// 读取 `control.listen` 并校验仅允许 `127.0.0.1`。
pub fn read_control_listen() -> Result<String, String> {
    let raw = std::env::var(CONFIG_LISTEN).unwrap_or_else(|_| DEFAULT_CONTROL_LISTEN.to_string());
    parse_control_listen(&raw)
}

pub fn parse_control_listen(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("control.listen 为空".into());
    }
    let Some((host, port)) = trimmed.rsplit_once(':') else {
        return Err("control.listen 必须是 HOST:PORT".into());
    };
    if host != "127.0.0.1" {
        return Err(format!("control.listen 只允许 127.0.0.1，拒绝 {host}"));
    }
    if port.parse::<u16>().is_err() || port == "0" {
        return Err("control.listen 端口无效".into());
    }
    Ok(trimmed.to_string())
}

/// `control.key` 路径：`control.key_path` 优先；否则 Windows 用 ProgramData；
/// 其它平台仅允许 `FAULT_PLATFORM_DB` 同目录下的 `control.key`（§11）。
pub fn control_key_path() -> Result<PathBuf, String> {
    if let Ok(path) = std::env::var(CONFIG_KEY_PATH) {
        if !path.trim().is_empty() {
            return Ok(PathBuf::from(path.trim()));
        }
    }
    #[cfg(windows)]
    {
        if let Ok(base) = std::env::var("ProgramData") {
            return Ok(PathBuf::from(base).join("FaultLocation").join(CONTROL_KEY_FILE));
        }
    }
    control_key_beside_platform_db()
}

fn control_key_beside_platform_db() -> Result<PathBuf, String> {
    let db = std::env::var(ENV_PLATFORM_DB).map_err(|_| {
        String::from("未设置 control.key_path，且 FAULT_PLATFORM_DB 未配置，无法定位 control.key")
    })?;
    let trimmed = db.trim();
    if trimmed.is_empty() {
        return Err("FAULT_PLATFORM_DB 为空".into());
    }
    let path = Path::new(trimmed);
    let Some(parent) = path.parent() else {
        return Err("FAULT_PLATFORM_DB 无父目录".into());
    };
    if parent.as_os_str().is_empty() {
        return Err("FAULT_PLATFORM_DB 无有效父目录".into());
    }
    Ok(parent.join(CONTROL_KEY_FILE))
}
