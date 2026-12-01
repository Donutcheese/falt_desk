//! 入库接口报文签名（docx 段 243「接口校验、防篡改、防重复提交」）。
//!
//! 口径：
//! - 只保护「采集端 → 平台」的内部写接口（`/api/v1/internal/*`、`/api/v2/internal/*`），
//!   浏览器与第三方走的是带会话令牌的业务接口，不在这里签名；
//! - 签名 = `sha256(hmac_sha256(key, "<时间戳>\n<原始请求体字节>"))`，
//!   头名固定 `x-frame-signature: sha256=<hex>`，时间戳头 `x-frame-timestamp: <秒>`；
//! - 时间戳绑定进被签内容，防止「把旧签名套到新报文上」；可接受窗口 ±`FRAME_SIGNATURE_WINDOW_SECONDS`；
//! - **未配置密钥时整套校验关闭**（保持向后兼容），配置后该接口缺签名一律 401，
//!   不做「先放过再观察」；
//! - 重复提交不靠签名解决：同一份数据重复上报由幂等键兜底，签名只保证完整性与来源。
//!
//! HMAC-SHA256 用工作区已有的 `sha2` 手工拼（RFC 2104），不引入新依赖，实现见
//! `hmac_sha256`，并有 RFC 4231 测试向量兜底。

use sha2::{Digest, Sha256};

/// 密钥环境变量名。生产由部署脚本注入，采集端与平台共用同一份。
pub const FRAME_SIGNATURE_ENV: &str = "FAULT_PLATFORM_FRAME_SIGNING_KEY";
/// 签名头。
pub const FRAME_SIGNATURE_HEADER: &str = "x-frame-signature";
/// 时间戳头（Unix 秒）。
pub const FRAME_TIMESTAMP_HEADER: &str = "x-frame-timestamp";
/// 签名算法标识，出现在头值的等号左侧。
pub const FRAME_SIGNATURE_SCHEME: &str = "sha256";
/// 时间戳可接受窗口（秒）。两端都按本机时钟算，超出即拒。
pub const FRAME_SIGNATURE_WINDOW_SECONDS: i64 = 300;
/// 密钥最短长度（字符）。太短的密钥等于没配。
pub const FRAME_SIGNATURE_MIN_KEY_CHARS: usize = 16;
/// 密钥最长长度（字符），防止把整段配置误当密钥。
pub const FRAME_SIGNATURE_MAX_KEY_CHARS: usize = 512;
/// 可校验请求体上限（64 MiB）。签名要读完整请求体，给一个明确上限而不是无限缓冲。
pub const MAX_SIGNED_BODY_BYTES: usize = 64 * 1024 * 1024;

/// 中文口径，随接口能力一起返回给运维页面/文档引用。
pub const FRAME_SIGNATURE_CALIBER: &str = "内部入库接口的报文签名：配置 FAULT_PLATFORM_FRAME_SIGNING_KEY 后，\
采集端每次上报都要带 x-frame-timestamp 与 x-frame-signature（sha256=<hex>，签名为 \
HMAC-SHA256(密钥, \"时间戳\\n原始请求体\")）；时间戳超出 ±300 秒或签名对不上返回 401。\
未配置密钥时校验关闭，接口行为与历史版本一致。签名只做完整性与来源校验，重复提交仍由幂等键兜底。";

const BLOCK_BYTES: usize = 64;

/// 签名失败的原因。`code()` 是给机器看的，`message()` 是给中文界面看的。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameSignatureError {
    /// 配置了密钥但请求没带时间戳。
    MissingTimestamp,
    /// 配置了密钥但请求没带签名。
    MissingSignature,
    /// 时间戳不是整数秒。
    BadTimestamp,
    /// 时间戳超出可接受窗口。
    Expired,
    /// 签名对不上（含请求体被改）。
    Mismatch,
}

impl FrameSignatureError {
    pub fn code(self) -> &'static str {
        match self {
            Self::MissingTimestamp | Self::MissingSignature | Self::BadTimestamp => {
                "signature_required"
            }
            Self::Expired => "signature_expired",
            Self::Mismatch => "signature_invalid",
        }
    }

    pub fn message(self) -> &'static str {
        match self {
            Self::MissingTimestamp => "缺少 x-frame-timestamp 时间戳头",
            Self::MissingSignature => "缺少 x-frame-signature 签名头",
            Self::BadTimestamp => "x-frame-timestamp 必须是 Unix 秒整数",
            Self::Expired => "报文时间戳超出允许窗口（±300 秒）",
            Self::Mismatch => "报文签名校验失败（内容被改动或密钥不一致）",
        }
    }
}

impl std::fmt::Display for FrameSignatureError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for FrameSignatureError {}

/// 报文签名器：持有密钥，负责签名与校验。
#[derive(Clone)]
pub struct FrameSigner {
    key: Vec<u8>,
}

impl std::fmt::Debug for FrameSigner {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // 密钥不进日志。
        formatter
            .debug_struct("FrameSigner")
            .field("key_len", &self.key.len())
            .finish()
    }
}

impl FrameSigner {
    /// 从配置值构造。支持两种写法：
    /// - `hex:<64 位十六进制>` 或纯 64 位十六进制 → 按字节解码（推荐，密钥可含任意二进制）；
    /// - 其它字符串 → 直接按 UTF-8 字节使用，要求长度 `FRAME_SIGNATURE_MIN_KEY_CHARS..=MAX`。
    pub fn from_key(raw: &str) -> Result<Self, String> {
        let value = raw.trim();
        if value.is_empty() {
            return Err("报文签名密钥不能为空".to_string());
        }
        let hex_body = value
            .strip_prefix("hex:")
            .or_else(|| if value.len() == 64 && value.chars().all(|c| c.is_ascii_hexdigit()) {
                Some(value)
            } else {
                None
            });
        if let Some(hex_body) = hex_body {
            let key = decode_hex(hex_body)?;
            if key.is_empty() {
                return Err("报文签名密钥不能为空".to_string());
            }
            return Ok(Self { key });
        }
        let length = value.chars().count();
        if length < FRAME_SIGNATURE_MIN_KEY_CHARS {
            return Err(format!(
                "报文签名密钥至少 {FRAME_SIGNATURE_MIN_KEY_CHARS} 个字符，当前 {length} 个"
            ));
        }
        if length > FRAME_SIGNATURE_MAX_KEY_CHARS {
            return Err(format!(
                "报文签名密钥最多 {FRAME_SIGNATURE_MAX_KEY_CHARS} 个字符，当前 {length} 个"
            ));
        }
        Ok(Self {
            key: value.as_bytes().to_vec(),
        })
    }

    /// 从环境变量 `FAULT_PLATFORM_FRAME_SIGNING_KEY` 构造。
    ///
    /// 三者都返回 `None`：没配、配了空白、配了非法值（非法值不静默降级成「不校验」以外的行为，
    /// 调用方应把 `Err` 打日志后按未配置处理，避免把接口锁死在无人知道的失败上）。
    pub fn from_env() -> Result<Option<Self>, String> {
        Self::from_env_var(FRAME_SIGNATURE_ENV)
    }

    pub fn from_env_var(name: &str) -> Result<Option<Self>, String> {
        match std::env::var(name) {
            Ok(raw) if raw.trim().is_empty() => Ok(None),
            Ok(raw) => Self::from_key(&raw).map(Some),
            Err(std::env::VarError::NotPresent) => Ok(None),
            Err(error) => Err(format!("读取 {name} 失败: {error}")),
        }
    }

    /// 计算签名头值 `sha256=<hex>`。
    pub fn sign(&self, timestamp: i64, body: &[u8]) -> String {
        let message = signed_message(timestamp, body);
        let digest = hmac_sha256(&self.key, &message);
        format!("{FRAME_SIGNATURE_SCHEME}={}", encode_hex(&digest))
    }

    /// 校验签名头与时间戳头。
    pub fn verify(
        &self,
        timestamp_header: Option<&str>,
        signature_header: Option<&str>,
        body: &[u8],
        now_epoch_seconds: i64,
    ) -> Result<(), FrameSignatureError> {
        let raw_timestamp = timestamp_header
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or(FrameSignatureError::MissingTimestamp)?;
        let raw_signature = signature_header
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or(FrameSignatureError::MissingSignature)?;
        let timestamp = raw_timestamp
            .parse::<i64>()
            .map_err(|_| FrameSignatureError::BadTimestamp)?;
        let skew = now_epoch_seconds.saturating_sub(timestamp).abs();
        if skew > FRAME_SIGNATURE_WINDOW_SECONDS {
            return Err(FrameSignatureError::Expired);
        }
        let expected = self.sign(timestamp, body);
        if constant_time_eq(expected.as_bytes(), raw_signature.as_bytes()) {
            Ok(())
        } else {
            Err(FrameSignatureError::Mismatch)
        }
    }
}

/// 被签内容：时间戳十进制秒 + `\n` + 原始请求体字节。
fn signed_message(timestamp: i64, body: &[u8]) -> Vec<u8> {
    let mut message = format!("{timestamp}\n").into_bytes();
    message.extend_from_slice(body);
    message
}

/// HMAC-SHA256（RFC 2104），块长 64 字节。
pub fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    let mut block = [0u8; BLOCK_BYTES];
    if key.len() > BLOCK_BYTES {
        let digest = Sha256::digest(key);
        block[..digest.len()].copy_from_slice(&digest);
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let mut inner_pad = [0x36u8; BLOCK_BYTES];
    let mut outer_pad = [0x5cu8; BLOCK_BYTES];
    for index in 0..BLOCK_BYTES {
        inner_pad[index] ^= block[index];
        outer_pad[index] ^= block[index];
    }
    let mut inner = Sha256::new();
    inner.update(inner_pad);
    inner.update(message);
    let inner_digest = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(outer_pad);
    outer.update(inner_digest);
    outer.finalize().into()
}

fn encode_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(DIGITS[(byte >> 4) as usize] as char);
        out.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    out
}

fn decode_hex(value: &str) -> Result<Vec<u8>, String> {
    let value = value.trim();
    if value.len() % 2 != 0 {
        return Err("报文签名密钥的十六进制长度必须是偶数".to_string());
    }
    let mut bytes = Vec::with_capacity(value.len() / 2);
    let raw = value.as_bytes();
    for pair in raw.chunks(2) {
        let high = hex_value(pair[0])?;
        let low = hex_value(pair[1])?;
        bytes.push((high << 4) | low);
    }
    Ok(bytes)
}

fn hex_value(byte: u8) -> Result<u8, String> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        _ => Err("报文签名密钥含非十六进制字符".to_string()),
    }
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0u8;
    for (a, b) in left.iter().zip(right.iter()) {
        diff |= a ^ b;
    }
    diff == 0
}

/// 当前 Unix 秒。校验时传进去而不是在校验器内部取，便于测试。
pub fn now_epoch_seconds() -> i64 {
    match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        Ok(duration) => duration.as_secs() as i64,
        Err(_) => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hmac_matches_rfc4231_case_two() {
        // RFC 4231 Test Case 2：key="Jefe"，data="what do ya want for nothing?"。
        let digest = hmac_sha256(b"Jefe", b"what do ya want for nothing?");
        assert_eq!(
            encode_hex(&digest),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    #[test]
    fn sign_and_verify_roundtrip() {
        let signer = FrameSigner::from_key("0123456789abcdef0123456789abcdef").unwrap();
        let body = br#"{"device_id":"dev-a","samples":[1,2,3]}"#;
        let timestamp = 1_800_000_000;
        let signature = signer.sign(timestamp, body);
        assert!(signature.starts_with("sha256="));
        assert_eq!(signature.len(), "sha256=".len() + 64);
        assert!(signer
            .verify(
                Some(&timestamp.to_string()),
                Some(&signature),
                body,
                timestamp + 10
            )
            .is_ok());
    }

    #[test]
    fn tampered_body_or_wrong_key_is_rejected() {
        let signer = FrameSigner::from_key("0123456789abcdef0123456789abcdef").unwrap();
        let timestamp = 1_800_000_000;
        let signature = signer.sign(timestamp, b"{\"a\":1}");
        assert_eq!(
            signer.verify(
                Some(&timestamp.to_string()),
                Some(&signature),
                b"{\"a\":2}",
                timestamp
            ),
            Err(FrameSignatureError::Mismatch)
        );
        let other = FrameSigner::from_key("fedcba9876543210fedcba9876543210").unwrap();
        assert_eq!(
            other.verify(
                Some(&timestamp.to_string()),
                Some(&signature),
                b"{\"a\":1}",
                timestamp
            ),
            Err(FrameSignatureError::Mismatch)
        );
    }

    #[test]
    fn missing_headers_and_bad_timestamp_are_reported() {
        let signer = FrameSigner::from_key("0123456789abcdef0123456789abcdef").unwrap();
        assert_eq!(
            signer.verify(None, Some("sha256=00"), b"{}", 0),
            Err(FrameSignatureError::MissingTimestamp)
        );
        assert_eq!(
            signer.verify(Some("1"), None, b"{}", 1),
            Err(FrameSignatureError::MissingSignature)
        );
        assert_eq!(
            signer.verify(Some("abc"), Some("sha256=00"), b"{}", 1),
            Err(FrameSignatureError::BadTimestamp)
        );
        assert_eq!(FrameSignatureError::MissingTimestamp.code(), "signature_required");
        assert_eq!(FrameSignatureError::Expired.code(), "signature_expired");
        assert_eq!(FrameSignatureError::Mismatch.code(), "signature_invalid");
    }

    #[test]
    fn timestamp_outside_window_is_rejected() {
        let signer = FrameSigner::from_key("0123456789abcdef0123456789abcdef").unwrap();
        let timestamp = 1_800_000_000;
        let signature = signer.sign(timestamp, b"{}");
        assert_eq!(
            signer.verify(
                Some(&timestamp.to_string()),
                Some(&signature),
                b"{}",
                timestamp + FRAME_SIGNATURE_WINDOW_SECONDS + 1
            ),
            Err(FrameSignatureError::Expired)
        );
        assert!(signer
            .verify(
                Some(&timestamp.to_string()),
                Some(&signature),
                b"{}",
                timestamp - FRAME_SIGNATURE_WINDOW_SECONDS
            )
            .is_ok());
    }

    #[test]
    fn key_parsing_accepts_hex_and_plain_text() {
        let hex_key = FrameSigner::from_key(
            "hex:00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff",
        )
        .unwrap();
        let plain = FrameSigner::from_key("0123456789abcdef0123456789abcdef").unwrap();
        // 明文写法按 UTF-8 字节；十六进制解码后是 32 字节，两者签名不同。
        assert_ne!(
            hex_key.sign(1, b"{}"),
            plain.sign(1, b"{}"),
            "两种密钥写法不应产生同一签名"
        );
        assert!(FrameSigner::from_key("short").is_err());
        assert!(FrameSigner::from_key("hex:zz").is_err());
        assert!(FrameSigner::from_key("   ").is_err());
    }
}
