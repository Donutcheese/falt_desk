//! P02-B 行为测试：0x11 基本信息设置 ACK 纯解码。
//! 真源 parseDeviceBasicInfoSetAck/parseBasicInfoRecordAscii/decodeFixedAscii/
//! _parseFrame（E 盘只读）。信封判定复用 FrameParser 已解析帧，不重算。

use protocol_core::{decode_device_basic_info_set_ack, BasicInfoAckMode, FrameParser, ParsedFrame};

const DEV_RAW: &[u8; 17] = b"DEV-PROBE-0000001";

fn parse_frame(raw: &[u8]) -> ParsedFrame {
    let mut parser = FrameParser::new();
    let mut frames = parser.feed(raw).expect("feed");
    assert_eq!(frames.len(), 1, "测试输入必须恰为一帧");
    frames.remove(0)
}

/// 手工构帧：55 66 + raw17 + ft + pt + len(u16BE) + payload + 累加和(u16BE)。
fn frame_bytes(ft: u8, pt: u8, payload: &[u8], raw17: &[u8; 17]) -> Vec<u8> {
    let mut body = vec![0x55, 0x66];
    body.extend_from_slice(raw17);
    body.push(ft);
    body.push(pt);
    body.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    body.extend_from_slice(payload);
    let sum: u32 = body.iter().map(|b| u32::from(*b)).sum();
    body.extend_from_slice(&((sum & 0xFFFF) as u16).to_be_bytes());
    body
}

fn ack_frame(payload: &[u8]) -> ParsedFrame {
    parse_frame(&frame_bytes(0x04, 0x11, payload, DEV_RAW))
}

/// 202 字节 ASCII 记录：八字段 50/10/4/50/4/20/32/32，段内右对齐补 NUL。
fn record(fields: [&str; 8]) -> Vec<u8> {
    let widths = [50, 10, 4, 50, 4, 20, 32, 32];
    let mut out = vec![0u8; 202];
    let mut offset = 0;
    for (value, width) in fields.iter().zip(widths) {
        let bytes = value.as_bytes();
        assert!(bytes.len() <= width, "测试值须适配段宽");
        out[offset..offset + bytes.len()].copy_from_slice(bytes);
        offset += width;
    }
    out
}

fn full_payload(fields: [&str; 8]) -> Vec<u8> {
    let mut p = vec![0x00];
    p.extend_from_slice(&record(fields));
    p
}

const SAMPLE: [&str; 8] = [
    "LINE-MON-01",
    "FPGA-V2",
    "1.5",
    "CEPRI",
    "2610",
    "SN-0001",
    "HW-1",
    "SW-2",
];

#[test]
fn envelope_rejects_wrong_direction_packet_and_empty_payload() {
    // 非 04 帧类型（03 下行/05 工作状态/06 工作状态应答）。
    for ft in [0x03u8, 0x05, 0x06] {
        let frame = parse_frame(&frame_bytes(ft, 0x11, &[0x00], DEV_RAW));
        assert!(
            decode_device_basic_info_set_ack(&frame).is_none(),
            "ft={ft}"
        );
    }
    // 非 11 packet。
    for pt in [0x03u8, 0x05, 0x07, 0x13] {
        let frame = parse_frame(&frame_bytes(0x04, pt, &[0x00], DEV_RAW));
        assert!(
            decode_device_basic_info_set_ack(&frame).is_none(),
            "pt={pt}"
        );
    }
    // 空载荷 → ack:null。
    let frame = ack_frame(&[]);
    assert!(decode_device_basic_info_set_ack(&frame).is_none());
}

#[test]
fn mode_dispatch_strictly_by_payload_length() {
    let cases: &[(&str, usize, BasicInfoAckMode)] = &[
        ("len1", 1, BasicInfoAckMode::StatusOnly),
        ("len203", 203, BasicInfoAckMode::FullArchiveEcho),
        ("len2", 2, BasicInfoAckMode::NonStandardLength),
        ("len5", 5, BasicInfoAckMode::NonStandardLength),
        ("len202", 202, BasicInfoAckMode::NonStandardLength),
        ("len204", 204, BasicInfoAckMode::NonStandardLength),
        ("len219", 219, BasicInfoAckMode::NonStandardLength),
        ("len220", 220, BasicInfoAckMode::NonStandardLength),
    ];
    for (tag, length, mode) in cases {
        let payload = vec![0x00u8; *length];
        let event = decode_device_basic_info_set_ack(&ack_frame(&payload))
            .unwrap_or_else(|| panic!("{tag} 应产出事件"));
        assert_eq!(event.mode, *mode, "{tag}");
        assert_eq!(event.mode.label(), mode.label(), "{tag}");
        if *mode != BasicInfoAckMode::FullArchiveEcho {
            assert!(event.fields.is_empty(), "{tag} 非完整回显不得造 values");
        }
    }
}

#[test]
fn status_semantics_reference_success_and_recognition() {
    for (status, success, recognized) in [
        (0x00u8, true, true),
        (0xFF, false, true),
        (0x01, false, false),
        (0x7F, false, false),
    ] {
        let event = decode_device_basic_info_set_ack(&ack_frame(&[status])).unwrap();
        assert_eq!(event.status, status, "原值保留");
        assert_eq!(
            event.reference_success, success,
            "仅 00 为真（{status:02X}）"
        );
        assert_eq!(event.recognized_status, recognized, "{status:02X}");
    }
    // 完整回显与非标准长度同样按首字节。
    let payload = full_payload(SAMPLE);
    let mut payload = payload.clone();
    payload[0] = 0xFF;
    let event = decode_device_basic_info_set_ack(&ack_frame(&payload)).unwrap();
    assert!(!event.reference_success && event.recognized_status);
    let event = decode_device_basic_info_set_ack(&ack_frame(&[0x01, 0x02])).unwrap();
    assert_eq!(event.status, 0x01);
    assert!(!event.reference_success && !event.recognized_status);
}

#[test]
fn full_echo_decodes_eight_fields_at_exact_offsets() {
    let event = decode_device_basic_info_set_ack(&ack_frame(&full_payload(SAMPLE))).unwrap();
    assert_eq!(event.mode, BasicInfoAckMode::FullArchiveEcho);
    let keys: Vec<&str> = event.fields.iter().map(|f| f.key).collect();
    assert_eq!(
        keys,
        vec![
            "terminalName",
            "model",
            "infoVersion",
            "manufacturer",
            "productionDate",
            "serialNumber",
            "hardwareVersion",
            "softwareVersion",
        ]
    );
    let values: Vec<&str> = event.fields.iter().map(|f| f.value.as_str()).collect();
    assert_eq!(values, SAMPLE.to_vec());
    // infoVersion/productionDate 是字符串，不复用上报侧 f32/HEX 解码。
    assert_eq!(event.fields[2].value, "1.5");
    assert_eq!(event.fields[4].value, "2610");
}

#[test]
fn field_nul_truncation_all_nul_and_content_after_nul() {
    // 全 NUL 段 → 空字符串。
    let event = decode_device_basic_info_set_ack(&ack_frame(&full_payload([""; 8]))).unwrap();
    assert!(event.fields.iter().all(|f| f.value.is_empty()));
    assert!(event.fields.iter().all(|f| !f.content_after_nul));
    // NUL 后有内容：截到首个 NUL，标记 content_after_nul。
    let mut rec = record(SAMPLE);
    rec[0] = b'A';
    rec[1] = 0;
    rec[2] = b'B';
    let mut payload = vec![0x00];
    payload.extend_from_slice(&rec);
    let event = decode_device_basic_info_set_ack(&ack_frame(&payload)).unwrap();
    assert_eq!(event.fields[0].value, "A");
    assert!(event.fields[0].content_after_nul, "NUL 后有内容必须标记");
    // 满宽无 NUL：整段保留。
    let full = "X".repeat(50);
    let event = decode_device_basic_info_set_ack(&ack_frame(&full_payload([
        full.as_str(),
        "",
        "",
        "",
        "",
        "",
        "",
        "",
    ])))
    .unwrap();
    assert_eq!(event.fields[0].value, full);
    assert!(!event.fields[0].content_after_nul);
}

#[test]
fn field_whitespace_trim_with_dart_set() {
    let mut rec = record(SAMPLE);
    // terminalName 段：首尾 ASCII 空白应被 Dart trim（U+0085/U+FEFF 等
    // 多字节空白会破坏段宽，其 trim 语义由真实 Dart parity 覆盖）。
    let plain = b"  A  ";
    rec[0..50].fill(0);
    rec[0..plain.len()].copy_from_slice(plain);
    let mut payload = vec![0x00];
    payload.extend_from_slice(&rec);
    let event = decode_device_basic_info_set_ack(&ack_frame(&payload)).unwrap();
    assert_eq!(event.fields[0].value, "A");
    assert!(event.fields[0].trimmed, "首尾空白必须标记 trimmed");
}

#[test]
fn field_high_bytes_replaced_per_byte() {
    // 0x80 → 1 个 U+FFFD；C3 A9 两个字节 → 2 个 U+FFFD（逐字节 ASCII 替换，非 UTF-8 解码）。
    let mut rec = record(SAMPLE);
    rec[0..50].fill(0);
    rec[0] = 0x80;
    rec[1] = 0xC3;
    rec[2] = 0xA9;
    let mut payload = vec![0x00];
    payload.extend_from_slice(&rec);
    let event = decode_device_basic_info_set_ack(&ack_frame(&payload)).unwrap();
    assert_eq!(event.fields[0].value, "\u{FFFD}\u{FFFD}\u{FFFD}");
    assert_eq!(event.fields[0].replaced_count, 3);
    // ASCII 控制字符（<0x80）原样保留、不替换。
    let mut rec = record(SAMPLE);
    rec[0..50].fill(0);
    rec[0] = 0x01;
    rec[1] = b'A';
    let mut payload = vec![0x00];
    payload.extend_from_slice(&rec);
    let event = decode_device_basic_info_set_ack(&ack_frame(&payload)).unwrap();
    assert_eq!(event.fields[0].value, "\u{1}A");
    assert_eq!(event.fields[0].replaced_count, 0);
}

#[test]
fn header_device_id_flutter_display_rules() {
    // 多处 NUL 全部过滤（不是截到首个 NUL）。
    let mut raw = [0u8; 17];
    raw[0..2].copy_from_slice(b"AB");
    raw[3] = 0;
    raw[4..6].copy_from_slice(b"CD");
    raw[6] = 0;
    raw[7] = b'E';
    let frame = parse_frame(&frame_bytes(0x04, 0x11, &[0x00], &raw));
    let event = decode_device_basic_info_set_ack(&frame).unwrap();
    assert_eq!(event.header_device_id, "ABCDE");
    // C3 A9 两个 ≥0x80 字节 → 两个 U+FFFD（Dart 逐字节；UTF-8 lossy 会得一个）。
    let mut raw = [0u8; 17];
    raw[0..2].copy_from_slice(b"AB");
    raw[3] = 0xC3;
    raw[4] = 0xA9;
    let frame = parse_frame(&frame_bytes(0x04, 0x11, &[0x00], &raw));
    let event = decode_device_basic_info_set_ack(&frame).unwrap();
    assert_eq!(event.header_device_id, "AB\u{FFFD}\u{FFFD}");
    // 首尾空白按 Dart trim 集剥离。
    let mut raw = [0u8; 17];
    raw[0] = b' ';
    raw[1] = b'X';
    raw[2] = b' ';
    let frame = parse_frame(&frame_bytes(0x04, 0x11, &[0x00], &raw));
    let event = decode_device_basic_info_set_ack(&frame).unwrap();
    assert_eq!(event.header_device_id, "X");
    // 全 NUL 头 → 空字符串。
    let frame = parse_frame(&frame_bytes(0x04, 0x11, &[0x00], &[0u8; 17]));
    let event = decode_device_basic_info_set_ack(&frame).unwrap();
    assert_eq!(event.header_device_id, "");
}

#[test]
fn event_preserves_raw_and_device_bytes() {
    let bytes = frame_bytes(0x04, 0x11, &full_payload(SAMPLE), DEV_RAW);
    let frame = parse_frame(&bytes);
    let event = decode_device_basic_info_set_ack(&frame).unwrap();
    assert_eq!(event.raw, bytes, "完整帧原保留");
    assert_eq!(&event.device_raw, DEV_RAW);
    assert_eq!(event.header_device_id, "DEV-PROBE-0000001");
}

#[test]
fn nonstandard_length_preserves_status_raw_no_defaults() {
    // 204 字节（203+1 尾字节）：非标准长度模式，不剥新 ID、不用内容猜模式。
    let mut payload = full_payload(SAMPLE);
    payload.push(0xAB);
    payload[0] = 0xFF;
    let event = decode_device_basic_info_set_ack(&ack_frame(&payload)).unwrap();
    assert_eq!(event.mode, BasicInfoAckMode::NonStandardLength);
    assert_eq!(event.status, 0xFF);
    assert!(!event.reference_success);
    assert!(event.fields.is_empty(), "非标准长度不得造默认档案");
    // 202 字节（少一状态）同样非标准，不进入完整回显分支。
    let event = decode_device_basic_info_set_ack(&ack_frame(&record(SAMPLE))).unwrap();
    assert_eq!(event.mode, BasicInfoAckMode::NonStandardLength);
    assert_eq!(event.status, record(SAMPLE)[0]);
}

#[test]
fn decoder_never_rejects_for_field_content() {
    // 空串/非法字节/全 NUL 记录都产出事件（兼容解码，不按设置输入校验拒绝）。
    let payload = full_payload([""; 8]);
    let event = decode_device_basic_info_set_ack(&ack_frame(&payload)).unwrap();
    assert_eq!(event.fields.len(), 8);
    assert!(event.fields.iter().all(|f| f.value.is_empty()));
    // 全 0x80 记录（无 NUL）：整段解码为替换字符，不拒绝、不截断。
    let mut rec = vec![0x80u8; 202];
    rec[0] = 0x41;
    let mut payload = vec![0x00];
    payload.extend_from_slice(&rec);
    let event = decode_device_basic_info_set_ack(&ack_frame(&payload)).unwrap();
    assert_eq!(event.fields[0].value, format!("A{}", "\u{FFFD}".repeat(49)));
    assert_eq!(event.fields[0].replaced_count, 49);
    assert_eq!(event.fields[1].replaced_count, 10);
}
