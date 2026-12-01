//! P01-B 工作状态/故障/基本信息载荷解码：偏移/端序/符号/ASCII/NUL/f32/时钟忠实性。
//! 真源：`work_status_packet.dart`（只读）；不依赖 Flutter 运行。

use protocol_core::{
    build_frame, parse_basic_info, parse_fault_info, parse_working_data,
    parse_working_data_records, validate_frame_for_ack, FrameParser, WorkStatusDecodeError,
    FRAME_WORK_STATUS, WS_FAULT_INFO, WS_HEARTBEAT, WS_WORKING_DATA,
};

const DEVICE: &str = "WFL25-20260705001";

// 时钟字段逐个传最直观（年/月/日/时/分/秒/毫秒/微秒/纳秒），拆结构体反而更难核对偏移。
#[allow(clippy::too_many_arguments)]
fn clock_bytes(
    year: u8,
    month: u8,
    day: u8,
    h: u8,
    m: u8,
    s: u8,
    ms: u16,
    us: u16,
    ns: u16,
) -> [u8; 12] {
    let mut c = [0u8; 12];
    c[0] = year;
    c[1] = month;
    c[2] = day;
    c[3] = h;
    c[4] = m;
    c[5] = s;
    c[6..8].copy_from_slice(&ms.to_be_bytes());
    c[8..10].copy_from_slice(&us.to_be_bytes());
    c[10..12].copy_from_slice(&ns.to_be_bytes());
    c
}

fn record(batt: u16, temp: i16, cur: u16, power: u8) -> Vec<u8> {
    let mut r = clock_bytes(0x26, 0x10, 0x06, 0x12, 0x34, 0x56, 1, 2, 3).to_vec();
    r.push(power);
    r.extend_from_slice(&batt.to_be_bytes());
    r.extend_from_slice(&temp.to_be_bytes());
    r.extend_from_slice(&cur.to_be_bytes());
    r.extend_from_slice(&[0xAA; 30]); // 保留区原样
    assert_eq!(r.len(), 49);
    r
}

fn fixed_ascii(text: &str, width: usize) -> Vec<u8> {
    let mut v = text.as_bytes().to_vec();
    assert!(v.len() <= width);
    v.resize(width, 0);
    v
}

fn basic_payload(version: f32, date: [u8; 4]) -> Vec<u8> {
    let mut p = Vec::new();
    p.extend_from_slice(&fixed_ascii("LINE-MON-01", 50));
    p.extend_from_slice(&fixed_ascii("FPGA-V2", 10));
    p.extend_from_slice(&version.to_be_bytes());
    p.extend_from_slice(&fixed_ascii("CEPRI", 50));
    p.extend_from_slice(&date);
    p.extend_from_slice(&fixed_ascii("SN-0001", 20));
    p.extend_from_slice(&fixed_ascii("HW-1", 32));
    p.extend_from_slice(&fixed_ascii("SW-2", 32));
    assert_eq!(p.len(), 202);
    p
}

#[test]
fn working_records_lengths_and_fields() {
    // 0/1/48 字节无完整记录；49 一条；98 两条；50/97/99 不整除或不足 → 空。
    for len in [0usize, 1, 48, 50, 97, 99] {
        assert!(
            parse_working_data_records(&vec![0u8; len]).is_empty(),
            "len={len}"
        );
    }
    let one = record(3300, -5, 7, 1);
    let records = parse_working_data_records(&one);
    assert_eq!(records.len(), 1);
    let r = &records[0];
    assert_eq!(r.power_source, 1);
    assert_eq!(r.battery_mv, 3300);
    assert_eq!(r.temperature_c, -5, "i16 大端符号忠实");
    assert_eq!(r.current_a, 7);
    assert_eq!(r.raw[..], one[..], "原 49 字节保留");
    assert_eq!(r.clock, "2026-10-06 12:34:56.001 (us=2, ns=3)");

    let two = [one.as_slice(), record(3600, 20, 9, 2).as_slice()].concat();
    assert_eq!(parse_working_data_records(&two).len(), 2, "多记录不丢项");
    let three = [two.as_slice(), one.as_slice()].concat();
    let rs = parse_working_data_records(&three);
    assert_eq!(rs.len(), 3);
    assert_eq!(rs[1].power_source, 2);
}

#[test]
fn working_single_length_rule() {
    let one = record(1, 0, 0, 0);
    assert!(parse_working_data(&one).is_ok());
    for len in [0usize, 48, 50, 98] {
        match parse_working_data(&vec![0u8; len]) {
            Err(WorkStatusDecodeError::Format(message)) => {
                assert_eq!(
                    message,
                    format!("单条工况数据必须为 49 Byte，实际为 {len} Byte")
                );
            }
            other => panic!("len={len} 应拒绝: {other:?}"),
        }
    }
    // 两条不得当单条成功。
    let two = [one.as_slice(), one.as_slice()].concat();
    assert!(parse_working_data(&two).is_err());
}

#[test]
fn working_bounds_signed_unsigned() {
    let r = parse_working_data(&record(u16::MAX, i16::MIN, u16::MAX, 255)).unwrap();
    assert_eq!(r.battery_mv, u16::MAX);
    assert_eq!(r.temperature_c, i16::MIN);
    assert_eq!(r.current_a, u16::MAX);
    assert_eq!(r.power_source, 255);
    let r = parse_working_data(&record(0, i16::MAX, 0, 0)).unwrap();
    assert_eq!(r.temperature_c, i16::MAX);
}

#[test]
fn fault_info_rules() {
    assert_eq!(parse_fault_info(&[]), None);
    assert_eq!(parse_fault_info(&[0u8; 11]), None);
    let clock = clock_bytes(0x26, 0x01, 0x02, 0x03, 0x04, 0x05, 0, 0, 0);
    let mut payload = clock.to_vec();
    payload.extend_from_slice(b"LINE FAULT A  \0\0");
    let info = parse_fault_info(&payload).expect("12 字节以上应解析");
    assert_eq!(info.description, "LINE FAULT A", "删全部 NUL 并 trim");
    assert_eq!(info.raw, payload, "原始字节保留");
    // 中间 NUL 全删（不同于取首个 NUL 前）。
    let mut payload = clock.to_vec();
    payload.extend_from_slice(b"AB\0CD");
    assert_eq!(parse_fault_info(&payload).unwrap().description, "ABCD");
    // 非法 ASCII 替换为 U+FFFD。
    let mut payload = clock.to_vec();
    payload.extend_from_slice(&[0xE4, 0x41]);
    assert_eq!(parse_fault_info(&payload).unwrap().description, "\u{FFFD}A");
    // 首尾空白 trim。
    let mut payload = clock.to_vec();
    payload.extend_from_slice(b"  x  ");
    assert_eq!(parse_fault_info(&payload).unwrap().description, "x");
}

#[test]
fn basic_info_fields_and_offsets() {
    let payload = basic_payload(1.5, [0x20, 0x26, 0x10, 0x06]);
    let info = parse_basic_info(&payload).expect("202 字节应解析");
    assert_eq!(info.terminal_name, "LINE-MON-01");
    assert_eq!(info.model, "FPGA-V2");
    assert_eq!(info.info_version, 1.5);
    assert_eq!(info.info_version_raw, [0x3F, 0xC0, 0x00, 0x00]);
    assert_eq!(info.manufacturer, "CEPRI");
    assert_eq!(
        info.production_date, "20261006",
        "四字节小写连续 HEX 不重解释"
    );
    assert_eq!(info.serial_number, "SN-0001");
    assert_eq!(info.hardware_version, "HW-1");
    assert_eq!(info.software_version, "SW-2");
    assert_eq!(info.raw[..], payload[..]);
    for len in [0usize, 201, 203] {
        assert_eq!(parse_basic_info(&vec![0u8; len]), None, "len={len}");
    }
}

#[test]
fn basic_info_ascii_and_float_edges() {
    // 首 NUL 前截断 + trim。
    let mut payload = basic_payload(0.0, [0x00; 4]);
    payload[0] = b'X';
    payload[1] = 0;
    payload[2] = b'Y';
    let info = parse_basic_info(&payload).unwrap();
    assert_eq!(info.terminal_name, "X");
    // 非法 ASCII 替换。
    let mut payload = basic_payload(-0.0, [0xFF; 4]);
    payload[0] = 0x80;
    payload[1] = 0x00;
    let info = parse_basic_info(&payload).unwrap();
    assert_eq!(
        info.terminal_name, "\u{FFFD}",
        "首 NUL 前截断且非法字节替换"
    );
    assert_eq!(info.production_date, "ffffffff");
    // 非有限 f32 保留原始位模式，不归零不 null。
    let payload = basic_payload(f32::NAN, [0x00; 4]);
    let info = parse_basic_info(&payload).unwrap();
    assert!(info.info_version.is_nan());
    assert_eq!(info.info_version_raw, f32::NAN.to_be_bytes());
    let payload = basic_payload(f32::INFINITY, [0x00; 4]);
    let info = parse_basic_info(&payload).unwrap();
    assert!(info.info_version.is_infinite());
    assert_eq!(info.info_version_raw, f32::INFINITY.to_be_bytes());
    // -0.0 符号保留。
    let payload = basic_payload(-0.0f32, [0x00; 4]);
    let info = parse_basic_info(&payload).unwrap();
    assert!(info.info_version.is_sign_negative());
}

#[test]
fn clock_variants_faithful() {
    // BCD 与 0x0A-0x0F 设备 hex 时间、整体二进制回退由 format_clock12 覆盖。
    let bcd = record(1, 0, 0, 0);
    assert_eq!(
        parse_working_data(&bcd).unwrap().clock,
        "2026-10-06 12:34:56.001 (us=2, ns=3)"
    );
    let mut hexish = clock_bytes(0x0A, 0x0B, 0x0C, 0x0D, 0x0E, 0x0F, 999, 999, 999);
    hexish[0] = 0x0A;
    let mut payload = hexish.to_vec();
    payload.push(0);
    payload.extend_from_slice(&0u16.to_be_bytes());
    payload.extend_from_slice(&0i16.to_be_bytes());
    payload.extend_from_slice(&0u16.to_be_bytes());
    payload.extend_from_slice(&[0; 30]);
    let clock = parse_working_data(&payload).unwrap().clock;
    assert!(
        clock.contains("10-11-12"),
        "0x0A-0x0F 设备 hex 解析: {clock}"
    );
    // 混合（含 >0x0F 或 A-F 混杂）整体回退原始字节。
    let mixed = clock_bytes(0x1A, 0x02, 0x03, 0x04, 0x05, 0x06, 0, 0, 0);
    let mut payload = mixed.to_vec();
    payload.push(0);
    payload.extend_from_slice(&[0; 36]);
    let clock = parse_working_data(&payload).unwrap().clock;
    assert!(clock.contains("2026-02-03"), "二进制回退: {clock}");
}

#[test]
fn no_panic_on_random_lengths() {
    for len in 0..=260usize {
        let _ = parse_working_data_records(&vec![0xFFu8; len]);
        let _ = parse_working_data(&vec![0xFFu8; len]);
        let _ = parse_fault_info(&vec![0xFFu8; len]);
        let _ = parse_basic_info(&vec![0xFFu8; len]);
    }
}

/// docx 段 39：装置上送的线路电流/电池状态/设备状态要能进入实时库。
/// ACK 校验路径必须把工况记录带出来，否则采集侧只能 ACK 完就丢。
#[test]
fn ack_path_surfaces_working_data_records_for_realtime_store() {
    let payload: Vec<u8> = [
        record(12_300, 275, 41, 1),
        record(12_200, 280, 40, 2),
    ]
    .concat();
    let bytes = build_frame(DEVICE, FRAME_WORK_STATUS, WS_WORKING_DATA, &payload).unwrap();
    let mut parser = FrameParser::new();
    let mut frames = parser.feed(&bytes).unwrap();
    assert_eq!(frames.len(), 1);
    let validation = validate_frame_for_ack(frames.remove(0), None, 0);
    assert!(validation.valid);
    assert_eq!(validation.working_data.len(), 2);
    let first = &validation.working_data[0];
    assert_eq!(first.power_source, 1);
    assert_eq!(first.battery_mv, 12_300);
    assert_eq!(first.temperature_c, 275);
    assert_eq!(first.current_a, 41);
    // 原样保留 49 字节，含保留区。
    assert_eq!(first.raw[49 - 1], 0xAA);

    // 心跳（空载荷）与故障信息不带工况记录。
    for (packet_type, payload) in [
        (WS_HEARTBEAT, Vec::new()),
        (WS_FAULT_INFO, vec![0u8; 12]),
    ] {
        let bytes = build_frame(DEVICE, FRAME_WORK_STATUS, packet_type, &payload).unwrap();
        let mut parser = FrameParser::new();
        let mut frames = parser.feed(&bytes).unwrap();
        let validation = validate_frame_for_ack(frames.remove(0), None, 0);
        assert!(validation.valid);
        assert!(validation.working_data.is_empty());
    }

    // 长度不是 49 整数倍：拒绝并给机器码，且没有记录。
    let bytes = build_frame(DEVICE, FRAME_WORK_STATUS, WS_WORKING_DATA, &[0u8; 50]).unwrap();
    let mut parser = FrameParser::new();
    let mut frames = parser.feed(&bytes).unwrap();
    let validation = validate_frame_for_ack(frames.remove(0), None, 0);
    assert!(!validation.valid);
    assert_eq!(
        validation.error_code,
        Some("work_status_working_data_length")
    );
    assert!(validation.working_data.is_empty());
}
