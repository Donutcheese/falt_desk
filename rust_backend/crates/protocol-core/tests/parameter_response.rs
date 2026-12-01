//! P01-A 严格参数应答解码：识别/解码分层、合法失败事件、文案逐项对齐、边界不 panic。
//! 真源：`parameter_codec.dart`（只读）；错误文案与 Dart `FormatException` 一致。

use protocol_core::{
    build_frame, decode_parameter_ack, is_parameter_ack_envelope, ParameterAck,
    ParameterAckDecodeError, ParsedFrame, FRAME_CONTROL_ACK,
};

const DEV: &str = "DEV-PROBE-0000001";

fn parse_one(bytes: &[u8]) -> ParsedFrame {
    let mut parser = protocol_core::FrameParser::new();
    let mut frames = parser.feed(bytes).expect("feed");
    assert_eq!(frames.len(), 1, "应恰好解析出一帧");
    frames.remove(0)
}

fn ack_frame(packet: u8, payload: &[u8]) -> ParsedFrame {
    parse_one(&build_frame(DEV, FRAME_CONTROL_ACK, packet, payload).unwrap())
}

fn items(pairs: &[(u16, u32)]) -> Vec<u8> {
    let mut payload = vec![0x00];
    payload.extend_from_slice(&(pairs.len() as u16).to_be_bytes());
    for (id, value) in pairs {
        payload.extend_from_slice(&id.to_be_bytes());
        payload.extend_from_slice(&value.to_be_bytes());
    }
    payload
}

fn ten() -> Vec<(u16, u32)> {
    (1..=10u16).map(|id| (id, u32::from(id) * 100)).collect()
}

fn err_message(result: Result<ParameterAck, ParameterAckDecodeError>) -> String {
    match result {
        Err(error) => {
            assert_eq!(error.error_type(), "FormatException");
            error.message().to_string()
        }
        Ok(ack) => panic!("应拒绝，实际 {ack:?}"),
    }
}

#[test]
fn envelope_and_decode_are_layered() {
    // 63 字节但重复 ID：识别器为真，严格解码拒绝。
    let mut pairs = ten();
    pairs[1] = (1, 7);
    let frame = ack_frame(0x05, &items(&pairs));
    assert!(is_parameter_ack_envelope(&frame), "63 字节零状态是信封");
    assert_eq!(
        err_message(decode_parameter_ack(&frame)),
        "参数编号重复: 0x0001"
    );
    // 未知 ID：信封为真，解码拒绝。
    let mut unknown = ten();
    unknown[9] = (11, 1);
    let frame = ack_frame(0x05, &items(&unknown));
    assert!(is_parameter_ack_envelope(&frame));
    assert_eq!(
        err_message(decode_parameter_ack(&frame)),
        "未知参数编号: 0x000B"
    );
}

#[test]
fn envelope_negatives() {
    // count0 / count1 不是信封；10/600 手动波形形状不得误当参数信封。
    assert!(!is_parameter_ack_envelope(&ack_frame(
        0x05,
        &[0x00, 0x00, 0x00]
    )));
    assert!(!is_parameter_ack_envelope(&ack_frame(
        0x05,
        &items(&[(1, 1)])
    )));
    assert!(!is_parameter_ack_envelope(&ack_frame(0x05, &[0u8; 10])));
    assert!(!is_parameter_ack_envelope(&ack_frame(0x05, &[0u8; 600])));
    assert!(!is_parameter_ack_envelope(&ack_frame(0x05, &[])));
    assert!(!is_parameter_ack_envelope(&ack_frame(0x01, &[0x00])));
    // count0/1 解码亦拒绝（长度/十项规则），不得成为成功事件。
    assert_eq!(
        err_message(decode_parameter_ack(&ack_frame(0x05, &[0x00, 0x00, 0x00]))),
        "参数应答必须返回 10 项，实际=0"
    );
    assert_eq!(
        err_message(decode_parameter_ack(&ack_frame(0x05, &items(&[(1, 1)])))),
        "参数应答必须返回 10 项，实际=1"
    );
    // 10/600 手动形状解码不得成功：按长度不匹配拒绝。
    let manual = ack_frame(0x05, &[0u8; 600]);
    assert!(err_message(decode_parameter_ack(&manual)).starts_with("参数应答长度不匹配"));
}

#[test]
fn failure_event_is_ok_with_empty_values() {
    for packet in [0x05u8, 0x03] {
        for status in [0x03u8, 0xFF] {
            let frame = ack_frame(packet, &[status]);
            assert!(
                !is_parameter_ack_envelope(&frame) || status == 0x03 || status == 0xFF,
                "非零单字节是信封"
            );
            assert!(is_parameter_ack_envelope(&frame), "非零单字节为合法信封");
            let ack = decode_parameter_ack(&frame).expect("合法失败事件不是解码错误");
            assert!(!ack.success());
            assert_eq!(ack.status, status);
            assert_eq!(ack.packet_type, packet);
            assert_eq!(ack.device_id, DEV);
            assert!(ack.values.is_empty(), "失败事件 values 为空");
        }
    }
}

#[test]
fn failure_with_extra_payload_rejected() {
    assert_eq!(
        err_message(decode_parameter_ack(&ack_frame(0x05, &[0x03, 0x00]))),
        "失败参数应答只能包含状态字节"
    );
}

#[test]
fn missing_status_and_wrong_packet_rejected() {
    assert_eq!(
        err_message(decode_parameter_ack(&ack_frame(0x05, &[]))),
        "参数应答缺少状态字节"
    );
    assert_eq!(
        err_message(decode_parameter_ack(&ack_frame(0x01, &[0x00]))),
        "不是参数读取或参数设置应答"
    );
    assert_eq!(
        err_message(decode_parameter_ack(&ack_frame(0x55, &[0x00]))),
        "不是参数读取或参数设置应答"
    );
}

#[test]
fn success_ten_items_order_independent_and_raw_preserved() {
    let mut pairs = ten();
    pairs.reverse();
    let frame = ack_frame(0x05, &items(&pairs));
    let ack = decode_parameter_ack(&frame).expect("逆序十项应成功");
    assert!(ack.success());
    assert_eq!(ack.values.len(), 10);
    for (id, value) in ten() {
        assert_eq!(ack.values.get(&id), Some(&value), "原数值保留不转换");
    }
    // 值域边界原样保留。
    let bounds = vec![
        (1u16, 0u32),
        (2, u32::MAX),
        (3, 1),
        (4, 0x7FFF_FFFF),
        (5, 0x8000_0000),
        (6, 100),
        (7, 600),
        (8, 0x00FF_00FF),
        (9, 0xF0F0_F0F0),
        (10, 42),
    ];
    let frame = ack_frame(0x03, &items(&bounds));
    let ack = decode_parameter_ack(&frame).expect("04/03 成功十项");
    assert_eq!(ack.values.get(&2), Some(&u32::MAX));
    assert_eq!(ack.values.get(&1), Some(&0));
    assert_eq!(ack.packet_type, 0x03);
}

#[test]
fn length_count_and_truncation_messages() {
    // 状态 0 + count=10 但只有 9 项：长度不匹配文案含数量/实际/期望。
    let mut short = vec![0x00u8];
    short.extend_from_slice(&10u16.to_be_bytes());
    for (id, value) in ten()[..9].iter() {
        short.extend_from_slice(&id.to_be_bytes());
        short.extend_from_slice(&value.to_be_bytes());
    }
    assert_eq!(
        err_message(decode_parameter_ack(&ack_frame(0x05, &short))),
        "参数应答长度不匹配: 数量=10，实际=57，期望=63"
    );
    // count=9 且 9 项：十项规则拒绝。
    let mut nine = items(&ten()[..9]);
    nine[1] = 0x00;
    nine[2] = 0x09;
    assert_eq!(
        err_message(decode_parameter_ack(&ack_frame(0x05, &nine))),
        "参数应答必须返回 10 项，实际=9"
    );
    // 状态 0 但仅 2 字节：缺数量字段。
    assert_eq!(
        err_message(decode_parameter_ack(&ack_frame(0x05, &[0x00, 0x00]))),
        "成功参数应答缺少数量字段"
    );
}

#[test]
fn truncated_slices_never_panic() {
    // 帧级残缺由 parser 缓冲（不产帧）；解码器 robustness 用直接构造的 ParsedFrame 覆盖。
    let full = build_frame(DEV, FRAME_CONTROL_ACK, 0x05, &items(&ten())).unwrap();
    let raw17 = parse_one(&full).device_raw;
    for len in 0..full.len() {
        let payload_end = len.saturating_sub(2).min(full.len() - 2).max(23);
        let frame = ParsedFrame {
            raw: full[..len].to_vec(),
            device_id: DEV.to_string(),
            device_raw: raw17,
            frame_type: FRAME_CONTROL_ACK,
            packet_type: 0x05,
            payload: full[23..payload_end].to_vec(),
            checksum: 0,
        };
        let _ = decode_parameter_ack(&frame);
        let _ = is_parameter_ack_envelope(&frame);
    }
    // 截断载荷（帧完整、payload 截断）逐长度不 panic。
    let payload = items(&ten());
    for len in 0..payload.len() {
        let frame = ack_frame(0x05, &payload[..len]);
        let _ = decode_parameter_ack(&frame);
        let _ = is_parameter_ack_envelope(&frame);
    }
    // 超长 payload 不 panic。
    let mut over = items(&ten());
    over.extend_from_slice(&[0u8; 64]);
    let _ = decode_parameter_ack(&ack_frame(0x05, &over));
}

#[test]
fn device_raw_preserved() {
    let frame = ack_frame(0x05, &items(&ten()));
    let ack = decode_parameter_ack(&frame).unwrap();
    assert_eq!(ack.device_raw, frame.device_raw);
    assert_eq!(ack.device_raw[0], b'D');
    assert_eq!(ack.device_raw[16], b'1');
}
