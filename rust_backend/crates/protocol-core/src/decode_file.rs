//! 离线 `.all` / `.vall` 三相解码。不得用于生产监测 wire 默认路径。
//!
//! 真值口径（T02 CTO 裁决）：宁夏 `ningxia_python_project/net_faultlocation/decode/all_file_decoder.py`
//! （algorithm-gold manifest 的 source_inputs；ceju 经 `shared.decode` 调用同一实现）
//! + 冻结金样 `algorithm-gold/cases/decode.truncated_tail` + QA 手算向量。
//! - 截断（QA D06）：真值 `:83-87` 取 `len // 6` 个完整点，丢弃不足 6 字节的尾部；
//!   金样 `decode.truncated_tail`（12 字节完整数据 + 1 尾随字节）期望 2 点。
//! - 不足一个完整点（< 6 字节，含空输入）返回 `None`（真值 `:84-85` 抛错，QA D07）。
//! - packed12 公式 `((b1 << 4) | b0) - 0x800` 对齐真值 `:99-101`。
//!
//! 已知分歧（不是真值，代码不随之改变）：Flutter `all_packager.dart:178,200` 低字节只取 4 位；
//! `offline_faultlocation/decode/all_file_decoder.py:96-101` 与
//! `database_gui_light/decode/all_file_decoder.py:49-50` 对非 6 倍数长度抛错。

/// 每个三相点占 6 字节（A/B/C 各 2 字节）。
const ABC_POINT_BYTES: usize = 6;

pub fn decode_packed12_abc(bytes: &[u8]) -> Option<Vec<[i32; 3]>> {
    if bytes.len() < ABC_POINT_BYTES {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / ABC_POINT_BYTES);
    // chunks_exact 丢弃不足 6 字节的尾部（截断语义，QA D04）。
    for chunk in bytes.chunks_exact(ABC_POINT_BYTES) {
        let a = ((i32::from(chunk[1]) << 4) | i32::from(chunk[0])) - 0x800;
        let b = ((i32::from(chunk[3]) << 4) | i32::from(chunk[2])) - 0x800;
        let c = ((i32::from(chunk[5]) << 4) | i32::from(chunk[4])) - 0x800;
        out.push([a, b, c]);
    }
    Some(out)
}

pub fn decode_i16_le_abc(bytes: &[u8]) -> Option<Vec<[i32; 3]>> {
    if bytes.len() < ABC_POINT_BYTES {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / ABC_POINT_BYTES);
    for chunk in bytes.chunks_exact(ABC_POINT_BYTES) {
        let a = i32::from(i16::from_le_bytes([chunk[0], chunk[1]]));
        let b = i32::from(i16::from_le_bytes([chunk[2], chunk[3]]));
        let c = i32::from(i16::from_le_bytes([chunk[4], chunk[5]]));
        out.push([a, b, c]);
    }
    Some(out)
}
