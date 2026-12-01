//! CSV / TXT / NPY 录波文件导入的解析规则。
//!
//! 契约 `POST /api/v2/waves/imports` 允许四种格式：`.all` 走 [`crate::wave_all`]，
//! 其余三种（`.csv`/`.txt`/`.npy`）在这里解析。口径与契约里的描述逐条对应：
//!
//! - CSV 用逗号分隔并支持双引号转义，引号不进列名、带引号的逗号不会被当成新列；
//! - TXT 用空白分隔，行内第一个 `#` 之后的注释截断，截断后为空的行跳过；
//! - NPY 只接受单个数值数组（`allow_pickle=false`），二维必须给 `channel_axis`，
//!   `channel_ids` 与该轴长度一致，样点轴长度为 0 视为无效；
//! - 三种格式都**不加** `.all` 的 150 点补零，样点数就是文件里的行数；
//! - 时间列只参与解析、留在原始字节里，不生成时间轴、也不反推采样率。
//!
//! 平台波形表把样点统一存成 `i32`，所以文本/浮点数组会按四舍五入转成整数；
//! 是否发生过精度损失记在 [`TableWave::values_were_integral`] 里，导入结果如实回显。

/// 文本表格的分隔方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delimiter {
    /// CSV：逗号，支持双引号转义。
    Comma,
    /// TXT 的默认行为：任意空白（空格/制表符）分隔，连续空白算一个。
    Whitespace,
    /// 制表符。
    Tab,
    /// 分号。
    Semicolon,
}

impl Delimiter {
    pub fn as_str(self) -> &'static str {
        match self {
            Delimiter::Comma => "comma",
            Delimiter::Whitespace => "whitespace",
            Delimiter::Tab => "tab",
            Delimiter::Semicolon => "semicolon",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "comma" => Some(Delimiter::Comma),
            "whitespace" => Some(Delimiter::Whitespace),
            "tab" => Some(Delimiter::Tab),
            "semicolon" => Some(Delimiter::Semicolon),
            _ => None,
        }
    }
}

/// 列定位：既可以用 0 起的下标，也可以用表头名字。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ColumnRef {
    Index(usize),
    Name(String),
}

impl ColumnRef {
    pub fn text(&self) -> String {
        match self {
            ColumnRef::Index(index) => index.to_string(),
            ColumnRef::Name(name) => name.clone(),
        }
    }
}

/// 一列要当成哪个通道。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableChannel {
    pub column: ColumnRef,
    pub channel_id: String,
}

/// 一份文本表格的导入说明。
#[derive(Debug, Clone)]
pub struct TableSpec {
    pub delimiter: Delimiter,
    pub has_header: bool,
    pub time_column: Option<ColumnRef>,
    pub channels: Vec<TableChannel>,
}

/// 解析成功后的表格波形。
#[derive(Debug, Clone, PartialEq)]
pub struct TableWave {
    /// 通道标识，顺序与交错样点一致。
    pub channel_ids: Vec<String>,
    /// 每通道样点数（= 有效数据行数）。
    pub sample_count: usize,
    /// 交错样点：c0r0 c1r0 … c0r1 c1r1 …
    pub samples: Vec<i32>,
    /// 是否所有样点原本就是整数（false 表示做过四舍五入）。
    pub values_were_integral: bool,
    /// 文件里的列数（用于结果回显）。
    pub columns: usize,
    /// 表头（没有表头时为空）。
    pub header: Vec<String>,
}

/// 表格解析失败的原因：机器码给流程判断，中文说明直接回界面。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TableError {
    Empty,
    NoChannels,
    DuplicateChannelId {
        channel_id: String,
    },
    MissingColumn {
        column: String,
        available: usize,
    },
    HeaderRequired {
        column: String,
    },
    TimeColumnAlsoChannel {
        column: String,
    },
    RowWidth {
        line: usize,
        expected: usize,
        found: usize,
    },
    NotNumeric {
        line: usize,
        column: usize,
        value: String,
    },
    OutOfRange {
        line: usize,
        column: usize,
        value: String,
    },
    /// NPY 专项失败。
    Npy(String),
}

impl TableError {
    pub fn code(&self) -> &'static str {
        match self {
            TableError::Empty => "wave_file_empty",
            TableError::NoChannels => "import_channels_missing",
            TableError::DuplicateChannelId { .. } => "import_channel_duplicated",
            TableError::MissingColumn { .. } => "import_column_missing",
            TableError::HeaderRequired { .. } => "import_header_required",
            TableError::TimeColumnAlsoChannel { .. } => "import_time_column_also_channel",
            TableError::RowWidth { .. } => "import_row_width_mismatch",
            TableError::NotNumeric { .. } => "import_value_not_numeric",
            TableError::OutOfRange { .. } => "import_value_out_of_range",
            TableError::Npy(_) => "import_npy_invalid",
        }
    }

    pub fn message(&self) -> String {
        match self {
            TableError::Empty => "文件没有可用的数据行".to_string(),
            TableError::NoChannels => "至少要声明一个通道列".to_string(),
            TableError::DuplicateChannelId { channel_id } => {
                format!("通道标识重复：{channel_id}")
            }
            TableError::MissingColumn { column, available } => {
                format!("找不到列 {column}（文件只有 {available} 列）")
            }
            TableError::HeaderRequired { column } => {
                format!("按列名 {column} 取值需要文件带表头（has_header=true）")
            }
            TableError::TimeColumnAlsoChannel { column } => {
                format!("列 {column} 同时被声明为时间列和通道列，请只选一种")
            }
            TableError::RowWidth {
                line,
                expected,
                found,
            } => format!(
                "第 {line} 行有 {found} 列，与表头声明的 {expected} 列不一致（带引号的逗号不会拆列）"
            ),
            TableError::NotNumeric { line, column, value } => {
                format!("第 {line} 行第 {column} 列不是数值：{value:?}")
            }
            TableError::OutOfRange { line, column, value } => format!(
                "第 {line} 行第 {column} 列超出 32 位整数范围：{value:?}（平台波形表按整数存样点）"
            ),
            TableError::Npy(detail) => format!("NPY 文件无法解析：{detail}"),
        }
    }
}

/// 解析 CSV / TXT 文本表格。
pub fn decode_table(bytes: &[u8], spec: &TableSpec) -> Result<TableWave, TableError> {
    if spec.channels.is_empty() {
        return Err(TableError::NoChannels);
    }
    for (index, channel) in spec.channels.iter().enumerate() {
        if spec.channels[..index]
            .iter()
            .any(|other| other.channel_id == channel.channel_id)
        {
            return Err(TableError::DuplicateChannelId {
                channel_id: channel.channel_id.clone(),
            });
        }
    }
    let text = String::from_utf8_lossy(bytes);
    let mut rows: Vec<(usize, Vec<String>)> = Vec::new();
    for (offset, raw_line) in text.lines().enumerate() {
        let line_no = offset + 1;
        let line = raw_line.trim_end_matches('\r');
        let line = match spec.delimiter {
            // TXT 的口径：行内第一个 # 之后全部是注释。
            Delimiter::Whitespace => line.split('#').next().unwrap_or("").trim(),
            _ => {
                let trimmed = line.trim();
                if trimmed.starts_with('#') {
                    continue;
                }
                trimmed
            }
        };
        if line.is_empty() {
            continue;
        }
        rows.push((line_no, split_line(line, spec.delimiter)));
    }
    if rows.is_empty() {
        return Err(TableError::Empty);
    }
    let header: Vec<String> = if spec.has_header {
        rows[0]
            .1
            .iter()
            .map(|cell| cell.trim().to_string())
            .collect()
    } else {
        Vec::new()
    };
    let first_width = rows[0].1.len();
    let columns = header.len().max(first_width);
    let body: &[(usize, Vec<String>)] = if spec.has_header { &rows[1..] } else { &rows[..] };
    if body.is_empty() {
        return Err(TableError::Empty);
    }

    let mut indices: Vec<usize> = Vec::with_capacity(spec.channels.len());
    for channel in &spec.channels {
        indices.push(resolve_column(&channel.column, &header, columns)?);
    }
    if let Some(time) = &spec.time_column {
        let time_index = resolve_column(time, &header, columns)?;
        if indices.contains(&time_index) {
            return Err(TableError::TimeColumnAlsoChannel {
                column: time.text(),
            });
        }
    }

    let expected = if header.is_empty() {
        first_width
    } else {
        header.len()
    };
    let mut samples = Vec::with_capacity(body.len() * indices.len());
    let mut integral = true;
    for (line_no, cells) in body {
        if cells.len() != expected {
            return Err(TableError::RowWidth {
                line: *line_no,
                expected,
                found: cells.len(),
            });
        }
        for index in &indices {
            let raw = cells[*index].trim();
            let value: f64 = raw.parse().map_err(|_| TableError::NotNumeric {
                line: *line_no,
                column: index + 1,
                value: raw.to_string(),
            })?;
            if !value.is_finite() {
                return Err(TableError::NotNumeric {
                    line: *line_no,
                    column: index + 1,
                    value: raw.to_string(),
                });
            }
            let rounded = value.round();
            if rounded < i32::MIN as f64 || rounded > i32::MAX as f64 {
                return Err(TableError::OutOfRange {
                    line: *line_no,
                    column: index + 1,
                    value: raw.to_string(),
                });
            }
            if (value - rounded).abs() > 1e-9 {
                integral = false;
            }
            samples.push(rounded as i32);
        }
    }
    Ok(TableWave {
        channel_ids: spec
            .channels
            .iter()
            .map(|channel| channel.channel_id.clone())
            .collect(),
        sample_count: body.len(),
        samples,
        values_were_integral: integral,
        columns,
        header,
    })
}

/// 解析 NPY 数值数组。
///
/// 只接受 `<f4`/`<f8`/`<i2`/`<i4`/`<i8`/`<u1`/`<u2`/`<u4` 这些小端数值 dtype；
/// 一维数组对应一个通道，二维数组按 `channel_axis` 决定通道在哪一维。
pub fn decode_npy(
    bytes: &[u8],
    channel_ids: &[String],
    channel_axis: Option<usize>,
) -> Result<TableWave, TableError> {
    if channel_ids.is_empty() {
        return Err(TableError::NoChannels);
    }
    let parsed = parse_npy(bytes)?;
    let (sample_axis, mapped): (usize, Vec<String>) = match parsed.shape.len() {
        1 => {
            if channel_ids.len() != 1 {
                return Err(TableError::Npy(format!(
                    "一维数组只有 1 个通道，channel_ids 给了 {} 个",
                    channel_ids.len()
                )));
            }
            (0, vec![channel_ids[0].clone()])
        }
        2 => {
            let axis = channel_axis.ok_or_else(|| {
                TableError::Npy("二维数组必须给出 channel_axis（0 或 1）".to_string())
            })?;
            if axis > 1 {
                return Err(TableError::Npy(format!(
                    "channel_axis 只能是 0 或 1，收到 {axis}"
                )));
            }
            if parsed.shape[axis] != channel_ids.len() {
                return Err(TableError::Npy(format!(
                    "shape[{axis}]={} 与 channel_ids 数量 {} 不一致",
                    parsed.shape[axis],
                    channel_ids.len()
                )));
            }
            (1 - axis, channel_ids.to_vec())
        }
        other => {
            return Err(TableError::Npy(format!(
                "只接受一维或二维数组，收到 {other} 维"
            )))
        }
    };
    let sample_count = parsed.shape[sample_axis];
    if sample_count == 0 {
        return Err(TableError::Npy("样点轴长度为 0".to_string()));
    }
    let channel_count = mapped.len();
    let mut samples = Vec::with_capacity(sample_count * channel_count);
    let mut integral = true;
    for row in 0..sample_count {
        for channel in 0..channel_count {
            let flat = if parsed.shape.len() == 1 {
                row
            } else if channel_axis == Some(0) {
                // 通道在行：c0s0 c0s1 … 按 C 顺序展开。
                channel * parsed.shape[1] + row
            } else {
                // 通道在列：s0c0 s0c1 …
                row * channel_count + channel
            };
            let value = parsed.value_at(flat)?;
            let rounded = value.round();
            if rounded < i32::MIN as f64 || rounded > i32::MAX as f64 {
                return Err(TableError::OutOfRange {
                    line: row + 1,
                    column: channel + 1,
                    value: format!("{value}"),
                });
            }
            if (value - rounded).abs() > 1e-9 {
                integral = false;
            }
            samples.push(rounded as i32);
        }
    }
    Ok(TableWave {
        channel_ids: mapped,
        sample_count,
        samples,
        values_were_integral: integral,
        columns: channel_count,
        header: Vec::new(),
    })
}

/// 解析出来的 NPY 数组头与字节区。
struct NpyArray<'a> {
    shape: Vec<usize>,
    offset: usize,
    kind: NpyKind,
    data: &'a [u8],
}

#[derive(Clone, Copy)]
enum NpyKind {
    F32,
    F64,
    I16,
    I32,
    I64,
    U8,
    U16,
    U32,
}

impl NpyKind {
    fn width(self) -> usize {
        match self {
            NpyKind::U8 => 1,
            NpyKind::I16 | NpyKind::U16 => 2,
            NpyKind::F32 | NpyKind::I32 | NpyKind::U32 => 4,
            NpyKind::F64 | NpyKind::I64 => 8,
        }
    }
}

impl NpyArray<'_> {
    fn value_at(&self, index: usize) -> Result<f64, TableError> {
        let width = self.kind.width();
        let start = self.offset + index * width;
        let end = start
            .checked_add(width)
            .ok_or_else(|| TableError::Npy("样点偏移溢出".to_string()))?;
        let Some(cell) = self.data.get(start..end) else {
            return Err(TableError::Npy(format!(
                "样点数据不足：缺少第 {} 个元素",
                index + 1
            )));
        };
        Ok(match self.kind {
            NpyKind::F32 => f64::from(f32::from_le_bytes(cell.try_into().unwrap_or([0; 4]))),
            NpyKind::F64 => f64::from_le_bytes(cell.try_into().unwrap_or([0; 8])),
            NpyKind::I16 => f64::from(i16::from_le_bytes(cell.try_into().unwrap_or([0; 2]))),
            NpyKind::I32 => f64::from(i32::from_le_bytes(cell.try_into().unwrap_or([0; 4]))),
            NpyKind::I64 => i64::from_le_bytes(cell.try_into().unwrap_or([0; 8])) as f64,
            NpyKind::U8 => f64::from(cell[0]),
            NpyKind::U16 => f64::from(u16::from_le_bytes(cell.try_into().unwrap_or([0; 2]))),
            NpyKind::U32 => f64::from(u32::from_le_bytes(cell.try_into().unwrap_or([0; 4]))),
        })
    }
}

fn parse_npy(bytes: &[u8]) -> Result<NpyArray<'_>, TableError> {
    let magic = b"\x93NUMPY";
    if bytes.len() < 10 || &bytes[..6] != magic {
        return Err(TableError::Npy(
            "缺少 NPY 魔数（只接受单个 .npy 数值数组）".to_string(),
        ));
    }
    let major = bytes[6];
    let (header_start, header_len) = if major == 1 {
        (10usize, u16::from_le_bytes([bytes[8], bytes[9]]) as usize)
    } else {
        if bytes.len() < 12 {
            return Err(TableError::Npy("头部长度字段不完整".to_string()));
        }
        (
            12usize,
            u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize,
        )
    };
    let header_end = header_start
        .checked_add(header_len)
        .ok_or_else(|| TableError::Npy("头部长度溢出".to_string()))?;
    if header_end > bytes.len() {
        return Err(TableError::Npy("头部长度超过文件大小".to_string()));
    }
    let text = String::from_utf8_lossy(&bytes[header_start..header_end]).to_string();
    let descr =
        extract_quoted(&text, "descr").ok_or_else(|| TableError::Npy("头部缺少 descr".to_string()))?;
    let shape =
        extract_shape(&text).ok_or_else(|| TableError::Npy("头部缺少 shape".to_string()))?;
    let kind = match descr.as_str() {
        "<f4" => NpyKind::F32,
        "<f8" => NpyKind::F64,
        "<i2" => NpyKind::I16,
        "<i4" => NpyKind::I32,
        "<i8" => NpyKind::I64,
        "|u1" | "<u1" => NpyKind::U8,
        "<u2" => NpyKind::U16,
        "<u4" => NpyKind::U32,
        other => {
            return Err(TableError::Npy(format!(
                "不支持的 dtype {other:?}（只接受小端数值类型）"
            )))
        }
    };
    Ok(NpyArray {
        shape,
        offset: header_end,
        kind,
        data: bytes,
    })
}

/// 从头部字典文本里取一个带引号的值，例如 `'descr': '<f4'`。
fn extract_quoted(text: &str, key: &str) -> Option<String> {
    let pattern = format!("'{key}'");
    let start = text.find(&pattern)? + pattern.len();
    let rest = &text[start..];
    let colon = rest.find(':')? + 1;
    let rest = &rest[colon..];
    let quote = rest.find('\'')? + 1;
    let rest = &rest[quote..];
    let end = rest.find('\'')?;
    Some(rest[..end].to_string())
}

/// 从头部字典文本里取 `shape`，例如 `'shape': (3, 4)`。
fn extract_shape(text: &str) -> Option<Vec<usize>> {
    let start = text.find("'shape'")?;
    let rest = &text[start..];
    let open = rest.find('(')? + 1;
    let close = rest[open..].find(')')? + open;
    let inner = &rest[open..close];
    let mut shape = Vec::new();
    for part in inner.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        shape.push(part.parse().ok()?);
    }
    if shape.is_empty() {
        None
    } else {
        Some(shape)
    }
}

/// 按分隔符切一行。CSV 支持双引号转义（`""` 表示一个引号），引号内的分隔符不拆列。
fn split_line(line: &str, delimiter: Delimiter) -> Vec<String> {
    match delimiter {
        Delimiter::Whitespace => line
            .split_whitespace()
            .map(|cell| cell.to_string())
            .collect(),
        Delimiter::Comma => split_quoted(line, ','),
        Delimiter::Semicolon => split_quoted(line, ';'),
        Delimiter::Tab => split_quoted(line, '\t'),
    }
}

fn split_quoted(line: &str, separator: char) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        if quoted {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    current.push('"');
                    chars.next();
                } else {
                    quoted = false;
                }
            } else {
                current.push(ch);
            }
            continue;
        }
        match ch {
            '"' if current.trim().is_empty() => {
                current.clear();
                quoted = true;
            }
            _ if ch == separator => {
                out.push(current.trim().to_string());
                current.clear();
            }
            _ => current.push(ch),
        }
    }
    out.push(current.trim().to_string());
    out
}

/// 把列引用解析成 0 起的下标。
fn resolve_column(
    column: &ColumnRef,
    header: &[String],
    columns: usize,
) -> Result<usize, TableError> {
    match column {
        ColumnRef::Index(index) => {
            if *index >= columns {
                Err(TableError::MissingColumn {
                    column: index.to_string(),
                    available: columns,
                })
            } else {
                Ok(*index)
            }
        }
        ColumnRef::Name(name) => {
            if header.is_empty() {
                return Err(TableError::HeaderRequired {
                    column: name.clone(),
                });
            }
            header
                .iter()
                .position(|cell| cell == name)
                .ok_or_else(|| TableError::MissingColumn {
                    column: name.clone(),
                    available: columns,
                })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(
        delimiter: Delimiter,
        has_header: bool,
        channels: &[(&str, &str)],
    ) -> TableSpec {
        TableSpec {
            delimiter,
            has_header,
            time_column: None,
            channels: channels
                .iter()
                .map(|(column, channel_id)| TableChannel {
                    column: ColumnRef::Name((*column).to_string()),
                    channel_id: (*channel_id).to_string(),
                })
                .collect(),
        }
    }

    fn spec_index(delimiter: Delimiter, channels: &[(&str, usize)]) -> TableSpec {
        TableSpec {
            delimiter,
            has_header: false,
            time_column: None,
            channels: channels
                .iter()
                .map(|(channel_id, column)| TableChannel {
                    column: ColumnRef::Index(*column),
                    channel_id: (*channel_id).to_string(),
                })
                .collect(),
        }
    }

    #[test]
    fn csv按列名取通道并交错展开() {
        let text = "time,a,b,c\n0,26,-23,-5\n1,25,-23,-5\n2,25,-24,-6\n";
        let wave = decode_table(text.as_bytes(), &spec(Delimiter::Comma, true, &[("a", "A"), ("b", "B"), ("c", "C")]))
            .expect("csv");
        assert_eq!(wave.channel_ids, vec!["A", "B", "C"]);
        assert_eq!(wave.sample_count, 3);
        assert_eq!(wave.samples, vec![26, -23, -5, 25, -23, -5, 25, -24, -6]);
        assert!(wave.values_were_integral);
        assert_eq!(wave.columns, 4);
    }

    #[test]
    fn csv引号里的逗号不拆列() {
        let text = "a,b,c\n\"1,2\",3,4\n";
        let spec = TableSpec {
            delimiter: Delimiter::Comma,
            has_header: true,
            time_column: None,
            channels: vec![
                TableChannel {
                    column: ColumnRef::Index(0),
                    channel_id: "A".to_string(),
                },
                TableChannel {
                    column: ColumnRef::Index(1),
                    channel_id: "B".to_string(),
                },
            ],
        };
        // 带引号的字段本身是一列，所以这一行仍是 3 列，第一列解析成数字时会失败。
        let error = decode_table(text.as_bytes(), &spec).expect_err("非数值");
        match error {
            TableError::NotNumeric { line, column, value } => {
                assert_eq!(line, 2);
                assert_eq!(column, 1);
                assert_eq!(value, "1,2");
            }
            other => panic!("期望 NotNumeric，实际 {other:?}"),
        }
    }

    #[test]
    fn txt按空白分隔并截断行内注释() {
        let text = "0 26 -23 -5  # 第一行\n# 整行注释\n1 25 -23 -5\n2 25 -24 -6\n";
        let wave = decode_table(
            text.as_bytes(),
            // 第一列是时间，通道取第 2–4 列。
            &spec_index(Delimiter::Whitespace, &[("A", 1), ("B", 2), ("C", 3)]),
        )
        .expect("txt");
        assert_eq!(wave.sample_count, 3);
        assert_eq!(wave.samples[..3], [26, -23, -5]);
        assert_eq!(*wave.samples.last().unwrap(), -6);
    }

    #[test]
    fn txt数值按四舍五入并标记精度损失() {
        let text = "0.4 2.6\n";
        let wave = decode_table(
            text.as_bytes(),
            &spec_index(Delimiter::Whitespace, &[("A", 0), ("B", 1)]),
        )
        .expect("txt");
        assert_eq!(wave.samples, vec![0, 3]);
        assert!(!wave.values_were_integral);
    }

    #[test]
    fn 没有数据行与列越界都有明确错误码() {
        let empty = decode_table(
            b"# only comments\n",
            &spec_index(Delimiter::Comma, &[("A", 0)]),
        )
        .expect_err("空文件");
        assert_eq!(empty.code(), "wave_file_empty");

        let missing = decode_table(b"1,2\n", &spec_index(Delimiter::Comma, &[("A", 9)]))
            .expect_err("列越界");
        assert_eq!(missing.code(), "import_column_missing");
    }

    fn npy_bytes(descr: &str, shape: &[usize], payload: &[u8]) -> Vec<u8> {
        let shape_text = match shape {
            [single] => format!("({single},)"),
            [rows, cols] => format!("({rows}, {cols})"),
            _ => "(0,)".to_string(),
        };
        let header = format!(
            "{{'descr': '{descr}', 'fortran_order': False, 'shape': {shape_text}, }}"
        );
        let mut header_bytes = header.into_bytes();
        // numpy 要求头部按 64 字节对齐，末尾补空格再加换行符。
        let padding = (64 - (10 + header_bytes.len() + 1) % 64) % 64;
        header_bytes.extend(std::iter::repeat_n(b' ', padding));
        header_bytes.push(b'\n');
        let mut out = b"\x93NUMPY\x01\x00".to_vec();
        out.extend_from_slice(&(header_bytes.len() as u16).to_le_bytes());
        out.extend_from_slice(&header_bytes);
        out.extend_from_slice(payload);
        out
    }

    #[test]
    fn npy一维浮点数组按通道导入() {
        let mut payload = Vec::new();
        for value in [1.0f32, -2.0, 3.4] {
            payload.extend_from_slice(&value.to_le_bytes());
        }
        let bytes = npy_bytes("<f4", &[3], &payload);
        let wave = decode_npy(&bytes, &["IA".to_string()], None).expect("npy");
        assert_eq!(wave.channel_ids, vec!["IA"]);
        assert_eq!(wave.sample_count, 3);
        assert_eq!(wave.samples, vec![1, -2, 3]);
        assert!(!wave.values_were_integral);
    }

    #[test]
    fn npy二维按channel_axis取通道() {
        // 3 行 2 列：s0=(1,10) s1=(2,20) s2=(3,30)
        let mut payload = Vec::new();
        for value in [1i16, 10, 2, 20, 3, 30] {
            payload.extend_from_slice(&value.to_le_bytes());
        }
        let bytes = npy_bytes("<i2", &[3, 2], &payload);
        let wave = decode_npy(
            &bytes,
            &["A".to_string(), "B".to_string()],
            Some(1),
        )
        .expect("npy");
        assert_eq!(wave.samples, vec![1, 10, 2, 20, 3, 30]);
        assert_eq!(wave.sample_count, 3);

        let error = decode_npy(&bytes, &["A".to_string()], Some(1)).expect_err("数量不符");
        assert!(error.message().contains("channel_ids"));
    }

    #[test]
    fn npy非数值数组被拒绝() {
        let error = decode_npy(b"not a npy file", &["A".to_string()], None).expect_err("魔数");
        assert_eq!(error.code(), "import_npy_invalid");
        assert!(error.message().contains("魔数"));
    }
}
