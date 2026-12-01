//! `.all` / `.vall` 录波文件的解码口径（docx 段 76「本地录波文件导入」）。
//!
//! 这套口径与仓库里的离线 Python 实现 `offline_faultlocation/decode/all_file_decoder.py`
//! 逐字段对齐，用来消除「Web 端只能导 COMTRADE、导不了站端原始录波」的缺口：
//!
//! - 头部是**空格分隔的 16 个字段**：站号、线路号、年月日时分秒、微秒、GPS 频率、
//!   GPS 标志、中断标志、启动类型、三个启动值。微秒与 GPS 频率保留原始文本
//!   （`360545.44`、`624.98694` 这类小数不是整型），不做浮点换算，避免回显时丢精度；
//! - 二进制区起点 = 第 16 个空格之后的首个 `0x0A` 之后 1 字节（`\r\n` 时结果与 CRLF 规范一致）；
//! - 负载长度必须是 6 的整数倍，每 6 字节一组三通道；
//! - 点数 **小于 32769** 时按 12 位打包：`((hi << 4) | lo) - 0x800`，其中
//!   `lo` 是第 1 个字节、`hi` 是第 2 个字节（与 Python 实现一致）；
//! - 点数 **不小于 32769** 时，按三通道小端有符号 16 位直读；
//! - 解码后每个通道尾部补 **150 个 0 样点**（与离线实现一致，用于波头检测的边界余量）。
//!
//! 本模块只做纯解码，不读文件、不落库：文件大小上限、SHA-256 对账、幂等与入库由 API 层负责。

use serde::{Deserialize, Serialize};

/// 单个录波文件的大小上限，与离线实现的 `MAX_DATA_LENGTH`（512 KiB）一致。
pub const ALL_MAX_FILE_BYTES: usize = 512 * 1024;

/// 头部字段数量：前 16 个空格分隔出的字段。
pub const ALL_HEADER_FIELD_COUNT: usize = 16;

/// 解码后每个通道尾部补的 0 样点数。
pub const ALL_PADDING_POINTS: usize = 150;

/// 点数达到该值走「三通道小端 int16 直读」，否则走 12 位打包。
pub const ALL_PACKED_POINT_LIMIT: usize = 32_769;

/// 头部 16 个字段。整型字段缺失或非数字时按 0，浮点字段同理按 0.0，
/// 与离线实现「先取文本、空则 0」的做法保持一致。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AllHeader {
    pub station: i64,
    pub line: i64,
    pub year: i64,
    pub month: i64,
    pub day: i64,
    pub hour: i64,
    pub minute: i64,
    pub second: i64,
    /// 微秒原文字段，可能是 `360545.44` 这种带小数的写法。
    pub micro_second: String,
    /// GPS 频率原文字段，可能是 `624.98694` 这种小数。
    pub gps_frequency: String,
    pub gps_flag: i64,
    pub break_flag: i64,
    pub startup_type: i64,
    pub startup_value1: f64,
    pub startup_value2: f64,
    pub startup_value3: f64,
}

impl AllHeader {
    /// 头部时钟文本（秒级精度）。微秒单独以原文暴露，不在这里四舍五入。
    pub fn clock_text(&self) -> String {
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            self.year, self.month, self.day, self.hour, self.minute, self.second
        )
    }
}

/// 解码后的录波：头部 + 三条通道（各自已补 150 个 0 样点）。
#[derive(Debug, Clone)]
pub struct AllWave {
    pub header: AllHeader,
    /// 解出的有效点数（不含尾部补的 150 个 0）。
    pub data_length: usize,
    /// true 表示走 12 位打包分支，false 表示三通道 int16 直读分支。
    pub packed: bool,
    /// 长度均为 `data_length + ALL_PADDING_POINTS`。
    pub channels: [Vec<i32>; 3],
}

impl AllWave {
    /// 编码名：平台波形表 `encoding` 列用这两个值区分打包与直读。
    pub fn encoding(&self) -> &'static str {
        if self.packed {
            "all-packed12-abc"
        } else {
            "all-i16le-abc"
        }
    }

    /// 头部 GPS 频率换算出的采样率（Hz）；头部没给可用数值时为 `None`。
    pub fn sample_rate_hz(&self) -> Option<u32> {
        sampling_rate_hz_from_gps(&self.header.gps_frequency)
    }

    /// 三通道交错后的样点（a0 b0 c0 a1 b1 c1 …），与波形表的调用约定一致。
    pub fn interleaved(&self) -> Vec<i32> {
        let mut out = Vec::with_capacity(self.channels[0].len() * 3);
        for index in 0..self.channels[0].len() {
            out.push(self.channels[0][index]);
            out.push(self.channels[1][index]);
            out.push(self.channels[2][index]);
        }
        out
    }
}

/// 头部 GPS 频率字段换算成采样率（Hz）。
///
/// 换算规则与仓库内的参考实现 `offline_faultlocation/signal_quality.py` 一致：
/// 带 `mhz` 乘 10^3、带 `khz` 原样、带 `hz` 除 10^3；没有单位时大于 10 万按 Hz、否则按 kHz。
/// 头部该字段是文本，可能是空串或 `0`，这时返回 `None`（采样率未知），不编造默认值。
pub fn sampling_rate_hz_from_gps(gps_frequency: &str) -> Option<u32> {
    let raw = gps_frequency.trim();
    if raw.is_empty() {
        return None;
    }
    let (number, rest) = split_leading_number(raw)?;
    let value: f64 = number.parse().ok()?;
    if !value.is_finite() || value <= 0.0 {
        return None;
    }
    let lower = rest.trim_start().to_ascii_lowercase();
    let kilo_hz = if lower.starts_with("mhz") {
        value * 1_000.0
    } else if lower.starts_with("khz") {
        value
    } else if lower.starts_with("hz") || value > 100_000.0 {
        value / 1_000.0
    } else {
        value
    };
    let hz = kilo_hz * 1_000.0;
    if !hz.is_finite() || hz <= 0.0 || hz > u32::MAX as f64 {
        return None;
    }
    Some(hz.round() as u32)
}

/// 从文本里切出前导数字（可带小数、指数与正负号），返回数字子串与剩余后缀。
fn split_leading_number(raw: &str) -> Option<(&str, &str)> {
    let bytes = raw.as_bytes();
    let mut end = 0usize;
    let mut seen_digit = false;
    let mut seen_dot = false;
    let mut seen_exponent = false;
    while end < bytes.len() {
        let byte = bytes[end];
        match byte {
            b'+' | b'-' if end == 0 => end += 1,
            b'0'..=b'9' => {
                seen_digit = true;
                end += 1;
            }
            b'.' if !seen_dot && !seen_exponent => {
                seen_dot = true;
                end += 1;
            }
            b'e' | b'E' if seen_digit && !seen_exponent => {
                seen_exponent = true;
                end += 1;
                if end < bytes.len() && (bytes[end] == b'+' || bytes[end] == b'-') {
                    end += 1;
                }
            }
            _ => break,
        }
    }
    if !seen_digit {
        return None;
    }
    Some((&raw[..end], &raw[end..]))
}

/// 解码失败的原因。`code()` 给机器码，`message()` 给中文说明（两者都直接回给界面）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AllDecodeError {
    Empty,
    TooLarge { bytes: usize },
    TooFewFields { found: usize },
    NoNewline { from: usize, scanned: usize },
    NotAligned { start: usize, bytes: usize, remainder: usize },
    NoPoints,
}

impl AllDecodeError {
    pub fn code(&self) -> &'static str {
        match self {
            AllDecodeError::Empty => "wave_file_empty",
            AllDecodeError::TooLarge { .. } => "wave_file_too_large",
            AllDecodeError::TooFewFields { .. } => "all_header_incomplete",
            AllDecodeError::NoNewline { .. } => "all_header_newline_missing",
            AllDecodeError::NotAligned { .. } => "all_payload_unaligned",
            AllDecodeError::NoPoints => "all_payload_empty",
        }
    }

    pub fn message(&self) -> String {
        match self {
            AllDecodeError::Empty => "文件为空：录波文件至少要有头部与一帧样点".to_string(),
            AllDecodeError::TooLarge { bytes } => format!(
                "文件过大：{} 字节，上限 {} 字节（与离线解码器的 MAX_DATA_LENGTH 一致）",
                bytes, ALL_MAX_FILE_BYTES
            ),
            AllDecodeError::TooFewFields { found } => format!(
                "头部格式异常：前 4096 字节内只找到 {} 个分隔空格，需要 {} 个",
                found, ALL_HEADER_FIELD_COUNT
            ),
            AllDecodeError::NoNewline { from, scanned } => format!(
                "头部格式异常：第 16 个空格（偏移 {}）起 {} 字节内没有换行符 0x0A，无法确定二进制起点",
                from, scanned
            ),
            AllDecodeError::NotAligned {
                start,
                bytes,
                remainder,
            } => format!(
                "样点区长度异常：起点偏移 {} 之后有 {} 字节，无法被 6 整除（余数 {}），多为头部偏移不对",
                start, bytes, remainder
            ),
            AllDecodeError::NoPoints => "样点数为 0：头部之后没有可解码的样点".to_string(),
        }
    }
}

/// 取一段字节的 ASCII 文本并去掉首尾空白（` \t\r\n`），非 ASCII 字节按 `?` 之外的
/// 最小惊讶做法处理：直接按 UTF-8 宽松解码，失败时退回逐字节映射。
fn field_text(buf: &[u8], start: usize, end: usize) -> String {
    let end = end.min(buf.len());
    let start = start.min(end);
    let mut slice = &buf[start..end];
    while let Some((first, rest)) = slice.split_first() {
        if first.is_ascii_whitespace() {
            slice = rest;
        } else {
            break;
        }
    }
    while let Some((last, rest)) = slice.split_last() {
        if last.is_ascii_whitespace() {
            slice = rest;
        } else {
            break;
        }
    }
    String::from_utf8_lossy(slice).trim().to_string()
}

fn field_i64(buf: &[u8], start: usize, end: usize) -> i64 {
    field_text(buf, start, end)
        .parse::<i64>()
        .unwrap_or_default()
}

fn field_f64(buf: &[u8], start: usize, end: usize) -> f64 {
    field_text(buf, start, end)
        .parse::<f64>()
        .unwrap_or_default()
}

/// 解析一份 `.all` / `.vall` 录波的字节内容。
pub fn decode_all(bytes: &[u8]) -> Result<AllWave, AllDecodeError> {
    if bytes.is_empty() {
        return Err(AllDecodeError::Empty);
    }
    if bytes.len() > ALL_MAX_FILE_BYTES {
        return Err(AllDecodeError::TooLarge { bytes: bytes.len() });
    }

    let scan = bytes.len().min(4096);
    let mut spaces: Vec<usize> = Vec::with_capacity(ALL_HEADER_FIELD_COUNT);
    for (index, byte) in bytes[..scan].iter().enumerate() {
        if *byte == b' ' {
            spaces.push(index);
            if spaces.len() == ALL_HEADER_FIELD_COUNT {
                break;
            }
        }
    }
    if spaces.len() < ALL_HEADER_FIELD_COUNT {
        return Err(AllDecodeError::TooFewFields {
            found: spaces.len(),
        });
    }

    let last_space = spaces[ALL_HEADER_FIELD_COUNT - 1];
    let scan_end = bytes.len().min(last_space + 4096);
    let payload_start = bytes[last_space..scan_end]
        .iter()
        .position(|byte| *byte == b'\n')
        .map(|offset| last_space + offset + 1);
    let Some(payload_start) = payload_start else {
        return Err(AllDecodeError::NoNewline {
            from: last_space,
            scanned: scan_end - last_space,
        });
    };

    let header = AllHeader {
        station: field_i64(bytes, 0, spaces[0]),
        line: field_i64(bytes, spaces[0], spaces[1]),
        year: field_i64(bytes, spaces[1], spaces[2]),
        month: field_i64(bytes, spaces[2], spaces[3]),
        day: field_i64(bytes, spaces[3], spaces[4]),
        hour: field_i64(bytes, spaces[4], spaces[5]),
        minute: field_i64(bytes, spaces[5], spaces[6]),
        second: field_i64(bytes, spaces[6], spaces[7]),
        micro_second: field_text(bytes, spaces[7], spaces[8]),
        gps_frequency: field_text(bytes, spaces[8], spaces[9]),
        gps_flag: field_i64(bytes, spaces[9], spaces[10]),
        break_flag: field_i64(bytes, spaces[10], spaces[11]),
        startup_type: field_i64(bytes, spaces[11], spaces[12]),
        startup_value1: field_f64(bytes, spaces[12], spaces[13]),
        startup_value2: field_f64(bytes, spaces[13], spaces[14]),
        startup_value3: field_f64(bytes, spaces[14], spaces[15]),
    };

    let raw = &bytes[payload_start..];
    let remainder = raw.len() % 6;
    if remainder != 0 {
        return Err(AllDecodeError::NotAligned {
            start: payload_start,
            bytes: raw.len(),
            remainder,
        });
    }
    let data_length = raw.len() / 6;
    if data_length == 0 {
        return Err(AllDecodeError::NoPoints);
    }

    let total = data_length + ALL_PADDING_POINTS;
    let mut channels: [Vec<i32>; 3] = [
        vec![0; total],
        vec![0; total],
        vec![0; total],
    ];
    let packed = data_length < ALL_PACKED_POINT_LIMIT;
    if packed {
        for (index, chunk) in raw.chunks_exact(6).enumerate() {
            channels[0][index] = ((i32::from(chunk[1]) << 4) | i32::from(chunk[0])) - 0x800;
            channels[1][index] = ((i32::from(chunk[3]) << 4) | i32::from(chunk[2])) - 0x800;
            channels[2][index] = ((i32::from(chunk[5]) << 4) | i32::from(chunk[4])) - 0x800;
        }
    } else {
        for (index, chunk) in raw.chunks_exact(6).enumerate() {
            for (channel, pair) in chunk.chunks_exact(2).enumerate() {
                channels[channel][index] = i32::from(i16::from_le_bytes([pair[0], pair[1]]));
            }
        }
    }

    Ok(AllWave {
        header,
        data_length,
        packed,
        channels,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 头部文本：16 个空格分隔字段 + 行尾一个空格 + 换行，与真实站端文件逐字节一致
    /// （站端在最后一个启动值之后还留一个空格，解码器按第 16 个空格定位换行）。
    const HEADER: &[u8] =
        b"20 1 2014 1 27 2 3 18 360545.44 624.98694 0 0 3 0.62 0.82 0.98 \r\n";

    /// 12 位打包：每 6 字节一组，低字节在前、高字节在后，值域 -2048..2047。
    fn packed_bytes(values: &[(i32, i32, i32)]) -> Vec<u8> {
        let mut out = Vec::new();
        for (a, b, c) in values {
            for value in [a, b, c] {
                // 站端把 12 位值拆成「低 4 位在前字节、高 8 位在后字节」：
                // 解码侧 ((hi << 4) | lo) 用低字节做低 4 位，所以这里 lo 只保留低 4 位。
                let raw = (value + 0x800) as u16;
                out.push((raw & 0x0F) as u8);
                out.push((raw >> 4) as u8);
            }
        }
        out
    }

    fn build_all(payload: &[u8]) -> Vec<u8> {
        let mut bytes = HEADER.to_vec();
        bytes.extend_from_slice(payload);
        bytes
    }

    #[test]
    fn 头部字段按空格切分并保留微秒与频率原文() {
        let bytes = build_all(&packed_bytes(&[(1, 2, 3)]));
        let wave = decode_all(&bytes).expect("解码成功");
        assert_eq!(wave.header.station, 20);
        assert_eq!(wave.header.line, 1);
        assert_eq!(wave.header.year, 2014);
        assert_eq!(wave.header.month, 1);
        assert_eq!(wave.header.day, 27);
        assert_eq!(wave.header.hour, 2);
        assert_eq!(wave.header.minute, 3);
        assert_eq!(wave.header.second, 18);
        assert_eq!(wave.header.micro_second, "360545.44");
        assert_eq!(wave.header.gps_frequency, "624.98694");
        assert_eq!(wave.header.startup_type, 3);
        assert_eq!(wave.header.startup_value1, 0.62);
        assert_eq!(wave.header.startup_value3, 0.98);
        assert_eq!(wave.header.clock_text(), "2014-01-27 02:03:18");
    }

    #[test]
    fn 十二位打包按低位在前解出并减去零点偏移() {
        // 0x800 对应 0，0x7FF 对应 -1，0xFFF 对应 2047。
        let bytes = build_all(&packed_bytes(&[(0, -1, 2047), (-2048, 26, -23)]));
        let wave = decode_all(&bytes).expect("解码成功");
        assert!(wave.packed);
        assert_eq!(wave.data_length, 2);
        assert_eq!(wave.channels[0][..2], [0, -2048]);
        assert_eq!(wave.channels[1][..2], [-1, 26]);
        assert_eq!(wave.channels[2][..2], [2047, -23]);
    }

    #[test]
    fn 通道尾部各补一百五十个零样点() {
        let bytes = build_all(&packed_bytes(&[(7, 8, 9)]));
        let wave = decode_all(&bytes).expect("解码成功");
        assert_eq!(wave.channels[0].len(), 1 + ALL_PADDING_POINTS);
        assert_eq!(wave.channels[1].len(), 1 + ALL_PADDING_POINTS);
        assert_eq!(wave.channels[2].len(), 1 + ALL_PADDING_POINTS);
        assert!(wave.channels[0][1..].iter().all(|value| *value == 0));
        assert!(wave.channels[1][1..].iter().all(|value| *value == 0));
        assert!(wave.channels[2][1..].iter().all(|value| *value == 0));
    }

    #[test]
    fn 交错样点按a_b_c顺序展开() {
        let bytes = build_all(&packed_bytes(&[(1, 2, 3), (4, 5, 6)]));
        let wave = decode_all(&bytes).expect("解码成功");
        assert_eq!(
            wave.interleaved()[..6],
            [1, 2, 3, 4, 5, 6],
            "交错顺序必须是 a0 b0 c0 a1 b1 c1"
        );
    }

    #[test]
    fn 点数达到上限时改走三通道小端直读() {
        // 直接构造 32769 点，验证分界点走 int16 分支（打包分支的值域装不下 30000）。
        let mut payload = Vec::with_capacity(ALL_PACKED_POINT_LIMIT * 6);
        for index in 0..ALL_PACKED_POINT_LIMIT {
            let base = index as i32;
            for channel in 0..3 {
                let value = base - channel * 1000;
                payload.extend_from_slice(&(value as i16).to_le_bytes());
            }
        }
        let bytes = build_all(&payload);
        let wave = decode_all(&bytes).expect("解码成功");
        assert!(!wave.packed, "32769 点必须走直读分支");
        assert_eq!(wave.data_length, ALL_PACKED_POINT_LIMIT);
        assert_eq!(wave.channels[0][..2], [0, 1]);
        assert_eq!(wave.channels[1][0], -1000);
        assert_eq!(wave.channels[2][0], -2000);
        assert_eq!(wave.encoding(), "all-i16le-abc");
    }

    #[test]
    fn 空文件与超限文件被拒绝() {
        assert_eq!(decode_all(&[]).expect_err("空文件"), AllDecodeError::Empty);
        let oversized = vec![0_u8; ALL_MAX_FILE_BYTES + 1];
        assert_eq!(
            decode_all(&oversized).expect_err("超限"),
            AllDecodeError::TooLarge {
                bytes: ALL_MAX_FILE_BYTES + 1
            }
        );
    }

    #[test]
    fn 头部空格不足与缺少换行都有明确错误码() {
        let few = decode_all(b"1 2 3 4 5\r\n").expect_err("空格不足要报错");
        assert_eq!(few.code(), "all_header_incomplete");
        assert!(few.message().contains("16"));
        assert!(few.message().contains("4"), "消息要带上实际找到的空格数");

        let mut no_newline = HEADER[..HEADER.len() - 2].to_vec();
        no_newline.extend_from_slice(&packed_bytes(&[(1, 1, 1)]));
        let err = decode_all(&no_newline).expect_err("没有换行要报错");
        assert_eq!(err.code(), "all_header_newline_missing");
    }

    #[test]
    fn 样点区不是六的整数倍时给出余数() {
        let mut payload = packed_bytes(&[(1, 2, 3)]);
        payload.push(0);
        let bytes = build_all(&payload);
        match decode_all(&bytes).expect_err("必须报错") {
            AllDecodeError::NotAligned { remainder, bytes: len, .. } => {
                assert_eq!(remainder, 1);
                assert_eq!(len, 7);
            }
            other => panic!("期望 NotAligned，实际 {other:?}"),
        }
    }

    #[test]
    fn 只有头部没有样点时报告零样点() {
        let bytes = build_all(&[]);
        assert_eq!(
            decode_all(&bytes).expect_err("零样点"),
            AllDecodeError::NoPoints
        );
    }

    #[test]
    fn 头部gps频率按参考实现换算采样率() {
        assert_eq!(super::sampling_rate_hz_from_gps("624.98694"), Some(624_987));
        assert_eq!(super::sampling_rate_hz_from_gps("1MHz"), Some(1_000_000));
        assert_eq!(super::sampling_rate_hz_from_gps("500 kHz"), Some(500_000));
        assert_eq!(super::sampling_rate_hz_from_gps("1000000Hz"), Some(1_000_000));
        assert_eq!(super::sampling_rate_hz_from_gps("2000000"), Some(2_000_000));
        assert_eq!(super::sampling_rate_hz_from_gps(""), None);
        assert_eq!(super::sampling_rate_hz_from_gps("0"), None);
        assert_eq!(super::sampling_rate_hz_from_gps("abc"), None);
    }

    #[test]
    fn 解码结果的采样率来自头部字段() {
        let bytes = build_all(&packed_bytes(&[(10, 30, 50)]));
        let wave = decode_all(&bytes).expect("decode");
        assert_eq!(wave.sample_rate_hz(), Some(624_987));

        // 头部换成带单位的 1MHz，换算结果要跟着变。
        let header = b"20 1 2014 1 27 2 3 18 360545.44 1MHz 0 0 3 0.62 0.82 0.98 \r\n";
        let mut custom = header.to_vec();
        custom.extend_from_slice(&packed_bytes(&[(10, 30, 50)]));
        let wave = decode_all(&custom).expect("decode");
        assert_eq!(wave.sample_rate_hz(), Some(1_000_000));
    }
}
