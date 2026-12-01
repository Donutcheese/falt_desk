//! docx 段 79：报文解析——兼容主流电力通讯规约，支持自定义报文解析规则，适配不同型号采集终端。
//!
//! 定位：平台自带规约（GB/T 35721 风格）已经在 `protocol-core` 里按字段解析；这里解决的是
//! **另一个问题**——现场不同型号采集终端的私有报文，平台不认识它的字段，但又需要把里面的
//! 量测/状态取出来入库展示。做法是让运维用一份规则集描述「哪一帧、从第几字节起、多长、
//! 什么编码、什么单位」，平台按规则抽取字段，不改一行代码就能适配新终端。
//!
//! 三条口径（写死在这里，避免调用方各自发明）：
//!
//! 1. **规则只做抽取，不改报文。** 抽取结果单独存一张表，原始帧字节（`raw_hex`）一起留档，
//!    现场核对时能逐字节对上；不符合任何规则时如实返回 `matched=false`，不猜字段。
//! 2. **越界字段跳过并记警告。** 帧比规则描述的短时，跳过的字段进 `warnings`，
//!    不拿 0 冒充量测（和装置工况库同一口径）。
//! 3. **优先级小者先匹配，命中即停。** 同一帧只套一条规则，避免同一份数据被两套规则各解一遍。

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// 自定义解析规则的口径说明（随接口下发，现场排障时能直接看懂边界在哪）。
pub const PARSE_RULE_CALIBER: &str = "自定义报文解析规则（docx 段 79）：一条规则 = 一组匹配条件（帧头字节 / 帧类型 / 报文类型 / 最小长度）+ 若干字段描述（偏移、长度、编码、字节序、比例、单位）。平台按 priority 从小到大匹配，命中第一条即停，只做抽取不改报文；字段越界时跳过并写警告，不用 0 冒充量测；未命中任何规则时如实返回 matched=false。抽取结果与原始帧 HEX 一起留档，便于与装置报文逐字节核对。";

/// 规则条数上限：再多就该考虑做成规约插件，而不是继续堆规则。
pub const MAX_RULES: usize = 64;
/// 单条规则字段数上限。
pub const MAX_FIELDS: usize = 64;
/// 单帧最大字节数（与分帧器接收缓冲同量级，防止规则被拿来解超大缓冲）。
pub const MAX_FRAME_BYTES: usize = 4096;
/// 默认优先级：数值越小越先匹配。
pub const DEFAULT_PRIORITY: i32 = 100;

/// 字段编码。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldKind {
    /// 无符号 8 位。
    #[default]
    U8,
    /// 无符号 16 位。
    U16,
    /// 无符号 32 位。
    U32,
    /// 有符号 16 位（温度等有负值的量测）。
    I16,
    /// 有符号 32 位。
    I32,
    /// BCD 编码（时间、编号常用），按字符串输出以保留前导零。
    Bcd,
    /// ASCII 文本，去掉尾部 NUL 与空格。
    Ascii,
    /// 原样 HEX 文本。
    Hex,
}


impl FieldKind {
    /// 该编码占用的字节数。
    pub fn width(self) -> usize {
        match self {
            Self::U8 => 1,
            Self::U16 | Self::I16 => 2,
            Self::U32 | Self::I32 => 4,
            // BCD / ASCII / HEX 由调用方给长度，这里只给一个最小宽度。
            Self::Bcd | Self::Ascii | Self::Hex => 1,
        }
    }

    /// 变长编码：长度由字段的 `len` 决定，而不是由编码固定。
    pub fn is_variable(self) -> bool {
        matches!(self, Self::Bcd | Self::Ascii | Self::Hex)
    }
}

/// 字节序；单字节与变长编码忽略此字段。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ByteOrder {
    #[default]
    Big,
    Little,
}


/// 一个字段怎么从帧里取出来。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FieldSpec {
    /// 字段名（同一个规则内唯一，直接作为抽取结果的键）。
    pub name: String,
    /// 相对帧首的字节偏移。
    pub offset: usize,
    /// 编码；缺省按无符号 8 位。
    #[serde(default)]
    pub kind: FieldKind,
    /// 变长编码的字节长度；定长编码留空即用 `kind.width()`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub len: Option<usize>,
    /// 字节序；缺省大端。
    #[serde(default)]
    pub order: ByteOrder,
    /// 比例系数：值 × scale（例如 0.01 表示两位小数）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale: Option<f64>,
    /// 单位，随字段一起展示（A / kV / ℃ / % 等），不做换算。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
}

impl FieldSpec {
    /// 实际读取的字节数。
    pub fn width(&self) -> usize {
        match self.kind {
            FieldKind::Bcd | FieldKind::Ascii | FieldKind::Hex => self.len.unwrap_or(1).max(1),
            other => other.width(),
        }
    }
}

/// 规则匹配条件；全部满足才算命中，未填的条件表示不限制。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RuleMatch {
    /// 帧类型（协议层解析出的 `frame_type`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_type: Option<u8>,
    /// 报文类型（协议层解析出的 `packet_type`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub packet_type: Option<u8>,
    /// 帧首若干字节的 HEX（区分厂家私有帧头），允许带空格与 `0x` 前缀。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header_hex: Option<String>,
    /// 帧最小字节数，短于此长度不匹配。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_len: Option<usize>,
}

/// 一条自定义解析规则。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParseRule {
    /// 规则名（全局唯一，作为主键）。
    pub name: String,
    /// 是否启用；停用的规则不参与匹配但保留定义。
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    /// 匹配优先级，小者先；相同优先级按规则名排序，保证结果可复现。
    #[serde(default = "default_priority")]
    pub priority: i32,
    /// 备注（现场说明这条规则对应哪家终端、哪个型号）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// 匹配条件。
    #[serde(default, rename = "match")]
    pub match_conditions: RuleMatch,
    /// 字段描述。
    #[serde(default)]
    pub fields: Vec<FieldSpec>,
}

fn default_enabled() -> bool {
    true
}

fn default_priority() -> i32 {
    DEFAULT_PRIORITY
}

/// 规则校验错误；每种错误都有中文说明，直接回给前端。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuleError {
    TooManyRules(usize),
    EmptyName,
    InvalidName(String),
    DuplicateName(String),
    TooManyFields(String, usize),
    EmptyFields(String),
    EmptyFieldName(String),
    DuplicateFieldName(String, String),
    FieldOutOfBounds(String, String, usize, usize),
    BadScale(String, String),
    BadHeaderHex(String, String),
    BadJson(String),
}

impl RuleError {
    /// 机器码，前端按它分支（422 `invalid_rule` 的 `details.reason`）。
    pub fn code(&self) -> &'static str {
        match self {
            Self::TooManyRules(_) => "too_many_rules",
            Self::EmptyName => "empty_name",
            Self::InvalidName(_) => "invalid_name",
            Self::DuplicateName(_) => "duplicate_name",
            Self::TooManyFields(_, _) => "too_many_fields",
            Self::EmptyFields(_) => "empty_fields",
            Self::EmptyFieldName(_) => "empty_field_name",
            Self::DuplicateFieldName(_, _) => "duplicate_field_name",
            Self::FieldOutOfBounds(_, _, _, _) => "field_out_of_bounds",
            Self::BadScale(_, _) => "bad_scale",
            Self::BadHeaderHex(_, _) => "bad_header_hex",
            Self::BadJson(_) => "bad_json",
        }
    }

    /// 中文说明（直接展示给运维）。
    pub fn message(&self) -> String {
        match self {
            Self::TooManyRules(count) => {
                format!("规则条数 {count} 超过上限 {MAX_RULES}，请合并或删减后再保存")
            }
            Self::EmptyName => "规则名不能为空".to_string(),
            Self::InvalidName(name) => format!(
                "规则名「{name}」不合法：只能用字母、数字、下划线、连字符与点，长度 1..=64"
            ),
            Self::DuplicateName(name) => format!("规则名「{name}」重复，规则名必须全局唯一"),
            Self::TooManyFields(name, count) => {
                format!("规则「{name}」有 {count} 个字段，超过上限 {MAX_FIELDS}")
            }
            Self::EmptyFields(name) => format!("规则「{name}」至少要有一个字段，否则抽不出任何数据"),
            Self::EmptyFieldName(rule) => format!("规则「{rule}」里有字段名为空"),
            Self::DuplicateFieldName(rule, field) => {
                format!("规则「{rule}」里字段名「{field}」重复，字段名在规则内必须唯一")
            }
            Self::FieldOutOfBounds(rule, field, end, limit) => format!(
                "规则「{rule}」的字段「{field}」读到第 {end} 字节，超过单帧上限 {limit} 字节"
            ),
            Self::BadScale(rule, field) => format!(
                "规则「{rule}」的字段「{field}」比例系数不合法：必须是有限正数（例如 0.01）"
            ),
            Self::BadHeaderHex(rule, hex) => format!(
                "规则「{rule}」的帧头 HEX「{hex}」不合法：需要偶数个十六进制字符（如 68 32 AA）"
            ),
            Self::BadJson(message) => format!("规则集 JSON 解析失败：{message}"),
        }
    }
}

impl std::fmt::Display for RuleError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

/// 规则集：一次下发/保存的全部规则。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct RuleSet {
    #[serde(default)]
    pub rules: Vec<ParseRule>,
}

impl RuleSet {
    pub fn new(rules: Vec<ParseRule>) -> Self {
        Self { rules }
    }

    /// 校验整份规则集（保存前必须过这一关）。
    pub fn validate(&self) -> Result<(), RuleError> {
        if self.rules.len() > MAX_RULES {
            return Err(RuleError::TooManyRules(self.rules.len()));
        }
        let mut names: Vec<&str> = Vec::with_capacity(self.rules.len());
        for rule in &self.rules {
            validate_rule(rule)?;
            if names.contains(&rule.name.as_str()) {
                return Err(RuleError::DuplicateName(rule.name.clone()));
            }
            names.push(rule.name.as_str());
        }
        Ok(())
    }

    /// 参与匹配的规则：只取启用的，按优先级与规则名排序，保证结果可复现。
    pub fn effective(&self) -> Vec<&ParseRule> {
        let mut list: Vec<&ParseRule> = self.rules.iter().filter(|rule| rule.enabled).collect();
        list.sort_by(|left, right| {
            left.priority
                .cmp(&right.priority)
                .then_with(|| left.name.cmp(&right.name))
        });
        list
    }

    /// 按优先级逐条匹配，命中第一条即停。
    pub fn match_rule(&self, frame: &FrameView<'_>) -> Option<&ParseRule> {
        self.effective()
            .into_iter()
            .find(|rule| rule.matches(frame))
    }

    /// 对一帧做抽取；没有规则命中时返回 `None`（调用方如实回 `matched=false`）。
    pub fn apply(&self, frame: &FrameView<'_>) -> Option<Extracted> {
        let rule = self.match_rule(frame)?;
        Some(rule.extract(frame))
    }

    /// 下发用的 JSON：规则清单 + 口径 + 统计，前端一次拿全。
    pub fn to_json(&self) -> Value {
        let mut rules: Vec<Value> = self.rules.iter().map(ParseRule::to_json).collect();
        rules.sort_by(|left, right| {
            left["priority"]
                .as_i64()
                .cmp(&right["priority"].as_i64())
                .then_with(|| {
                    left["name"]
                        .as_str()
                        .unwrap_or_default()
                        .cmp(right["name"].as_str().unwrap_or_default())
                })
        });
        json!({
            "rules": rules,
            "total": self.rules.len(),
            "enabled": self.rules.iter().filter(|rule| rule.enabled).count(),
            "caliber": PARSE_RULE_CALIBER,
        })
    }

    /// 从 JSON 还原并校验。
    pub fn from_json(value: &Value) -> Result<Self, RuleError> {
        let value = if value.get("rules").is_some() {
            value.clone()
        } else if value.is_array() {
            json!({ "rules": value })
        } else {
            return Err(RuleError::BadJson("期望 {\"rules\":[…]} 或规则数组".into()));
        };
        let set: Self = serde_json::from_value(value)
            .map_err(|error| RuleError::BadJson(error.to_string()))?;
        set.validate()?;
        Ok(set)
    }
}

fn validate_rule(rule: &ParseRule) -> Result<(), RuleError> {
    if rule.name.trim().is_empty() {
        return Err(RuleError::EmptyName);
    }
    if rule.name.chars().count() > 64
        || !rule
            .name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.'))
    {
        return Err(RuleError::InvalidName(rule.name.clone()));
    }
    if rule.fields.len() > MAX_FIELDS {
        return Err(RuleError::TooManyFields(rule.name.clone(), rule.fields.len()));
    }
    if rule.fields.is_empty() {
        return Err(RuleError::EmptyFields(rule.name.clone()));
    }
    let mut names: Vec<&str> = Vec::with_capacity(rule.fields.len());
    for field in &rule.fields {
        if field.name.trim().is_empty() {
            return Err(RuleError::EmptyFieldName(rule.name.clone()));
        }
        if names.contains(&field.name.as_str()) {
            return Err(RuleError::DuplicateFieldName(
                rule.name.clone(),
                field.name.clone(),
            ));
        }
        names.push(field.name.as_str());
        let end = field.offset.saturating_add(field.width());
        if end > MAX_FRAME_BYTES {
            return Err(RuleError::FieldOutOfBounds(
                rule.name.clone(),
                field.name.clone(),
                end,
                MAX_FRAME_BYTES,
            ));
        }
        if let Some(scale) = field.scale {
            if !scale.is_finite() || scale <= 0.0 {
                return Err(RuleError::BadScale(rule.name.clone(), field.name.clone()));
            }
        }
    }
    if let Some(header) = &rule.match_conditions.header_hex {
        parse_hex(header).map_err(|_| RuleError::BadHeaderHex(rule.name.clone(), header.clone()))?;
    }
    Ok(())
}

/// 传给规则集的一帧：原始字节 + 协议层已解析出的类型。
#[derive(Debug, Clone, Copy)]
pub struct FrameView<'a> {
    pub bytes: &'a [u8],
    pub frame_type: Option<u8>,
    pub packet_type: Option<u8>,
}

impl<'a> FrameView<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            frame_type: None,
            packet_type: None,
        }
    }

    pub fn with_types(bytes: &'a [u8], frame_type: u8, packet_type: u8) -> Self {
        Self {
            bytes,
            frame_type: Some(frame_type),
            packet_type: Some(packet_type),
        }
    }

    /// 只拿到部分类型信息时用：`None` 表示这类信息未知，规则里写了对应条件的就匹配不上。
    pub fn with_hints(bytes: &'a [u8], frame_type: Option<u8>, packet_type: Option<u8>) -> Self {
        Self {
            bytes,
            frame_type,
            packet_type,
        }
    }
}

/// 抽取结果。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Extracted {
    /// 命中的规则名。
    pub rule: String,
    /// 抽出（或跳过并告警）的字段。
    pub fields: Vec<ExtractedField>,
    /// 越界等警告，中文。
    pub warnings: Vec<String>,
}

/// 单个字段的抽取结果。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExtractedField {
    pub name: String,
    pub kind: FieldKind,
    pub offset: usize,
    /// 该字段读到的原始字节 HEX（越界时为空串）。
    pub raw_hex: String,
    /// 解码后的值：整数/浮点为 JSON number，BCD 与文本为 string。
    pub value: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
}

impl ParseRule {
    /// 这条规则是否匹配给定帧。
    pub fn matches(&self, frame: &FrameView<'_>) -> bool {
        let cond = &self.match_conditions;
        if let Some(expected) = cond.frame_type {
            if frame.frame_type != Some(expected) {
                return false;
            }
        }
        if let Some(expected) = cond.packet_type {
            if frame.packet_type != Some(expected) {
                return false;
            }
        }
        if let Some(min_len) = cond.min_len {
            if frame.bytes.len() < min_len {
                return false;
            }
        }
        if let Some(header) = &cond.header_hex {
            let Ok(expected) = parse_hex(header) else {
                return false;
            };
            if frame.bytes.len() < expected.len() {
                return false;
            }
            if frame.bytes[..expected.len()] != expected[..] {
                return false;
            }
        }
        true
    }

    /// 按字段描述抽取；越界字段跳过并写警告。
    pub fn extract(&self, frame: &FrameView<'_>) -> Extracted {
        let mut fields = Vec::with_capacity(self.fields.len());
        let mut warnings = Vec::new();
        for spec in &self.fields {
            let width = spec.width();
            let end = spec.offset.saturating_add(width);
            if end > frame.bytes.len() {
                warnings.push(format!(
                    "字段「{}」需要第 {}..{} 字节，但这一帧只有 {} 字节，已跳过（不填 0）",
                    spec.name,
                    spec.offset,
                    end,
                    frame.bytes.len()
                ));
                continue;
            }
            let slice = &frame.bytes[spec.offset..end];
            let value = decode_field(spec, slice);
            fields.push(ExtractedField {
                name: spec.name.clone(),
                kind: spec.kind,
                offset: spec.offset,
                raw_hex: slice
                    .iter()
                    .map(|byte| format!("{byte:02X}"))
                    .collect::<String>(),
                value,
                unit: spec.unit.clone(),
            });
        }
        Extracted {
            rule: self.name.clone(),
            fields,
            warnings,
        }
    }

    /// 单条规则下发形态。
    pub fn to_json(&self) -> Value {
        json!({
            "name": self.name,
            "enabled": self.enabled,
            "priority": self.priority,
            "description": self.description,
            "match": self.match_conditions,
            "fields": self.fields,
            "field_count": self.fields.len(),
        })
    }
}

fn decode_field(spec: &FieldSpec, slice: &[u8]) -> Value {
    let raw = match spec.kind {
        FieldKind::U8 => u64::from(slice[0]),
        FieldKind::U16 => u64::from(read_uint(slice, spec.order) as u16),
        FieldKind::U32 => read_uint(slice, spec.order),
        FieldKind::I16 => {
            let value = read_uint(slice, spec.order) as u16 as i16;
            return scaled_number(f64::from(value), spec);
        }
        FieldKind::I32 => {
            let value = read_uint(slice, spec.order) as u32 as i32;
            return scaled_number(f64::from(value), spec);
        }
        FieldKind::Bcd => {
            let digits: String = slice
                .iter()
                .flat_map(|byte| [byte >> 4, byte & 0x0F])
                .map(|nibble| char::from(b'0' + nibble.min(9)))
                .collect();
            return Value::String(digits);
        }
        FieldKind::Ascii => {
            let text: String = slice
                .iter()
                .map(|byte| if byte.is_ascii_graphic() || *byte == b' ' { char::from(*byte) } else { '\u{0}' })
                .collect();
            return Value::String(
                text.trim_matches(|ch: char| ch == '\u{0}' || ch == ' ')
                    .to_string(),
            );
        }
        FieldKind::Hex => {
            return Value::String(
                slice
                    .iter()
                    .map(|byte| format!("{byte:02X}"))
                    .collect::<String>(),
            );
        }
    };
    scaled_number(raw as f64, spec)
}

fn scaled_number(raw: f64, spec: &FieldSpec) -> Value {
    match spec.scale {
        Some(scale) => {
            let scaled = raw * scale;
            let rounded = (scaled * 1_000_000.0).round() / 1_000_000.0;
            json!(rounded)
        }
        None => {
            if raw.fract() == 0.0 {
                json!(raw as i64)
            } else {
                json!(raw)
            }
        }
    }
}

fn read_uint(slice: &[u8], order: ByteOrder) -> u64 {
    match order {
        ByteOrder::Big => slice.iter().fold(0u64, |acc, byte| (acc << 8) | u64::from(*byte)),
        ByteOrder::Little => slice
            .iter()
            .rev()
            .fold(0u64, |acc, byte| (acc << 8) | u64::from(*byte)),
    }
}

/// 解析 HEX 文本：忽略空格、冒号、连字符与 `0x` 前缀。
pub fn parse_hex(input: &str) -> Result<Vec<u8>, String> {
    // 先整体去掉 `0x` / `0X` 前缀，否则前缀里的 `0` 会被当成一个半字节。
    let without_prefix = input.replace("0x", " ").replace("0X", " ");
    let cleaned: String = without_prefix
        .chars()
        .filter(|ch| ch.is_ascii_hexdigit())
        .collect();
    if cleaned.len() % 2 != 0 {
        return Err("HEX 长度必须为偶数".into());
    }
    (0..cleaned.len())
        .step_by(2)
        .map(|index| {
            u8::from_str_radix(&cleaned[index..index + 2], 16)
                .map_err(|error| format!("HEX 解析失败：{error}"))
        })
        .collect()
}

/// 把字节编码成连续大写 HEX。
pub fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02X}")).collect()
}

/// 预览请求的解析结果：未命中时 `matched=false`，命中的话带字段与警告。
pub fn preview_json(set: &RuleSet, frame: &FrameView<'_>) -> Value {
    match set.apply(frame) {
        Some(extracted) => json!({
            "matched": true,
            "rule": extracted.rule,
            "fields": extracted.fields,
            "warnings": extracted.warnings,
            "frame_len": frame.bytes.len(),
            "raw_hex": hex_encode(frame.bytes),
        }),
        None => json!({
            "matched": false,
            "rule": null,
            "fields": [],
            "warnings": ["没有任何启用规则命中这一帧：核对帧类型 / 报文类型 / 帧头字节与最小长度".to_string()],
            "frame_len": frame.bytes.len(),
            "raw_hex": hex_encode(frame.bytes),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(name: &str, priority: i32, fields: Vec<FieldSpec>) -> ParseRule {
        ParseRule {
            name: name.into(),
            enabled: true,
            priority,
            description: None,
            match_conditions: RuleMatch::default(),
            fields,
        }
    }

    fn field(name: &str, offset: usize, kind: FieldKind) -> FieldSpec {
        FieldSpec {
            name: name.into(),
            offset,
            kind,
            len: None,
            order: ByteOrder::Big,
            scale: None,
            unit: None,
        }
    }

    #[test]
    fn 校验拒绝空名字与非法字符() {
        let mut set = RuleSet::new(vec![rule("", 1, vec![field("a", 0, FieldKind::U8)])]);
        assert_eq!(set.validate().unwrap_err().code(), "empty_name");
        set.rules[0].name = "厂家 A/1".into();
        assert_eq!(set.validate().unwrap_err().code(), "invalid_name");
        set.rules[0].name = "vendor_a".into();
        assert!(set.validate().is_ok());
    }

    #[test]
    fn 校验拒绝重复规则名与重复字段名() {
        let one = rule("dup", 1, vec![field("a", 0, FieldKind::U8)]);
        let set = RuleSet::new(vec![one.clone(), one]);
        assert_eq!(set.validate().unwrap_err().code(), "duplicate_name");
        let bad = rule("x", 1, vec![field("a", 0, FieldKind::U8), field("a", 1, FieldKind::U8)]);
        assert_eq!(RuleSet::new(vec![bad]).validate().unwrap_err().code(), "duplicate_field_name");
    }

    #[test]
    fn 校验拒绝空字段与越界字段() {
        assert_eq!(
            RuleSet::new(vec![rule("empty", 1, vec![])]).validate().unwrap_err().code(),
            "empty_fields"
        );
        let far = field("big", MAX_FRAME_BYTES, FieldKind::U32);
        assert_eq!(
            RuleSet::new(vec![rule("far", 1, vec![far])]).validate().unwrap_err().code(),
            "field_out_of_bounds"
        );
    }

    #[test]
    fn 校验拒绝非法比例与非法帧头() {
        let mut scaled = field("i", 0, FieldKind::I16);
        scaled.scale = Some(0.0);
        assert_eq!(
            RuleSet::new(vec![rule("s", 1, vec![scaled])]).validate().unwrap_err().code(),
            "bad_scale"
        );
        let mut bad_header = rule("h", 1, vec![field("a", 0, FieldKind::U8)]);
        bad_header.match_conditions.header_hex = Some("68 3".into());
        assert_eq!(
            RuleSet::new(vec![bad_header]).validate().unwrap_err().code(),
            "bad_header_hex"
        );
    }

    #[test]
    fn 优先级小的先匹配且命中即停() {
        let mut first = rule("first", 10, vec![field("a", 0, FieldKind::U8)]);
        first.match_conditions.frame_type = Some(0x20);
        let mut second = rule("second", 20, vec![field("b", 1, FieldKind::U8)]);
        second.match_conditions.frame_type = Some(0x20);
        let set = RuleSet::new(vec![second, first]);
        let frame = FrameView::with_types(&[0xAA, 0xBB], 0x20, 0x01);
        let hit = set.apply(&frame).expect("应当命中");
        assert_eq!(hit.rule, "first");
        assert_eq!(hit.fields.len(), 1);
        assert_eq!(hit.fields[0].value, json!(0xAA));
    }

    #[test]
    fn 停用的规则不参与匹配() {
        let mut disabled = rule("off", 1, vec![field("a", 0, FieldKind::U8)]);
        disabled.enabled = false;
        let set = RuleSet::new(vec![disabled]);
        assert!(set.apply(&FrameView::new(&[0x01])).is_none());
    }

    #[test]
    fn 帧头与最小长度参与匹配() {
        let mut rule = rule("header", 5, vec![field("a", 0, FieldKind::U8)]);
        rule.match_conditions.header_hex = Some("0x68 0x32".into());
        rule.match_conditions.min_len = Some(4);
        let set = RuleSet::new(vec![rule]);
        assert!(set.apply(&FrameView::new(&[0x68, 0x32])).is_none(), "帧太短不应命中");
        assert!(set.apply(&FrameView::new(&[0x68, 0x32, 0x00, 0x01])).is_some());
        assert!(set.apply(&FrameView::new(&[0x68, 0x33, 0x00, 0x01])).is_none(), "帧头不同不应命中");
    }

    #[test]
    fn 抽取支持大小端与比例系数() {
        let big = FieldSpec {
            name: "u".into(),
            offset: 0,
            kind: FieldKind::U16,
            len: None,
            order: ByteOrder::Big,
            scale: Some(0.1),
            unit: Some("kV".into()),
        };
        let little = FieldSpec {
            name: "l".into(),
            offset: 0,
            kind: FieldKind::U16,
            len: None,
            order: ByteOrder::Little,
            scale: None,
            unit: None,
        };
        let set = RuleSet::new(vec![rule("endian", 1, vec![big, little])]);
        let hit = set.apply(&FrameView::new(&[0x01, 0x02])).expect("应当命中");
        assert_eq!(hit.fields[0].value, json!(25.8));
        assert_eq!(hit.fields[0].unit.as_deref(), Some("kV"));
        assert_eq!(hit.fields[1].value, json!(513));
    }

    #[test]
    fn 抽取处理有符号数_bcd_ascii_与_hex() {
        let fields = vec![
            FieldSpec {
                name: "temp".into(),
                offset: 0,
                kind: FieldKind::I16,
                len: None,
                order: ByteOrder::Big,
                scale: Some(0.1),
                unit: Some("℃".into()),
            },
            FieldSpec {
                name: "clock".into(),
                offset: 2,
                kind: FieldKind::Bcd,
                len: Some(4),
                order: ByteOrder::Big,
                scale: None,
                unit: None,
            },
            FieldSpec {
                name: "model".into(),
                offset: 6,
                kind: FieldKind::Ascii,
                len: Some(4),
                order: ByteOrder::Big,
                scale: None,
                unit: None,
            },
            FieldSpec {
                name: "raw".into(),
                offset: 6,
                kind: FieldKind::Hex,
                len: Some(2),
                order: ByteOrder::Big,
                scale: None,
                unit: None,
            },
        ];
        let set = RuleSet::new(vec![rule("mixed", 1, fields)]);
        let bytes = [0xFF, 0xF6, 0x20, 0x26, 0x10, 0x19, b'A', b'B', 0x00, 0x20];
        let hit = set.apply(&FrameView::new(&bytes)).expect("应当命中");
        assert_eq!(hit.fields[0].value, json!(-1.0), "0xFFF6 是有符号 -10，×0.1 得 -1.0");
        assert_eq!(hit.fields[1].value, json!("20261019"));
        assert_eq!(hit.fields[2].value, json!("AB"));
        assert_eq!(hit.fields[3].value, json!("4142"));
        assert!(hit.warnings.is_empty());
    }

    #[test]
    fn 越界字段跳过并写警告不填零() {
        let fields = vec![
            FieldSpec {
                name: "ok".into(),
                offset: 0,
                kind: FieldKind::U8,
                len: None,
                order: ByteOrder::Big,
                scale: None,
                unit: None,
            },
            FieldSpec {
                name: "beyond".into(),
                offset: 8,
                kind: FieldKind::U32,
                len: None,
                order: ByteOrder::Big,
                scale: None,
                unit: None,
            },
        ];
        let set = RuleSet::new(vec![rule("short", 1, fields)]);
        let hit = set.apply(&FrameView::new(&[0x01, 0x02])).expect("应当命中");
        assert_eq!(hit.fields.len(), 1, "越界字段不应出现在结果里");
        assert_eq!(hit.warnings.len(), 1);
        assert!(hit.warnings[0].contains("已跳过"));
    }

    #[test]
    fn 规则集_json_往返并拒绝坏结构() {
        let set = RuleSet::new(vec![rule("a", 7, vec![field("x", 0, FieldKind::U8)])]);
        let text = serde_json::to_value(&set).unwrap();
        let back = RuleSet::from_json(&text).expect("应当能还原");
        assert_eq!(back, set);
        let array = json!([{"name": "b", "fields": [{"name": "y", "offset": 0}]}]);
        let from_array = RuleSet::from_json(&array).expect("数组形态也应接受");
        assert_eq!(from_array.rules.len(), 1);
        assert_eq!(from_array.rules[0].priority, DEFAULT_PRIORITY, "缺省优先级应回落");
        assert!(from_array.rules[0].enabled, "缺省应启用");
        assert_eq!(
            RuleSet::from_json(&json!({"rules": "not-an-array"}))
                .unwrap_err()
                .code(),
            "bad_json"
        );
    }

    #[test]
    fn 预览给出未命中口径而不是猜字段() {
        let set = RuleSet::new(vec![]);
        let out = preview_json(&set, &FrameView::new(&[0x68, 0x32]));
        assert_eq!(out["matched"], json!(false));
        assert_eq!(out["fields"], json!([]));
        assert_eq!(out["raw_hex"], json!("6832"));
        assert!(out["warnings"][0]
            .as_str()
            .unwrap_or_default()
            .contains("没有任何启用规则命中"));
    }

    #[test]
    fn hex_解析忽略分隔与大小写() {
        assert_eq!(parse_hex("68 32 aa").unwrap(), vec![0x68, 0x32, 0xAA]);
        assert_eq!(parse_hex("0x68-0x32").unwrap(), vec![0x68, 0x32]);
        assert!(parse_hex("683").is_err());
    }
}
