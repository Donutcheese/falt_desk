//! ingest 与 api 共用的 18444 控制面鉴权密钥路径与只读加载。
//! 密钥由安装/运维写入本机文件，无默认值；不得写入仓库。

use std::fs;
use std::io::Read;
use std::path::Path;

use sha2::{Digest, Sha256};

use super::control_config::{control_key_path, read_control_listen};

pub use super::control_config::{CONFIG_KEY_PATH, CONFIG_LISTEN, CONTROL_KEY_FILE, DEFAULT_CONTROL_LISTEN};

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

/// 解析密钥文件路径（`control.key_path` 或 `FAULT_PLATFORM_DB` 同目录 `control.key`）。
pub fn control_secret_path() -> Result<std::path::PathBuf, SecretError> {
    control_key_path().map_err(SecretError::Invalid)
}

/// 只读密钥；不存在或无效则错误（不自动生成、不写入）。
pub fn read_control_secret() -> Result<String, SecretError> {
    let path = control_secret_path()?;
    if !path.is_file() {
        return Err(SecretError::Invalid(format!(
            "控制密钥不存在：{}",
            path.display()
        )));
    }
    read_secret_file(&path)
}

fn read_secret_file(path: &Path) -> Result<String, SecretError> {
    let mut text = String::new();
    fs::File::open(path)?.read_to_string(&mut text)?;
    let secret = text.trim().to_string();
    if secret.len() < 32 {
        return Err(SecretError::Invalid("控制密钥文件内容无效".into()));
    }
    Ok(secret)
}

/// 恒定时间比较鉴权字符串（hello 的 auth 字段）。
pub fn auth_matches(expected: &str, presented: &str) -> bool {
    let a = Sha256::digest(expected.as_bytes());
    let b = Sha256::digest(presented.as_bytes());
    let mut diff = 0u8;
    for (left, right) in a.iter().zip(b.iter()) {
        diff |= left ^ right;
    }
    diff == 0 && expected.len() == presented.len()
}

/// 启动前校验 `control.listen`（与 [`read_control_listen`] 相同规则）。
pub fn validate_control_listen_for_startup() -> Result<String, String> {
    read_control_listen()
}
