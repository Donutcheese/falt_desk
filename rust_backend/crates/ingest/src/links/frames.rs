//! 主机下行控制帧。字节必须与 `contracts/fixtures/dart-host-control`（Flutter
//! `control_packet.dart` 的 oracle 输出）逐字节一致。
//!
//! 0x35 不在 T03 范围（CTO 裁决）；手动触发只接受 0x09/0x0A/0x0B。
//! 帧布局：`55 66` + 17 字节 raw 装置标识 + 帧类型 `0x03` + 报文类型 + 载荷长度
//! u16 大端 + 载荷 + 累加和 u16 大端（含帧头、不含校验位本身）。
//! 装置 ID 输入兼容 Flutter `frame.dart` 的 ASCII / 十六进制 token / Verilog `8'hXX`
//! 三种语法与错误文案（D08），不得把任意输入按 UTF-8 编码入帧。

use std::collections::BTreeMap;

use protocol_core::DEVICE_ID_LENGTH;

pub const MANUAL_PACKET_TYPES: [u8; 3] = [0x09, 0x0A, 0x0B];
/// debug_frame 设计上限（OpenAPI x-debug-frame-rules.max_frame_bytes）。
pub const DEBUG_FRAME_MAX_BYTES: usize = 256;
/// 参数设置必须包含的参数编号 0x0001..=0x000A。
pub const PARAM_SET_COUNT: usize = 10;

/// 下行控制帧帧类型（与冻结夹具一致；上行控制应答为 0x04）。
const FRAME_TYPE_CONTROL_DOWN: u8 = 0x03;
/// 帧头到载荷前的固定字节数：2 + 17 + 1 + 1 + 2。
const DEBUG_HEADER_LEN: usize = 23;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrameBuildError {
    /// 装置标识不合法；消息与 Dart `FormatException` 文案一致。
    InvalidDeviceId(String),
    UnsupportedManualChannel(u8),
    IncompleteParamSet,
    TimeOutOfRange,
    /// 参数帧 count 或载荷长度超出 u16 字段可表达范围（checked 拒绝，不静默截断）。
    ParamPayloadTooLarge,
    /// debug_frame 结构或载荷不符合已审核命令。
    InvalidDebugFrame(&'static str),
}

/// D08：解析装置 ID 输入为 17 字节 raw（不足补 0x00）。
/// 语法优先级与 Flutter `_parseDeviceIdBytes` 一致：Verilog `8'hXX` 全匹配 →
/// 十六进制 token（可带 0x 前缀、分隔符限空白与 `,;:{}_-[]()`）→ ASCII；非 ASCII
/// 且不符合前两种语法时拒绝。
pub fn parse_device_input(device_id: &str) -> Result<[u8; DEVICE_ID_LENGTH], FrameBuildError> {
    let normalized = dart_trim(device_id);
    let bytes = parse_device_bytes(normalized)?;
    if bytes.is_empty() {
        return Err(FrameBuildError::InvalidDeviceId("终端 ID 不能为空".into()));
    }
    if bytes.len() > DEVICE_ID_LENGTH {
        return Err(FrameBuildError::InvalidDeviceId(
            "终端 ID 不能超过 17 字节".into(),
        ));
    }
    let mut out = [0u8; DEVICE_ID_LENGTH];
    out[..bytes.len()].copy_from_slice(&bytes);
    Ok(out)
}

fn is_hex(c: char) -> bool {
    c.is_ascii_hexdigit()
}

/// Dart `String.trim()` 空白集：Unicode White_Space 加 U+FEFF（含 U+0085 NEL）。
/// 以 E 盘真实 Dart（frame.dart sha256 99d467a4…）实测为准：两端 U+0085 被 trim；
/// 与 Rust `char::is_whitespace` 不同（后者不含 U+FEFF），不得混用。
fn is_dart_trim_space(c: char) -> bool {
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

/// Dart 正则 `\s`（ECMAScript）空白集：仅用于 hex 内部分隔符判定；
/// 与 trim 集的差异是不含 U+0085（实测 44+U+0085+45 两端均拒绝）。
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

fn dart_trim(value: &str) -> &str {
    value.trim_matches(is_dart_trim_space)
}

/// Dart 分隔符集合：`[\s,;:{}_\-\[\]()]]`（\s 为上述 ECMAScript 空白）。
fn is_separator(c: char) -> bool {
    is_ecma_space(c)
        || matches!(
            c,
            ',' | ';' | ':' | '{' | '}' | '_' | '-' | '[' | ']' | '(' | ')'
        )
}

fn parse_device_bytes(value: &str) -> Result<Vec<u8>, FrameBuildError> {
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
    if !value.is_ascii() {
        return Err(FrameBuildError::InvalidDeviceId(
            "终端 ID 含非 ASCII 字符".into(),
        ));
    }
    Ok(value.as_bytes().to_vec())
}

fn build_control_frame(raw: &[u8; DEVICE_ID_LENGTH], packet: u8, payload: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(DEBUG_HEADER_LEN + payload.len() + 2);
    body.extend_from_slice(&[0x55, 0x66]);
    body.extend_from_slice(raw);
    body.push(FRAME_TYPE_CONTROL_DOWN);
    body.push(packet);
    body.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    body.extend_from_slice(payload);
    let sum: u32 = body.iter().map(|b| u32::from(*b)).sum();
    body.extend_from_slice(&((sum & 0xFFFF) as u16).to_be_bytes());
    body
}

/// Flutter `buildResetFrame`：0x03/0x01 空载荷。
pub fn build_reset_frame(device_id: &str) -> Result<Vec<u8>, FrameBuildError> {
    let raw = parse_device_input(device_id)?;
    Ok(build_control_frame(&raw, 0x01, &[]))
}

/// Flutter `buildParamReadFrame`：0x03/0x05 空载荷。
pub fn build_param_read_frame(device_id: &str) -> Result<Vec<u8>, FrameBuildError> {
    let raw = parse_device_input(device_id)?;
    Ok(build_control_frame(&raw, 0x05, &[]))
}

/// Flutter `buildParamSetFrame`：按调用方顺序写入 (id, value) 对；count 大端。
pub fn build_param_set_frame(
    device_id: &str,
    pairs: &[(u16, u32)],
) -> Result<Vec<u8>, FrameBuildError> {
    let raw = parse_device_input(device_id)?;
    // checked：count 须 fits u16，且载荷 2+6k 须 fits u16 长度字段（k 最大 10922）；
    // 超限明确拒绝，禁止静默截断生成长度错误帧。
    let count = u16::try_from(pairs.len()).map_err(|_| FrameBuildError::ParamPayloadTooLarge)?;
    let payload_len = usize::from(count)
        .checked_mul(6)
        .and_then(|v| v.checked_add(2))
        .filter(|len| *len <= u16::MAX as usize)
        .ok_or(FrameBuildError::ParamPayloadTooLarge)?;
    let mut payload = Vec::with_capacity(payload_len);
    payload.extend_from_slice(&count.to_be_bytes());
    for (id, value) in pairs {
        payload.extend_from_slice(&id.to_be_bytes());
        payload.extend_from_slice(&value.to_be_bytes());
    }
    Ok(build_control_frame(&raw, 0x03, &payload))
}

/// Flutter `buildCompleteParamSetFrame`：十项参数各一次，按编号升序；
/// 缺项/未知键替换一律 `IncompleteParamSet`。
pub fn build_complete_param_set_frame(
    device_id: &str,
    values: &BTreeMap<u16, u32>,
) -> Result<Vec<u8>, FrameBuildError> {
    let complete = values.len() == PARAM_SET_COUNT
        && values
            .keys()
            .enumerate()
            .all(|(idx, key)| *key as usize == idx + 1);
    if !complete {
        return Err(FrameBuildError::IncompleteParamSet);
    }
    let pairs: Vec<(u16, u32)> = values.iter().map(|(id, value)| (*id, *value)).collect();
    build_param_set_frame(device_id, &pairs)
}

/// Flutter `buildManualRangingFrame`，只接受 0x09/0x0A/0x0B。
pub fn build_manual_frame(device_id: &str, packet_type: u8) -> Result<Vec<u8>, FrameBuildError> {
    if !MANUAL_PACKET_TYPES.contains(&packet_type) {
        return Err(FrameBuildError::UnsupportedManualChannel(packet_type));
    }
    let raw = parse_device_input(device_id)?;
    Ok(build_control_frame(&raw, packet_type, &[]))
}

/// Flutter `encodeParameterTimeOfDay`：HHMMSS 的 BCD，越界 `TimeOutOfRange`。
pub fn encode_time_of_day(hour: u8, minute: u8, second: u8) -> Result<u32, FrameBuildError> {
    if hour > 23 || minute > 59 || second > 59 {
        return Err(FrameBuildError::TimeOutOfRange);
    }
    let bcd = |value: u8| ((value / 10) << 4) | (value % 10);
    Ok((u32::from(bcd(hour)) << 16) | (u32::from(bcd(minute)) << 8) | u32::from(bcd(second)))
}

/// 校验一帧待发送的 debug_frame，返回其报文类型。
/// 规则见 OpenAPI DebugFrameCommandRequest（:3953）与 x-debug-frame-rules：
/// 精确单帧（长度字段与实际严格一致，不放行尾部垃圾/双帧）、总长 ≤256、头 55 66、
/// 17 字节 raw 等于绑定证据、帧类型 0x03、校验和正确；白名单 packet 0x01/0x05/0x09/
/// 0x0A/0x0B 必须空载荷，packet 0x03 必须为完整十项参数信封（count=10 且编号集合恰为
/// 1..=10 各一次，接受任意线序；升序只是完整构造器的输出习惯，非校验要求）。
pub fn validate_debug_frame(
    frame: &[u8],
    bound_device_raw: &[u8; 17],
) -> Result<u8, FrameBuildError> {
    let invalid = FrameBuildError::InvalidDebugFrame;
    if frame.len() > DEBUG_FRAME_MAX_BYTES {
        return Err(invalid("超过 256 字节上限"));
    }
    if frame.len() < DEBUG_HEADER_LEN + 2 {
        return Err(invalid("帧过短"));
    }
    if frame[0] != 0x55 || frame[1] != 0x66 {
        return Err(invalid("帧头不是 55 66"));
    }
    if frame[2..19] != bound_device_raw[..] {
        return Err(invalid("装置标识与绑定证据不符"));
    }
    if frame[19] != FRAME_TYPE_CONTROL_DOWN {
        return Err(invalid("帧类型不是下行控制 0x03"));
    }
    let packet = frame[20];
    let declared = u16::from_be_bytes([frame[21], frame[22]]) as usize;
    if frame.len() != DEBUG_HEADER_LEN + declared + 2 {
        return Err(invalid("长度字段与实际不符或不是精确单帧"));
    }
    let sum: u32 = frame[..frame.len() - 2].iter().map(|b| u32::from(*b)).sum();
    let checksum = u16::from_be_bytes([frame[frame.len() - 2], frame[frame.len() - 1]]);
    if (sum & 0xFFFF) as u16 != checksum {
        return Err(invalid("校验和错误"));
    }
    let payload = &frame[DEBUG_HEADER_LEN..DEBUG_HEADER_LEN + declared];
    match packet {
        0x01 | 0x05 | 0x09 | 0x0A | 0x0B => {
            if !payload.is_empty() {
                return Err(invalid("白名单报文类型必须空载荷"));
            }
            Ok(packet)
        }
        0x03 => {
            if declared != 2 + 6 * PARAM_SET_COUNT {
                return Err(invalid("参数信封不是完整十项"));
            }
            let count = u16::from_be_bytes([payload[0], payload[1]]);
            if count as usize != PARAM_SET_COUNT {
                return Err(invalid("参数计数不是十项"));
            }
            // 冻结 openapi-v2.yaml:3961：十项参数各出现一次，不要求线序升序；
            // 集合恰为 1..=10 且无重复，接受任意顺序。
            let mut seen = [false; PARAM_SET_COUNT];
            for idx in 0..PARAM_SET_COUNT {
                let id = u16::from_be_bytes([payload[2 + idx * 6], payload[3 + idx * 6]]);
                let slot = id as usize;
                if !(1..=PARAM_SET_COUNT).contains(&slot) || seen[slot - 1] {
                    return Err(invalid("参数编号必须恰为十项各一次"));
                }
                seen[slot - 1] = true;
            }
            Ok(packet)
        }
        _ => Err(invalid("不支持的 debug 报文类型")),
    }
}
