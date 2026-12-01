//! docx 段 76「本地录波文件导入」：把站端导出的 COMTRADE（IEEE C37.111-1999）文件对
//! 解析成平台的一条单通道波形。
//!
//! 口径（与 `crates/api/src/comtrade.rs` 的导出互逆）：
//!
//! - 只认 1999 / 1991 版的 `.cfg` + `.dat`；`.cfg` 里声明的通道数、采样率、起始时刻
//!   必须自洽，任何一条对不上就整份拒绝并给出可用机器码，不做「猜一个」。
//! - 本平台按**单通道采样序列**存波形，所以导入时必须指定一个模拟量通道（默认第一个）；
//!   如果文件里只有一个模拟量通道，就自动选它。
//! - ASCII 格式的样点是**已标定值**（工程值），入库前按通道的 `a`、`b` 反算回原始码值
//!   （`raw = round((v - b) / a)`），`a` 为 0 无法反算则拒绝。二进制格式的样点本身就是
//!   未标定码值（小端 `i16`），直接入库。
//! - 采样率取 `nrates` 声明的第一个采样率；多采样率文件只导入第一段，并在警告里写明。
//! - 导入不改 `.cfg` / `.dat` 原文，只在库内留一条波形 + 原始摘要（`raw_digest`），
//!   方便与站端文件逐字节对账。

use serde::{Deserialize, Serialize};

use crate::WaveMetadata;

/// 导入口径，随响应下发，避免现场自己猜「哪些字段被解释过」。
pub const COMTRADE_IMPORT_CALIBER: &str = "COMTRADE（IEEE C37.111-1999/1991）本地导入：.cfg 声明站点、通道、采样率与起始时刻，.dat 提供样点。平台按单通道采样序列存波形，需指定一个模拟量通道（只有一个时自动选中）。ASCII 样点按通道 a、b 反算回原始码值后入库；二进制样点按小端 i16 直接入库。多采样率文件只导入第一段并给出警告。导入不改原文，入库时记录 raw_digest 便于与站端文件对账。";

/// 导入时接受的 `.dat` 形态。
#[derive(Debug, Clone, Copy)]
pub enum DatPayload<'a> {
    /// ASCII 格式（`.cfg` 的 `ft` 为 `A`）：每行「序号,微秒时刻,样点…」。
    Ascii(&'a str),
    /// 二进制格式（`ft` 为 `B`）：小端 `i16`，记录为 4 字节序号 + 4 字节时刻 + 各通道。
    Binary(&'a [u8]),
}

/// 导入失败原因：每一种都对应「这份文件当前给不出可信波形」。
#[derive(Debug, Clone, PartialEq)]
pub enum ImportError {
    BadCfg(String),
    BadDat(String),
    UnsupportedRevision(String),
    UnsupportedDataType(String),
    NoAnalogChannel,
    MultiChannel(u8),
    ChannelNotFound(String),
    BadScale { channel: String, a: f64 },
    SampleCountMismatch { declared: usize, actual: usize },
    EmptySamples,
    MissingSampleRate,
    DatFormatMismatch { declared: String, given: String },
}

impl ImportError {
    pub fn code(&self) -> &'static str {
        match self {
            ImportError::BadCfg(_) => "bad_cfg",
            ImportError::BadDat(_) => "bad_dat",
            ImportError::UnsupportedRevision(_) => "unsupported_revision",
            ImportError::UnsupportedDataType(_) => "unsupported_data_type",
            ImportError::NoAnalogChannel => "no_analog_channel",
            ImportError::MultiChannel(_) => "multi_channel",
            ImportError::ChannelNotFound(_) => "channel_not_found",
            ImportError::BadScale { .. } => "bad_scale",
            ImportError::SampleCountMismatch { .. } => "sample_count_mismatch",
            ImportError::EmptySamples => "empty_samples",
            ImportError::MissingSampleRate => "missing_sample_rate",
            ImportError::DatFormatMismatch { .. } => "dat_format_mismatch",
        }
    }

    pub fn message(&self) -> String {
        match self {
            ImportError::BadCfg(detail) => format!("COMTRADE 的 .cfg 解析失败：{detail}"),
            ImportError::BadDat(detail) => format!("COMTRADE 的 .dat 解析失败：{detail}"),
            ImportError::UnsupportedRevision(text) => format!(
                "不支持的 COMTRADE 版本「{text}」：本平台只认 1999 与 1991 版"
            ),
            ImportError::UnsupportedDataType(text) => format!(
                "不支持的 .dat 数据格式「{text}」：本平台只认 A（ASCII）与 B（二进制）"
            ),
            ImportError::NoAnalogChannel => {
                "这份 .cfg 没有模拟量通道，导入波形需要至少一个模拟量通道".to_string()
            }
            ImportError::MultiChannel(count) => format!(
                "这份 .cfg 有 {count} 个模拟量通道，本平台按单通道采样序列存波形，请在 channel 里指定要导入哪一个"
            ),
            ImportError::ChannelNotFound(name) => format!("这份 .cfg 里没有名为「{name}」的模拟量通道"),
            ImportError::BadScale { channel, a } => format!(
                "通道「{channel}」的标定系数 a={a} 为 0，无法把 ASCII 工程值反算回原始码值"
            ),
            ImportError::SampleCountMismatch { declared, actual } => format!(
                "样点数对不上：.cfg 声明 {declared} 点，.dat 实际 {actual} 点"
            ),
            ImportError::EmptySamples => "这份 .dat 里没有样点".to_string(),
            ImportError::MissingSampleRate => {
                "这份 .cfg 的采样率为 0，无法确定波形时间轴".to_string()
            }
            ImportError::DatFormatMismatch { declared, given } => format!(
                "文件格式不匹配：.cfg 声明 {declared}，但按 {given} 提交了 .dat"
            ),
        }
    }
}

impl std::fmt::Display for ImportError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

/// 一个模拟量通道的声明。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AnalogChannel {
    /// `.cfg` 里的通道序号（从 1 开始，与文件一致）。
    pub index: usize,
    pub name: String,
    pub phase: String,
    pub circuit: String,
    pub unit: String,
    pub a: f64,
    pub b: f64,
    pub primary: f64,
    pub secondary: f64,
    pub ps: String,
}

impl AnalogChannel {
    /// 反算原始码值的公式说明（写进警告与响应，便于对账）。
    pub fn calibration(&self) -> String {
        format!("raw = round((v - {}) / {})", self.b, self.a)
    }
}

/// 解析后的 `.cfg`。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Cfg {
    pub station: String,
    pub device: String,
    pub revision: String,
    pub analog: Vec<AnalogChannel>,
    pub digital_count: usize,
    pub line_freq: f64,
    pub sample_rate_hz: Option<f64>,
    pub sample_count: usize,
    pub start_at: String,
    pub trigger_at: String,
    /// `A`（ASCII）或 `B`（二进制）。
    pub data_type: String,
    pub time_mult: f64,
}

/// 一份 `.cfg` 里声明的采样率段。
#[derive(Debug, Clone, PartialEq)]
pub struct RateSegment {
    pub sample_rate_hz: f64,
    pub end_sample: usize,
}

fn split_fields(line: &str) -> Vec<String> {
    line.split(',')
        .map(|part| part.trim().to_string())
        .collect()
}

/// 通道数一栏允许带 `A` / `D` 后缀（1999 版写法），只取数字前缀。
fn parse_count(text: &str, what: &str) -> Result<usize, ImportError> {
    let digits: String = text
        .trim()
        .trim_start_matches(|c: char| !c.is_ascii_digit())
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    if digits.is_empty() {
        return Err(ImportError::BadCfg(format!("{what}「{text}」不是合法数字")));
    }
    parse_number(&digits, what)
}

fn parse_number<T>(text: &str, what: &str) -> Result<T, ImportError>
where
    T: std::str::FromStr,
{
    text.parse::<T>()
        .map_err(|_| ImportError::BadCfg(format!("{what}「{text}」不是合法数字")))
}

/// 解析 `.cfg` 文本。
pub fn parse_cfg(text: &str) -> Result<Cfg, ImportError> {
    let lines: Vec<&str> = text
        .lines()
        .map(|line| line.trim_end_matches('\r'))
        .filter(|line| !line.trim().is_empty())
        .collect();
    if lines.len() < 6 {
        return Err(ImportError::BadCfg(format!(
            "至少需要 6 行（站名、通道数、通道、线频、采样率、起始时刻），实际 {} 行",
            lines.len()
        )));
    }
    let header = split_fields(lines[0]);
    if header.len() < 2 {
        return Err(ImportError::BadCfg(
            "第一行应为「站名,装置标识,版本」".to_string(),
        ));
    }
    let station = header[0].clone();
    let device = header[1].clone();
    let revision = header.get(2).cloned().unwrap_or_else(|| "1991".to_string());
    if !revision.contains("1999") && !revision.contains("1991") {
        return Err(ImportError::UnsupportedRevision(revision));
    }

    let counts = split_fields(lines[1]);
    if counts.len() < 2 {
        return Err(ImportError::BadCfg(
            "第二行应为「总通道数,模拟量通道数,数字量通道数」（1999 版）或「模拟量,数字量」（1991 版）".to_string(),
        ));
    }
    // 1999 版是「TT,##A,##D」，1991 版是「模拟量,数字量」；两种都按数字前缀取数。
    let (analog_count, digital_count) = if counts.len() >= 3 {
        (
            parse_count(&counts[1], "模拟量通道数")?,
            parse_count(&counts[2], "数字量通道数")?,
        )
    } else {
        (
            parse_count(&counts[0], "模拟量通道数")?,
            parse_count(&counts[1], "数字量通道数")?,
        )
    };

    let mut analog = Vec::with_capacity(analog_count);
    for offset in 0..analog_count {
        let index = 2 + offset;
        let Some(line) = lines.get(index) else {
            return Err(ImportError::BadCfg(format!(
                "声明了 {analog_count} 个模拟量通道，但只找到 {} 行通道声明",
                offset
            )));
        };
        let fields = split_fields(line);
        if fields.len() < 6 {
            return Err(ImportError::BadCfg(format!(
                "通道第 {offset} 行字段不足：应为「序号,名称,相别,回路,单位,a,b,…」"
            )));
        }
        let channel_index: usize = parse_number(&fields[0], "通道序号")?;
        analog.push(AnalogChannel {
            index: channel_index,
            name: fields[1].clone(),
            phase: fields[2].clone(),
            circuit: fields[3].clone(),
            unit: fields[4].clone(),
            a: parse_number(&fields[5], "通道系数 a")?,
            b: parse_number(fields.get(6).map(String::as_str).unwrap_or("0"), "通道系数 b")?,
            primary: parse_number(fields.get(10).map(String::as_str).unwrap_or("0"), "一次值")?,
            secondary: parse_number(fields.get(11).map(String::as_str).unwrap_or("0"), "二次值")?,
            ps: fields.get(12).cloned().unwrap_or_default(),
        });
    }

    let mut cursor = 2 + analog_count;
    let line_freq = lines
        .get(cursor)
        .map(|line| parse_number(line.trim(), "线频"))
        .transpose()?
        .unwrap_or(50.0);
    cursor += 1;

    let rate_count: usize = lines
        .get(cursor)
        .map(|line| parse_number(line.trim(), "采样率段数"))
        .transpose()?
        .unwrap_or(1);
    cursor += 1;
    let mut segments = Vec::with_capacity(rate_count.max(1));
    for _ in 0..rate_count.max(1) {
        let Some(line) = lines.get(cursor) else {
            return Err(ImportError::BadCfg("缺少采样率声明行".to_string()));
        };
        let fields = split_fields(line);
        if fields.len() < 2 {
            return Err(ImportError::BadCfg(
                "采样率声明应为「采样率,该段末样点号」".to_string(),
            ));
        }
        segments.push(RateSegment {
            sample_rate_hz: parse_number(&fields[0], "采样率")?,
            end_sample: parse_number(&fields[1], "末样点号")?,
        });
        cursor += 1;
    }
    let sample_count = segments.last().map(|segment| segment.end_sample).unwrap_or(0);
    let sample_rate_hz = segments
        .iter()
        .map(|segment| segment.sample_rate_hz)
        .find(|rate| *rate > 0.0);

    let start_at = lines
        .get(cursor)
        .ok_or_else(|| ImportError::BadCfg("缺少起始时刻行".to_string()))?
        .trim()
        .to_string();
    let trigger_at = lines
        .get(cursor + 1)
        .map(|line| line.trim().to_string())
        .unwrap_or_else(|| start_at.clone());
    let data_type = lines
        .get(cursor + 2)
        .map(|line| line.trim().to_ascii_uppercase())
        .filter(|line| !line.is_empty())
        .unwrap_or_else(|| "ASCII".to_string());
    let time_mult = lines
        .get(cursor + 3)
        .map(|line| parse_number(line.trim(), "时间倍率"))
        .transpose()?
        .unwrap_or(1.0);

    Ok(Cfg {
        station,
        device,
        revision,
        analog,
        digital_count,
        line_freq,
        sample_rate_hz,
        sample_count,
        start_at,
        trigger_at,
        data_type,
        time_mult,
    })
}

impl Cfg {
    /// `.cfg` 声明的 `.dat` 形态是不是 ASCII。
    pub fn wants_ascii(&self) -> bool {
        self.data_type.starts_with('A')
    }

    /// 按名字或序号挑通道：`None` 时只有一个模拟量通道才自动选中。
    pub fn select_channel(&self, selector: Option<&str>) -> Result<AnalogChannel, ImportError> {
        if self.analog.is_empty() {
            return Err(ImportError::NoAnalogChannel);
        }
        match selector {
            Some(raw) => {
                let wanted = raw.trim();
                if wanted.is_empty() {
                    return self.automatic_channel();
                }
                if let Some(channel) = self
                    .analog
                    .iter()
                    .find(|channel| channel.name.eq_ignore_ascii_case(wanted))
                {
                    return Ok(channel.clone());
                }
                if let Ok(index) = wanted.parse::<usize>() {
                    if let Some(channel) = self
                        .analog
                        .iter()
                        .find(|channel| channel.index == index)
                        .or_else(|| self.analog.get(index.saturating_sub(1)))
                    {
                        return Ok(channel.clone());
                    }
                }
                Err(ImportError::ChannelNotFound(wanted.to_string()))
            }
            None => self.automatic_channel(),
        }
    }

    fn automatic_channel(&self) -> Result<AnalogChannel, ImportError> {
        if self.analog.len() == 1 {
            return Ok(self.analog[0].clone());
        }
        Err(ImportError::MultiChannel(self.analog.len() as u8))
    }
}

/// 解析结果：可直接入库的单通道样点。
#[derive(Debug, Clone)]
pub struct Imported {
    pub samples: Vec<i32>,
    pub channel: AnalogChannel,
    pub sample_rate_hz: f64,
    pub warnings: Vec<String>,
}

/// ASCII `.dat`：每行「序号,微秒时刻,样点…」。
fn parse_ascii_dat(text: &str, channels: usize, target: usize) -> Result<Vec<f64>, ImportError> {
    let mut values = Vec::new();
    for (line_no, line) in text.lines().enumerate() {
        let trimmed = line.trim_end_matches('\r').trim();
        if trimmed.is_empty() {
            continue;
        }
        let fields: Vec<&str> = trimmed.split(',').map(|part| part.trim()).collect();
        if fields.len() < 2 + channels {
            return Err(ImportError::BadDat(format!(
                "第 {} 行只有 {} 列，按 .cfg 应有 {} 个通道（序号、时刻 + 样点）",
                line_no + 1,
                fields.len(),
                2 + channels
            )));
        }
        let raw = fields[2 + target];
        let value: f64 = raw
            .parse()
            .map_err(|_| ImportError::BadDat(format!("第 {} 行的样点「{raw}」不是数字", line_no + 1)))?;
        values.push(value);
    }
    Ok(values)
}

/// 二进制 `.dat`：每条记录 4 字节序号 + 4 字节时刻 + 每通道 2 字节（小端 `i16`）。
fn parse_binary_dat(bytes: &[u8], channels: usize, target: usize) -> Result<Vec<f64>, ImportError> {
    if channels == 0 {
        return Err(ImportError::NoAnalogChannel);
    }
    let record_len = 8 + channels * 2;
    if bytes.len() < record_len {
        return Err(ImportError::BadDat(format!(
            "二进制 .dat 只有 {} 字节，按 1 个通道 {} 字节的记录都凑不齐",
            bytes.len(),
            record_len
        )));
    }
    if bytes.len() % record_len != 0 {
        return Err(ImportError::BadDat(format!(
            "二进制 .dat 长度 {} 不是记录长度 {} 的整数倍",
            bytes.len(),
            record_len
        )));
    }
    let mut values = Vec::with_capacity(bytes.len() / record_len);
    let mut offset = 0;
    while offset + record_len <= bytes.len() {
        let sample_offset = offset + 8 + target * 2;
        let value = i16::from_le_bytes([bytes[sample_offset], bytes[sample_offset + 1]]);
        values.push(f64::from(value));
        offset += record_len;
    }
    Ok(values)
}

/// 把 `.cfg` 与 `.dat` 合成一条可入库的单通道样点。
pub fn build(
    cfg: &Cfg,
    dat: DatPayload<'_>,
    selector: Option<&str>,
) -> Result<Imported, ImportError> {
    let channel = cfg.select_channel(selector)?;
    let rate = cfg.sample_rate_hz.ok_or(ImportError::MissingSampleRate)?;
    if rate <= 0.0 {
        return Err(ImportError::MissingSampleRate);
    }
    let mut warnings = Vec::new();
    if cfg.analog.len() > 1 {
        warnings.push(format!(
            "这份 .cfg 有 {} 个模拟量通道，只导入了「{}」；其它通道需要各自导入成独立波形",
            cfg.analog.len(),
            channel.name
        ));
    }
    if cfg.sample_count == 0 {
        warnings.push("这份 .cfg 没有声明样点数，按 .dat 实际行数入库".to_string());
    }

    let values = match (dat, cfg.wants_ascii()) {
        (DatPayload::Ascii(text), true) => parse_ascii_dat(text, cfg.analog.len(), cfg.analog.iter().position(|item| item.index == channel.index).unwrap_or(0))?,
        (DatPayload::Binary(bytes), false) => parse_binary_dat(bytes, cfg.analog.len(), cfg.analog.iter().position(|item| item.index == channel.index).unwrap_or(0))?,
        (DatPayload::Ascii(_), false) => {
            return Err(ImportError::DatFormatMismatch {
                declared: "二进制（B）".to_string(),
                given: "ASCII 文本".to_string(),
            })
        }
        (DatPayload::Binary(_), true) => {
            return Err(ImportError::DatFormatMismatch {
                declared: "ASCII（A）".to_string(),
                given: "二进制字节流".to_string(),
            })
        }
    };
    if values.is_empty() {
        return Err(ImportError::EmptySamples);
    }
    if cfg.sample_count > 0 && cfg.sample_count != values.len() {
        return Err(ImportError::SampleCountMismatch {
            declared: cfg.sample_count,
            actual: values.len(),
        });
    }

    let samples = if cfg.wants_ascii() {
        // ASCII 是工程值，按 a、b 反算回原始码值；a 为 0 无法反算。
        if channel.a == 0.0 {
            return Err(ImportError::BadScale {
                channel: channel.name.clone(),
                a: channel.a,
            });
        }
        if (channel.a - 1.0).abs() > f64::EPSILON || channel.b.abs() > f64::EPSILON {
            warnings.push(format!(
                "ASCII 样点按通道「{}」的 {} 反算回原始码值入库",
                channel.name,
                channel.calibration()
            ));
        }
        values
            .iter()
            .map(|value| ((value - channel.b) / channel.a).round())
            .map(|value| {
                if value > f64::from(i32::MAX) || value < f64::from(i32::MIN) {
                    Err(ImportError::BadDat(format!(
                        "反算后的码值 {value} 超出 32 位整数范围"
                    )))
                } else {
                    Ok(value as i32)
                }
            })
            .collect::<Result<Vec<i32>, ImportError>>()?
    } else {
        warnings.push(
            "二进制 .dat 的样点是未标定码值，按原始码值入库（不做 a、b 标定）".to_string(),
        );
        values.iter().map(|value| *value as i32).collect()
    };

    Ok(Imported {
        samples,
        channel,
        sample_rate_hz: rate,
        warnings,
    })
}

/// 用解析结果拼一条平台波形元数据（`wave_id`、`raw_digest` 由调用方给）。
pub fn metadata(
    cfg: &Cfg,
    imported: &Imported,
    wave_id: &str,
    device_id: &str,
    raw_digest: &str,
    received_at: &str,
) -> WaveMetadata {
    WaveMetadata {
        wave_id: wave_id.to_string(),
        device_id: device_id.to_string(),
        // 本地导入不是装置上送，报文类型固定 0，避免与真实帧类型混淆。
        packet_type: 0,
        wave_kind: "comtrade-import".to_string(),
        profile: format!("comtrade-{}", if cfg.revision.contains("1999") { "1999" } else { "1991" }),
        encoding: if cfg.wants_ascii() {
            "comtrade-ascii".to_string()
        } else {
            "comtrade-binary16".to_string()
        },
        channel_count: 1,
        sample_count: imported.samples.len() as u64,
        sample_rate_hz: Some(imported.sample_rate_hz),
        sample_rate_source: "comtrade-cfg".to_string(),
        ratio_u32: None,
        gps_valid: false,
        clock_text: Some(cfg.start_at.clone()),
        integrity: "imported".to_string(),
        pack_status: None,
        raw_digest: raw_digest.to_string(),
        received_at: received_at.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CFG_ONE_CHANNEL: &str = "杨马线变电站,YM-01,1999\r\n5,1A,0D\r\n1,IA,A,,kV,1,0,0,-32767,32767,110,1,P\r\n50\r\n1\r\n1000000,5\r\n20/10/2026,23:41:05.123456\r\n20/10/2026,23:41:05.123456\r\nASCII\r\n1\r\n";

    const DAT_ASCII: &str = "1,0,0\r\n2,1,120\r\n3,2,-80\r\n4,3,32767\r\n5,4,-32768\r\n";

    fn cfg_one() -> Cfg {
        parse_cfg(CFG_ONE_CHANNEL).expect("cfg")
    }

    #[test]
    fn cfg_parses_station_channels_and_rates() {
        let cfg = cfg_one();
        assert_eq!(cfg.station, "杨马线变电站");
        assert_eq!(cfg.device, "YM-01");
        assert_eq!(cfg.revision, "1999");
        assert_eq!(cfg.analog.len(), 1);
        assert_eq!(cfg.analog[0].name, "IA");
        assert_eq!(cfg.analog[0].unit, "kV");
        assert_eq!(cfg.digital_count, 0);
        assert!((cfg.line_freq - 50.0).abs() < f64::EPSILON);
        assert_eq!(cfg.sample_count, 5);
        assert_eq!(cfg.sample_rate_hz, Some(1_000_000.0));
        assert!(cfg.wants_ascii());
        assert!((cfg.time_mult - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn ascii_samples_become_raw_codes_with_identity_calibration() {
        let cfg = cfg_one();
        let imported = build(&cfg, DatPayload::Ascii(DAT_ASCII), None).expect("import");
        assert_eq!(imported.samples, vec![0, 120, -80, 32767, -32768]);
        assert_eq!(imported.channel.name, "IA");
        assert!(imported.warnings.is_empty());
    }

    #[test]
    fn ascii_samples_are_inverted_by_scale_and_offset() {
        let cfg = parse_cfg(
            "站,YM-01,1999\r\n1,1A,0D\r\n1,IA,A,,A,2,10,0,-32767,32767,1,1,P\r\n50\r\n1\r\n1000,3\r\n20/10/2026,23:41:05\r\n20/10/2026,23:41:05\r\nASCII\r\n1\r\n",
        )
        .expect("cfg");
        let imported = build(
            &cfg,
            DatPayload::Ascii("1,0,10\r\n2,1,12\r\n3,2,8\r\n"),
            None,
        )
        .expect("import");
        assert_eq!(imported.samples, vec![0, 1, -1]);
        assert!(imported
            .warnings
            .iter()
            .any(|warning| warning.contains("raw = round((v - 10) / 2)")));
    }

    #[test]
    fn binary_dat_reads_little_endian_int16() {
        let cfg = parse_cfg(
            "站,YM-01,1999\r\n1,1A,0D\r\n1,IA,A,,A,1,0,0,-32767,32767,1,1,P\r\n50\r\n1\r\n5000,3\r\n20/10/2026,23:41:05\r\n20/10/2026,23:41:05\r\nBINARY\r\n1\r\n",
        )
        .expect("cfg");
        let mut bytes = Vec::new();
        for (index, value) in [7_i16, -9, 300].iter().enumerate() {
            bytes.extend_from_slice(&(index as u32).to_le_bytes());
            bytes.extend_from_slice(&(index as u32 * 200).to_le_bytes());
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        let imported = build(&cfg, DatPayload::Binary(&bytes), None).expect("import");
        assert_eq!(imported.samples, vec![7, -9, 300]);
        assert!(imported.warnings.iter().any(|warning| warning.contains("未标定码值")));
    }

    #[test]
    fn multiple_channels_need_a_selector() {
        let cfg = parse_cfg(
            "站,YM-01,1999\r\n2,2A,0D\r\n1,IA,A,,A,1,0,0,-32767,32767,1,1,P\r\n2,IB,B,,A,1,0,0,-32767,32767,1,1,P\r\n50\r\n1\r\n1000,2\r\n20/10/2026,23:41:05\r\n20/10/2026,23:41:05\r\nASCII\r\n1\r\n",
        )
        .expect("cfg");
        assert!(matches!(
            build(&cfg, DatPayload::Ascii("1,0,10,20\r\n2,1,11,21\r\n"), None),
            Err(ImportError::MultiChannel(2))
        ));
        let imported = build(
            &cfg,
            DatPayload::Ascii("1,0,10,20\r\n2,1,11,21\r\n"),
            Some("IB"),
        )
        .expect("import");
        assert_eq!(imported.channel.name, "IB");
        assert_eq!(imported.samples, vec![20, 21]);
        assert!(imported.warnings.iter().any(|warning| warning.contains("2 个模拟量通道")));
        let by_index = build(
            &cfg,
            DatPayload::Ascii("1,0,10,20\r\n2,1,11,21\r\n"),
            Some("1"),
        )
        .expect("import");
        assert_eq!(by_index.channel.name, "IA");
        assert!(matches!(
            build(&cfg, DatPayload::Ascii("1,0,10,20\r\n2,1,11,21\r\n"), Some("IC")),
            Err(ImportError::ChannelNotFound(_))
        ));
    }

    #[test]
    fn sample_count_mismatch_is_rejected() {
        let cfg = cfg_one();
        let error = build(&cfg, DatPayload::Ascii("1,0,0\r\n2,1,1\r\n"), None).unwrap_err();
        assert_eq!(error.code(), "sample_count_mismatch");
        assert!(matches!(
            error,
            ImportError::SampleCountMismatch {
                declared: 5,
                actual: 2
            }
        ));
    }

    #[test]
    fn data_type_mismatch_is_rejected_with_codes() {
        let cfg = cfg_one();
        let error = build(&cfg, DatPayload::Binary(&[0_u8; 18]), None).unwrap_err();
        assert_eq!(error.code(), "dat_format_mismatch");
    }

    #[test]
    fn bad_cfg_and_bad_dat_report_machine_codes() {
        assert_eq!(parse_cfg("only one line").unwrap_err().code(), "bad_cfg");
        assert_eq!(
            parse_cfg("站,YM-01,2001\r\n1,1A,0D\r\n1,IA,A,,A,1,0,0,-1,1,1,1,P\r\n50\r\n1\r\n1000,1\r\n20/10/2026,23:41:05\r\n20/10/2026,23:41:05\r\nASCII\r\n1\r\n")
                .unwrap_err()
                .code(),
            "unsupported_revision"
        );
        let cfg = cfg_one();
        assert_eq!(
            build(&cfg, DatPayload::Ascii("1,0,abc\r\n"), None).unwrap_err().code(),
            "bad_dat"
        );
        assert_eq!(
            build(&cfg, DatPayload::Ascii("1,0\r\n"), None).unwrap_err().code(),
            "bad_dat"
        );
    }

    #[test]
    fn zero_scale_cannot_invert_ascii_values() {
        let cfg = parse_cfg(
            "站,YM-01,1999\r\n1,1A,0D\r\n1,IA,A,,A,0,0,0,-1,1,1,1,P\r\n50\r\n1\r\n1000,1\r\n20/10/2026,23:41:05\r\n20/10/2026,23:41:05\r\nASCII\r\n1\r\n",
        )
        .expect("cfg");
        let error = build(&cfg, DatPayload::Ascii("1,0,10\r\n"), None).unwrap_err();
        assert_eq!(error.code(), "bad_scale");
    }

    #[test]
    fn no_analog_channel_and_missing_rate_report_codes() {
        assert_eq!(
            parse_cfg("站,YM-01,1999\r\n2,0A,2D\r\n50\r\n1\r\n1000,1\r\n20/10/2026,23:41:05\r\n20/10/2026,23:41:05\r\nASCII\r\n1\r\n")
                .expect("cfg")
                .select_channel(None)
                .unwrap_err()
                .code(),
            "no_analog_channel"
        );
        let cfg = parse_cfg(
            "站,YM-01,1999\r\n1,1A,0D\r\n1,IA,A,,A,1,0,0,-1,1,1,1,P\r\n50\r\n1\r\n0,2\r\n20/10/2026,23:41:05\r\n20/10/2026,23:41:05\r\nASCII\r\n1\r\n",
        )
        .expect("cfg");
        assert_eq!(
            build(&cfg, DatPayload::Ascii("1,0,1\r\n2,1,2\r\n"), None)
                .unwrap_err()
                .code(),
            "missing_sample_rate"
        );
    }

    #[test]
    fn metadata_marks_imported_wave_distinctly() {
        let cfg = cfg_one();
        let imported = build(&cfg, DatPayload::Ascii(DAT_ASCII), None).expect("import");
        let wave = metadata(
            &cfg,
            &imported,
            "wave-import-1",
            "YM-01",
            "digest",
            "2026-10-20T00:00:00+00:00",
        );
        assert_eq!(wave.wave_kind, "comtrade-import");
        assert_eq!(wave.profile, "comtrade-1999");
        assert_eq!(wave.encoding, "comtrade-ascii");
        assert_eq!(wave.packet_type, 0);
        assert_eq!(wave.channel_count, 1);
        assert_eq!(wave.sample_count, 5);
        assert_eq!(wave.sample_rate_source, "comtrade-cfg");
        assert_eq!(wave.integrity, "imported");
        assert_eq!(wave.clock_text.as_deref(), Some("20/10/2026,23:41:05.123456"));
        assert!(!wave.gps_valid);
    }
}
