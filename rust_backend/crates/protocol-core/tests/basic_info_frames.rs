//! P02-A 基本信息设置纯构造：固定 ASCII codec 文案/顺序、202 布局、0x11 整合、
//! 0x13/15/17/19/1B 旧字段宽度、改号固定档案。真源 basic_info_settings.dart（只读）。

use protocol_core::{
    build_device_basic_info_set_frame, build_device_id_set_frame, build_manufacturer_set_frame,
    build_production_date_set_frame, build_serial_number_set_frame, build_terminal_model_set_frame,
    build_terminal_name_set_frame, encode_basic_info_settings_record, BasicInfoEncodeError,
    BasicInfoSettings, FrameParser, ParsedFrame,
};

const DEV: &str = "DEV-PROBE-0000001";

fn settings() -> BasicInfoSettings {
    BasicInfoSettings {
        terminal_name: "LINE-MON-01".into(),
        model: "FPGA-V2".into(),
        info_version: "1.5".into(),
        manufacturer: "CEPRI".into(),
        production_date: "2610".into(),
        serial_number: "SN-0001".into(),
        hardware_version: "HW-1".into(),
        software_version: "SW-2".into(),
    }
}

fn with_field(mut s: BasicInfoSettings, field: &str, value: &str) -> BasicInfoSettings {
    match field {
        "terminal_name" => s.terminal_name = value.into(),
        "model" => s.model = value.into(),
        "info_version" => s.info_version = value.into(),
        "manufacturer" => s.manufacturer = value.into(),
        "production_date" => s.production_date = value.into(),
        "serial_number" => s.serial_number = value.into(),
        "hardware_version" => s.hardware_version = value.into(),
        "software_version" => s.software_version = value.into(),
        _ => panic!("未知字段 {field}"),
    }
    s
}

fn parse_one(bytes: &[u8]) -> ParsedFrame {
    let mut parser = FrameParser::new();
    let mut frames = parser.feed(bytes).expect("feed");
    assert_eq!(frames.len(), 1);
    frames.remove(0)
}

fn err_of(result: Result<Vec<u8>, protocol_core::BasicInfoEncodeError>) -> String {
    match result {
        Err(error) => error.message().to_string(),
        Ok(bytes) => panic!("应拒绝，实际 {} 字节", bytes.len()),
    }
}

#[test]
fn record_layout_202_and_ascii_padding() {
    let record = encode_basic_info_settings_record(&settings()).unwrap();
    assert_eq!(record.len(), 202);
    assert_eq!(&record[0..11], b"LINE-MON-01");
    assert_eq!(record[11..50].iter().all(|b| *b == 0), true);
    assert_eq!(&record[50..57], b"FPGA-V2");
    assert_eq!(&record[60..63], b"1.5");
    assert_eq!(record[63], 0, "设置侧 infoVersion 为固定 ASCII 补 NUL");
    assert_eq!(&record[64..69], b"CEPRI");
    assert_eq!(&record[114..118], b"2610");
    assert_eq!(&record[118..125], b"SN-0001");
    assert_eq!(&record[138..142], b"HW-1");
    assert_eq!(&record[170..174], b"SW-2");
}

#[test]
fn trim_whitespace_and_bom_semantics() {
    for value in [
        "  A  ",
        "\u{FEFF}A\u{FEFF}",
        "\u{0085}A\u{0085}",
        "\u{2028}A\u{2029}",
    ] {
        let s = with_field(settings(), "model", value);
        let record = encode_basic_info_settings_record(&s).unwrap();
        assert_eq!(&record[50..51], b"A", "value={value:?} 应 trim 后补 NUL");
        assert_eq!(record[51..60].iter().all(|b| *b == 0), true);
    }
    // U+200B 非 Dart 空白且非 ASCII → 拒绝。
    let s = with_field(settings(), "model", "\u{200B}A");
    assert_eq!(
        err_of(encode_basic_info_settings_record(&s).map(|r| r.to_vec())),
        "DOCX 规定设置内容必须使用 ASCII 字符"
    );
}

#[test]
fn empty_and_whitespace_only_rejected() {
    for value in ["", "   ", "\u{0085}", "\u{FEFF}"] {
        let s = with_field(settings(), "terminal_name", value);
        assert_eq!(
            err_of(encode_basic_info_settings_record(&s).map(|r| r.to_vec())),
            "设置内容不能为空"
        );
    }
}

#[test]
fn non_ascii_rejected_before_width() {
    for value in ["终端", "A🚀", "\u{00E9}"] {
        let s = with_field(settings(), "terminal_name", value);
        assert_eq!(
            err_of(encode_basic_info_settings_record(&s).map(|r| r.to_vec())),
            "DOCX 规定设置内容必须使用 ASCII 字符"
        );
    }
    // 复合优先级：非 ASCII 且超宽 → 先报非 ASCII。
    let s = with_field(settings(), "model", &"终端".repeat(20));
    assert_eq!(
        err_of(encode_basic_info_settings_record(&s).map(|r| r.to_vec())),
        "DOCX 规定设置内容必须使用 ASCII 字符"
    );
}

#[test]
fn width_limits_per_field() {
    let limits = [
        ("terminal_name", 50),
        ("model", 10),
        ("info_version", 4),
        ("manufacturer", 50),
        ("production_date", 4),
        ("serial_number", 20),
        ("hardware_version", 32),
        ("software_version", 32),
    ];
    for (field, width) in limits {
        let full = "A".repeat(width);
        let s = with_field(settings(), field, &full);
        assert!(
            encode_basic_info_settings_record(&s).is_ok(),
            "{field} 满宽 {width} 应接受"
        );
        let over = "A".repeat(width + 1);
        let s = with_field(settings(), field, &over);
        assert_eq!(
            err_of(encode_basic_info_settings_record(&s).map(|r| r.to_vec())),
            format!("设置内容不能超过 {width} 个 ASCII 字节")
        );
    }
}

#[test]
fn nul_and_control_chars_accepted_as_ascii() {
    // 真实源 ascii.encode 接受 0x00-0x7F（含 NUL/控制符），兼容层不得自行变严。
    let s = with_field(settings(), "model", "A\u{1}B\0C");
    let record = encode_basic_info_settings_record(&s).unwrap();
    assert_eq!(&record[50..55], b"A\x01B\0C".as_ref());
}

#[test]
fn integrated_frame_0x11_layout() {
    let frame = parse_one(
        &build_device_basic_info_set_frame("DEV-PROBE-0000002", DEV, &settings()).unwrap(),
    );
    assert_eq!(frame.frame_type, 0x03);
    assert_eq!(frame.packet_type, 0x11);
    assert_eq!(frame.device_id, "DEV-PROBE-0000002", "帧头为原 ID");
    assert_eq!(frame.payload.len(), 219);
    assert_eq!(&frame.payload[0..17], &frame_device_raw(DEV)[..]);
    let record = encode_basic_info_settings_record(&settings()).unwrap();
    assert_eq!(&frame.payload[17..], &record[..]);
}

fn frame_device_raw(device: &str) -> [u8; 17] {
    protocol_core::normalize_device_id(device).expect("device id")
}

#[test]
fn legacy_field_frames_packets_and_widths() {
    let cases = [
        (
            build_terminal_name_set_frame(DEV, "N").unwrap(),
            0x13u8,
            50usize,
        ),
        (build_terminal_model_set_frame(DEV, "M").unwrap(), 0x15, 10),
        (build_manufacturer_set_frame(DEV, "F").unwrap(), 0x17, 50),
        (
            build_production_date_set_frame(DEV, "2610").unwrap(),
            0x19,
            50,
        ),
        (build_serial_number_set_frame(DEV, "S").unwrap(), 0x1B, 20),
    ];
    for (bytes, packet, width) in cases {
        let frame = parse_one(&bytes);
        assert_eq!(frame.packet_type, packet);
        assert_eq!(
            frame.payload.len(),
            width,
            "0x{packet:02X} 载荷宽度 {width}"
        );
    }
    // 0x19 旧生产日期为 50 字节，与整合记录内 4 字节日期不混用。
    let frame = parse_one(&build_production_date_set_frame(DEV, "2610").unwrap());
    assert_eq!(frame.payload.len(), 50);
}

#[test]
fn device_id_set_frame_uses_fixed_archive() {
    let archive = BasicInfoSettings {
        terminal_name: "LineMonitor-A01".into(),
        model: "WFL35721A".into(),
        info_version: "1.00".into(),
        manufacturer: "ChinaEPRI".into(),
        production_date: "2608".into(),
        serial_number: "SN202608070001".into(),
        hardware_version: "HWVer1_0".into(),
        software_version: "SWVer1_0".into(),
    };
    assert_eq!(
        build_device_id_set_frame(DEV, "DEV-PROBE-0000002").unwrap(),
        build_device_basic_info_set_frame(DEV, "DEV-PROBE-0000002", &archive).unwrap(),
        "改号兼容帧固定档案值，仅作兼容 helper"
    );
}

#[test]
fn device_id_errors_propagate() {
    assert_eq!(
        err_of(build_device_basic_info_set_frame("   ", DEV, &settings())),
        "终端 ID 不能为空"
    );
    assert_eq!(
        err_of(build_device_basic_info_set_frame(
            DEV,
            "DEV-PROBE-00000012",
            &settings()
        )),
        "终端 ID 不能超过 17 字节"
    );
}

#[test]
fn device_id_dart_syntax_paths() {
    // Verilog 8'hXX 全匹配：≥0x80 字节直接进帧头（不经字符串往返破坏）。
    let frame = build_terminal_name_set_frame("8'hFF 8'h01", "OK").unwrap();
    assert_eq!(&frame[0..4], &[0x55, 0x66, 0xFF, 0x01]);
    assert!(frame[4..19].iter().all(|b| *b == 0), "帧头余量须补 NUL");
    // hex token：0x44,0x45 → "DE"，逗号是合法分隔符。
    let frame = build_terminal_name_set_frame("0x44,0x45", "OK").unwrap();
    assert_eq!(&frame[2..4], b"DE");
    // 字面 ASCII：含 V/P/R/O 等非 hex 字符时 hex 判定失败，按 ascii.encode 原样。
    let frame = build_terminal_name_set_frame(DEV, "OK").unwrap();
    assert_eq!(&frame[2..19], DEV.as_bytes());
    // 非 ASCII → ArgumentError，消息按 Dart inspect 转义（引号/换行/反斜杠/制表符实测样本）。
    let err = build_terminal_name_set_frame("设备-000000000001", "OK").unwrap_err();
    assert!(matches!(err, BasicInfoEncodeError::ArgumentError(_)));
    assert_eq!(err.error_type(), "ArgumentError");
    assert_eq!(
        err.message(),
        "Invalid argument (string): Contains invalid characters.: \"设备-000000000001\""
    );
    let err = build_terminal_name_set_frame("设\"A\nB\\C", "OK").unwrap_err();
    assert_eq!(
        err.message(),
        "Invalid argument (string): Contains invalid characters.: \"设\\\"A\\nB\\\\C\""
    );
    let err = build_terminal_name_set_frame("AB\t设", "OK").unwrap_err();
    assert_eq!(
        err.message(),
        "Invalid argument (string): Contains invalid characters.: \"AB\\t设\""
    );
    // U+0085 属 Dart trim 集：两端剥离后仅剩非 ASCII 字符仍拒绝，消息为 trim 后值。
    let err = build_terminal_name_set_frame("\u{0085}设", "OK").unwrap_err();
    assert_eq!(
        err.message(),
        "Invalid argument (string): Contains invalid characters.: \"设\""
    );
    // 旧字段命令与 Dart 一致：先求值设置内容，再归一化 ID（见下表驱动回归）。
    let err = build_terminal_name_set_frame("", "").unwrap_err();
    assert_eq!(err.message(), "设置内容不能为空");
}

/// 五旧字段命令错误优先级表驱动回归：Dart `_buildFixedAsciiControlFrame` 先求值
/// `encodeFixedAscii(value)` 再 `normalizeDeviceId(device_id)`，即 value→device_id；
/// 整合 0x11 仍为 new_id→八字段→original_id（见 integrated_frame_0x11_layout）。
#[test]
fn legacy_command_error_priority_value_before_device_id() {
    type Builder = fn(&str, &str) -> Result<Vec<u8>, protocol_core::BasicInfoEncodeError>;
    let builders: [(Builder, usize, &str); 5] = [
        (build_terminal_name_set_frame, 50, "name"),
        (build_terminal_model_set_frame, 10, "model"),
        (build_manufacturer_set_frame, 50, "mfr"),
        (build_production_date_set_frame, 50, "date"),
        (build_serial_number_set_frame, 20, "serial"),
    ];
    for (build, width, tag) in builders {
        // (ID空, 值空) → 值错误优先。
        assert_eq!(err_of(build("", "")), "设置内容不能为空", "{tag}");
        // (ID空, 值非ASCII) → 值错误优先。
        assert_eq!(
            err_of(build("", "终端")),
            "DOCX 规定设置内容必须使用 ASCII 字符",
            "{tag}"
        );
        // (ID非ASCII, 值空) → 值错误优先且仍为 FormatException。
        let err = build("设", "").unwrap_err();
        assert_eq!(err.error_type(), "FormatException", "{tag}");
        assert_eq!(err.message(), "设置内容不能为空", "{tag}");
        // (ID超长, 值超宽) → 值超宽优先。
        assert_eq!(
            err_of(build("DEV-TOO-LONG-0000000001", &"A".repeat(width + 1))),
            format!("设置内容不能超过 {width} 个 ASCII 字节"),
            "{tag}"
        );
        // (ID非法, 值合法) → ID 错误。
        assert_eq!(err_of(build("", "OK")), "终端 ID 不能为空", "{tag}");
        let err = build("设", "OK").unwrap_err();
        assert_eq!(err.error_type(), "ArgumentError", "{tag}");
        // (ID合法, 值非法) → 值错误。
        assert_eq!(err_of(build(DEV, "")), "设置内容不能为空", "{tag}");
        assert_eq!(
            err_of(build(DEV, &"A".repeat(width + 1))),
            format!("设置内容不能超过 {width} 个 ASCII 字节"),
            "{tag}"
        );
    }
}
