//! 报表 Word（`.docx`）产物生成。
//!
//! docx 817 段 80/96/112 要求「生成通讯状态报表 / 告警统计报表 / 数据统计报表」，段 107/113
//! 要求「导出」。CSV 已由 `GET /api/v2/reports/export?format=csv` 提供；本模块补的是能直接用
//! Word / WPS 打开的 `.docx` 产物。
//!
//! 三条自我约束：
//!
//! 1. **不引入新依赖**：DOCX 本质是 ZIP，条目用 stored（不压缩）写出即可，Office 与 python-docx
//!    都接受。仓库离线构建装不上 `zip` crate，手写 ZIP 头比引依赖更可控。
//! 2. **不编造数据**：调用方只传服务端已经聚合好的数字，本模块只负责排版与转义。
//! 3. **不渲染 PDF**：中文 PDF 需要嵌入字体（授权与体积问题），本轮如实不做，页面上写明只有 CSV 与 Word。

use std::io::Write;

/// 报表 Word 口径（与页面上的说明同源，避免两边措辞漂移）。
pub const REPORT_DOCX_CALIBER: &str = "报表 Word 产物：由服务端按当前时间窗聚合后渲染，\
数字与页面、CSV 同源；DOCX 是 stored（不压缩）ZIP，可被 Word/WPS/python-docx 直接打开。\
PDF 未接入：中文 PDF 需要随包分发字体，涉及授权，平台不内置字体文件。";

/// 表格列宽权重：数字越大越宽，最终按页宽等比分配。
#[derive(Clone, Copy)]
pub struct DocxColumn {
    pub title: &'static str,
    pub weight: u16,
}

/// 一张表：表头 + 行；单元格全部按纯文本渲染。
pub struct DocxTable {
    pub columns: Vec<DocxColumn>,
    pub rows: Vec<Vec<String>>,
}

/// 一节：一级标题 + 说明段落 + 可选表格。
pub struct DocxSection {
    pub heading: String,
    pub paragraphs: Vec<String>,
    pub table: Option<DocxTable>,
}

/// 一份报表文档。
pub struct DocxReport {
    pub title: String,
    pub subtitle: String,
    pub generated_at: String,
    pub window_text: String,
    pub sections: Vec<DocxSection>,
    pub caliber: Vec<String>,
}

const W_NS: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
const REL_NS: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const PAGE_TEXT_WIDTH: u32 = 9_360;

fn escape_xml(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            // Word 不接受 0x00-0x08 / 0x0B / 0x0C / 0x0E-0x1F 这些控制字符，直接换成空格。
            control if (control as u32) < 0x20 && control != '\t' && control != '\n' => {
                out.push(' ')
            }
            other => out.push(other),
        }
    }
    out
}

fn run(text: &str, bold: bool, size_half_points: u32) -> String {
    let bold_xml = if bold { "<w:b/>" } else { "" };
    format!(
        "<w:r><w:rPr>{bold_xml}<w:sz w:val=\"{size_half_points}\"/>\
<w:szCs w:val=\"{size_half_points}\"/></w:rPr>\
<w:t xml:space=\"preserve\">{}</w:t></w:r>",
        escape_xml(text)
    )
}

fn paragraph(text: &str, style: Option<&str>, bold: bool, size_half_points: u32) -> String {
    let style_xml = match style {
        Some(name) => format!("<w:pStyle w:val=\"{name}\"/>"),
        None => String::new(),
    };
    format!(
        "<w:p><w:pPr>{style_xml}<w:spacing w:after=\"120\"/></w:pPr>{}</w:p>",
        run(text, bold, size_half_points)
    )
}

fn cell(text: &str, width: u32, bold: bool) -> String {
    format!(
        "<w:tc><w:tcPr><w:tcW w:w=\"{width}\" w:type=\"dxa\"/></w:tcPr>\
<w:p><w:pPr><w:spacing w:after=\"0\"/></w:pPr>{}</w:p></w:tc>",
        run(text, bold, 18)
    )
}

fn table_xml(table: &DocxTable) -> String {
    let total_weight: u32 = table.columns.iter().map(|c| u32::from(c.weight.max(1))).sum();
    let widths: Vec<u32> = table
        .columns
        .iter()
        .map(|c| PAGE_TEXT_WIDTH * u32::from(c.weight.max(1)) / total_weight.max(1))
        .collect();
    let border = "<w:tblBorders>\
<w:top w:val=\"single\" w:sz=\"6\" w:space=\"0\" w:color=\"999999\"/>\
<w:left w:val=\"single\" w:sz=\"6\" w:space=\"0\" w:color=\"999999\"/>\
<w:bottom w:val=\"single\" w:sz=\"6\" w:space=\"0\" w:color=\"999999\"/>\
<w:right w:val=\"single\" w:sz=\"6\" w:space=\"0\" w:color=\"999999\"/>\
<w:insideH w:val=\"single\" w:sz=\"6\" w:space=\"0\" w:color=\"999999\"/>\
<w:insideV w:val=\"single\" w:sz=\"6\" w:space=\"0\" w:color=\"999999\"/>\
</w:tblBorders>";
    let mut xml = String::from("<w:tbl><w:tblPr><w:tblW w:w=\"0\" w:type=\"auto\"/>");
    xml.push_str(border);
    xml.push_str("</w:tblPr><w:tblGrid>");
    for width in &widths {
        xml.push_str(&format!("<w:gridCol w:w=\"{width}\"/>"));
    }
    xml.push_str("</w:tblGrid><w:tr><w:trPr><w:tblHeader/></w:trPr>");
    for (index, column) in table.columns.iter().enumerate() {
        xml.push_str(&cell(column.title, widths[index], true));
    }
    xml.push_str("</w:tr>");
    for row in &table.rows {
        xml.push_str("<w:tr>");
        for (index, width) in widths.iter().enumerate() {
            let text = row.get(index).map(String::as_str).unwrap_or("");
            xml.push_str(&cell(text, *width, false));
        }
        xml.push_str("</w:tr>");
    }
    xml.push_str("</w:tbl>");
    // 表格后补一个空段落，避免两张连续表格被 Word 合并成一张。
    xml.push_str("<w:p><w:pPr><w:spacing w:after=\"120\"/></w:pPr></w:p>");
    xml
}

fn document_xml(report: &DocxReport) -> String {
    let mut body = String::new();
    body.push_str(&paragraph(&report.title, Some("Title"), true, 36));
    body.push_str(&paragraph(&report.subtitle, None, false, 20));
    body.push_str(&paragraph(&report.generated_at, None, false, 18));
    body.push_str(&paragraph(&report.window_text, None, false, 18));
    for section in &report.sections {
        body.push_str(&paragraph(&section.heading, Some("Heading1"), true, 28));
        for text in &section.paragraphs {
            body.push_str(&paragraph(text, None, false, 20));
        }
        if let Some(table) = &section.table {
            body.push_str(&table_xml(table));
        }
    }
    if !report.caliber.is_empty() {
        body.push_str(&paragraph("口径与边界", Some("Heading1"), true, 28));
        for text in &report.caliber {
            body.push_str(&paragraph(text, None, false, 18));
        }
    }
    body.push_str(
        "<w:sectPr><w:pgSz w:w=\"11906\" w:h=\"16838\"/>\
<w:pgMar w:top=\"1440\" w:right=\"1200\" w:bottom=\"1440\" w:left=\"1200\" \
w:header=\"851\" w:footer=\"992\" w:gutter=\"0\"/></w:sectPr>",
    );
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
<w:document xmlns:w=\"{W_NS}\"><w:body>{body}</w:body></w:document>"
    )
}

fn styles_xml() -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
<w:styles xmlns:w=\"{W_NS}\">\
<w:docDefaults><w:rPrDefault><w:rPr>\
<w:rFonts w:ascii=\"Times New Roman\" w:hAnsi=\"Times New Roman\" w:eastAsia=\"宋体\"/>\
<w:sz w:val=\"20\"/><w:szCs w:val=\"20\"/></w:rPr></w:rPrDefault>\
<w:pPrDefault><w:pPr><w:spacing w:after=\"0\"/></w:pPr></w:pPrDefault></w:docDefaults>\
<w:style w:type=\"paragraph\" w:default=\"1\" w:styleId=\"Normal\">\
<w:name w:val=\"Normal\"/><w:qFormat/></w:style>\
<w:style w:type=\"paragraph\" w:styleId=\"Title\">\
<w:name w:val=\"Title\"/><w:basedOn w:val=\"Normal\"/><w:qFormat/></w:style>\
<w:style w:type=\"paragraph\" w:styleId=\"Heading1\">\
<w:name w:val=\"heading 1\"/><w:basedOn w:val=\"Normal\"/><w:next w:val=\"Normal\"/>\
<w:qFormat/></w:style>\
</w:styles>"
    )
}

fn content_types_xml() -> String {
    "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">\
<Default Extension=\"rels\" \
ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>\
<Default Extension=\"xml\" ContentType=\"application/xml\"/>\
<Override PartName=\"/word/document.xml\" \
ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml\"/>\
<Override PartName=\"/word/styles.xml\" \
ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml\"/>\
<Override PartName=\"/docProps/core.xml\" \
ContentType=\"application/vnd.openxmlformats-package.core-properties+xml\"/>\
</Types>"
        .to_string()
}

fn package_rels_xml() -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
<Relationships xmlns=\"{REL_NS}\">\
<Relationship Id=\"rId1\" \
Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" \
Target=\"word/document.xml\"/>\
<Relationship Id=\"rId2\" \
Type=\"http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties\" \
Target=\"docProps/core.xml\"/>\
</Relationships>"
    )
}

fn document_rels_xml() -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
<Relationships xmlns=\"{REL_NS}\">\
<Relationship Id=\"rId1\" \
Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles\" \
Target=\"styles.xml\"/>\
</Relationships>"
    )
}

fn core_props_xml(report: &DocxReport) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
<cp:coreProperties \
xmlns:cp=\"http://schemas.openxmlformats.org/package/2006/metadata/core-properties\" \
xmlns:dc=\"http://purl.org/dc/elements/1.1/\" \
xmlns:dcterms=\"http://purl.org/dc/terms/\" \
xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\">\
<dc:title>{title}</dc:title>\
<dc:creator>行波故障测距数据管理平台</dc:creator>\
<cp:lastModifiedBy>行波故障测距数据管理平台</cp:lastModifiedBy>\
<dcterms:created xsi:type=\"dcterms:W3CDTF\">{stamp}</dcterms:created>\
<dcterms:modified xsi:type=\"dcterms:W3CDTF\">{stamp}</dcterms:modified>\
</cp:coreProperties>",
        title = escape_xml(&report.title),
        stamp = escape_xml(&report.generated_at),
    )
}

/// 标准 CRC-32（IEEE 802.3，DOCX/ZIP 用的就是它）。
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for byte in data {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn dos_timestamp(generated_at: &str) -> (u16, u16) {
    // DOCX 的时间戳只是「文件修改时间」，取不到合法值就用固定值，保证产物可复现。
    // `generated_at` 是 RFC 3339 形式（如 2026-10-20T03:15:00+08:00），这里只粗取年月日时分。
    let year = generated_at
        .get(0..4)
        .and_then(|text| text.parse::<u16>().ok())
        .filter(|year| *year >= 1980)
        .unwrap_or(2026);
    let month = generated_at
        .get(5..7)
        .and_then(|text| text.parse::<u16>().ok())
        .filter(|value| (1..=12).contains(value))
        .unwrap_or(1);
    let day = generated_at
        .get(8..10)
        .and_then(|text| text.parse::<u16>().ok())
        .filter(|value| (1..=28).contains(value))
        .unwrap_or(1);
    let hour = generated_at
        .get(11..13)
        .and_then(|text| text.parse::<u16>().ok())
        .filter(|value| *value < 24)
        .unwrap_or(0);
    let minute = generated_at
        .get(14..16)
        .and_then(|text| text.parse::<u16>().ok())
        .filter(|value| *value < 60)
        .unwrap_or(0);
    let date = ((year - 1980) << 9) | (month << 5) | day;
    let time = (hour << 11) | (minute << 5);
    (date, time)
}

fn write_u16<W: Write>(writer: &mut W, value: u16) -> std::io::Result<()> {
    writer.write_all(&value.to_le_bytes())
}

fn write_u32<W: Write>(writer: &mut W, value: u32) -> std::io::Result<()> {
    writer.write_all(&value.to_le_bytes())
}

/// 把若干条目写成 stored（不压缩）ZIP。条目顺序即参数顺序，不做排序。
pub fn zip_stored(
    entries: &[(&str, Vec<u8>)],
    generated_at: &str,
) -> Result<Vec<u8>, std::io::Error> {
    let (date, time) = dos_timestamp(generated_at);
    let mut out: Vec<u8> = Vec::new();
    let mut central: Vec<u8> = Vec::new();
    for (name, data) in entries {
        if name.is_empty() || name.len() > u16::MAX as usize || data.len() > u32::MAX as usize {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "ZIP 条目名或内容超长",
            ));
        }
        let offset = out.len() as u32;
        let crc = crc32(data);
        // 本地文件头
        write_u32(&mut out, 0x0403_4B50)?;
        write_u16(&mut out, 20)?;
        write_u16(&mut out, 0x0800)?; // UTF-8 名字标志
        write_u16(&mut out, 0)?; // stored
        write_u16(&mut out, time)?;
        write_u16(&mut out, date)?;
        write_u32(&mut out, crc)?;
        write_u32(&mut out, data.len() as u32)?;
        write_u32(&mut out, data.len() as u32)?;
        write_u16(&mut out, name.len() as u16)?;
        write_u16(&mut out, 0)?; // extra
        out.write_all(name.as_bytes())?;
        out.write_all(data)?;

        // 中央目录条目
        write_u32(&mut central, 0x0201_4B50)?;
        write_u16(&mut central, 20)?; // 生成系统版本
        write_u16(&mut central, 20)?;
        write_u16(&mut central, 0x0800)?;
        write_u16(&mut central, 0)?;
        write_u16(&mut central, time)?;
        write_u16(&mut central, date)?;
        write_u32(&mut central, crc)?;
        write_u32(&mut central, data.len() as u32)?;
        write_u32(&mut central, data.len() as u32)?;
        write_u16(&mut central, name.len() as u16)?;
        write_u16(&mut central, 0)?; // extra
        write_u16(&mut central, 0)?; // 注释
        write_u16(&mut central, 0)?; // 起始磁盘
        write_u16(&mut central, 0)?; // 内部属性
        write_u32(&mut central, 0)?; // 外部属性
        write_u32(&mut central, offset)?;
        central.write_all(name.as_bytes())?;
    }
    let central_offset = out.len() as u32;
    let central_size = central.len() as u32;
    out.write_all(&central)?;
    // 中央目录结束记录
    write_u32(&mut out, 0x0605_4B50)?;
    write_u16(&mut out, 0)?;
    write_u16(&mut out, 0)?;
    write_u16(&mut out, entries.len() as u16)?;
    write_u16(&mut out, entries.len() as u16)?;
    write_u32(&mut out, central_size)?;
    write_u32(&mut out, central_offset)?;
    write_u16(&mut out, 0)?;
    Ok(out)
}

/// 渲染整份报表为 DOCX 字节。
pub fn build_report_docx(report: &DocxReport) -> Result<Vec<u8>, std::io::Error> {
    let entries = vec![
        ("[Content_Types].xml", content_types_xml().into_bytes()),
        ("_rels/.rels", package_rels_xml().into_bytes()),
        ("word/document.xml", document_xml(report).into_bytes()),
        ("word/styles.xml", styles_xml().into_bytes()),
        ("word/_rels/document.xml.rels", document_rels_xml().into_bytes()),
        ("docProps/core.xml", core_props_xml(report).into_bytes()),
    ];
    zip_stored(&entries, &report.generated_at)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_report() -> DocxReport {
        DocxReport {
            title: "行波故障测距报表".to_string(),
            subtitle: "统计报表与导出".to_string(),
            generated_at: "2026-10-20T03:15:00+08:00".to_string(),
            window_text: "统计时间窗：全部历史（不填起止时间表示全部）".to_string(),
            sections: vec![
                DocxSection {
                    heading: "一、故障统计".to_string(),
                    paragraphs: vec!["共 2 条故障；按线路聚合前 20 条。".to_string()],
                    table: Some(DocxTable {
                        columns: vec![
                            DocxColumn { title: "线路", weight: 3 },
                            DocxColumn { title: "次数", weight: 1 },
                        ],
                        rows: vec![
                            vec!["甲线 <甲>&".to_string(), "1".to_string()],
                            vec!["乙线".to_string(), "1".to_string()],
                        ],
                    }),
                },
                DocxSection {
                    heading: "二、告警统计".to_string(),
                    paragraphs: vec!["一级 0 · 未结案 0".to_string()],
                    table: None,
                },
            ],
            caliber: vec![REPORT_DOCX_CALIBER.to_string()],
        }
    }

    fn list_entries(bytes: &[u8]) -> Vec<String> {
        // 从中央目录读条目名，顺带校验 EOCD 里的条目数与偏移。
        let eocd = bytes.len() - 22;
        assert_eq!(&bytes[eocd..eocd + 4], b"PK\x05\x06", "缺少 EOCD");
        let total = u16::from_le_bytes([bytes[eocd + 10], bytes[eocd + 11]]) as usize;
        let cd_offset = u32::from_le_bytes([
            bytes[eocd + 16],
            bytes[eocd + 17],
            bytes[eocd + 18],
            bytes[eocd + 19],
        ]) as usize;
        let mut names = Vec::new();
        let mut cursor = cd_offset;
        for _ in 0..total {
            assert_eq!(&bytes[cursor..cursor + 4], b"PK\x01\x02", "中央目录签名不对");
            let name_len = u16::from_le_bytes([bytes[cursor + 28], bytes[cursor + 29]]) as usize;
            let extra_len = u16::from_le_bytes([bytes[cursor + 30], bytes[cursor + 31]]) as usize;
            let comment_len = u16::from_le_bytes([bytes[cursor + 32], bytes[cursor + 33]]) as usize;
            let start = cursor + 46;
            names.push(String::from_utf8(bytes[start..start + name_len].to_vec()).unwrap());
            cursor = start + name_len + extra_len + comment_len;
        }
        names
    }

    #[test]
    fn crc32_按标准多项式计算() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0);
    }

    #[test]
    fn docx包含六件套且顺序稳定() {
        let bytes = build_report_docx(&sample_report()).unwrap();
        assert_eq!(&bytes[0..4], b"PK\x03\x04");
        let names = list_entries(&bytes);
        assert_eq!(
            names,
            vec![
                "[Content_Types].xml",
                "_rels/.rels",
                "word/document.xml",
                "word/styles.xml",
                "word/_rels/document.xml.rels",
                "docProps/core.xml",
            ]
        );
    }

    #[test]
    fn 正文包含标题章节与表格文本并做了xml转义() {
        let bytes = build_report_docx(&sample_report()).unwrap();
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("行波故障测距报表"));
        assert!(text.contains("一、故障统计"));
        assert!(text.contains("二、告警统计"));
        assert!(text.contains("甲线 &lt;甲&gt;&amp;"), "尖括号与与号必须转义");
        assert!(!text.contains("<甲>"), "未转义文本不应直接出现");
        assert!(text.contains("口径与边界"));
    }

    /// 按条目名从本地头读出内容；stored 方式下数据紧随头部，无需解压。
    fn read_entry(bytes: &[u8], name: &str) -> Vec<u8> {
        let mut cursor = 0usize;
        loop {
            assert_eq!(&bytes[cursor..cursor + 4], b"PK\x03\x04", "本地头签名不对");
            let size = u32::from_le_bytes([
                bytes[cursor + 18],
                bytes[cursor + 19],
                bytes[cursor + 20],
                bytes[cursor + 21],
            ]) as usize;
            let name_len = u16::from_le_bytes([bytes[cursor + 26], bytes[cursor + 27]]) as usize;
            let extra_len = u16::from_le_bytes([bytes[cursor + 28], bytes[cursor + 29]]) as usize;
            let start = cursor + 30;
            let entry_name = String::from_utf8(bytes[start..start + name_len].to_vec()).unwrap();
            let data_start = start + name_len + extra_len;
            if entry_name == name {
                return bytes[data_start..data_start + size].to_vec();
            }
            cursor = data_start + size;
        }
    }

    #[test]
    fn 控制字符被替换为空格() {
        assert_eq!(escape_xml("标题\u{0}带控制符"), "标题 带控制符");
        assert_eq!(escape_xml("保留\t制表与\n换行"), "保留\t制表与\n换行");

        let report = DocxReport {
            title: "标题\u{0}带控制符".to_string(),
            subtitle: String::new(),
            generated_at: "2026-10-20T03:15:00+08:00".to_string(),
            window_text: String::new(),
            sections: Vec::new(),
            caliber: Vec::new(),
        };
        let bytes = build_report_docx(&report).unwrap();
        let document = read_entry(&bytes, "word/document.xml");
        let text = String::from_utf8(document).unwrap();
        assert!(text.contains("标题 带控制符"));
        assert!(!text.contains('\u{0}'), "正文里不应残留控制字符");
    }

    #[test]
    fn 条目内容与crc和本地头一致() {
        let entries = vec![("a.txt", b"hello".to_vec())];
        let bytes = zip_stored(&entries, "2026-10-20T03:15:00+08:00").unwrap();
        // 本地头：签名 4 + 26 固定字节 + 名 5 + 数据 5
        assert_eq!(&bytes[0..4], b"PK\x03\x04");
        let crc = u32::from_le_bytes([bytes[14], bytes[15], bytes[16], bytes[17]]);
        assert_eq!(crc, crc32(b"hello"));
        let name_len = u16::from_le_bytes([bytes[26], bytes[27]]) as usize;
        assert_eq!(name_len, 5);
        assert_eq!(&bytes[30..35], b"a.txt");
        assert_eq!(&bytes[35..40], b"hello");
    }

    #[test]
    fn 生成时间不合法时回落到固定dos时间戳() {
        let (date, time) = dos_timestamp("not-a-time");
        assert_eq!(date, ((2026 - 1980) << 9) | (1 << 5) | 1);
        assert_eq!(time, 0);
    }
}
