//! 服务端 PDF 报表渲染。
//!
//! 约束与取舍（与 `report_docx.rs` 同一思路：不引第三方渲染库）：
//!
//! - PDF 1.7 结构手写：目录 / 页 / 内容流 / 字体全部自己拼，只用 `flate2` 做流压缩；
//! - 中文靠**嵌入本机操作系统已有的 TrueType 字体**（默认 Windows 自带的黑体等），
//!   字体文件不随程序分发，随包的只有「去哪找字体」的路径列表；
//! - 找不到字体时导出接口明确报 422 `pdf_font_unavailable`，不生成没有中文的假 PDF；
//! - 字体必须是单字体 TrueType（`glyf` 轮廓）。`.ttc` 字体集合与 CFF 轮廓（`OTTO`）直接拒绝并说明原因，
//!   因为嵌入 TTC 面与 CFF 都需要额外实现，做不到就不做。
//!
//! 嵌入的是**裁剪过的字体**：只保留这份报表真正用到的字形轮廓，其余字形在 `loca` 里标成零长度。
//! 这种子集化不改字形号——`cmap`、`hmtx`、`maxp` 原样保留，所以 PDF 的 `/CIDToGIDMap /Identity`
//! 与 ToUnicode 都不用重写；代价只是字体文件里没用的轮廓仍然占着偏移空间（但不再占字流字节）。
//! 实测单份报表从约 5 MB 降到几百 KB 量级，具体数字在页面与接口说明里照实写。

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use flate2::write::ZlibEncoder;
use flate2::Compression;

use crate::report_docx::DocxReport;

/// 指定字体文件的绝对路径；不设则按 [`CANDIDATE_FONTS`] 逐个探测。
pub const PDF_FONT_ENV: &str = "FAULT_PLATFORM_PDF_FONT";

/// 探测顺序：都是 Windows 自带或常见的中文单字体 TrueType（`.ttf`）。
/// `.ttc` 字体集合刻意不列（嵌入需要选面与面内偏移，本轮不做）。
pub const CANDIDATE_FONTS: &[&str] = &[
    r"C:\Windows\Fonts\simhei.ttf",
    r"C:\Windows\Fonts\simfang.ttf",
    r"C:\Windows\Fonts\simkai.ttf",
    r"C:\Windows\Fonts\SIMYOU.TTF",
    r"C:\Windows\Fonts\STSONG.TTF",
    r"C:\Windows\Fonts\Deng.ttf",
    r"/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc",
];

const PAGE_WIDTH: f32 = 595.0;
const PAGE_HEIGHT: f32 = 842.0;
const MARGIN: f32 = 48.0;
const LINE_GAP: f32 = 4.0;

/// 字体不可用的原因；`reason()` 给运维与页面看的中文说明。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FontError {
    /// 既没有 `FAULT_PLATFORM_PDF_FONT`，候选路径也都不存在。
    NotFound { tried: Vec<String> },
    /// 路径存在但读不出来。
    Unreadable { path: String, detail: String },
    /// 文件太短，不是 sfnt 容器。
    TooShort,
    /// `ttcf`：字体集合，本轮不支持。
    Collection,
    /// `OTTO`：CFF 轮廓，本轮只认 `glyf`。
    CffOutlines,
    /// 缺少必需表。
    MissingTable { table: &'static str },
    /// `cmap` 里没有可用的 Unicode 子表。
    NoUsableCmap,
    /// 表结构越界或字段非法。
    Malformed { detail: String },
}

impl FontError {
    /// 给页面/运维看的中文原因，不含内网路径以外的敏感信息。
    pub fn reason(&self) -> String {
        match self {
            FontError::NotFound { tried } => format!(
                "服务端没有可用中文字体：请把 TrueType 单字体文件路径写进环境变量 {PDF_FONT_ENV}，\
                 或安装到默认探测路径之一（{}）；PDF 不做无字体降级，宁可报错也不出乱码文件",
                tried.join("、")
            ),
            FontError::Unreadable { path, detail } => {
                format!("字体文件读不出来：{path}（{detail}）")
            }
            FontError::TooShort => "字体文件过短，不是 TrueType/OpenType 容器".to_string(),
            FontError::Collection => {
                "字体文件是 .ttc 字体集合，本轮只支持单字体 .ttf；请用 fonttools 拆出单个字体或改用 simhei.ttf".to_string()
            }
            FontError::CffOutlines => {
                "字体文件是 CFF 轮廓（OTTO），本轮只支持 glyf 轮廓的 TrueType 字体".to_string()
            }
            FontError::MissingTable { table } => {
                format!("字体文件缺少必需表 {table}，无法嵌入 PDF")
            }
            FontError::NoUsableCmap => "字体没有 Unicode cmap 子表（format 4/12），无法做字符映射".to_string(),
            FontError::Malformed { detail } => format!("字体表结构非法：{detail}"),
        }
    }
}

/// 字体可用性摘要，给 `/api/v1/health` 与页面用。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PdfFontAvailability {
    pub available: bool,
    pub path: Option<String>,
    pub reason: Option<String>,
}

fn read_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    let slice = bytes.get(offset..offset + 2)?;
    Some(u16::from_be_bytes([slice[0], slice[1]]))
}

fn read_i16(bytes: &[u8], offset: usize) -> Option<i16> {
    read_u16(bytes, offset).map(|value| value as i16)
}

fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice = bytes.get(offset..offset + 4)?;
    Some(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

/// 单个 TrueType 字体 + 解析出来的排版必需字段。
#[derive(Debug)]
pub struct TrueTypeFont {
    bytes: Vec<u8>,
    units_per_em: u16,
    num_glyphs: u16,
    ascent: i16,
    descent: i16,
    bbox: (i16, i16, i16, i16),
    /// 每个字形的水平步进（字体单位）。
    advances: Vec<u16>,
    /// cmap 子表在文件里的偏移与格式。
    cmap_offset: usize,
    cmap_format: u16,
    /// 表目录：标签 → (偏移, 长度)；子集化要按标签找 `glyf` / `loca`。
    tables: BTreeMap<[u8; 4], (usize, usize)>,
    /// `head.indexToLocFormat`：0=short（偏移/2），1=long（原始偏移）。
    index_to_loc_format: i16,
}

impl TrueTypeFont {
    /// 解析 sfnt 容器与排版必需表；不解析 `glyf` 轮廓本身（嵌入的是整份文件，用不着）。
    pub fn parse(bytes: Vec<u8>) -> Result<Self, FontError> {
        if bytes.len() < 12 {
            return Err(FontError::TooShort);
        }
        let tag = &bytes[0..4];
        if tag == b"ttcf" {
            return Err(FontError::Collection);
        }
        if tag == b"OTTO" {
            return Err(FontError::CffOutlines);
        }
        let num_tables = read_u16(&bytes, 4).ok_or(FontError::TooShort)? as usize;
        let mut tables = BTreeMap::new();
        for index in 0..num_tables {
            let record = 12 + index * 16;
            let tag_bytes = bytes
                .get(record..record + 4)
                .ok_or(FontError::TooShort)?;
            let mut key = [0u8; 4];
            key.copy_from_slice(tag_bytes);
            let offset = read_u32(&bytes, record + 8).ok_or(FontError::TooShort)? as usize;
            let length = read_u32(&bytes, record + 12).ok_or(FontError::TooShort)? as usize;
            if offset > bytes.len() || length > bytes.len() || offset + length > bytes.len() {
                return Err(FontError::Malformed {
                    detail: format!("表 {key:?} 越界"),
                });
            }
            tables.insert(key, (offset, length));
        }
        let required = |name: &[u8; 4], table: &'static str| -> Result<(usize, usize), FontError> {
            tables
                .get(name)
                .copied()
                .ok_or(FontError::MissingTable { table })
        };
        for (name, table) in [
            (b"glyf", "glyf"),
            (b"loca", "loca"),
            (b"head", "head"),
            (b"hhea", "hhea"),
            (b"hmtx", "hmtx"),
            (b"maxp", "maxp"),
            (b"cmap", "cmap"),
        ] {
            required(name, table)?;
        }
        if tables.contains_key(b"CFF ") || tables.contains_key(b"CFF2") {
            return Err(FontError::CffOutlines);
        }

        let (head_offset, _) = tables[b"head"];
        let units_per_em = read_u16(&bytes, head_offset + 18).ok_or(FontError::Malformed {
            detail: "head.unitsPerEm 读不出来".to_string(),
        })?;
        if units_per_em == 0 {
            return Err(FontError::Malformed {
                detail: "head.unitsPerEm 为 0".to_string(),
            });
        }
        let bbox = (
            read_i16(&bytes, head_offset + 36).unwrap_or(0),
            read_i16(&bytes, head_offset + 38).unwrap_or(0),
            read_i16(&bytes, head_offset + 40).unwrap_or(0),
            read_i16(&bytes, head_offset + 42).unwrap_or(0),
        );

        let (maxp_offset, _) = tables[b"maxp"];
        let num_glyphs = read_u16(&bytes, maxp_offset + 4).ok_or(FontError::Malformed {
            detail: "maxp.numGlyphs 读不出来".to_string(),
        })?;
        if num_glyphs == 0 {
            return Err(FontError::Malformed {
                detail: "maxp.numGlyphs 为 0".to_string(),
            });
        }

        let (hhea_offset, _) = tables[b"hhea"];
        let ascent = read_i16(&bytes, hhea_offset + 4).unwrap_or(0);
        let descent = read_i16(&bytes, hhea_offset + 6).unwrap_or(0);
        let num_h_metrics = read_u16(&bytes, hhea_offset + 34).unwrap_or(0);
        if num_h_metrics == 0 || num_h_metrics > num_glyphs {
            return Err(FontError::Malformed {
                detail: format!("hhea.numberOfHMetrics={num_h_metrics} 与 numGlyphs={num_glyphs} 不匹配"),
            });
        }

        let (hmtx_offset, hmtx_len) = tables[b"hmtx"];
        let mut advances = Vec::with_capacity(num_glyphs as usize);
        let mut last = 0u16;
        for glyph in 0..num_glyphs {
            if glyph < num_h_metrics {
                let index = hmtx_offset + glyph as usize * 4;
                if index + 2 > hmtx_offset + hmtx_len {
                    return Err(FontError::Malformed {
                        detail: "hmtx 越界".to_string(),
                    });
                }
                last = read_u16(&bytes, index).unwrap_or(0);
            }
            advances.push(last);
        }

        let (cmap_table_offset, cmap_len) = tables[b"cmap"];
        let (cmap_offset, cmap_format) =
            select_cmap(&bytes, cmap_table_offset, cmap_len).ok_or(FontError::NoUsableCmap)?;

        let index_to_loc_format = read_i16(&bytes, head_offset + 50).unwrap_or(0);
        if index_to_loc_format != 0 && index_to_loc_format != 1 {
            return Err(FontError::Malformed {
                detail: format!("head.indexToLocFormat={index_to_loc_format} 不是 0/1"),
            });
        }

        Ok(TrueTypeFont {
            bytes,
            units_per_em,
            num_glyphs,
            ascent,
            descent,
            bbox,
            advances,
            cmap_offset,
            cmap_format,
            tables,
            index_to_loc_format,
        })
    }

    /// 字符 → 字形号；字体里没有的字符返回 `None`（调用方要替换成占位符，不能静默画空格）。
    pub fn glyph(&self, ch: char) -> Option<u16> {
        let code = ch as u32;
        let glyph = match self.cmap_format {
            4 => self.glyph_from_cmap_format4(code),
            12 => self.glyph_from_cmap_format12(code),
            _ => None,
        }?;
        if glyph < self.num_glyphs {
            Some(glyph)
        } else {
            None
        }
    }

    fn glyph_from_cmap_format4(&self, code: u32) -> Option<u16> {
        if code > 0xFFFF {
            return None;
        }
        let code = code as u16;
        let base = self.cmap_offset;
        let seg_count_x2 = read_u16(&self.bytes, base + 6)?;
        let seg_count = seg_count_x2 / 2;
        let end_offset = base + 14;
        let start_offset = end_offset + seg_count_x2 as usize + 2;
        let delta_offset = start_offset + seg_count_x2 as usize;
        let range_offset = delta_offset + seg_count_x2 as usize;
        for segment in 0..seg_count {
            let end = read_u16(&self.bytes, end_offset + segment as usize * 2)?;
            if code > end {
                continue;
            }
            let start = read_u16(&self.bytes, start_offset + segment as usize * 2)?;
            if code < start {
                return None;
            }
            let delta = read_i16(&self.bytes, delta_offset + segment as usize * 2)?;
            let range = read_u16(&self.bytes, range_offset + segment as usize * 2)?;
            if range == 0 {
                return Some(code.wrapping_add(delta as u16));
            }
            let glyph_offset = range_offset
                + segment as usize * 2
                + range as usize
                + (code - start) as usize * 2;
            let glyph = read_u16(&self.bytes, glyph_offset)?;
            if glyph == 0 {
                return None;
            }
            return Some(glyph.wrapping_add(delta as u16));
        }
        None
    }

    fn glyph_from_cmap_format12(&self, code: u32) -> Option<u16> {
        let base = self.cmap_offset;
        let groups = read_u32(&self.bytes, base + 12)?;
        let mut low = 0u32;
        let mut high = groups;
        while low < high {
            let middle = (low + high) / 2;
            let record = base + 16 + middle as usize * 12;
            let start = read_u32(&self.bytes, record)?;
            let end = read_u32(&self.bytes, record + 4)?;
            if code < start {
                high = middle;
            } else if code > end {
                low = middle + 1;
            } else {
                let start_glyph = read_u32(&self.bytes, record + 8)?;
                let glyph = start_glyph + (code - start);
                return u16::try_from(glyph).ok();
            }
        }
        None
    }

    /// 以 1000 单位/em 的字体单位表示的字符宽度；缺字按 1000 走（等宽兜底，不影响截断判断）。
    pub fn advance_1000(&self, ch: char) -> u16 {
        let Some(glyph) = self.glyph(ch) else {
            return 1000;
        };
        let raw = *self.advances.get(glyph as usize).unwrap_or(&1000) as u32;
        let scaled = raw * 1000 / self.units_per_em.max(1) as u32;
        u16::try_from(scaled).unwrap_or(1000)
    }

    /// 文本在给定字号下的宽度（PDF 单位，即 1/72 英寸）。
    pub fn text_width(&self, text: &str, size: f32) -> f32 {
        let total: u32 = text.chars().map(|ch| self.advance_1000(ch) as u32).sum();
        total as f32 * size / 1000.0
    }

    /// 原始字体字节（只在测试里用：子集化之后嵌入的是裁剪过的版本）。
    #[cfg(test)]
    fn font_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// `loca` 表解析成 numGlyphs+1 个 glyf 内偏移（字节）。
    fn loca_offsets(&self) -> Option<Vec<u32>> {
        let (offset, length) = *self.tables.get(b"loca")?;
        let count = self.num_glyphs as usize + 1;
        let long = self.index_to_loc_format != 0;
        let needed = if long { count * 4 } else { count * 2 };
        if length < needed {
            return None;
        }
        let mut out = Vec::with_capacity(count);
        for index in 0..count {
            let value = if long {
                read_u32(&self.bytes, offset + index * 4)?
            } else {
                read_u16(&self.bytes, offset + index * 2)? as u32 * 2
            };
            out.push(value);
        }
        Some(out)
    }

    /// 复合字形（`numberOfContours < 0`）引用的部件字形号。
    fn composite_components(&self, glyph: u16, loca: &[u32]) -> Vec<u16> {
        let mut out = Vec::new();
        let (glyf_offset, glyf_len) = match self.tables.get(b"glyf") {
            Some(value) => *value,
            None => return out,
        };
        if glyph as usize + 1 >= loca.len() {
            return out;
        }
        let start = glyf_offset + loca[glyph as usize] as usize;
        let end = (glyf_offset + loca[glyph as usize + 1] as usize).min(glyf_offset + glyf_len);
        if end < start + 10 {
            return out;
        }
        let contours = read_i16(&self.bytes, start).unwrap_or(0);
        if contours >= 0 {
            return out;
        }
        let mut cursor = start + 10;
        while let Some(flags) = read_u16(&self.bytes, cursor) {
            let Some(component) = read_u16(&self.bytes, cursor + 2) else {
                break;
            };
            out.push(component);
            cursor += 4;
            // ARG_1_AND_2_ARE_WORDS=0x0001；WE_HAVE_A_SCALE=0x0008；X_AND_Y_SCALE=0x0040；TWO_BY_TWO=0x0080
            cursor += if flags & 0x0001 != 0 { 4 } else { 2 };
            if flags & 0x0008 != 0 {
                cursor += 2;
            } else if flags & 0x0040 != 0 {
                cursor += 4;
            } else if flags & 0x0080 != 0 {
                cursor += 8;
            }
            if flags & 0x0020 == 0 || cursor + 4 > end {
                break;
            }
        }
        out
    }

    /// 裁剪字体：只保留 `used` 里（含复合字形依赖与 `.notdef`）字形的轮廓。
    ///
    /// 只动 `glyf` 与 `loca`，字形号不变；没用到的字形在 `loca` 里是等值偏移（= 空字形，
    /// TrueType 允许），因此 `cmap`/`hmtx`/`maxp`/PDF 侧的 CID 映射都不用改。
    /// 任何前提不满足（缺表、short `loca` 装不下、长度异常）都原样返回整份字体：
    /// 宁可 PDF 大一点，也不能吐出一份渲染器读不懂的字体。
    pub fn subset(&self, used: &BTreeSet<u16>) -> Vec<u8> {
        let fallback = || self.bytes.clone();
        let loca = match self.loca_offsets() {
            Some(value) => value,
            None => return fallback(),
        };
        let (glyf_offset, glyf_len) = match self.tables.get(b"glyf") {
            Some(value) => *value,
            None => return fallback(),
        };
        let (_, loca_len) = match self.tables.get(b"loca") {
            Some(value) => *value,
            None => return fallback(),
        };
        let long = self.index_to_loc_format != 0;
        let loca_entry = if long { 4 } else { 2 };
        if loca_len < (self.num_glyphs as usize + 1) * loca_entry {
            return fallback();
        }

        // 1) 展开复合字形依赖（字体里用到的字形可能由其它字形拼出来）。
        let mut keep: BTreeSet<u16> = BTreeSet::new();
        keep.insert(0); // .notdef 总要留着
        for glyph in used {
            if (*glyph as usize) < self.num_glyphs as usize {
                keep.insert(*glyph);
            }
        }
        let mut frontier: Vec<u16> = keep.iter().copied().collect();
        while let Some(glyph) = frontier.pop() {
            for component in self.composite_components(glyph, &loca) {
                if (component as usize) < self.num_glyphs as usize && keep.insert(component) {
                    frontier.push(component);
                }
            }
        }

        // 2) 按字形号顺序重排 glyf，只拷保留字形的轮廓（每段补到偶数字节）。
        let mut new_glyf: Vec<u8> = Vec::new();
        let mut new_loca: Vec<u32> = Vec::with_capacity(self.num_glyphs as usize + 1);
        for glyph in 0..self.num_glyphs as usize {
            let start = loca[glyph] as usize;
            let end = loca[glyph + 1] as usize;
            new_loca.push(new_glyf.len() as u32);
            if keep.contains(&(glyph as u16)) && end > start && start < glyf_len && end <= glyf_len {
                new_glyf.extend_from_slice(&self.bytes[glyf_offset + start..glyf_offset + end]);
                if new_glyf.len() % 2 != 0 {
                    new_glyf.push(0);
                }
            }
        }
        new_loca.push(new_glyf.len() as u32);
        if new_glyf.len() > glyf_len {
            return fallback();
        }
        // short loca 存的是「偏移/2」，且最大 0x1FFFE；装不下就退回整份字体。
        if !long {
            for value in &new_loca {
                if value % 2 != 0 || *value > 0x1_FFFE {
                    return fallback();
                }
            }
        }

        // 3) 重建整份 sfnt：`glyf` 换成裁剪后的轮廓、`loca` 换成新偏移，其余表原样搬运。
        //    不能只在原文件里改前缀——那样没用到的轮廓还留在文件里，PDF 一样大。
        let mut new_loca_bytes: Vec<u8> = Vec::with_capacity(new_loca.len() * if long { 4 } else { 2 });
        for value in &new_loca {
            if long {
                new_loca_bytes.extend_from_slice(&value.to_be_bytes());
            } else {
                new_loca_bytes.extend_from_slice(&((value / 2) as u16).to_be_bytes());
            }
        }
        let mut overrides: BTreeMap<[u8; 4], Vec<u8>> = BTreeMap::new();
        overrides.insert(*b"glyf", new_glyf);
        // loca 表可能带尾部填充，重建时按新偏移精确给长度。
        overrides.insert(*b"loca", new_loca_bytes);
        match self.rebuild_sfnt(&overrides) {
            Some(bytes) => bytes,
            None => fallback(),
        }
    }

    /// 用给定的表内容重建 sfnt（表目录重新排偏移，数据补 4 字节对齐；校验和写 0）。
    fn rebuild_sfnt(&self, overrides: &BTreeMap<[u8; 4], Vec<u8>>) -> Option<Vec<u8>> {
        let mut tags: Vec<[u8; 4]> = self.tables.keys().copied().collect();
        tags.sort();
        let count = tags.len();
        if count > u16::MAX as usize {
            return None;
        }
        let mut search_range: u16 = 16;
        let mut entry_selector: u16 = 0;
        while (search_range as usize) * 2 <= count * 16 {
            search_range *= 2;
            entry_selector += 1;
        }
        let range_shift = (count as u16) * 16 - search_range;

        let directory_size = 12 + count * 16;
        let mut offsets: Vec<(usize, usize)> = Vec::with_capacity(count);
        let mut cursor = directory_size;
        for tag in &tags {
            let data = match overrides.get(tag) {
                Some(data) => data.clone(),
                None => {
                    let (offset, length) = *self.tables.get(tag)?;
                    self.bytes.get(offset..offset + length)?.to_vec()
                }
            };
            let length = data.len();
            offsets.push((cursor, length));
            data.len(); // 长度单独记着，下面按 4 字节对齐推进
            cursor += length;
            if cursor % 4 != 0 {
                cursor += 4 - cursor % 4;
            }
            if cursor > u32::MAX as usize {
                return None;
            }
        }

        let mut out: Vec<u8> = Vec::with_capacity(cursor);
        out.extend_from_slice(&self.bytes[0..4]); // sfntVersion 原样
        out.extend_from_slice(&(count as u16).to_be_bytes());
        out.extend_from_slice(&search_range.to_be_bytes());
        out.extend_from_slice(&entry_selector.to_be_bytes());
        out.extend_from_slice(&range_shift.to_be_bytes());
        for (tag, (offset, length)) in tags.iter().zip(offsets.iter()) {
            out.extend_from_slice(tag);
            out.extend_from_slice(&0u32.to_be_bytes()); // checkSum 由校验器可选，写 0
            out.extend_from_slice(&(*offset as u32).to_be_bytes());
            out.extend_from_slice(&(*length as u32).to_be_bytes());
        }
        for (tag, (offset, length)) in tags.iter().zip(offsets.iter()) {
            debug_assert_eq!(out.len(), *offset, "表 {tag:?} 偏移与规划不一致");
            let data = match overrides.get(tag) {
                Some(data) => data.clone(),
                None => {
                    let (source_offset, _) = *self.tables.get(tag)?;
                    self.bytes.get(source_offset..source_offset + length)?.to_vec()
                }
            };
            out.extend_from_slice(&data);
            while out.len() % 4 != 0 {
                out.push(0);
            }
        }
        Some(out)
    }

    fn scaled(&self, value: i16) -> i16 {
        let scaled = value as i32 * 1000 / self.units_per_em.max(1) as i32;
        scaled.clamp(i16::MIN as i32, i16::MAX as i32) as i16
    }
}

fn select_cmap(bytes: &[u8], table_offset: usize, table_len: usize) -> Option<(usize, u16)> {
    let count = read_u16(bytes, table_offset + 2)? as usize;
    let mut best: Option<(u32, usize, u16)> = None;
    for index in 0..count {
        let record = table_offset + 4 + index * 8;
        if record + 8 > table_offset + table_len {
            break;
        }
        let platform = read_u16(bytes, record)?;
        let encoding = read_u16(bytes, record + 2)?;
        let subtable_relative = read_u32(bytes, record + 4)? as usize;
        if subtable_relative >= table_len {
            continue;
        }
        let subtable = table_offset + subtable_relative;
        let format = read_u16(bytes, subtable)?;
        // 优先级：Windows Unicode 全量(3/10) > Windows BMP(3/1) > Unicode BMP(0/x)。
        let rank = match (platform, encoding, format) {
            (3, 10, 12) => 40,
            (0, _, 12) => 30,
            (3, 1, 4) => 20,
            (0, _, 4) => 10,
            _ => continue,
        };
        if best.map(|(current, _, _)| rank > current).unwrap_or(true) {
            best = Some((rank, subtable, format));
        }
    }
    best.map(|(_, offset, format)| (offset, format))
}

/// 已加载的字体文件（带路径，便于健康检查与日志说明来源）。
pub struct PdfFont {
    pub path: PathBuf,
    pub font: TrueTypeFont,
}

impl PdfFont {
    /// 显式路径加载。
    pub fn load_from_path(path: &Path) -> Result<Self, FontError> {
        let bytes = std::fs::read(path).map_err(|error| FontError::Unreadable {
            path: path.display().to_string(),
            detail: error.to_string(),
        })?;
        let font = TrueTypeFont::parse(bytes)?;
        Ok(PdfFont {
            path: path.to_path_buf(),
            font,
        })
    }

    /// 先看环境变量，再按候选路径探测。
    pub fn discover() -> Result<Self, FontError> {
        if let Ok(configured) = std::env::var(PDF_FONT_ENV) {
            let trimmed = configured.trim();
            if !trimmed.is_empty() {
                return Self::load_from_path(Path::new(trimmed));
            }
        }
        let mut tried = Vec::new();
        let mut last_error: Option<FontError> = None;
        for candidate in CANDIDATE_FONTS {
            let path = Path::new(candidate);
            if !path.is_file() {
                tried.push(candidate.to_string());
                continue;
            }
            match Self::load_from_path(path) {
                Ok(font) => return Ok(font),
                Err(error) => {
                    tried.push(candidate.to_string());
                    last_error = Some(error);
                }
            }
        }
        Err(last_error.unwrap_or(FontError::NotFound { tried }))
    }

    /// 供 `/api/v1/health` 与导出接口复用的可用性摘要（进程内只算一次）。
    pub fn availability() -> PdfFontAvailability {
        static CACHE: OnceLock<PdfFontAvailability> = OnceLock::new();
        CACHE
            .get_or_init(|| match Self::discover() {
                Ok(font) => PdfFontAvailability {
                    available: true,
                    path: Some(font.path.display().to_string()),
                    reason: None,
                },
                Err(error) => PdfFontAvailability {
                    available: false,
                    path: None,
                    reason: Some(error.reason()),
                },
            })
            .clone()
    }
}

/// 排版后的页面：每页是一串绝对坐标绘制指令。
struct PagePlan {
    /// `(x, y, size, text)`
    items: Vec<(f32, f32, f32, String)>,
}

impl PagePlan {
    fn new() -> Self {
        PagePlan { items: Vec::new() }
    }
}

struct Layout<'a> {
    font: &'a TrueTypeFont,
    pages: Vec<PagePlan>,
    current: PagePlan,
    cursor_y: f32,
}

impl<'a> Layout<'a> {
    fn new(font: &'a TrueTypeFont) -> Self {
        Layout {
            font,
            pages: Vec::new(),
            current: PagePlan::new(),
            cursor_y: PAGE_HEIGHT - MARGIN,
        }
    }

    fn ensure_room(&mut self, height: f32) {
        if self.cursor_y - height < MARGIN {
            let finished = std::mem::replace(&mut self.current, PagePlan::new());
            self.pages.push(finished);
            self.cursor_y = PAGE_HEIGHT - MARGIN;
        }
    }

    /// 按可用宽度把文本切成多行（中文逐字切，英文按空格优先）。
    fn wrap(&self, text: &str, size: f32, width: f32) -> Vec<String> {
        let mut lines = Vec::new();
        let mut line = String::new();
        let mut line_width = 0.0f32;
        for ch in text.chars() {
            if ch == '\n' {
                lines.push(std::mem::take(&mut line));
                line_width = 0.0;
                continue;
            }
            let char_width = self.font.text_width(&ch.to_string(), size);
            if line_width + char_width > width && !line.is_empty() {
                lines.push(std::mem::take(&mut line));
                line_width = 0.0;
            }
            line.push(ch);
            line_width += char_width;
        }
        if !line.is_empty() || lines.is_empty() {
            lines.push(line);
        }
        lines
    }

    fn push_text(&mut self, text: &str, size: f32, x: f32, gap_after: f32) {
        let width = PAGE_WIDTH - 2.0 * MARGIN;
        let lines = self.wrap(text, size, width);
        for line in lines.iter() {
            let height = size + LINE_GAP;
            self.ensure_room(height);
            let y = self.cursor_y - size;
            self.current.items.push((x, y, size, line.clone()));
            self.cursor_y -= height;
        }
        self.cursor_y -= gap_after;
    }

    fn push_rule(&mut self) {
        self.ensure_room(6.0);
        let y = self.cursor_y;
        self.current
            .items
            .push((MARGIN, y, 0.0, String::from("__RULE__")));
        self.cursor_y -= 6.0;
    }

    fn push_table(&mut self, weights: &[u16], header: &[String], rows: &[Vec<String>]) {
        let usable = PAGE_WIDTH - 2.0 * MARGIN;
        let total: u32 = weights.iter().map(|weight| *weight as u32).sum();
        let widths: Vec<f32> = weights
            .iter()
            .map(|weight| usable * *weight as f32 / total.max(1) as f32)
            .collect();
        let size = 9.0f32;
        let draw_row = |layout: &mut Layout<'a>, cells: &[String], bold: bool| {
            let mut wrapped: Vec<Vec<String>> = Vec::new();
            for (index, cell) in cells.iter().enumerate() {
                let width = widths.get(index).copied().unwrap_or(usable) - 4.0;
                wrapped.push(layout.wrap(cell, size, width.max(10.0)));
            }
            let row_lines = wrapped.iter().map(Vec::len).max().unwrap_or(1);
            let row_height = row_lines as f32 * (size + 2.0) + 2.0;
            layout.ensure_room(row_height);
            let top = layout.cursor_y;
            let mut x = MARGIN;
            for (index, lines) in wrapped.iter().enumerate() {
                for (line_index, line) in lines.iter().enumerate() {
                    let y = top - size - line_index as f32 * (size + 2.0);
                    let _ = bold;
                    layout.current.items.push((x + 3.0, y, size, line.clone()));
                }
                x += widths.get(index).copied().unwrap_or(0.0);
            }
            layout.cursor_y = top - row_height;
        };
        draw_row(self, header, true);
        self.push_rule();
        for row in rows {
            draw_row(self, row, false);
        }
        self.cursor_y -= 8.0;
    }

    fn finish(mut self) -> Vec<PagePlan> {
        let current = std::mem::replace(&mut self.current, PagePlan::new());
        if !current.items.is_empty() {
            self.pages.push(current);
        }
        if self.pages.is_empty() {
            self.pages.push(PagePlan::new());
        }
        self.pages
    }
}

fn flate(data: &[u8]) -> Vec<u8> {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::new(6));
    encoder
        .write_all(data)
        .expect("写内存缓冲不会失败");
    encoder.finish().unwrap_or_default()
}

/// 把报表模型渲染成 PDF 字节。
pub fn build_report_pdf(font: &PdfFont, report: &DocxReport) -> Result<Vec<u8>, String> {
    let face = &font.font;
    let mut layout = Layout::new(face);
    layout.push_text(&report.title, 18.0, MARGIN, 2.0);
    layout.push_text(&report.subtitle, 11.0, MARGIN, 2.0);
    layout.push_text(
        &format!("{} · {}", report.generated_at, report.window_text),
        9.5,
        MARGIN,
        6.0,
    );
    layout.push_rule();

    for section in &report.sections {
        layout.push_text(&section.heading, 13.5, MARGIN, 2.0);
        for paragraph in &section.paragraphs {
            layout.push_text(paragraph, 10.5, MARGIN, 1.0);
        }
        if let Some(table) = &section.table {
            let weights: Vec<u16> = table.columns.iter().map(|column| column.weight).collect();
            let header: Vec<String> = table
                .columns
                .iter()
                .map(|column| column.title.to_string())
                .collect();
            layout.push_table(&weights, &header, &table.rows);
        }
    }

    layout.push_rule();
    layout.push_text("口径说明", 11.5, MARGIN, 1.0);
    for line in &report.caliber {
        layout.push_text(line, 9.0, MARGIN, 0.5);
    }
    layout.push_text(
        "本 PDF 由服务端渲染；中文字体来自本机操作系统的 TrueType 字体，随包不分发字体文件。",
        9.0,
        MARGIN,
        0.0,
    );

    let pages = layout.finish();
    Ok(serialize_pdf(face, &font.path, &pages, &report.title))
}

fn serialize_pdf(
    face: &TrueTypeFont,
    font_path: &Path,
    pages: &[PagePlan],
    title: &str,
) -> Vec<u8> {
    // 收集用到的字形，建立 CID → Unicode 反查（ToUnicode 用）。
    let mut cid_to_unicode: BTreeMap<u16, char> = BTreeMap::new();
    for page in pages {
        for (_, _, _, text) in &page.items {
            if text == "__RULE__" {
                continue;
            }
            for ch in text.chars() {
                if let Some(glyph) = face.glyph(ch) {
                    cid_to_unicode.entry(glyph).or_insert(ch);
                }
            }
        }
    }
    let mut widths_entries = String::from("[");
    for cid in cid_to_unicode.keys() {
        let width = *face.advances.get(*cid as usize).unwrap_or(&1000) as u32;
        let scaled = width * 1000 / face.units_per_em.max(1) as u32;
        widths_entries.push_str(&format!("{cid} [{}] ", scaled));
    }
    widths_entries.push(']');

    let mut to_unicode = String::new();
    to_unicode.push_str(
        "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n\
         /CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n\
         /CMapName /Adobe-Identity-UCS def\n/CMapType 2 def\n\
         1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange\n",
    );
    let entries: Vec<(u16, char)> = cid_to_unicode.iter().map(|(k, v)| (*k, *v)).collect();
    for chunk in entries.chunks(100) {
        to_unicode.push_str(&format!("{} beginbfchar\n", chunk.len()));
        for (cid, ch) in chunk {
            let mut buffer = [0u16; 2];
            let encoded = ch.encode_utf16(&mut buffer);
            let unicode_hex: String = encoded.iter().map(|unit| format!("{unit:04X}")).collect();
            to_unicode.push_str(&format!("<{cid:04X}> <{unicode_hex}>\n"));
        }
        to_unicode.push_str("endbfchar\n");
    }
    to_unicode.push_str("endcmap\nCMapName currentdict /CMap defineresource pop\nend\nend\n");

    // 只嵌入用到的字形轮廓（字形号不变，cmap/hmtx 与 CID 映射都不用重写）。
    let used_glyphs: BTreeSet<u16> = cid_to_unicode.keys().copied().collect();
    let font_bytes = face.subset(&used_glyphs);
    let compressed_font = flate(&font_bytes);

    let mut objects: Vec<Vec<u8>> = Vec::new();
    // 1: Catalog, 2: Pages, 3: Type0, 4: CIDFont, 5: FontDescriptor, 6: FontFile2, 7: ToUnicode
    // 之后每页两个对象：Page 与 Contents。
    let first_page_object = 8;
    let page_objects: Vec<usize> = (0..pages.len())
        .map(|index| first_page_object + index * 2)
        .collect();
    let mut kids = String::new();
    for object in &page_objects {
        kids.push_str(&format!("{object} 0 R "));
    }

    objects.push(b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
    objects.push(
        format!(
            "<< /Type /Pages /Count {} /Kids [{}] >>",
            pages.len(),
            kids.trim_end()
        )
        .into_bytes(),
    );
    let base_font = format!(
        "FAULT{}",
        font_path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("FONT")
            .chars()
            .filter(|ch| ch.is_ascii_alphanumeric())
            .collect::<String>()
    );
    objects.push(
        format!(
            "<< /Type /Font /Subtype /Type0 /BaseFont /{base_font} /Encoding /Identity-H \
             /DescendantFonts [4 0 R] /ToUnicode 7 0 R >>"
        )
        .into_bytes(),
    );
    objects.push(
        format!(
            "<< /Type /Font /Subtype /CIDFontType2 /BaseFont /{base_font} \
             /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> \
             /FontDescriptor 5 0 R /DW 1000 /W {widths_entries} /CIDToGIDMap /Identity >>"
        )
        .into_bytes(),
    );
    let cap_height = face.scaled(face.ascent).max(0) * 7 / 10;
    objects.push(
        format!(
            "<< /Type /FontDescriptor /FontName /{base_font} /Flags 32 \
             /FontBBox [{} {} {} {}] /ItalicAngle 0 /Ascent {} /Descent {} /CapHeight {} /StemV 80 \
             /FontFile2 6 0 R >>",
            face.bbox.0,
            face.bbox.1,
            face.bbox.2,
            face.bbox.3,
            face.scaled(face.ascent),
            face.scaled(face.descent),
            cap_height
        )
        .into_bytes(),
    );
    let mut font_stream = format!(
        "<< /Length {} /Length1 {} /Filter /FlateDecode >>\nstream\n",
        compressed_font.len(),
        font_bytes.len()
    )
    .into_bytes();
    font_stream.extend_from_slice(&compressed_font);
    font_stream.extend_from_slice(b"\nendstream");
    objects.push(font_stream);
    let to_unicode_bytes = to_unicode.into_bytes();
    let mut to_unicode_stream = format!(
        "<< /Length {} >>\nstream\n",
        to_unicode_bytes.len()
    )
    .into_bytes();
    to_unicode_stream.extend_from_slice(&to_unicode_bytes);
    to_unicode_stream.extend_from_slice(b"\nendstream");
    objects.push(to_unicode_stream);

    for page in pages {
        let mut content = String::new();
        for (x, y, size, text) in &page.items {
            if text == "__RULE__" {
                content.push_str(&format!(
                    "0.78 G 0.6 w {:.2} {:.2} m {:.2} {:.2} l S\n",
                    MARGIN,
                    y,
                    PAGE_WIDTH - MARGIN,
                    y
                ));
                continue;
            }
            let mut hex = String::new();
            for ch in text.chars() {
                let glyph = face.glyph(ch).unwrap_or_else(|| face.glyph('?').unwrap_or(0));
                hex.push_str(&format!("{glyph:04X}"));
            }
            if hex.is_empty() {
                continue;
            }
            content.push_str(&format!(
                "BT 0 g /F1 {size:.2} Tf {x:.2} {y:.2} Td <{hex}> Tj ET\n"
            ));
        }
        let content_bytes = content.into_bytes();
        let compressed = flate(&content_bytes);
        let mut stream = format!(
            "<< /Length {} /Filter /FlateDecode >>\nstream\n",
            compressed.len()
        )
        .into_bytes();
        stream.extend_from_slice(&compressed);
        stream.extend_from_slice(b"\nendstream");
        objects.push(
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {PAGE_WIDTH} {PAGE_HEIGHT}] \
                 /Resources << /Font << /F1 3 0 R >> >> /Contents {} 0 R >>",
                objects.len() + 2
            )
            .into_bytes(),
        );
        objects.push(stream);
    }

    // 组装：头部 + 每个对象 + 交叉引用表 + trailer。
    let mut out: Vec<u8> = Vec::new();
    out.extend_from_slice(b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n");
    let mut offsets: Vec<usize> = Vec::with_capacity(objects.len());
    for (index, object) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", index + 1).as_bytes());
        out.extend_from_slice(object);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref_offset = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n", objects.len() + 1).as_bytes());
    out.extend_from_slice(b"0000000000 65535 f \n");
    for offset in &offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    let escaped_title = title.replace(['(', ')', '\\'], " ");
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R /Info << /Title ({escaped_title}) /Producer (FaultLocation report_pdf) >> >>\nstartxref\n{xref_offset}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn be16(value: u16) -> [u8; 2] {
        value.to_be_bytes()
    }

    fn be32(value: u32) -> [u8; 4] {
        value.to_be_bytes()
    }

    /// 4 个字形、`loca` 全为 0（空轮廓）的极小字体：0=notdef、1='A'、2='中'、3=' '。
    /// 只满足解析器与 PDF 结构测试，不用于真实渲染。
    fn synthetic_font() -> Vec<u8> {
        let mut loca = Vec::new();
        for _ in 0..5 {
            loca.extend_from_slice(&be16(0));
        }
        font_from_parts(loca, vec![0, 0])
    }

    /// 带真实轮廓的 4 字形字体，用来验子集化。
    ///
    /// `composite=false`：字形 1/2 各一段 10 字节轮廓，`glyf` 偏移 0/0/10/20。
    /// `composite=true`：字形 3 变成复合字形，引用字形 1（flags=0x0000、部件号 1）。
    fn outlined_font(composite: bool) -> Vec<u8> {
        let glyph_a: Vec<u8> = vec![0, 1, 0, 0, 0, 0, 1, 244, 2, 188];
        let glyph_zh: Vec<u8> = vec![0, 1, 0, 0, 0, 0, 3, 232, 3, 232];
        let glyph_space: Vec<u8> = if composite {
            // numberOfContours=-1、bbox 全 0、flags=0x0000（无 ARG_WORDS/无缩放）、glyphIndex=1
            vec![0xFF, 0xFF, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]
        } else {
            Vec::new()
        };
        let mut glyf: Vec<u8> = Vec::new();
        let mut offsets: Vec<u16> = vec![0];
        for data in [Vec::new(), glyph_a, glyph_zh, glyph_space] {
            glyf.extend_from_slice(&data);
            if glyf.len() % 2 != 0 {
                glyf.push(0);
            }
            offsets.push(glyf.len() as u16);
        }
        let mut loca = Vec::new();
        for offset in offsets {
            loca.extend_from_slice(&be16(offset / 2)); // short loca 存「偏移/2」
        }
        font_from_parts(loca, glyf)
    }

    /// 用给定的 `loca`/`glyf` 拼出完整 sfnt，其余表固定。
    fn font_from_parts(loca: Vec<u8>, glyf: Vec<u8>) -> Vec<u8> {
        // 各表内容
        let mut head = vec![0u8; 54];
        head[0..4].copy_from_slice(&be32(0x0001_0000));
        head[12..16].copy_from_slice(&be32(0x5F0F_3CF5));
        head[16..18].copy_from_slice(&be16(0));
        head[18..20].copy_from_slice(&be16(1000)); // unitsPerEm
        head[36..38].copy_from_slice(&be16(0));
        head[38..40].copy_from_slice(&be16(0));
        head[40..42].copy_from_slice(&be16(1000));
        head[42..44].copy_from_slice(&be16(1000));
        head[50..52].copy_from_slice(&be16(0)); // indexToLocFormat = short

        let mut hhea = vec![0u8; 36];
        hhea[0..4].copy_from_slice(&be32(0x0001_0000));
        hhea[4..6].copy_from_slice(&be16(800)); // ascent
        hhea[6..8].copy_from_slice(&be16(200)); // descent（正值表示 200/1000 下降）
        hhea[34..36].copy_from_slice(&be16(4)); // numberOfHMetrics

        let mut maxp = vec![0u8; 6];
        maxp[0..4].copy_from_slice(&be32(0x0001_0000));
        maxp[4..6].copy_from_slice(&be16(4)); // numGlyphs

        let advances = [500u16, 600, 1000, 250];
        let mut hmtx = Vec::new();
        for advance in advances {
            hmtx.extend_from_slice(&be16(advance));
            hmtx.extend_from_slice(&be16(0));
        }

        // cmap format 4：四段各覆盖一个字符（' '、'A'、'中'），末段是 0xFFFF 哨兵。
        let segs: [(u16, u16, u16); 4] = [
            (0x20, 0x20, 3u16.wrapping_sub(0x20)),
            (0x41, 0x41, 1u16.wrapping_sub(0x41)),
            (0x4E2D, 0x4E2D, 2u16.wrapping_sub(0x4E2D)),
            (0xFFFF, 0xFFFF, 1),
        ];
        let seg_count = segs.len() as u16;
        let mut sub = Vec::new();
        sub.extend_from_slice(&be16(4));
        let length_placeholder = sub.len();
        sub.extend_from_slice(&be16(0)); // length 占位
        sub.extend_from_slice(&be16(0)); // language
        sub.extend_from_slice(&be16(seg_count * 2));
        sub.extend_from_slice(&be16(0)); // searchRange
        sub.extend_from_slice(&be16(0)); // entrySelector
        sub.extend_from_slice(&be16(0)); // rangeShift
        for (_, end, _) in segs {
            sub.extend_from_slice(&be16(end));
        }
        sub.extend_from_slice(&be16(0)); // reservedPad
        for (start, _, _) in segs {
            sub.extend_from_slice(&be16(start));
        }
        for (_, _, delta) in segs {
            sub.extend_from_slice(&be16(delta));
        }
        for _ in segs {
            sub.extend_from_slice(&be16(0)); // idRangeOffset 全 0
        }
        let length = sub.len() as u16;
        sub[length_placeholder..length_placeholder + 2].copy_from_slice(&be16(length));

        let mut cmap = Vec::new();
        cmap.extend_from_slice(&be16(0));
        cmap.extend_from_slice(&be16(1));
        cmap.extend_from_slice(&be16(3));
        cmap.extend_from_slice(&be16(1));
        cmap.extend_from_slice(&be32(12)); // 子表紧跟记录之后
        cmap.extend_from_slice(&sub);

        let mut tables: Vec<(&[u8; 4], Vec<u8>)> = vec![
            (b"cmap", cmap),
            (b"glyf", glyf),
            (b"head", head),
            (b"hhea", hhea),
            (b"hmtx", hmtx),
            (b"loca", loca),
            (b"maxp", maxp),
        ];
        tables.sort_by(|left, right| left.0.cmp(right.0));

        let count = tables.len() as u16;
        let mut out: Vec<u8> = Vec::new();
        out.extend_from_slice(&be32(0x0001_0000));
        out.extend_from_slice(&be16(count));
        out.extend_from_slice(&be16(16));
        out.extend_from_slice(&be16(0));
        out.extend_from_slice(&be16(0));
        let directory_size = 12 + tables.len() * 16;
        let mut offset = directory_size;
        let mut records = Vec::new();
        for (tag, data) in &tables {
            records.push((*tag, offset, data.len()));
            offset += data.len();
            if offset % 4 != 0 {
                offset += 4 - offset % 4;
            }
        }
        for (tag, table_offset, length) in &records {
            out.extend_from_slice(*tag);
            out.extend_from_slice(&be32(0));
            out.extend_from_slice(&be32(*table_offset as u32));
            out.extend_from_slice(&be32(*length as u32));
        }
        let mut cursor = directory_size;
        for (_, data) in &tables {
            let padding = (4 - cursor % 4) % 4;
            out.extend_from_slice(&vec![0u8; padding]);
            cursor += padding;
            out.extend_from_slice(data);
            cursor += data.len();
        }
        out
    }

    fn test_font() -> PdfFont {
        PdfFont {
            path: PathBuf::from("synthetic.ttf"),
            font: TrueTypeFont::parse(synthetic_font()).expect("合成字体应能解析"),
        }
    }

    fn sample_report() -> DocxReport {
        use crate::report_docx::{DocxColumn, DocxSection, DocxTable};
        DocxReport {
            title: "行波故障测距数据统计报表".to_string(),
            subtitle: "输电线路分布式故障诊断系统".to_string(),
            generated_at: "2026-10-20T08:00:00Z".to_string(),
            window_text: "统计时间窗：全部历史".to_string(),
            sections: vec![DocxSection {
                heading: "一、总览指标".to_string(),
                paragraphs: vec!["生成时间 2026-10-20T08:00:00Z；指标按当前统计时间窗聚合。".to_string()],
                table: Some(DocxTable {
                    columns: vec![
                        DocxColumn {
                            title: "指标",
                            weight: 3,
                        },
                        DocxColumn {
                            title: "数值",
                            weight: 2,
                        },
                    ],
                    rows: vec![vec!["故障总数".to_string(), "0".to_string()]],
                }),
            }],
            caliber: vec!["统计口径说明。".to_string()],
        }
    }

    #[test]
    fn parses_synthetic_font_and_maps_characters() {
        let font = TrueTypeFont::parse(synthetic_font()).expect("应解析成功");
        assert_eq!(font.units_per_em, 1000);
        assert_eq!(font.num_glyphs, 4);
        assert_eq!(font.glyph('A'), Some(1));
        assert_eq!(font.glyph('中'), Some(2));
        assert_eq!(font.glyph(' '), Some(3));
        assert_eq!(font.glyph('Z'), None);
        assert_eq!(font.advance_1000('A'), 600);
        assert_eq!(font.advance_1000('中'), 1000);
        assert_eq!(font.advance_1000(' '), 250);
    }

    #[test]
    fn rejects_collection_and_cff_outlines() {
        let mut collection = synthetic_font();
        collection[0..4].copy_from_slice(b"ttcf");
        assert_eq!(
            TrueTypeFont::parse(collection).unwrap_err(),
            FontError::Collection
        );
        let mut cff = synthetic_font();
        cff[0..4].copy_from_slice(b"OTTO");
        assert_eq!(
            TrueTypeFont::parse(cff).unwrap_err(),
            FontError::CffOutlines
        );
    }

    #[test]
    fn rejects_missing_required_table() {
        // 把 cmap 记录改成不存在的标签，等价于缺表。
        let mut bytes = synthetic_font();
        let index = (0..bytes.len().saturating_sub(4))
            .find(|offset| &bytes[*offset..*offset + 4] == b"cmap")
            .expect("目录里应有 cmap");
        bytes[index..index + 4].copy_from_slice(b"zzzz");
        match TrueTypeFont::parse(bytes) {
            Err(FontError::MissingTable { table }) => assert_eq!(table, "cmap"),
            other => panic!("应报缺表，实际 {other:?}"),
        }
    }

    #[test]
    fn rejects_truncated_file() {
        assert_eq!(
            TrueTypeFont::parse(vec![0u8; 4]).unwrap_err(),
            FontError::TooShort
        );
    }

    #[test]
    fn pdf_has_consistent_xref_and_type0_font() {
        let font = test_font();
        let pdf = build_report_pdf(&font, &sample_report()).expect("应渲染成功");
        let text = String::from_utf8_lossy(&pdf);
        assert!(text.starts_with("%PDF-1.7"), "应带 PDF 头");
        assert!(text.contains("/Type /Catalog"));
        assert!(text.contains("/Subtype /Type0"));
        assert!(text.contains("/FontFile2 6 0 R"));
        assert!(text.contains("/CIDToGIDMap /Identity"));
        assert!(text.trim_end().ends_with("%%EOF"), "应以 %%EOF 结尾");
        // xref 的每一行偏移都必须真的指向「N 0 obj」。
        let startxref = text
            .rsplit("startxref")
            .next()
            .and_then(|tail| tail.split_whitespace().next())
            .and_then(|value| value.parse::<usize>().ok())
            .expect("应有 startxref");
        let xref = &pdf[startxref..];
        let xref_text = String::from_utf8_lossy(xref);
        let mut lines = xref_text.lines();
        assert!(lines.next().unwrap_or("").starts_with("xref"));
        let header = lines.next().unwrap_or("");
        let count: usize = header.split_whitespace().nth(1).unwrap_or("0").parse().unwrap_or(0);
        assert!(count >= 8, "至少 8 个对象，实际 {count}");
        for entry in lines.skip(1).take(count - 1) {
            let offset: usize = entry
                .split_whitespace()
                .next()
                .unwrap_or("0")
                .parse()
                .unwrap_or(0);
            let snippet = String::from_utf8_lossy(&pdf[offset..offset.saturating_add(16).min(pdf.len())]);
            assert!(
                snippet.contains(" 0 obj"),
                "xref 偏移 {offset} 没指向对象头：{snippet:?}"
            );
        }
        // ToUnicode 必须把用到的字映射回去（A / 中 都在样例标题里）。
        assert!(text.contains("<0041>") || text.contains("<4E2D>"), "ToUnicode 应包含字符映射");
    }

    #[test]
    fn paginates_long_documents() {
        use crate::report_docx::DocxSection;
        let font = test_font();
        let mut report = sample_report();
        report.sections = (0..30)
            .map(|index| DocxSection {
                heading: format!("第 {index} 节"),
                paragraphs: vec!["这是一段用于测试分页的中文文本，重复足够多次以便跨越页边界。".repeat(6)],
                table: None,
            })
            .collect();
        let pdf = build_report_pdf(&font, &report).expect("应渲染成功");
        let text = String::from_utf8_lossy(&pdf);
        let count = text.matches("/Type /Page ").count();
        assert!(count >= 2, "长文档应分页，实际 {count} 页");
    }

    #[test]
    fn font_availability_reports_reason_when_missing() {
        let error = FontError::NotFound {
            tried: vec!["C:\\Windows\\Fonts\\simhei.ttf".to_string()],
        };
        let reason = error.reason();
        assert!(reason.contains("FAULT_PLATFORM_PDF_FONT"));
        assert!(reason.contains("simhei.ttf"));
    }

    #[test]
    fn real_font_pdf_is_subset_sized() {
        // 只在真有系统字体的机器上跑：验证子集化把整份字体裁成「只用到的轮廓」。
        let candidate = Path::new(r"C:\Windows\Fonts\simhei.ttf");
        if !candidate.is_file() {
            return;
        }
        let font = PdfFont::load_from_path(candidate).expect("系统黑体应能解析");
        let pdf = build_report_pdf(&font, &sample_report()).expect("应渲染成功");
        let source = std::fs::read(candidate).expect("应读得到字体文件");
        assert!(
            pdf.len() * 4 < source.len(),
            "子集化后 PDF({}) 应远小于整份字体({})",
            pdf.len(),
            source.len()
        );
        assert!(pdf.len() > 20_000, "PDF 至少要有正文与字体表，实际 {}", pdf.len());
        let text = String::from_utf8_lossy(&pdf[..1024.min(pdf.len())]);
        assert!(text.starts_with("%PDF-1.7"));
        let all = String::from_utf8_lossy(&pdf);
        let length1: usize = all
            .split("/Length1 ")
            .nth(1)
            .and_then(|tail| tail.split_whitespace().next())
            .and_then(|value| value.parse().ok())
            .expect("字体流应带 Length1");
        assert!(
            length1 < source.len() / 4,
            "Length1={length1} 应远小于整份字体 {}",
            source.len()
        );
    }

    #[test]
    fn subset_keeps_only_used_outlines_and_glyph_ids() {
        let font = TrueTypeFont::parse(outlined_font(false)).expect("应解析成功");
        assert_eq!(font.loca_offsets().expect("应有 loca"), vec![0, 0, 10, 20, 20]);

        let subset = TrueTypeFont::parse(font.subset(&BTreeSet::from([1u16])))
            .expect("子集结果仍应是合法字体");
        // 字形号、cmap 与步进都不变，PDF 侧 CID 映射才不用重写。
        assert_eq!(subset.glyph('A'), Some(1));
        assert_eq!(subset.glyph('中'), Some(2));
        assert_eq!(subset.advance_1000('A'), 600);
        // 只留 .notdef 与 'A' 的轮廓，其余字形变成零长度。
        assert_eq!(subset.loca_offsets().expect("应有 loca"), vec![0, 0, 10, 10, 10]);
    }

    #[test]
    fn subset_follows_composite_glyph_components() {
        let font = TrueTypeFont::parse(outlined_font(true)).expect("应解析成功");
        // 只请求字形 3（复合字形），它引用字形 1：两个都必须留下。
        let subset = TrueTypeFont::parse(font.subset(&BTreeSet::from([3u16])))
            .expect("子集结果仍应是合法字体");
        assert_eq!(subset.loca_offsets().expect("应有 loca"), vec![0, 0, 10, 10, 24]);
    }

    #[test]
    fn subset_keeps_empty_outlines_intact() {
        let font = TrueTypeFont::parse(synthetic_font()).expect("应解析成功");
        let subset = font.subset(&BTreeSet::from([1u16]));
        // 重建 sfnt 会重排偏移（去掉原文件的表间填充），所以只比长度量级与可解析性。
        assert!(subset.len() + 64 >= font.font_bytes().len(), "体积不应明显变大");
        let reparsed = TrueTypeFont::parse(subset).expect("重建后仍应是合法字体");
        assert_eq!(reparsed.num_glyphs, font.num_glyphs);
        assert_eq!(reparsed.glyph('A'), Some(1));
        assert_eq!(
            reparsed.loca_offsets().expect("应有 loca"),
            vec![0, 0, 0, 0, 0],
            "没有轮廓的字体重建后仍应是全空字形"
        );
    }
}
