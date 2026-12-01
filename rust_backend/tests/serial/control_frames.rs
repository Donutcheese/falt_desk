//! T03-R03A 命令下行帧构造与 debug_frame 严格单帧校验。
//! 14 个 dart-host-control 冻结夹具逐字节零差异；D08 三种设备 ID 输入语法；
//! D13 debug 通道严格单帧白名单。帧布局：55 66 + raw17 + 帧类型 03 + packet +
//! 长度 u16 大端 + 载荷 + 累加和 u16 大端（含头、不含校验位本身）。

#[path = "support/mod.rs"]
mod support;

use std::collections::BTreeMap;

use ingest::links::frames::{
    build_complete_param_set_frame, build_manual_frame, build_param_read_frame,
    build_param_set_frame, build_reset_frame, encode_time_of_day, validate_debug_frame,
    FrameBuildError,
};
use protocol_core::FRAME_CONTROL_ACK;
use serde_json::Value;
use support::{device_raw, load_case, manifest, unhex, PROBE_DEVICE};

const OTHER_DEVICE: &str = "DEV-PROBE-0000002";

fn values_map(value: &Value) -> BTreeMap<u16, u32> {
    value
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.parse::<u16>().unwrap(), v.as_u64().unwrap() as u32))
        .collect()
}

fn run_case(case: &Value) -> Result<Value, FrameBuildError> {
    let input = &case["input"];
    let device = input["device_id"].as_str().unwrap_or("");
    let frame = |r: Result<Vec<u8>, FrameBuildError>| r.map(|b| Value::String(hex::encode(b)));
    match case["constructor"].as_str().unwrap() {
        "buildResetFrame" => frame(build_reset_frame(device)),
        "buildParamReadFrame" => frame(build_param_read_frame(device)),
        "buildManualRangingFrame" => frame(build_manual_frame(
            device,
            input["packet_type"].as_u64().unwrap() as u8,
        )),
        "buildCompleteParamSetFrame" => frame(build_complete_param_set_frame(
            device,
            &values_map(&input["values"]),
        )),
        "buildParamSetFrame" => {
            let pairs: Vec<(u16, u32)> = input["pairs"]
                .as_array()
                .unwrap()
                .iter()
                .map(|p| (p[0].as_u64().unwrap() as u16, p[1].as_u64().unwrap() as u32))
                .collect();
            frame(build_param_set_frame(device, &pairs))
        }
        "encodeParameterTimeOfDay" => encode_time_of_day(
            input["hour"].as_u64().unwrap() as u8,
            input["minute"].as_u64().unwrap() as u8,
            input["second"].as_u64().unwrap() as u8,
        )
        .map(Value::from),
        other => panic!("未知构造器 {other}"),
    }
}

fn error_matches(case: &Value, error: &FrameBuildError) -> bool {
    let message = case["message"].as_str().unwrap_or("");
    match (case["error_type"].as_str().unwrap(), error) {
        ("FormatException", FrameBuildError::InvalidDeviceId(m)) => m == message,
        ("FormatException", FrameBuildError::UnsupportedManualChannel(p)) => {
            u64::from(*p) == case["input"]["packet_type"].as_u64().unwrap_or(u64::MAX)
        }
        ("StateError", FrameBuildError::IncompleteParamSet) => true,
        ("RangeError", FrameBuildError::TimeOutOfRange) => true,
        _ => false,
    }
}

/// 14 个冻结夹具逐字节/逐值/逐错误文案零差异。
#[test]
fn control_frames_match_all_dart_host_control_fixtures() {
    let manifest = manifest("dart-host-control");
    let ids: Vec<String> = manifest["cases"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(ids.len(), 14);
    let mut mismatches = Vec::new();
    for id in &ids {
        let case = load_case("dart-host-control", id);
        let actual = run_case(&case);
        let ok = if case["ok"].as_bool().unwrap() {
            let expected = if case.get("hex").is_some() {
                case["hex"].clone()
            } else {
                case["value"].clone()
            };
            actual.as_ref().ok() == Some(&expected)
        } else {
            matches!(&actual, Err(e) if error_matches(&case, e))
        };
        println!("[case] {id}: {}", if ok { "match" } else { "MISMATCH" });
        if !ok {
            mismatches.push(format!("{id}: {actual:?}"));
        }
    }
    assert!(
        mismatches.is_empty(),
        "与 Dart oracle 不一致: {mismatches:#?}"
    );
}

/// D08：ASCII / 十六进制 token / Verilog 8'hXX 三种输入语法绑定同一 17 字节 raw。
#[test]
fn device_id_input_syntaxes_bind_same_raw() {
    let ascii = build_reset_frame(PROBE_DEVICE).unwrap();
    let hex_tokens =
        build_reset_frame("44 45 56 2D 50 52 4F 42 45 2D 30 30 30 30 30 30 31").unwrap();
    let hex_0x = build_reset_frame(
        "0x44,0x45,0x56,0x2D,0x50,0x52,0x4F,0x42,0x45,0x2D,0x30,0x30,0x30,0x30,0x30,0x30,0x31",
    )
    .unwrap();
    let verilog = build_reset_frame(
        "8'h44 8'h45 8'h56 8'h2D 8'h50 8'h52 8'h4F 8'h42 8'h45 8'h2D 8'h30 8'h30 8'h30 8'h30 8'h30 8'h30 8'h31",
    )
    .unwrap();
    assert_eq!(hex_tokens, ascii, "十六进制 token 与 ASCII 绑定同一 raw");
    assert_eq!(hex_0x, ascii, "0x 前缀 token 与 ASCII 绑定同一 raw");
    assert_eq!(verilog, ascii, "Verilog 8'hXX 与 ASCII 绑定同一 raw");
    assert_eq!(&ascii[2..19], &device_raw(PROBE_DEVICE));
    println!("[control-frames] id_syntaxes ok");
}

/// D08：非法中文/空/超长按 Flutter 行为返回错误，不得按 UTF-8 编码入帧。
#[test]
fn device_id_invalid_inputs_rejected_like_flutter() {
    let chinese = build_reset_frame("终端一号");
    assert!(
        matches!(chinese, Err(FrameBuildError::InvalidDeviceId(_))),
        "中文输入不得按 UTF-8 入帧，实际 {chinese:?}"
    );
    match build_reset_frame("   ") {
        Err(FrameBuildError::InvalidDeviceId(m)) => assert_eq!(m, "终端 ID 不能为空"),
        other => panic!("空 ID 文案不符: {other:?}"),
    }
    match build_param_read_frame("DEV-PROBE-00000012") {
        Err(FrameBuildError::InvalidDeviceId(m)) => assert_eq!(m, "终端 ID 不能超过 17 字节"),
        other => panic!("超长 ID 文案不符: {other:?}"),
    }
    // 短 ID 补零与夹具一致。
    let short = build_param_read_frame("DEV-1").unwrap();
    assert_eq!(
        hex::encode(short),
        load_case("dart-host-control", "device_id.short_padded")["hex"]
            .as_str()
            .unwrap()
    );
    println!("[control-frames] id_invalid ok");
}

#[test]
fn manual_channels_limited_to_approved_three() {
    for channel in [0x09u8, 0x0A, 0x0B] {
        assert!(build_manual_frame(PROBE_DEVICE, channel).is_ok());
    }
    for channel in [0x05u8, 0x35, 0x01, 0x55] {
        assert_eq!(
            build_manual_frame(PROBE_DEVICE, channel),
            Err(FrameBuildError::UnsupportedManualChannel(channel)),
            "通道 0x{channel:02x} 必须拒绝"
        );
    }
    println!("[control-frames] manual_channels ok");
}

#[test]
fn param_set_keeps_caller_order_and_complete_requires_ten_ascending() {
    let raw = build_param_set_frame(PROBE_DEVICE, &[(2, 0x1234_5678), (1, 0)]).unwrap();
    assert_eq!(
        hex::encode(raw),
        load_case("dart-host-control", "param_set.raw_order")["hex"]
            .as_str()
            .unwrap(),
        "保持调用方 pair 顺序"
    );
    let mut ten = BTreeMap::new();
    for id in 1..=10u16 {
        ten.insert(id, u32::from(id) * 100);
    }
    assert!(build_complete_param_set_frame(PROBE_DEVICE, &ten).is_ok());

    let mut nine = ten.clone();
    nine.remove(&10u16);
    assert_eq!(
        build_complete_param_set_frame(PROBE_DEVICE, &nine),
        Err(FrameBuildError::IncompleteParamSet),
        "缺项不得用未知键替换"
    );
    let mut substituted = nine.clone();
    substituted.insert(11, 1);
    assert_eq!(
        build_complete_param_set_frame(PROBE_DEVICE, &substituted),
        Err(FrameBuildError::IncompleteParamSet),
        "未知键替换缺失项必须拒绝"
    );
    println!("[control-frames] param_set ok");
}

#[test]
fn time_of_day_bcd_and_bounds() {
    assert_eq!(encode_time_of_day(0, 0, 0), Ok(0));
    assert_eq!(encode_time_of_day(23, 59, 59), Ok(0x235959));
    assert_eq!(encode_time_of_day(8, 5, 9), Ok(0x080509));
    for (h, m, s) in [(24u8, 0, 0), (0, 60, 0), (0, 0, 60), (99, 99, 99)] {
        assert_eq!(
            encode_time_of_day(h, m, s),
            Err(FrameBuildError::TimeOutOfRange),
            "{h}:{m}:{s} 越界必须拒绝"
        );
    }
    println!("[control-frames] bcd ok");
}

fn debug_frame_bytes(packet: u8, payload: &[u8]) -> Vec<u8> {
    let mut body = vec![0x55, 0x66];
    body.extend_from_slice(&device_raw(PROBE_DEVICE));
    body.push(0x03);
    body.push(packet);
    body.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    body.extend_from_slice(payload);
    let sum: u32 = body.iter().map(|b| u32::from(*b)).sum();
    body.extend_from_slice(&((sum & 0xFFFF) as u16).to_be_bytes());
    body
}

fn complete_param_payload() -> Vec<u8> {
    let mut payload = vec![0x00, 0x0A];
    for id in 1..=10u16 {
        payload.extend_from_slice(&id.to_be_bytes());
        payload.extend_from_slice(&(u32::from(id) * 7).to_be_bytes());
    }
    payload
}

/// D13：debug 严格单帧——精确长度、≤256、头/设备/帧类型/长度/校验、白名单 packet 与载荷。
#[test]
fn debug_frame_strict_single_frame_validation() {
    let bound = device_raw(PROBE_DEVICE);
    // 正例：空载荷白名单与完整十项参数信封。
    for packet in [0x01u8, 0x05, 0x09, 0x0A, 0x0B] {
        assert_eq!(
            validate_debug_frame(&debug_frame_bytes(packet, &[]), &bound),
            Ok(packet),
            "packet 0x{packet:02x} 空载荷应通过"
        );
    }
    assert_eq!(
        validate_debug_frame(&debug_frame_bytes(0x03, &complete_param_payload()), &bound),
        Ok(0x03),
        "完整十项参数信封应通过"
    );
    assert_eq!(
        validate_debug_frame(
            &unhex(
                load_case("dart-host-control", "reset.basic")["hex"]
                    .as_str()
                    .unwrap(),
            ),
            &bound
        ),
        Ok(0x01),
        "冻结夹具 reset.basic 应通过"
    );

    // 负例：空/过短/奇异长度。
    for (label, bytes) in [
        ("空", vec![]),
        ("过短", vec![0x55, 0x66, 0x44]),
        ("奇异长度", debug_frame_bytes(0x01, &[])[..20].to_vec()),
    ] {
        assert!(
            validate_debug_frame(&bytes, &bound).is_err(),
            "{label} 必须拒绝"
        );
    }
    // 尾部垃圾 / 双帧：不得用 parser 重同步或长度兼容放过额外字节。
    let mut tail_garbage = debug_frame_bytes(0x01, &[]);
    tail_garbage.push(0x00);
    assert!(
        validate_debug_frame(&tail_garbage, &bound).is_err(),
        "尾部垃圾必须拒绝"
    );
    let mut double = debug_frame_bytes(0x01, &[]);
    double.extend_from_slice(&debug_frame_bytes(0x01, &[]));
    assert!(
        validate_debug_frame(&double, &bound).is_err(),
        "双帧必须拒绝"
    );
    // 坏校验。
    let mut bad_sum = debug_frame_bytes(0x01, &[]);
    let last = bad_sum.len() - 1;
    bad_sum[last] ^= 0xFF;
    assert!(
        validate_debug_frame(&bad_sum, &bound).is_err(),
        "坏校验必须拒绝"
    );
    // 错设备绑定。
    let other = {
        let mut body = vec![0x55, 0x66];
        body.extend_from_slice(&device_raw(OTHER_DEVICE));
        body.push(0x03);
        body.push(0x01);
        body.extend_from_slice(&0u16.to_be_bytes());
        let sum: u32 = body.iter().map(|b| u32::from(*b)).sum();
        body.extend_from_slice(&((sum & 0xFFFF) as u16).to_be_bytes());
        body
    };
    assert!(
        validate_debug_frame(&other, &bound).is_err(),
        "错设备必须拒绝"
    );
    // 上行帧类型（0x04 控制应答 / 0x02 监测 / 0x06 工作状态）。
    for ft in [FRAME_CONTROL_ACK, 0x02, 0x06] {
        let mut up = debug_frame_bytes(0x01, &[]);
        up[19] = ft;
        let n = up.len();
        let sum: u32 = up[..n - 2].iter().map(|b| u32::from(*b)).sum();
        let checksum = ((sum & 0xFFFF) as u16).to_be_bytes();
        up[n - 2..].copy_from_slice(&checksum);
        assert!(
            validate_debug_frame(&up, &bound).is_err(),
            "上行帧类型 0x{ft:02x} 必须拒绝"
        );
    }
    // 不支持 packet 与空载荷 packet 带载荷。
    assert!(
        validate_debug_frame(&debug_frame_bytes(0x35, &[]), &bound).is_err(),
        "0x35 不在 debug 白名单"
    );
    assert!(
        validate_debug_frame(&debug_frame_bytes(0x07, &[]), &bound).is_err(),
        "0x07 不在 debug 白名单"
    );
    assert!(
        validate_debug_frame(&debug_frame_bytes(0x01, &[0x00]), &bound).is_err(),
        "空载荷 packet 带载荷必须拒绝"
    );
    // 参数信封不完整（k=1）或计数与长度不符。
    let mut incomplete = vec![0x00, 0x01];
    incomplete.extend_from_slice(&1u16.to_be_bytes());
    incomplete.extend_from_slice(&0u32.to_be_bytes());
    assert!(
        validate_debug_frame(&debug_frame_bytes(0x03, &incomplete), &bound).is_err(),
        "非完整十项信封必须拒绝"
    );
    let mut bad_count = complete_param_payload();
    bad_count[1] = 0x09;
    assert!(
        validate_debug_frame(&debug_frame_bytes(0x03, &bad_count), &bound).is_err(),
        "count 与长度不符必须拒绝"
    );
    // 超 256 字节。
    assert!(
        validate_debug_frame(&debug_frame_bytes(0x03, &vec![0u8; 240]), &bound).is_err(),
        "超 256 字节必须拒绝"
    );
    println!("[control-frames] debug_strict ok");
}

#[test]
fn control_frames_are_send_sync_types() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<FrameBuildError>();
    println!("[control-frames] send_sync ok");
}

/// D08 精确兼容：Dart trim 与分隔符集合含 U+00A0/U+FEFF 等 ECMAScript 空白。
#[test]
fn device_id_ecma_whitespace_and_trim_semantics() {
    // U+00A0 作为内部分隔符：十六进制 token 路径接受。
    let nbsp = build_reset_frame("44\u{00A0}45").unwrap();
    let mut expected_raw = vec![0x44u8, 0x45];
    expected_raw.resize(17, 0);
    assert_eq!(
        &nbsp[2..19],
        &expected_raw[..],
        "U+00A0 分隔的 hex token 应接受"
    );
    // U+FEFF 两端被 trim：与纯 ASCII 一致。
    let bom = build_param_read_frame("\u{FEFF}DEV-1\u{FEFF}").unwrap();
    let plain = build_param_read_frame("DEV-1").unwrap();
    assert_eq!(bom, plain, "U+FEFF 两端应被 trim");
    // 0X 大写前缀 token。
    let upper = build_reset_frame("0X44 0X45").unwrap();
    let mut raw44 = vec![0x44u8, 0x45];
    raw44.resize(17, 0);
    assert_eq!(&upper[2..19], &raw44[..]);
    // U+2028 行分隔符属 ECMAScript 空白。
    let ls = build_reset_frame("44\u{2028}45").unwrap();
    assert_eq!(&ls[2..19], &raw44[..]);
    // 非空白非 ASCII 普通名仍拒绝。
    assert!(matches!(
        build_reset_frame("终端\u{00A0}一号"),
        Err(FrameBuildError::InvalidDeviceId(_))
    ));
    println!("[control-frames] ecma_trim ok");
}

/// 参数帧载荷长度与 count 必须 checked：10922 可编码、10923/65536 明确拒绝且不 panic。
#[test]
fn param_set_payload_length_checked_no_silent_truncation() {
    let max_pairs: Vec<(u16, u32)> = (0..10922u16).map(|i| (i, u32::from(i))).collect();
    let frame = build_param_set_frame(PROBE_DEVICE, &max_pairs).unwrap();
    let declared = u16::from_be_bytes([frame[21], frame[22]]) as usize;
    assert_eq!(declared, 2 + 6 * 10922, "N 必须与实际载荷一致");
    assert_eq!(frame.len(), 23 + declared + 2);

    let over: Vec<(u16, u32)> = (0..10923u32).map(|i| ((i % 65535) as u16, i)).collect();
    assert!(
        matches!(
            build_param_set_frame(PROBE_DEVICE, &over),
            Err(FrameBuildError::ParamPayloadTooLarge)
        ),
        "10923 对必须明确拒绝"
    );
    let huge: Vec<(u16, u32)> = (0..65536u32).map(|i| ((i % 65535) as u16, 0)).collect();
    assert!(
        matches!(
            build_param_set_frame(PROBE_DEVICE, &huge),
            Err(FrameBuildError::ParamPayloadTooLarge)
        ),
        "65536 对 count 溢出必须拒绝"
    );
    println!("[control-frames] param_len_checked ok");
}

/// debug 0x03 信封：十项 ID 集合恰 1..=10 各一次，接受任意顺序；重复/漏项/未知 ID 拒绝。
#[test]
fn debug_param_envelope_accepts_any_order_but_exact_set() {
    let bound = device_raw(PROBE_DEVICE);
    let envelope = |ids: &[u16]| -> Vec<u8> {
        let mut payload = vec![];
        payload.extend_from_slice(&(ids.len() as u16).to_be_bytes());
        for (i, id) in ids.iter().enumerate() {
            payload.extend_from_slice(&id.to_be_bytes());
            payload.extend_from_slice(&(i as u32).to_be_bytes());
        }
        debug_frame_bytes(0x03, &payload)
    };
    let mut reversed: Vec<u16> = (1..=10).collect();
    reversed.reverse();
    assert_eq!(
        validate_debug_frame(&envelope(&reversed), &bound),
        Ok(0x03),
        "完整逆序应接受"
    );
    let shuffled = [3u16, 1, 7, 2, 9, 4, 10, 5, 8, 6];
    assert_eq!(validate_debug_frame(&envelope(&shuffled), &bound), Ok(0x03));
    let duplicated = [1u16, 1, 2, 3, 4, 5, 6, 7, 8, 9];
    assert!(
        validate_debug_frame(&envelope(&duplicated), &bound).is_err(),
        "重复 ID 拒绝"
    );
    let unknown = [1u16, 2, 3, 4, 5, 6, 7, 8, 9, 11];
    assert!(
        validate_debug_frame(&envelope(&unknown), &bound).is_err(),
        "未知 ID 拒绝"
    );
    println!("[control-frames] debug_permutation ok");
}

/// Dart `String.trim` 空白集与 RegExp `\s` 分隔符集不同：U+0085 只属于 trim；
/// U+180E/U+200B 两者都不属于；NBSP/BOM 语义保留。
#[test]
fn device_id_dart_trim_set_differs_from_separator_set() {
    let nel = build_param_read_frame("\u{0085}DEV-1\u{0085}").unwrap();
    assert_eq!(
        nel,
        build_param_read_frame("DEV-1").unwrap(),
        "两端 U+0085 应被 trim"
    );
    match build_reset_frame("\u{0085}") {
        Err(FrameBuildError::InvalidDeviceId(m)) => assert_eq!(m, "终端 ID 不能为空"),
        other => panic!("单独 U+0085 trim 后应为空: {other:?}"),
    }
    assert!(
        matches!(
            build_reset_frame("44\u{0085}45"),
            Err(FrameBuildError::InvalidDeviceId(_))
        ),
        "U+0085 不得加入内部 hex 分隔符集合"
    );
    for c in ['\u{180E}', '\u{200B}'] {
        let both = format!("{c}DEV-1{c}");
        assert!(
            matches!(
                build_reset_frame(&both),
                Err(FrameBuildError::InvalidDeviceId(_))
            ),
            "U+{:04X} 非 Dart 空白，两端不 trim",
            c as u32
        );
        let inner = format!("44{c}45");
        assert!(
            matches!(
                build_reset_frame(&inner),
                Err(FrameBuildError::InvalidDeviceId(_))
            ),
            "U+{:04X} 内部亦拒绝",
            c as u32
        );
    }
    assert_eq!(
        build_reset_frame("44\u{00A0}45").unwrap(),
        build_reset_frame("44 45").unwrap(),
        "NBSP 仍是内部 hex 分隔符"
    );
    assert_eq!(
        build_param_read_frame("\u{FEFF}DEV-1\u{FEFF}").unwrap(),
        build_param_read_frame("DEV-1").unwrap(),
        "BOM 两端 trim 保留"
    );
    println!("[control-frames] trim_vs_separator ok");
}
