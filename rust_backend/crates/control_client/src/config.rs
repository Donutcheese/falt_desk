//! 18444 控制面连接配置（与 ingest 同键名，api 侧独立副本，不依赖 ingest）。

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

pub const CONTROL_KEY_FILE: &str = "control.key";
pub const CONFIG_LISTEN: &str = "control.listen";
pub const CONFIG_KEY_PATH: &str = "control.key_path";
pub const ENV_PLATFORM_DB: &str = "FAULT_PLATFORM_DB";
pub const DEFAULT_CONTROL_LISTEN: &str = "127.0.0.1:18444";

#[derive(Debug)]
pub enum SecretError {
    Io(std::io::Error),
    Invalid(String),
}

impl std::fmt::Display for SecretError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(error) => write!(f, "{error}"),
            Self::Invalid(message) => write!(f, "{message}"),
        }
    }
}

impl From<std::io::Error> for SecretError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

pub fn read_control_listen() -> Result<String, String> {
    let raw = std::env::var(CONFIG_LISTEN).unwrap_or_else(|_| DEFAULT_CONTROL_LISTEN.to_string());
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

pub fn read_control_secret() -> Result<String, SecretError> {
    let path = control_key_path().map_err(SecretError::Invalid)?;
    if !path.is_file() {
        return Err(SecretError::Invalid(format!(
            "控制密钥不存在：{}",
            path.display()
        )));
    }
    let mut text = String::new();
    fs::File::open(&path)?.read_to_string(&mut text)?;
    let secret = text.trim().to_string();
    if secret.len() < 32 {
        return Err(SecretError::Invalid("控制密钥文件内容无效".into()));
    }
    Ok(secret)
}
