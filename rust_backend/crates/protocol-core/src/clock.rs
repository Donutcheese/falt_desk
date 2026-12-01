fn is_device_hex_time_field(value: u8) -> bool {
    let high = value >> 4;
    let low = value & 0x0F;
    if high <= 9 && low <= 9 {
        return true;
    }
    high == 0 && (0x0A..=0x0F).contains(&low)
}

fn decode_device_hex_time_field(value: u8) -> u8 {
    let high = value >> 4;
    let low = value & 0x0F;
    if high == 0 && (0x0A..=0x0F).contains(&low) {
        return low;
    }
    high * 10 + low
}

/// 与 Flutter `ClockCodec.format12` 相同的文本，用作序列键的一部分。
pub fn format_clock12(clock: &[u8]) -> String {
    if clock.len() < 12 {
        return "无效(长度不足)".to_string();
    }
    let raw = &clock[..6];
    let uses_device_hex = raw.iter().copied().all(is_device_hex_time_field);
    let fields: Vec<u16> = if uses_device_hex {
        raw.iter()
            .copied()
            .map(|value| u16::from(decode_device_hex_time_field(value)))
            .collect()
    } else {
        raw.iter().copied().map(u16::from).collect()
    };
    let year = if fields[0] < 100 {
        2000 + fields[0]
    } else {
        fields[0]
    };
    let ms = u16::from_be_bytes([clock[6], clock[7]]);
    let us = u16::from_be_bytes([clock[8], clock[9]]);
    let ns = u16::from_be_bytes([clock[10], clock[11]]);
    format!(
        "{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}.{ms:03} (us={us}, ns={ns})",
        month = fields[1],
        day = fields[2],
        hour = fields[3],
        minute = fields[4],
        second = fields[5],
    )
}

pub fn format_send_number(sn: &[u8]) -> String {
    if sn.len() < 6 {
        return hex_text(sn);
    }
    let year = if sn[0] < 100 {
        2000 + u16::from(sn[0])
    } else {
        u16::from(sn[0])
    };
    let serial = (u32::from(sn[3]) << 16) | (u32::from(sn[4]) << 8) | u32::from(sn[5]);
    format!(
        "{year:04}-{month:02}-{day:02} 编号={serial} (HEX {hex})",
        month = sn[1],
        day = sn[2],
        hex = hex_text(&sn[3..6]),
    )
}

fn hex_text(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|byte| format!("{byte:02X}"))
        .collect::<Vec<_>>()
        .join(" ")
}
