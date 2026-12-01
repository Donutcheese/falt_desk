//! 网关令牌路径、控制口密钥初始化（格式对齐 #96 `read_control_secret`）。

use std::fs::{self, OpenOptions};
use uuid::Uuid;
use std::io::Write;
use std::path::{Path, PathBuf};

pub const GATEWAY_TOKEN_FILE: &str = "gateway.token";
/// 配置键 `gateway.token_path` 的环境覆盖（release 从文件读令牌）。
pub const ENV_GATEWAY_TOKEN_PATH: &str = "GATEWAY_TOKEN_PATH";

/// 与 ingest `#96` `read_control_secret` 一致：文件 UTF-8 文本 trim 后长度 ≥ 32（64 位小写 hex）。
pub fn format_control_secret(raw: &[u8; 32]) -> String {
    raw.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub fn gateway_token_path(db_path: &Path) -> PathBuf {
    if let Ok(path) = std::env::var(ENV_GATEWAY_TOKEN_PATH) {
        let trimmed = path.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    db_path
        .parent()
        .map(|dir| dir.join(GATEWAY_TOKEN_FILE))
        .unwrap_or_else(|| PathBuf::from(GATEWAY_TOKEN_FILE))
}

pub fn read_gateway_token_file(path: &Path) -> std::io::Result<String> {
    let text = fs::read_to_string(path)?;
    Ok(text.trim().to_string())
}

/// 原子创建控制密钥文件；已存在则 `AlreadyExists`。
/// Windows 须传 `service_account`（§11 L736，由 P6 安装器 `--service-account` 提供）。
pub fn init_control_key_at(
    path: &Path,
    secret: &str,
    service_account: Option<&str>,
) -> Result<(), InitControlKeyError> {
    #[cfg(not(windows))]
    let _ = service_account;

    if secret.trim().len() < 32 {
        return Err(InitControlKeyError::InvalidSecret);
    }
    if path.is_file() {
        return Err(InitControlKeyError::AlreadyExists);
    }
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        file.write_all(secret.as_bytes())?;
        file.write_all(b"\n")?;
        return Ok(());
    }

    #[cfg(windows)]
    {
        let cleanup = |path: &Path| {
            let _ = fs::remove_file(path);
        };
        let Some(service) = service_account.map(str::trim).filter(|value| !value.is_empty()) else {
            return Err(InitControlKeyError::ServiceAccountRequired);
        };
        if let Err(error) = crate::windows_acl::validate_service_account(service) {
            return Err(InitControlKeyError::ServiceAccountInvalid(error.to_string()));
        }
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)?;
        if let Err(error) = crate::windows_acl::restrict_installer_write_temp(path) {
            cleanup(path);
            return Err(error.into());
        }
        let mut file = match OpenOptions::new().write(true).open(path) {
            Ok(file) => file,
            Err(error) => {
                cleanup(path);
                return Err(error.into());
            }
        };
        if file.write_all(secret.as_bytes()).is_err() {
            cleanup(path);
            return Err(InitControlKeyError::Io(std::io::Error::last_os_error()));
        }
        if file.write_all(b"\n").is_err() {
            cleanup(path);
            return Err(InitControlKeyError::Io(std::io::Error::last_os_error()));
        }
        drop(file);
        if let Err(error) = crate::windows_acl::restrict_control_key_final(path, service) {
            cleanup(path);
            return Err(error.into());
        }
        Ok(())
    }

    #[cfg(not(any(unix, windows)))]
    {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)?;
        file.write_all(secret.as_bytes())?;
        file.write_all(b"\n")?;
        Ok(())
    }
}

#[derive(Debug)]
pub enum InitControlKeyError {
    AlreadyExists,
    InvalidSecret,
    ServiceAccountRequired,
    ServiceAccountInvalid(String),
    Io(std::io::Error),
}

impl From<std::io::Error> for InitControlKeyError {
    fn from(value: std::io::Error) -> Self {
        if value.kind() == std::io::ErrorKind::AlreadyExists {
            Self::AlreadyExists
        } else {
            Self::Io(value)
        }
    }
}

impl std::fmt::Display for InitControlKeyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AlreadyExists => write!(f, "密钥已存在"),
            Self::InvalidSecret => write!(f, "生成的密钥长度无效"),
            Self::ServiceAccountRequired => write!(f, "缺少 --service-account"),
            Self::ServiceAccountInvalid(message) => write!(f, "服务账户无效: {message}"),
            Self::Io(error) => write!(f, "{error}"),
        }
    }
}

pub fn random_control_secret() -> String {
    let mut raw = [0u8; 32];
    raw[..16].copy_from_slice(Uuid::new_v4().as_bytes());
    raw[16..].copy_from_slice(Uuid::new_v4().as_bytes());
    format_control_secret(&raw)
}
