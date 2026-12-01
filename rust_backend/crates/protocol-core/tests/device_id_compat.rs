//! P02-A round-2：共享严格设备 ID 归一化与 raw17 成帧收口的独立核心单测。
//! 覆盖 raw17 高字节/补零/空与超长/错误映射/Dart safeToString 逐字符独立转义，
//! 并验证旧公开 wrapper（`normalize_device_id`/`build_frame` UTF-8 历史行为）保持。

use protocol_core::{
    build_frame, build_frame_raw17, dart_invalid_argument_message, dart_safe_to_string,
    normalize_device_id, normalize_device_id_flutter, DeviceIdEncodeError, FRAME_CONTROL,
};

const DEV: &str = "DEV-PROBE-0000001";

#[test]
fn flutter_strict_raw17_high_bytes_and_padding() {
    // Verilog 高字节直接进 raw17，不损失、不静默 UTF-8。
    let raw = normalize_device_id_flutter("8'hFF 8'h80").unwrap();
    assert_eq!(&raw[0..2], &[0xFF, 0x80]);
    assert!(raw[2..].iter().all(|b| *b == 0), "余量补 NUL");
    // hex token 同样保留高字节。
    let raw = normalize_device_id_flutter("0xff,0x80").unwrap();
    assert_eq!(&raw[0..2], &[0xFF, 0x80]);
    // 字面 ASCII 原样 + 补零。
    let raw = normalize_device_id_flutter(DEV).unwrap();
    assert_eq!(&raw[0..17], DEV.as_bytes());
    // Dart trim 集两端剥离（U+0085/U+FEFF）；值取非 hex 字面避免 hex 路径。
    let raw = normalize_device_id_flutter("\u{0085}MN\u{FEFF}").unwrap();
    assert_eq!(&raw[0..2], b"MN");
}

#[test]
fn flutter_strict_empty_and_overlong() {
    let err = normalize_device_id_flutter("  \u{00a0} ").unwrap_err();
    assert!(matches!(err, DeviceIdEncodeError::Format(_)));
    assert_eq!(err.message(), "终端 ID 不能为空");
    assert_eq!(err.error_type(), "FormatException");
    let err = normalize_device_id_flutter("DEV-PROBE-00000012").unwrap_err();
    assert_eq!(err.message(), "终端 ID 不能超过 17 字节");
    // 17 字节 hex 恰好接受。
    assert!(normalize_device_id_flutter(&"ff".repeat(17)).is_ok());
    let err = normalize_device_id_flutter(&"ff".repeat(18)).unwrap_err();
    assert_eq!(err.message(), "终端 ID 不能超过 17 字节");
}

#[test]
fn flutter_strict_non_ascii_argument_error_messages() {
    // 转义按真实 Dart 实测样本断言（逐字符独立、无状态，含反斜杠组合输入）。
    let err = normalize_device_id_flutter("设备-000000000001").unwrap_err();
    assert_eq!(err.error_type(), "ArgumentError");
    assert_eq!(
        err.message(),
        "Invalid argument (string): Contains invalid characters.: \"设备-000000000001\""
    );
    let err = normalize_device_id_flutter("设\u{0}").unwrap_err();
    assert_eq!(
        err.message(),
        "Invalid argument (string): Contains invalid characters.: \"设\\u0000\""
    );
    let err = normalize_device_id_flutter("A\u{8}B设").unwrap_err();
    assert_eq!(
        err.message(),
        "Invalid argument (string): Contains invalid characters.: \"A\\bB设\""
    );
    let err = normalize_device_id_flutter("A\u{7f}设").unwrap_err();
    assert_eq!(
        err.message(),
        "Invalid argument (string): Contains invalid characters.: \"A\u{7f}设\"",
        "DEL 原样保留"
    );
    // 组合输入（反斜杠后接控制字符/反斜杠/天文平面）：逐字符独立转义、无状态。
    let err = normalize_device_id_flutter("A\\\t设").unwrap_err();
    assert_eq!(
        err.message(),
        "Invalid argument (string): Contains invalid characters.: \"A\\\\\\t设\""
    );
    let err = normalize_device_id_flutter("A\\\\设").unwrap_err();
    assert_eq!(
        err.message(),
        "Invalid argument (string): Contains invalid characters.: \"A\\\\\\\\设\""
    );
    let err = normalize_device_id_flutter("A\\\u{0}设").unwrap_err();
    assert_eq!(
        err.message(),
        "Invalid argument (string): Contains invalid characters.: \"A\\\\\\u0000设\""
    );
    let err = normalize_device_id_flutter("A\\\u{8}设").unwrap_err();
    assert_eq!(
        err.message(),
        "Invalid argument (string): Contains invalid characters.: \"A\\\\\\b设\""
    );
    let err = normalize_device_id_flutter("A\\\u{1f680}设").unwrap_err();
    assert_eq!(
        err.message(),
        "Invalid argument (string): Contains invalid characters.: \"A\\\\\u{1f680}设\"",
        "天文平面原样保留"
    );
    assert_eq!(dart_safe_to_string("A\t设"), "\"A\\t设\"");
    assert_eq!(dart_safe_to_string("A\u{b}设"), "\"A\\u000b设\"");
    assert_eq!(dart_safe_to_string("A\u{c}设"), "\"A\\f设\"");
    assert_eq!(
        dart_invalid_argument_message("设"),
        "Invalid argument (string): Contains invalid characters.: \"设\""
    );
}

#[test]
fn raw17_shared_builder_keeps_high_bytes() {
    let raw = normalize_device_id_flutter("8'hFF 8'h01").unwrap();
    let frame = build_frame_raw17(&raw, FRAME_CONTROL, 0x13, b"OK");
    assert_eq!(&frame[0..4], &[0x55, 0x66, 0xFF, 0x01]);
    assert_eq!(frame[19], FRAME_CONTROL);
    assert_eq!(frame[20], 0x13);
    assert_eq!(&frame[23..25], b"OK");
    // 校验和覆盖含高字节帧头。
    let sum: u32 = frame[..frame.len() - 2].iter().map(|b| u32::from(*b)).sum();
    let ck = u16::from_be_bytes([frame[frame.len() - 2], frame[frame.len() - 1]]);
    assert_eq!(ck, (sum & 0xFFFF) as u16);
    // ASCII ID 下旧字符串接口与共享 builder 输出一致。
    let legacy = build_frame(DEV, FRAME_CONTROL, 0x13, b"OK").unwrap();
    let raw = normalize_device_id_flutter(DEV).unwrap();
    assert_eq!(legacy, build_frame_raw17(&raw, FRAME_CONTROL, 0x13, b"OK"));
}

#[test]
fn legacy_wrapper_historical_behavior_preserved() {
    // 旧接口 UTF-8 历史行为保持：非 ASCII 且 UTF-8 ≤17 字节时接受（不拒绝）。
    let raw = normalize_device_id("设AB").unwrap();
    assert_eq!(&raw[0..5], "设AB".as_bytes());
    // 旧接口 trim 为 Rust 空白集：不含 U+FEFF（Dart 集含），此为两入口差异点之一。
    let raw = normalize_device_id("\u{FEFF}MN").unwrap();
    assert_eq!(&raw[0..5], "\u{FEFF}MN".as_bytes());
    let raw = normalize_device_id_flutter("\u{FEFF}MN").unwrap();
    assert_eq!(&raw[0..2], b"MN");
    // 旧接口错误文案保持。
    assert_eq!(normalize_device_id("").unwrap_err(), "终端 ID 不能为空");
    assert_eq!(
        normalize_device_id("DEV-PROBE-00000012").unwrap_err(),
        "终端 ID 不能超过 17 字节"
    );
    // 旧接口无 Verilog/hex 三路径：字面串原样 UTF-8。
    let raw = normalize_device_id("8'h41").unwrap();
    assert_eq!(&raw[0..5], b"8'h41");
}
