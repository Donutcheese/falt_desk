//! Flutter 严格兼容的设备 ID 归一化（P02-A round-2 共享收口，唯一一份）。
//! 真源：E 盘只读 `frame.dart::normalizeDeviceId/_parseDeviceIdBytes` 与
//! Dart VM `Error.safeToString` 对字符串的转义（`ascii.encode` 抛 `ArgumentError`
//! 时的消息体），全部按真实 Dart 同输入实测校准（30+ 样本，含反斜杠后接控制
//! 字符/反斜杠/引号/天文平面的组合输入；转义逐字符独立、无状态）。
//! 三路径：Verilog `8'hXX`（大小写不敏感）全匹配 → hex token
//! `(?:0x)?[0-9A-Fa-f]{2}` 且其余字符全为分隔符 `[\s,;:{}_\-\[\]()]` →
//! `ascii.encode`（非 ASCII 抛 `ArgumentError`）。
//! 本模块是 Flutter 严格兼容入口；frame.rs 旧 `normalize_device_id`（UTF-8 历史
//! 行为）保留原语义供旧控制入口使用，不是严格兼容入口，全面迁移待后续票裁定。

use crate::constants::DEVICE_ID_LENGTH;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceIdEncodeError {
    /// Dart `FormatException`：trim 后空、或解析结果超 17 字节。
    Format(String),
    /// Dart `ascii.encode` 的 `ArgumentError`：含非 ASCII 字符。
    ArgumentError(String),
}

impl DeviceIdEncodeError {
    pub fn message(&self) -> &str {
        match self {
            DeviceIdEncodeError::Format(m) | DeviceIdEncodeError::ArgumentError(m) => m,
        }
    }

    /// Dart 导出适配层的 error_type 名称。
    pub fn error_type(&self) -> &'static str {
        match self {
            DeviceIdEncodeError::Format(_) => "FormatException",
            DeviceIdEncodeError::ArgumentError(_) => "ArgumentError",
        }
    }
}

/// Dart `String.trim()` 空白集（Unicode White_Space + U+FEFF，含 U+0085）。
pub fn is_dart_trim_space(c: char) -> bool {
    matches!(
        c,
        '\u{0009}'..='\u{000D}'
            | '\u{0020}'
            | '\u{0085}'
            | '\u{00A0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200A}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202F}'
            | '\u{205F}'
            | '\u{3000}'
            | '\u{FEFF}'
    )
}

/// Dart 正则 `\s`（ECMAScript）空白集：仅用于 hex 分隔符判定；不含 U+0085。
fn is_ecma_space(c: char) -> bool {
    matches!(
        c,
        '\u{0009}'..='\u{000D}'
            | '\u{0020}'
            | '\u{00A0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200A}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202F}'
            | '\u{205F}'
            | '\u{3000}'
            | '\u{FEFF}'
    )
}

/// Dart 分隔符集合：`[\s,;:{}_\-\[\]()]`（\s 为 ECMAScript 空白）。
fn is_separator(c: char) -> bool {
    is_ecma_space(c)
        || matches!(
            c,
            ',' | ';' | ':' | '{' | '}' | '_' | '-' | '[' | ']' | '(' | ')'
        )
}

fn is_hex(c: char) -> bool {
    c.is_ascii_hexdigit()
}

/// Dart VM `Error.safeToString`（`_stringToSafeString`）对字符串的黑盒拟合，
/// **逐字符独立转义、无状态**：双引号包裹；`"`→`\"`、`\`→`\\`；
/// `\b \t \n \f \r` 短形；其余 C0 控制字符小写 `\uXXXX`；DEL 及以上
/// （含非 ASCII 与天文平面）原样保留。全部按真实 Dart 同输入实测校准
/// （含反斜杠后接控制字符/反斜杠/引号/天文平面的组合输入）。
pub fn dart_safe_to_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\u{0008}' => out.push_str("\\b"),
            '\u{0009}' => out.push_str("\\t"),
            '\u{000A}' => out.push_str("\\n"),
            '\u{000C}' => out.push_str("\\f"),
            '\u{000D}' => out.push_str("\\r"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Dart `ascii.encode` 失败消息全文（`ArgumentError.value(string, "string", …)`）。
pub fn dart_invalid_argument_message(value: &str) -> String {
    format!(
        "Invalid argument (string): Contains invalid characters.: {}",
        dart_safe_to_string(value)
    )
}

/// Dart `_parseDeviceIdBytes`：Verilog → hex token → `ascii.encode`。
fn parse_device_id_bytes(value: &str) -> Result<Vec<u8>, DeviceIdEncodeError> {
    let chars: Vec<char> = value.chars().collect();
    // Verilog：8'hXX（大小写不敏感）全匹配。
    let mut verilog = Vec::new();
    let mut i = 0;
    while i + 5 <= chars.len() {
        if chars[i] == '8'
            && chars[i + 1] == '\''
            && (chars[i + 2] == 'h' || chars[i + 2] == 'H')
            && is_hex(chars[i + 3])
            && is_hex(chars[i + 4])
        {
            let hex: String = chars[i + 3..i + 5].iter().collect();
            verilog.push(u8::from_str_radix(&hex, 16).unwrap_or(0));
            i += 5;
        } else {
            i += 1;
        }
    }
    if !verilog.is_empty() {
        return Ok(verilog);
    }
    // 十六进制 token：(?:0x)?[0-9A-Fa-f]{2} 最左扫描；其余字符必须全是分隔符。
    let mut tokens = Vec::new();
    let mut rest = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let prefixed = i + 4 <= chars.len()
            && chars[i] == '0'
            && (chars[i + 1] == 'x' || chars[i + 1] == 'X')
            && is_hex(chars[i + 2])
            && is_hex(chars[i + 3]);
        let plain = i + 2 <= chars.len() && is_hex(chars[i]) && is_hex(chars[i + 1]);
        if prefixed {
            let hex: String = chars[i + 2..i + 4].iter().collect();
            tokens.push(u8::from_str_radix(&hex, 16).unwrap_or(0));
            i += 4;
        } else if plain {
            let hex: String = chars[i..i + 2].iter().collect();
            tokens.push(u8::from_str_radix(&hex, 16).unwrap_or(0));
            i += 2;
        } else {
            rest.push(chars[i]);
            i += 1;
        }
    }
    if !tokens.is_empty() && rest.iter().copied().all(is_separator) {
        return Ok(tokens);
    }
    // ascii.encode：非 ASCII 抛 ArgumentError（safeToString 转义后的原值进消息）。
    if !value.is_ascii() {
        return Err(DeviceIdEncodeError::ArgumentError(
            dart_invalid_argument_message(value),
        ));
    }
    Ok(value.as_bytes().to_vec())
}

/// Dart `_parseFrame` 的 deviceId 显示规则（P02-B 共享显示辅助）：
/// 过滤**所有** NUL 字节（不是截到首个）、逐字节 ASCII 无效替换为 U+FFFD、
/// 再按 Dart trim 集剥离首尾空白。仅用于展示/ACK 头，不参与归一化或错误语义。
pub fn display_device_id_flutter(raw: &[u8; DEVICE_ID_LENGTH]) -> String {
    let mut decoded = String::new();
    for byte in raw.iter().filter(|b| **b != 0) {
        if *byte < 0x80 {
            decoded.push(*byte as char);
        } else {
            decoded.push('\u{FFFD}');
        }
    }
    decoded.trim_matches(is_dart_trim_space).to_string()
}

/// Dart `normalizeDeviceId`：trim → 三路径解析 → 空/超 17 字节拒绝 → 补 NUL。
/// Flutter 严格兼容入口：非 ASCII 不静默 UTF-8，hex/Verilog 高字节不损失。
pub fn normalize_device_id_flutter(
    device_id: &str,
) -> Result<[u8; DEVICE_ID_LENGTH], DeviceIdEncodeError> {
    let normalized = device_id.trim_matches(is_dart_trim_space);
    let bytes = parse_device_id_bytes(normalized)?;
    if bytes.is_empty() {
        return Err(DeviceIdEncodeError::Format("终端 ID 不能为空".into()));
    }
    if bytes.len() > DEVICE_ID_LENGTH {
        return Err(DeviceIdEncodeError::Format(
            "终端 ID 不能超过 17 字节".into(),
        ));
    }
    let mut out = [0u8; DEVICE_ID_LENGTH];
    out[..bytes.len()].copy_from_slice(&bytes);
    Ok(out)
}
