//! P01-C 升级应答类型化诊断事件：信封门禁、已知/未知状态、raw 保留、截断不 panic。
//! 不访问 pending；不产 ACK；不声称 Dart 存在升级业务 decoder。

use protocol_core::{
    build_frame, decode_upgrade_ack, ParsedFrame, UpgradeAckEnvelopeError, UpgradeReportedStatus,
    FRAME_CONTROL_ACK,
};

const DEV: &str = "DEV-PROBE-0000001";

fn parse_one(bytes: &[u8]) -> ParsedFrame {
    let mut parser = protocol_core::FrameParser::new();
    let mut frames = parser.feed(bytes).expect("feed");
    assert_eq!(frames.len(), 1);
    frames.remove(0)
}

fn frame(ft: u8, pt: u8, payload: &[u8]) -> ParsedFrame {
    parse_one(&build_frame(DEV, ft, pt, payload).unwrap())
}

fn err(frame: &ParsedFrame) -> &'static str {
    match decode_upgrade_ack(frame) {
        Err(UpgradeAckEnvelopeError::NotUpgradeAck(message)) => message,
        Ok(event) => panic!("应拒绝，实际 {event:?}"),
    }
}

#[test]
fn known_statuses_mapped() {
    let ok = frame(FRAME_CONTROL_ACK, 0x07, &[0x00]);
    let event = decode_upgrade_ack(&ok).expect("00 为已知成功报告");
    assert_eq!(event.reported, UpgradeReportedStatus::ReportedSuccess);
    assert!(event.recognized_status);
    assert_eq!(event.success, Some(true));
    assert_eq!(event.status, 0x00);
    assert_eq!(event.packet_type, 0x07);
    assert_eq!(event.device_id, DEV);

    let fail = frame(FRAME_CONTROL_ACK, 0x07, &[0xFF]);
    let event = decode_upgrade_ack(&fail).expect("FF 为已知失败报告");
    assert_eq!(event.reported, UpgradeReportedStatus::ReportedFailure);
    assert!(event.recognized_status);
    assert_eq!(event.success, Some(false));
}

#[test]
fn unknown_status_keeps_diagnostic_without_success_bool() {
    for status in [0x03u8, 0x7F, 0x01, 0xFE] {
        let frame = frame(FRAME_CONTROL_ACK, 0x07, &[status]);
        let event = decode_upgrade_ack(&frame).expect("未知单状态仍保留诊断事件");
        assert_eq!(event.reported, UpgradeReportedStatus::UnknownStatus);
        assert!(!event.recognized_status);
        assert_eq!(event.success, None, "未知状态不得给可误当成功的 bool");
        assert_eq!(event.status, status);
        assert_eq!(event.raw, frame.raw, "raw 帧原样保留");
    }
}

#[test]
fn envelope_gate_rejects_other_directions_packets_lengths() {
    // 错方向：02 监测 / 06 工作状态 / 03 下行。
    assert!(err(&frame(0x02, 0x07, &[0x00])).contains("方向"));
    assert!(err(&frame(0x06, 0x07, &[0x00])).contains("方向"));
    assert!(err(&frame(0x03, 0x07, &[0x00])).contains("方向"));
    // 错 packet：复位 01 / 参数 03 / 参数读 05 / 基本设置 11 / 未知 35。
    for pt in [0x01u8, 0x03, 0x05, 0x11, 0x35] {
        assert!(err(&frame(FRAME_CONTROL_ACK, pt, &[0x00])).contains("报文类型"));
    }
    // 载荷长度：0 / 2 / 超长。
    assert!(err(&frame(FRAME_CONTROL_ACK, 0x07, &[])).contains("载荷"));
    assert!(err(&frame(FRAME_CONTROL_ACK, 0x07, &[0x00, 0x01])).contains("载荷"));
    assert!(err(&frame(FRAME_CONTROL_ACK, 0x07, &[0u8; 40])).contains("载荷"));
}

#[test]
fn device_raw_and_raw_preserved() {
    let frame = frame(FRAME_CONTROL_ACK, 0x07, &[0x00]);
    let event = decode_upgrade_ack(&frame).unwrap();
    assert_eq!(event.device_raw, frame.device_raw);
    assert_eq!(event.device_raw[0], b'D');
    assert_eq!(event.raw, frame.raw);
}

#[test]
fn truncated_feeds_and_no_panic() {
    let full = build_frame(DEV, FRAME_CONTROL_ACK, 0x07, &[0x00]).unwrap();
    // 缺尾不产帧；feed 到完整尾只产一次；重复完整帧保持解析事实（不去重）。
    let mut parser = protocol_core::FrameParser::new();
    assert!(parser.feed(&full[..full.len() - 1]).unwrap().is_empty());
    let frames = parser.feed(&full[full.len() - 1..]).unwrap();
    assert_eq!(frames.len(), 1);
    let mut parser = protocol_core::FrameParser::new();
    let doubled = [full.as_slice(), full.as_slice()].concat();
    assert_eq!(parser.feed(&doubled).unwrap().len(), 2, "重复帧如实解析");
    // 各截断长度直接构造 ParsedFrame 不 panic。
    let raw17 = parse_one(&full).device_raw;
    for len in 0..=3usize {
        let candidate = ParsedFrame {
            raw: full[..full.len().saturating_sub(2)].to_vec(),
            device_id: DEV.to_string(),
            device_raw: raw17,
            frame_type: FRAME_CONTROL_ACK,
            packet_type: 0x07,
            payload: vec![0x00; len],
            checksum: 0,
        };
        let _ = decode_upgrade_ack(&candidate);
    }
}

#[test]
fn no_ack_emitted_by_typed_decode() {
    // 类型化解码不产 ACK：沿冻结 validate/build 路径 04/07 的 ack 为 null。
    let frame = frame(FRAME_CONTROL_ACK, 0x07, &[0x00]);
    let validation = protocol_core::validate_frame_for_ack(frame.clone(), None, 0);
    assert!(validation.valid);
    assert_eq!(validation.error_code, None);
    assert!(protocol_core::build_validated_ack(&validation, false).is_none());
    let _ = decode_upgrade_ack(&frame).unwrap();
}
