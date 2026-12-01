use protocol_core::*;

const DEVICE: &str = "WFL25-20260705001";
const CLOCK: [u8; 12] = [
    0x26, 0x09, 0x30, 0x12, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
];

fn send_number(serial: u32) -> [u8; 6] {
    [
        0x26,
        0x09,
        0x30,
        ((serial >> 16) & 0xFF) as u8,
        ((serial >> 8) & 0xFF) as u8,
        (serial & 0xFF) as u8,
    ]
}

fn fixed_current(samples: &[i16], packet: u8, serial: u32) -> Vec<u8> {
    let payload = build_monitor_payload(
        samples,
        packet,
        1,
        1,
        samples.len() as u16,
        1,
        1,
        1,
        true,
        &CLOCK,
        &send_number(serial),
        Some(MONITOR_WAVEFORM_BYTES_PER_PACKET),
    );
    assert_eq!(payload.len(), MONITOR_FIXED_PAYLOAD_LEN);
    build_frame(DEVICE, FRAME_MONITOR, packet, &payload).unwrap()
}

fn dynamic_current(
    samples: &[i16],
    packet: u8,
    seg: u8,
    total: u8,
    points: u16,
    serial: u32,
) -> Vec<u8> {
    let payload = build_monitor_payload(
        samples,
        packet,
        seg,
        total,
        points,
        2,
        1,
        1,
        true,
        &CLOCK,
        &send_number(serial),
        None,
    );
    build_frame(DEVICE, FRAME_MONITOR, packet, &payload).unwrap()
}

fn ack_of(frame: &[u8]) -> Option<Vec<u8>> {
    let mut parser = FrameParser::new();
    let parsed = parser.feed(frame).unwrap();
    assert_eq!(parsed.len(), 1);
    let mut seq = MonitorSequenceContext::new();
    let (_validation, decision) = decide_ack(parsed.into_iter().next().unwrap(), Some(&mut seq), 0);
    decision.bytes
}

#[test]
fn fixed_1015_current_ack_is_02_same_packet_and_raw_device() {
    let frame = fixed_current(&[1, -2, 32767, -32768], MONITOR_TW_CURRENT, 1);
    assert_eq!(frame.len(), MONITOR_FIXED_PACKET_LEN);
    let ack = ack_of(&frame).expect("监测帧必须应答");
    assert_eq!(ack[OFF_FRAME_TYPE], FRAME_MONITOR_ACK);
    assert_eq!(ack[OFF_PACKET_TYPE], MONITOR_TW_CURRENT);
    assert_eq!(
        &ack[OFF_DEVICE_ID..OFF_DEVICE_ID + 17],
        &frame[OFF_DEVICE_ID..OFF_DEVICE_ID + 17]
    );
    assert_eq!(
        u16::from_be_bytes([ack[OFF_PAYLOAD_LEN], ack[OFF_PAYLOAD_LEN + 1]]),
        1
    );
    assert_eq!(ack[OFF_PAYLOAD], 0x00);
    assert_eq!(ack.len(), FIXED_HEADER_LEN + 1 + 2);
    let mut parser = FrameParser::new();
    let parsed = parser.feed(&frame).unwrap().remove(0);
    let mut seq = MonitorSequenceContext::new();
    let (validation, _) = decide_ack(parsed, Some(&mut seq), 0);
    let monitor = validation.monitor.unwrap();
    assert_eq!(monitor.channel_count, 1);
    assert_eq!(monitor.encoding, WaveEncoding::I16BeSingle);
    assert_eq!(&monitor.samples[..4], &[1, -2, 32767, -32768]);
    assert_eq!(monitor.sample_rate_unit, "MHz");
    assert_eq!(monitor.ratio_u32, 1);
    assert!(monitor.samples.len() < 480 || monitor.samples.iter().skip(4).all(|v| *v == 0));
    assert_eq!(monitor.samples.len(), 4, "固定末包必须裁掉填充零");
}

#[test]
fn length_divisible_by_six_stays_single_channel() {
    let samples = [1, 2, 3, 4, 5, 6];
    let frame = dynamic_current(&samples, MONITOR_HIDDEN_CURRENT, 1, 1, 6, 3);
    let mut parser = FrameParser::new();
    let parsed = parser.feed(&frame).unwrap().remove(0);
    let (validation, decision) = decide_ack(parsed, Some(&mut MonitorSequenceContext::new()), 0);
    assert_eq!(decision.bytes.unwrap()[OFF_PAYLOAD], 0x00);
    let monitor = validation.monitor.unwrap();
    assert_eq!(monitor.channel_count, 1);
    assert_eq!(
        monitor.samples,
        samples.iter().copied().map(i32::from).collect::<Vec<_>>()
    );
}

#[test]
fn power_frequency_voltage_is_unsigned16() {
    let samples = [0u16, 1, 32768, 65535];
    let payload =
        build_unsigned_monitor_payload(&samples, 1, 1, 4, 4, 1, true, &CLOCK, &send_number(1));
    let frame = build_frame(DEVICE, FRAME_MONITOR, MONITOR_PF_VOLTAGE, &payload).unwrap();
    let mut parser = FrameParser::new();
    let parsed = parser.feed(&frame).unwrap().remove(0);
    let (validation, decision) = decide_ack(parsed, None, 0);
    assert!(decision.bytes.unwrap()[OFF_FRAME_TYPE] == FRAME_MONITOR_ACK);
    let monitor = validation.monitor.unwrap();
    assert_eq!(monitor.encoding, WaveEncoding::U16BeSingle);
    assert_eq!(monitor.samples, vec![0, 1, 32768, 65535]);
    assert_eq!(monitor.sample_rate_unit, "kHz");
    assert!((monitor.sample_rate_hz - 4_000.0).abs() < 1e-9);
}

#[test]
fn heartbeat_and_bad_checksum_do_not_ack() {
    let heartbeat = build_frame(DEVICE, FRAME_WORK_STATUS, WS_HEARTBEAT, &[]).unwrap();
    assert!(ack_of(&heartbeat).is_none());
    let mut broken = fixed_current(&[1, 2], MONITOR_PF_CURRENT, 1);
    let last = broken.len() - 1;
    broken[last] ^= 0xFF;
    let mut parser = FrameParser::new();
    assert!(parser.feed(&broken).unwrap().is_empty());
}

#[test]
fn work_status_uses_06_and_unknown_packet_is_ff() {
    let basic = build_frame(DEVICE, FRAME_WORK_STATUS, WS_BASIC_INFO, &vec![0u8; 202]).unwrap();
    let ack = ack_of(&basic).unwrap();
    assert_eq!(ack[OFF_FRAME_TYPE], FRAME_WORK_STATUS_ACK);
    assert_eq!(ack[OFF_PAYLOAD], 0x00);
    let short = build_frame(DEVICE, FRAME_WORK_STATUS, WS_BASIC_INFO, &[0u8; 10]).unwrap();
    assert_eq!(ack_of(&short).unwrap()[OFF_PAYLOAD], 0xFF);
    let unknown = build_frame(DEVICE, FRAME_WORK_STATUS, 0x7F, &[0]).unwrap();
    let mut parser = FrameParser::new();
    let parsed = parser.feed(&unknown).unwrap();
    assert_eq!(parsed.len(), 1, "未定义工作状态仍成帧");
    let ack = decide_ack(parsed.into_iter().next().unwrap(), None, 0)
        .1
        .bytes
        .unwrap();
    assert_eq!(ack[OFF_FRAME_TYPE], FRAME_WORK_STATUS_ACK);
    assert_eq!(ack[OFF_PAYLOAD], 0xFF);
}

#[test]
fn delayed_tail_4151_acks_only_after_complete_frame() {
    let samples = vec![7i16; 2048];
    let frame = dynamic_current(&samples, MONITOR_TW_CURRENT, 1, 1, 2048, 9);
    assert_eq!(frame.len(), 4151, "2048 点动态帧应为 4151 字节");
    let mut parser = FrameParser::new();
    assert!(parser.feed(&frame[..4096]).unwrap().is_empty());
    let parsed = parser.feed(&frame[4096..]).unwrap();
    assert_eq!(parsed.len(), 1);
    let (validation, decision) = decide_ack(parsed.into_iter().next().unwrap(), None, 0);
    assert_eq!(decision.bytes.unwrap()[OFF_PAYLOAD], 0x00);
    assert_eq!(validation.monitor.unwrap().samples.len(), 2048);
}

#[test]
fn sequence_capacity_conflict_and_tombstone() {
    let mut seq = MonitorSequenceContext::new();
    for index in 0..32 {
        let mut clock = CLOCK;
        clock[11] = index;
        let payload = build_monitor_payload(
            &[1, 2],
            MONITOR_TW_CURRENT,
            1,
            2,
            4,
            1,
            1,
            1,
            true,
            &clock,
            &send_number(1),
            None,
        );
        let frame = build_frame(DEVICE, FRAME_MONITOR, MONITOR_TW_CURRENT, &payload).unwrap();
        let parsed = FrameParser::new().feed(&frame).unwrap().remove(0);
        let (_, decision) = decide_ack(parsed, Some(&mut seq), 1_000);
        assert_eq!(decision.bytes.unwrap()[OFF_PAYLOAD], 0x00);
    }
    assert_eq!(seq.sequence_count(), 32);
    let mut clock = CLOCK;
    clock[5] = 40;
    let payload = build_monitor_payload(
        &[1, 2],
        MONITOR_TW_CURRENT,
        1,
        2,
        4,
        1,
        1,
        1,
        true,
        &clock,
        &send_number(1),
        None,
    );
    let frame = build_frame(DEVICE, FRAME_MONITOR, MONITOR_TW_CURRENT, &payload).unwrap();
    let parsed = FrameParser::new().feed(&frame).unwrap().remove(0);
    let (validation, decision) = decide_ack(parsed, Some(&mut seq), 1_000);
    assert_eq!(validation.error_code, Some("monitor_sequence_capacity"));
    assert_eq!(decision.bytes.unwrap()[OFF_PAYLOAD], 0xFF);

    let mut clock = CLOCK;
    clock[4] = 1;
    let first = build_monitor_payload(
        &[9, 8],
        MONITOR_PF_CURRENT,
        1,
        1,
        2,
        50,
        1,
        3,
        true,
        &clock,
        &send_number(1),
        None,
    );
    let frame = build_frame(DEVICE, FRAME_MONITOR, MONITOR_PF_CURRENT, &first).unwrap();
    let parsed = FrameParser::new().feed(&frame).unwrap().remove(0);
    assert_eq!(
        decide_ack(parsed, Some(&mut seq), 2_000).1.bytes.unwrap()[OFF_PAYLOAD],
        0x00
    );
    let conflict = build_monitor_payload(
        &[9, 8],
        MONITOR_PF_CURRENT,
        1,
        1,
        2,
        60,
        1,
        3,
        true,
        &clock,
        &send_number(2),
        None,
    );
    let frame = build_frame(DEVICE, FRAME_MONITOR, MONITOR_PF_CURRENT, &conflict).unwrap();
    let parsed = FrameParser::new().feed(&frame).unwrap().remove(0);
    let (validation, decision) = decide_ack(parsed, Some(&mut seq), 2_100);
    assert_eq!(validation.error_code, Some("monitor_sequence_declaration"));
    assert_eq!(decision.bytes.unwrap()[OFF_PAYLOAD], 0xFF);
    assert!(seq.completed_sequence_count() > 0);
    seq.prune(2_100 + 30_000);
    assert_eq!(seq.completed_sequence_count(), 0);
}

#[test]
fn assembly_duplicate_conflict_and_publish_throttle() {
    let mut assembler = WaveformAssembler::new();
    let mut parser = FrameParser::new();
    let first = dynamic_current(&[1, 2, 3, 4], MONITOR_TW_CURRENT, 1, 2, 8, 1);
    let second = dynamic_current(&[5, 6, 7, 8], MONITOR_TW_CURRENT, 2, 2, 8, 2);
    let parsed = parser.feed(&first).unwrap().remove(0);
    let (validation, ack) = decide_ack(parsed, None, 0);
    assert_eq!(ack.bytes.as_ref().unwrap()[OFF_PAYLOAD], 0x00);
    let event = validation.monitor.unwrap();
    let published = assembler.accept("COM", &event, 0);
    assert_eq!(published.publish, PublishDecision::Immediate);
    let again = assembler.accept("COM", &event, 100);
    assert_eq!(again.status, AssemblyStatus::Duplicate);
    assert_eq!(again.samples.len(), 4);
    let parsed = FrameParser::new().feed(&second).unwrap().remove(0);
    let (validation, _) = decide_ack(parsed, None, 0);
    let done = assembler.accept("COM", validation.monitor.as_ref().unwrap(), 200);
    assert_eq!(done.status, AssemblyStatus::Completed);
    assert_eq!(done.samples, vec![1, 2, 3, 4, 5, 6, 7, 8]);
    let mut open = WaveformAssembler::new();
    let head = dynamic_current(&[1, 2], MONITOR_TW_CURRENT, 1, 2, 4, 1);
    let parsed = FrameParser::new().feed(&head).unwrap().remove(0);
    let (validation, _) = decide_ack(parsed, None, 0);
    let original = validation.monitor.unwrap();
    assert_eq!(
        open.accept("COM", &original, 0).status,
        AssemblyStatus::Accepted
    );
    let mut changed = original.clone();
    changed.samples = vec![9, 9];
    changed.waveform_bytes = vec![0, 9, 0, 9];
    assert_eq!(
        open.accept("COM", &changed, 50).status,
        AssemblyStatus::Rejected
    );
}

#[test]
fn offline_abc_does_not_change_wire_default() {
    let packed = decode_packed12_abc(&[0x00, 0x80, 0x00, 0x80, 0x00, 0x80]).unwrap();
    assert_eq!(packed, vec![[0, 0, 0]]);
    let le = decode_i16_le_abc(&[0x01, 0x00, 0x02, 0x00, 0x03, 0x00]).unwrap();
    assert_eq!(le, vec![[1, 2, 3]]);
}

#[test]
fn extended_rate_is_two_byte_khz() {
    let payload = build_monitor_payload(
        &[4, 5],
        MONITOR_TW_CURRENT,
        1,
        1,
        2,
        500,
        2,
        7,
        false,
        &CLOCK,
        &send_number(1),
        None,
    );
    let frame = build_frame(DEVICE, FRAME_MONITOR, MONITOR_TW_CURRENT, &payload).unwrap();
    let parsed = FrameParser::new().feed(&frame).unwrap().remove(0);
    let monitor = decide_ack(parsed, None, 0).0.monitor.unwrap();
    assert_eq!(monitor.sample_rate, 500);
    assert_eq!(monitor.sample_rate_unit, "kHz");
    assert!((monitor.sample_rate_hz - 500_000.0).abs() < 1e-6);
    assert!(!monitor.gps_valid);
    assert_eq!(monitor.ratio_u32, 7);
}

#[test]
fn random_slices_do_not_change_frame() {
    let frame = dynamic_current(&[11, -11, 0, 42], MONITOR_PF_CURRENT, 1, 1, 4, 4);
    let expected = FrameParser::new().feed(&frame).unwrap().remove(0).raw;
    for split in 0..=frame.len() {
        let mut parser = FrameParser::new();
        let mut frames = parser.feed(&frame[..split]).unwrap();
        frames.extend(parser.feed(&frame[split..]).unwrap());
        assert_eq!(frames.len(), 1, "split {split}");
        assert_eq!(frames[0].raw, expected);
    }
}

// ======================================================================
// T02-CLOSE 第一阶段补充（QA-T02-matrix v1 编号写在测试名与注释中）。
// 真值：Flutter 冻结源码语义（经 tests/oracle/test_assembly_differential.py 差分确认）、
// 冻结金样与手算字面字节。Rust 若与 Dart 不同，测试仍按 Dart 写并在报告中列出。
// ======================================================================

fn clock_with(tail: u16) -> [u8; 12] {
    let mut clock = CLOCK;
    clock[10] = (tail >> 8) as u8;
    clock[11] = (tail & 0xFF) as u8;
    clock
}

#[allow(clippy::too_many_arguments)]
fn monitor_frame(
    device: &str,
    samples: &[i16],
    packet: u8,
    seg: u8,
    total: u8,
    points: u16,
    clock: &[u8; 12],
    serial: u32,
) -> Vec<u8> {
    let payload = build_monitor_payload(
        samples,
        packet,
        seg,
        total,
        points,
        2,
        1,
        1,
        true,
        clock,
        &send_number(serial),
        None,
    );
    build_frame(device, FRAME_MONITOR, packet, &payload).unwrap()
}

fn parse_one(frame: &[u8]) -> ParsedFrame {
    let mut frames = FrameParser::new().feed(frame).unwrap();
    assert_eq!(frames.len(), 1);
    frames.remove(0)
}

fn event_of(frame: &[u8]) -> MonitorEvent {
    decide_ack(parse_one(frame), None, 0).0.monitor.unwrap()
}

fn seg_event(seg: u8, total: u8, samples: &[i16], clock: &[u8; 12], serial: u32) -> MonitorEvent {
    let points = u16::from(total) * samples.len() as u16;
    event_of(&monitor_frame(
        DEVICE,
        samples,
        MONITOR_TW_CURRENT,
        seg,
        total,
        points,
        clock,
        serial,
    ))
}

fn ack_status(
    seq: &mut MonitorSequenceContext,
    frame: &[u8],
    now_ms: i64,
) -> (u8, Option<&'static str>) {
    let (validation, decision) = decide_ack(parse_one(frame), Some(seq), now_ms);
    (decision.bytes.unwrap()[OFF_PAYLOAD], validation.error_code)
}

// ---------------------------------------------------------------- D：离线 ABC 解码
// 真值：ningxia net_faultlocation/decode/all_file_decoder.py（ceju 经 shared.decode 调用）
// + 金样 decode.truncated_tail + QA 手算向量（QA-T02-matrix §5A）。

#[test]
fn d02_packed12_sign_boundaries_hand_vectors() {
    // ((b1 << 4) | b0) - 0x800：0x000→-2048，0x7FF→-1，0x800→0，0x801→1，0xFFF→2047。
    let bytes = [
        0x00, 0x00, 0x0F, 0x7F, 0x00, 0x80, // A=0x000, B=0x7FF, C=0x800
        0x01, 0x80, 0x0F, 0xFF, 0x00, 0x00, // A=0x801, B=0xFFF, C=0x000
    ];
    assert_eq!(
        decode_packed12_abc(&bytes).unwrap(),
        vec![[-2048, -1, 0], [1, 2047, -2048]]
    );
}

#[test]
fn d02_d05_gold_header_packed12_data_section_literal() {
    // algorithm-gold/cases/decode.header_packed12 头部之后的数据区（手抄字面量）。
    let data = [
        0x01, 0x80, 0x02, 0x80, 0x03, 0x80, 0x0F, 0x7F, 0x0E, 0x7F, 0x0D, 0x7F,
    ];
    let points = decode_packed12_abc(&data).unwrap();
    assert_eq!(points, vec![[1, 2, 3], [-1, -2, -3]]);
    let a: Vec<i32> = points.iter().map(|p| p[0]).collect();
    let b: Vec<i32> = points.iter().map(|p| p[1]).collect();
    let c: Vec<i32> = points.iter().map(|p| p[2]).collect();
    assert_eq!((a, b, c), (vec![1, -1], vec![2, -2], vec![3, -3]));
}

#[test]
fn d03_packed12_low_byte_above_0x0f_overlaps_like_ningxia_decoder() {
    // 真值 ningxia net_faultlocation all_file_decoder.py:99-101 不掩码低字节：
    // b0=0x1F, b1=0x80 → 0x81F-0x800=31。
    // Dart all_packager.dart:199-200 掩码低半字节会得到 15，属已记录分歧，不是真值。
    let bytes = [0x1F, 0x80, 0xF0, 0x80, 0xFF, 0x7F];
    assert_eq!(
        decode_packed12_abc(&bytes).unwrap(),
        vec![[31, 0x8F0 - 0x800, 0x7FF - 0x800]]
    );
}

#[test]
fn d04_le16_sign_boundaries_hand_vectors() {
    let bytes = [
        0x00, 0x80, 0xFF, 0x7F, 0xFF, 0xFF, // -32768, 32767, -1
        0x01, 0x00, 0x00, 0x00, 0xFE, 0xFF, // 1, 0, -2
    ];
    assert_eq!(
        decode_i16_le_abc(&bytes).unwrap(),
        vec![[-32768, 32767, -1], [1, 0, -2]]
    );
}

#[test]
fn d05_channel_order_offsets_0_2_4_detect_swap() {
    // 三通道取互不相同的非零值，A/C 或 A/B 互换都会失败。
    let packed = [0x05, 0x80, 0x0A, 0x7F, 0x64, 0x80];
    assert_eq!(decode_packed12_abc(&packed).unwrap(), vec![[5, -6, 100]]);
    let le = [0x11, 0x00, 0xDE, 0xFF, 0x00, 0x01];
    assert_eq!(decode_i16_le_abc(&le).unwrap(), vec![[17, -34, 256]]);
}

#[test]
fn d06_truncated_tail_drops_partial_point_gold_decode_truncated_tail() {
    // decode.truncated_tail：12 字节完整数据 + 1 个尾随字节 0x99，金样期望 2 点。
    let data = [
        0x01, 0x80, 0x02, 0x80, 0x03, 0x80, 0x0F, 0x7F, 0x0E, 0x7F, 0x0D, 0x7F, 0x99,
    ];
    assert_eq!(
        decode_packed12_abc(&data).unwrap(),
        vec![[1, 2, 3], [-1, -2, -3]]
    );
    for extra in 1..6 {
        let len = 6 + extra;
        assert_eq!(
            decode_packed12_abc(&data[..len]).unwrap().len(),
            1,
            "len {len}"
        );
        assert_eq!(
            decode_i16_le_abc(&data[..len]).unwrap().len(),
            1,
            "len {len}"
        );
    }
    assert_eq!(decode_i16_le_abc(&data).unwrap().len(), 2);
}

#[test]
fn d07_empty_and_shorter_than_one_point_is_none() {
    let bytes = [0x01u8, 0x80, 0x02, 0x80, 0x03];
    for len in 0..6 {
        assert!(decode_packed12_abc(&bytes[..len]).is_none(), "len {len}");
        assert!(decode_i16_le_abc(&bytes[..len]).is_none(), "len {len}");
    }
}

#[test]
fn d02_point_count_is_len_div_6() {
    let bytes = vec![0x00u8; 6 * 7 + 4];
    assert_eq!(decode_packed12_abc(&bytes).unwrap().len(), 7);
    assert_eq!(decode_i16_le_abc(&bytes).unwrap().len(), 7);
}

// ---------------------------------------------------------------- A：组包 / 发布

#[test]
fn a02_restart_resets_publish_throttle() {
    // Flutter waveform_assembler.dart:110-112：restarted 时移除节流戳。
    let mut assembler = WaveformAssembler::new();
    let first = assembler.accept("COM", &seg_event(1, 3, &[1, 2, 3, 4], &CLOCK, 1), 0);
    assert_eq!(first.publish, PublishDecision::Immediate);
    let restarted = assembler.accept("COM", &seg_event(1, 3, &[5, 6, 7, 8], &CLOCK, 5), 500);
    assert!(restarted.restarted);
    assert_eq!(restarted.publish, PublishDecision::Immediate);
    let next = assembler.accept("COM", &seg_event(2, 3, &[9, 9, 9, 9], &CLOCK, 6), 700);
    assert_eq!(next.publish, PublishDecision::Throttled);
}

#[test]
fn a03_duplicate_goes_through_publish_throttle() {
    // Flutter：重复包仍 accepted，按连续前缀与 1s 节流决定是否发布。
    let mut assembler = WaveformAssembler::new();
    let seg1 = seg_event(1, 3, &[1, 2, 3, 4], &CLOCK, 1);
    assert_eq!(
        assembler.accept("COM", &seg1, 0).publish,
        PublishDecision::Immediate
    );
    let dup_fast = assembler.accept("COM", &seg1, 100);
    assert_eq!(dup_fast.status, AssemblyStatus::Duplicate);
    assert_eq!(dup_fast.publish, PublishDecision::Throttled);
    let dup_slow = assembler.accept("COM", &seg1, 1_200);
    assert_eq!(dup_slow.status, AssemblyStatus::Duplicate);
    assert_eq!(dup_slow.publish, PublishDecision::Immediate);
    assert_eq!(dup_slow.samples, vec![1, 2, 3, 4], "重复包不得增长");
    // 重复包刷新了节流戳：100ms 后的新分包被节流。
    let seg2 = seg_event(2, 3, &[5, 6, 7, 8], &CLOCK, 2);
    assert_eq!(
        assembler.accept("COM", &seg2, 1_300).publish,
        PublishDecision::Throttled
    );
}

#[test]
fn a05_out_of_order_without_first_segment_neither_publishes_nor_stamps() {
    // Flutter waveform_assembler.dart:114-117：连续前缀 0 点时直接返回，不计节流、不写戳。
    let mut assembler = WaveformAssembler::new();
    let seg2 = assembler.accept("COM", &seg_event(2, 3, &[5, 6, 7, 8], &CLOCK, 2), 0);
    assert_eq!(seg2.status, AssemblyStatus::Accepted);
    assert_eq!(seg2.publish, PublishDecision::None);
    // 后到的首段因 packets[1] 缺失被视为新 generation（Flutter WS:249 同样丢弃先到的第 2 段）。
    let seg1 = assembler.accept("COM", &seg_event(1, 3, &[1, 2, 3, 4], &CLOCK, 1), 100);
    assert!(seg1.restarted);
    assert_eq!(
        seg1.publish,
        PublishDecision::Immediate,
        "未写戳，首个连续包立即发布"
    );
    assert_eq!(seg1.samples, vec![1, 2, 3, 4]);
}

#[test]
fn a14_default_incomplete_session_cap_256_then_257th_rejected() {
    // 已批准偏差：CONTRACTS.md:164 冻结 256（Flutter WaveformSessionStore 为 16）。
    let mut assembler = WaveformAssembler::new();
    for index in 0..256u16 {
        let event = seg_event(1, 2, &[1, 2], &clock_with(index), 1);
        assert_eq!(
            assembler.accept("COM", &event, i64::from(index)).status,
            AssemblyStatus::Accepted,
            "session {index}"
        );
    }
    assert_eq!(assembler.store().incomplete_session_count(), 256);
    let overflow = assembler.accept("COM", &seg_event(1, 2, &[1, 2], &clock_with(256), 1), 300);
    assert_eq!(overflow.status, AssemblyStatus::Rejected);
    assert_eq!(assembler.store().incomplete_session_count(), 256);
    // 已有会话的后续分包不受上限影响。
    let done = assembler.accept("COM", &seg_event(2, 2, &[3, 4], &clock_with(0), 2), 400);
    assert_eq!(done.status, AssemblyStatus::Completed);
    assert_eq!(assembler.store().incomplete_session_count(), 255);
}

#[test]
fn a15_per_session_limit_exact_and_plus_two_bytes() {
    // 单会话上限按 CONTRACTS 128MiB；此处用 with_limits 缩小到 16 字节验证边界（QA：上限+2 字节）。
    let mut assembler =
        WaveformAssembler::with_store(WaveformSessionStore::with_limits(8, 16, 1 << 20));
    let clock_a = clock_with(1);
    assert_eq!(
        assembler
            .accept("COM", &seg_event(1, 3, &[1, 2, 3, 4], &clock_a, 1), 0)
            .status,
        AssemblyStatus::Accepted
    );
    assert_eq!(
        assembler
            .accept("COM", &seg_event(2, 3, &[5, 6, 7, 8], &clock_a, 2), 10)
            .status,
        AssemblyStatus::Accepted,
        "恰好 16 字节允许"
    );
    let over = assembler.accept("COM", &seg_event(3, 3, &[9], &clock_a, 3), 20);
    assert_eq!(over.status, AssemblyStatus::Rejected, "16+2 字节拒绝");
    assert_eq!(assembler.store().retained_byte_count(), 16);
}

#[test]
fn a15_global_budget_rejects_new_session_and_leaves_no_residue() {
    // 全局 256MiB 缺失是缺陷（CTO 裁决）。口径同 Flutter _canRetain：未完成 + 新包 + 最近完整。
    let mut assembler =
        WaveformAssembler::with_store(WaveformSessionStore::with_limits(8, 1 << 20, 16));
    for index in 0..2u16 {
        let status = assembler
            .accept(
                "COM",
                &seg_event(1, 2, &[1, 2, 3, 4], &clock_with(index), 1),
                0,
            )
            .status;
        assert_eq!(status, AssemblyStatus::Accepted);
    }
    assert_eq!(assembler.store().retained_byte_count(), 16);
    let third = assembler.accept("COM", &seg_event(1, 2, &[1, 2, 3, 4], &clock_with(2), 1), 0);
    assert_eq!(third.status, AssemblyStatus::Rejected);
    assert_eq!(
        assembler.store().incomplete_session_count(),
        2,
        "被拒新会话不得残留"
    );
    assert_eq!(assembler.store().retained_byte_count(), 16);
}

#[test]
fn a15_global_budget_counts_last_complete_waveform() {
    // Flutter _canCompleteSession / _canRetain：完成后最近完整波形计入全局预算。
    let mut assembler =
        WaveformAssembler::with_store(WaveformSessionStore::with_limits(8, 1 << 20, 24));
    let a = clock_with(10);
    assembler.accept("COM", &seg_event(1, 2, &[1, 2, 3, 4], &a, 1), 0);
    let done = assembler.accept("COM", &seg_event(2, 2, &[5, 6, 7, 8], &a, 2), 10);
    assert_eq!(done.status, AssemblyStatus::Completed);
    assert_eq!(assembler.store().retained_byte_count(), 16);
    let b = assembler.accept(
        "COM",
        &seg_event(1, 2, &[1, 2, 3, 4], &clock_with(11), 1),
        20,
    );
    assert_eq!(b.status, AssemblyStatus::Accepted, "8+16=24 恰好允许");
    let c = assembler.accept(
        "COM",
        &seg_event(1, 2, &[1, 2, 3, 4], &clock_with(12), 1),
        30,
    );
    assert_eq!(c.status, AssemblyStatus::Rejected, "8+8+16=32 超出");
}

// ---------------------------------------------------------------- S：序列上下文（Dart 语义）

fn nonlast_frame(clock: &[u8; 12], device: &str, packet: u8, points: u16) -> Vec<u8> {
    monitor_frame(device, &[1, 2], packet, 1, 2, points, clock, 1)
}

fn last_frame(clock: &[u8; 12], points: u16) -> Vec<u8> {
    monitor_frame(DEVICE, &[1, 2], MONITOR_TW_CURRENT, 1, 1, points, clock, 1)
}

#[test]
fn s01_s05_capacity_32_rejects_33rd_nonlast_but_accepts_last_segment() {
    let mut seq = MonitorSequenceContext::new();
    for index in 0..32u16 {
        let frame = nonlast_frame(&clock_with(index), DEVICE, MONITOR_TW_CURRENT, 4);
        assert_eq!(ack_status(&mut seq, &frame, 0).0, 0x00);
    }
    assert_eq!(seq.sequence_count(), 32);
    let rejected = nonlast_frame(&clock_with(40), DEVICE, MONITOR_TW_CURRENT, 4);
    assert_eq!(
        ack_status(&mut seq, &rejected, 1),
        (0xFF, Some("monitor_sequence_capacity"))
    );
    // S05：容量满时新序列的末段（单段）直接转墓碑，应答成功。
    assert_eq!(
        ack_status(&mut seq, &last_frame(&clock_with(41), 2), 2).0,
        0x00
    );
    assert_eq!(seq.sequence_count(), 32);
    assert_eq!(seq.completed_sequence_count(), 1);
}

#[test]
fn s02_tombstones_capped_at_32_oldest_evicted() {
    let mut seq = MonitorSequenceContext::new();
    for index in 0..33u16 {
        assert_eq!(
            ack_status(&mut seq, &last_frame(&clock_with(index), 2), 0).0,
            0x00
        );
        assert!(seq.completed_sequence_count() <= 32);
    }
    assert_eq!(seq.completed_sequence_count(), 32);
    // 最旧（index 0）已被淘汰：改声明不冲突；index 1 仍在：改声明冲突。
    assert_eq!(
        ack_status(&mut seq, &last_frame(&clock_with(0), 4), 1).0,
        0x00
    );
    assert_eq!(
        ack_status(&mut seq, &last_frame(&clock_with(2), 4), 1),
        (0xFF, Some("monitor_sequence_declaration"))
    );
}

#[test]
fn s03_active_5min_before_equal_after() {
    // Dart validation.dart prune：!touchedAt.isAfter(now-5min) 即剔除，等于边界视为过期。
    for (at, expect_count) in [(299_999i64, 2usize), (300_000, 1), (300_001, 1)] {
        let mut seq = MonitorSequenceContext::new();
        ack_status(
            &mut seq,
            &nonlast_frame(&clock_with(1), DEVICE, MONITOR_TW_CURRENT, 4),
            0,
        );
        ack_status(
            &mut seq,
            &nonlast_frame(&clock_with(2), DEVICE, MONITOR_TW_CURRENT, 4),
            at,
        );
        assert_eq!(seq.sequence_count(), expect_count, "at {at}");
    }
}

#[test]
fn s04_tombstone_30s_before_equal_after() {
    for (at, expect_count) in [(29_999i64, 2usize), (30_000, 1), (30_001, 1)] {
        let mut seq = MonitorSequenceContext::new();
        ack_status(&mut seq, &last_frame(&clock_with(1), 2), 0);
        ack_status(&mut seq, &last_frame(&clock_with(2), 2), at);
        assert_eq!(seq.completed_sequence_count(), expect_count, "at {at}");
    }
}

#[test]
fn s09_a16_sequence_key_isolates_device_packet_and_clock() {
    let base = nonlast_frame(&clock_with(1), DEVICE, MONITOR_TW_CURRENT, 4);
    let variants = [
        (
            "device",
            nonlast_frame(&clock_with(1), "WFL25-20260705002", MONITOR_TW_CURRENT, 6),
        ),
        (
            "packet",
            nonlast_frame(&clock_with(1), DEVICE, MONITOR_HIDDEN_CURRENT, 6),
        ),
        (
            "clock",
            nonlast_frame(&clock_with(2), DEVICE, MONITOR_TW_CURRENT, 6),
        ),
    ];
    for (label, variant) in variants {
        let mut seq = MonitorSequenceContext::new();
        assert_eq!(ack_status(&mut seq, &base, 0).0, 0x00);
        assert_eq!(
            ack_status(&mut seq, &variant, 1).0,
            0x00,
            "{label} 维度应隔离"
        );
        assert_eq!(seq.sequence_count(), 2, "{label}");
        let conflict = nonlast_frame(&clock_with(1), DEVICE, MONITOR_TW_CURRENT, 6);
        assert_eq!(
            ack_status(&mut seq, &conflict, 2),
            (0xFF, Some("monitor_sequence_declaration")),
            "{label}: 同键改声明必须冲突"
        );
    }
    // 端口隔离：每个端口一个上下文（serial_service 每服务一个 MonitorSequenceContext）。
    let mut com1 = MonitorSequenceContext::new();
    let mut com2 = MonitorSequenceContext::new();
    assert_eq!(ack_status(&mut com1, &base, 0).0, 0x00);
    let changed = nonlast_frame(&clock_with(1), DEVICE, MONITOR_TW_CURRENT, 6);
    assert_eq!(ack_status(&mut com2, &changed, 1).0, 0x00);
}

// ---------------------------------------------------------------- M：分片 / 粘包 / 噪声

struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }
}

/// 噪声与帧连续拼接；返回整串字节与每帧结束偏移。噪声不含 0x55（帧头首字节）。
fn mixed_stream() -> (Vec<u8>, Vec<usize>) {
    let noise_a = [0x00u8, 0x11, 0xAA, 0x13, 0x66];
    let noise_b = [0xFEu8, 0x01];
    let parts: Vec<(Vec<u8>, bool)> = vec![
        (noise_a.to_vec(), false),
        (fixed_current(&[1, -2, 3, -4], MONITOR_TW_CURRENT, 1), true),
        (
            dynamic_current(&vec![7i16; 2048], MONITOR_HIDDEN_CURRENT, 1, 1, 2048, 9),
            true,
        ),
        (
            build_frame(DEVICE, FRAME_WORK_STATUS, WS_HEARTBEAT, &[]).unwrap(),
            true,
        ),
        (noise_b.to_vec(), false),
        (
            dynamic_current(&[11, -11, 0, 42], MONITOR_PF_CURRENT, 1, 1, 4, 4),
            true,
        ),
        (
            build_frame(DEVICE, FRAME_WORK_STATUS, WS_BASIC_INFO, &vec![0u8; 202]).unwrap(),
            true,
        ),
        (
            monitor_frame(
                DEVICE,
                &[5, 6],
                MONITOR_TW_CURRENT,
                1,
                2,
                4,
                &clock_with(7),
                3,
            ),
            true,
        ),
        (noise_a.to_vec(), false),
    ];
    let mut stream = Vec::new();
    let mut ends = Vec::new();
    for (bytes, is_frame) in parts {
        stream.extend_from_slice(&bytes);
        if is_frame {
            ends.push(stream.len());
        }
    }
    (stream, ends)
}

fn acks_of(frames: &[ParsedFrame]) -> Vec<Option<Vec<u8>>> {
    let mut seq = MonitorSequenceContext::new();
    frames
        .iter()
        .map(|frame| decide_ack(frame.clone(), Some(&mut seq), 0).1.bytes)
        .collect()
}

fn feed_in_chunks(
    stream: &[u8],
    ends: &[usize],
    sizes: &mut dyn FnMut() -> usize,
) -> (Vec<ParsedFrame>, usize) {
    let mut parser = FrameParser::new();
    let mut frames = Vec::new();
    let mut consumed = 0usize;
    while consumed < stream.len() {
        let size = sizes().min(stream.len() - consumed);
        let emitted = parser.feed(&stream[consumed..consumed + size]).unwrap();
        consumed += size;
        frames.extend(emitted);
        let ready = ends.iter().filter(|end| **end <= consumed).count();
        assert_eq!(
            frames.len(),
            ready,
            "consumed {consumed}: 已到齐的帧必须且只能全部吐出"
        );
    }
    (frames, parser.buffered_byte_count())
}

#[test]
fn m02_m04_m05_m06_fixed_seed_fragmentation_matches_single_feed() {
    let (stream, ends) = mixed_stream();
    let mut single = FrameParser::new();
    let baseline = single.feed(&stream).unwrap();
    assert_eq!(baseline.len(), ends.len(), "粘包 + 噪声整串应吐出全部帧");
    let baseline_raw: Vec<Vec<u8>> = baseline.iter().map(|f| f.raw.clone()).collect();
    let baseline_acks = acks_of(&baseline);
    let baseline_buffered = single.buffered_byte_count();
    for seed in [1u64, 7, 42, 2026, 0xDEAD_BEEF, 0x5566_0102] {
        let mut rng = Lcg(seed);
        // 0 表示空块（M04），上限覆盖跨 4096 边界的大块。
        let mut sizes = || (rng.next() % 700) as usize;
        let (frames, buffered) = feed_in_chunks(&stream, &ends, &mut sizes);
        let raw: Vec<Vec<u8>> = frames.iter().map(|f| f.raw.clone()).collect();
        assert_eq!(raw, baseline_raw, "seed {seed}");
        assert_eq!(acks_of(&frames), baseline_acks, "seed {seed}");
        assert_eq!(buffered, baseline_buffered, "seed {seed}");
    }
}

#[test]
fn m03_single_byte_feed_matches_single_feed() {
    let (stream, ends) = mixed_stream();
    let baseline = FrameParser::new().feed(&stream).unwrap();
    let mut one = || 1usize;
    let (frames, _) = feed_in_chunks(&stream, &ends, &mut one);
    assert_eq!(
        frames.iter().map(|f| f.raw.clone()).collect::<Vec<_>>(),
        baseline.iter().map(|f| f.raw.clone()).collect::<Vec<_>>()
    );
    assert_eq!(acks_of(&frames), acks_of(&baseline));
}

#[test]
fn m04_empty_chunks_interleaved_change_nothing() {
    let frame = fixed_current(&[1, 2, 3], MONITOR_TW_CURRENT, 1);
    let mut parser = FrameParser::new();
    let mut frames = Vec::new();
    for byte in &frame {
        assert!(parser.feed(&[]).unwrap().is_empty());
        frames.extend(parser.feed(std::slice::from_ref(byte)).unwrap());
        assert!(parser.feed(&[]).unwrap().is_empty());
    }
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].raw, frame);
    assert_eq!(parser.buffered_byte_count(), 0);
}

#[test]
fn m08_every_cut_point_per_layout() {
    let layouts = [
        (
            "fixed_1015",
            fixed_current(&[1, -2, 3, -4], MONITOR_TW_CURRENT, 1),
        ),
        (
            "dynamic_header_n",
            dynamic_current(&[9, 8, 7], MONITOR_HIDDEN_CURRENT, 1, 1, 3, 2),
        ),
        (
            "work_status_basic",
            build_frame(DEVICE, FRAME_WORK_STATUS, WS_BASIC_INFO, &vec![0u8; 202]).unwrap(),
        ),
        (
            "heartbeat",
            build_frame(DEVICE, FRAME_WORK_STATUS, WS_HEARTBEAT, &[]).unwrap(),
        ),
    ];
    for (label, frame) in layouts {
        let expected = parse_one(&frame).raw;
        for split in 0..=frame.len() {
            let mut parser = FrameParser::new();
            let head = parser.feed(&frame[..split]).unwrap();
            assert_eq!(
                head.len(),
                usize::from(split == frame.len()),
                "{label} split {split}: 不得提前吐帧"
            );
            let mut frames = head;
            frames.extend(parser.feed(&frame[split..]).unwrap());
            assert_eq!(frames.len(), 1, "{label} split {split}");
            assert_eq!(frames[0].raw, expected, "{label} split {split}");
            assert_eq!(parser.buffered_byte_count(), 0, "{label} split {split}");
        }
    }
}

#[test]
fn m09_buffer_limit_clears_buffer_and_recovers() {
    let heartbeat = build_frame(DEVICE, FRAME_WORK_STATUS, WS_HEARTBEAT, &[]).unwrap();
    assert!(heartbeat.len() <= 64);
    let mut parser = FrameParser::with_limit(64);
    // 单块超限。
    assert_eq!(parser.feed(&[0x00; 65]).unwrap_err().limit_bytes, 64);
    // 半帧滞留 + 新块累计超限：清空缓冲（对齐 Dart ReceiveBufferLimitExceeded）。
    assert!(parser.feed(&heartbeat[..20]).unwrap().is_empty());
    assert_eq!(parser.buffered_byte_count(), 20);
    assert_eq!(parser.feed(&[0x00; 50]).unwrap_err().limit_bytes, 64);
    assert_eq!(parser.buffered_byte_count(), 0);
    assert_eq!(
        parser.feed(&heartbeat).unwrap().len(),
        1,
        "超限后可恢复成帧"
    );
}

// ---------------------------------------------------------------- QA §5A 手算向量（HV-*）

#[test]
fn d02_d03_d05_qa_hand_vectors_packed12() {
    // HV-P12-01：A=+1000, B=-1000, C=+7（A/C 互换可检出）。
    assert_eq!(
        decode_packed12_abc(&[0xE8, 0xBE, 0x18, 0x41, 0x07, 0x80]).unwrap(),
        vec![[1000, -1000, 7]]
    );
    // HV-P12-02：A=[+2047,-1], B=[-2048,+1], C=[0,-2047]。
    assert_eq!(
        decode_packed12_abc(&[
            0xFF, 0xFF, 0x00, 0x00, 0x00, 0x80, 0xFF, 0x7F, 0x01, 0x80, 0x01, 0x00
        ])
        .unwrap(),
        vec![[2047, -2048, 0], [-1, 1, -2047]]
    );
    // HV-P12-03：位重叠 A=-1808（Dart all_packager 得 -2048，已知分歧）。
    assert_eq!(
        decode_packed12_abc(&[0xF0, 0x00, 0x01, 0x80, 0x00, 0x80]).unwrap(),
        vec![[-1808, 1, 0]]
    );
}

#[test]
fn d04_qa_hand_vector_le16() {
    // HV-LE16-01：A=[-32768,1], B=[32767,-2], C=[-1,258]（字节序反了会得 513）。
    assert_eq!(
        decode_i16_le_abc(&[
            0x00, 0x80, 0xFF, 0x7F, 0xFF, 0xFF, 0x01, 0x00, 0xFE, 0xFF, 0x02, 0x01
        ])
        .unwrap(),
        vec![[-32768, 32767, -1], [1, -2, 258]]
    );
}

#[test]
fn d06_d07_qa_hand_vectors_odd_trunc_short() {
    // HV-ODD-01：7 字节 → 1 点。
    assert_eq!(
        decode_packed12_abc(&[0xE8, 0xBE, 0x18, 0x41, 0x07, 0x80, 0x99]).unwrap(),
        vec![[1000, -1000, 7]]
    );
    // HV-TRUNC-01：17 字节 → 2 点（同 HV-P12-02）。
    assert_eq!(
        decode_packed12_abc(&[
            0xFF, 0xFF, 0x00, 0x00, 0x00, 0x80, 0xFF, 0x7F, 0x01, 0x80, 0x01, 0x00, 0xAA, 0xBB,
            0xCC, 0xDD, 0xEE
        ])
        .unwrap(),
        vec![[2047, -2048, 0], [-1, 1, -2047]]
    );
    // HV-SHORT-01：5 字节 → 错误（None），不是 0 点成功。
    assert!(decode_packed12_abc(&[0x01, 0x80, 0x02, 0x80, 0x03]).is_none());
}

// ---------------------------------------------------------------- P-TRIM / DISC（CTO 10-06 11:32 裁决）

#[test]
fn p_trim_a13b_partial_publish_clamps_to_declared_points() {
    // Flutter contiguousValues → _joinDecodedSegments（WS:405-415、476-494）：部分发布也裁到声明点数。
    let mut assembler = WaveformAssembler::new();
    let clock = clock_with(77);
    let first = event_of(&monitor_frame(
        DEVICE,
        &[1, 2, 3, 4],
        MONITOR_TW_CURRENT,
        1,
        3,
        6,
        &clock,
        1,
    ));
    let published = assembler.accept("COM", &first, 0);
    assert_eq!(published.publish, PublishDecision::Immediate);
    assert_eq!(published.samples, vec![1, 2, 3, 4]);
    let second = event_of(&monitor_frame(
        DEVICE,
        &[5, 6, 7, 8],
        MONITOR_TW_CURRENT,
        2,
        3,
        6,
        &clock,
        2,
    ));
    let partial = assembler.accept("COM", &second, 1_100);
    assert_eq!(partial.status, AssemblyStatus::Accepted);
    assert_eq!(partial.publish, PublishDecision::Immediate);
    assert_eq!(
        partial.samples,
        vec![1, 2, 3, 4, 5, 6],
        "部分发布裁到声明 6 点"
    );
    // 重复包同样按声明裁剪。
    let duplicate = assembler.accept("COM", &second, 2_200);
    assert_eq!(duplicate.status, AssemblyStatus::Duplicate);
    assert_eq!(duplicate.samples, vec![1, 2, 3, 4, 5, 6]);
    let third = event_of(&monitor_frame(
        DEVICE,
        &[9, 9, 9, 9],
        MONITOR_TW_CURRENT,
        3,
        3,
        6,
        &clock,
        3,
    ));
    let done = assembler.accept("COM", &third, 2_300);
    assert_eq!(done.status, AssemblyStatus::Completed);
    assert_eq!(done.samples, vec![1, 2, 3, 4, 5, 6]);
}

#[test]
fn disc_port_disconnect_marks_waiting_then_resume_clears() {
    // Flutter markPortDisconnected（WS:377-384）置 waitingForResume；被接受的分包（含重复包）清除（WS:291、325）。
    let mut assembler = WaveformAssembler::new();
    let seg = |n: u8, serial: u32| seg_event(n, 3, &[1, 2, 3, 4], &CLOCK, serial);
    assembler.accept("COM1", &seg(1, 1), 0);
    assembler.accept("COM2", &seg(1, 1), 10);
    assert_eq!(assembler.store().waiting_for_resume_count(), 0);
    assembler.mark_port_disconnected("COM1");
    assert_eq!(assembler.store().waiting_for_resume_count(), 1);
    assert!(assembler.store().is_waiting_for_resume(
        "COM1",
        DEVICE,
        MONITOR_TW_CURRENT,
        &seg(1, 1).clock_text
    ));
    assert!(!assembler.store().is_waiting_for_resume(
        "COM2",
        DEVICE,
        MONITOR_TW_CURRENT,
        &seg(1, 1).clock_text
    ));
    assert_eq!(
        assembler.store().incomplete_session_count(),
        2,
        "断口保留会话等待续传"
    );
    // 其它端口的分包不清除 COM1 的等待状态。
    assembler.accept("COM2", &seg(2, 2), 200);
    assert_eq!(assembler.store().waiting_for_resume_count(), 1);
    // 重复包续传即清除。
    let resumed = assembler.accept("COM1", &seg(1, 1), 1_300);
    assert_eq!(resumed.status, AssemblyStatus::Duplicate);
    assert_eq!(assembler.store().waiting_for_resume_count(), 0);
    // 再次断口后，新分包续传清除并最终完成。
    assembler.mark_port_disconnected("COM1");
    assert_eq!(assembler.store().waiting_for_resume_count(), 1);
    assembler.accept("COM1", &seg(2, 2), 1_500);
    assert_eq!(assembler.store().waiting_for_resume_count(), 0);
    let rejected = seg_event(2, 3, &[9, 9, 9, 9], &CLOCK, 9);
    assembler.mark_port_disconnected("COM1");
    assert_eq!(
        assembler.accept("COM1", &rejected, 1_600).status,
        AssemblyStatus::Rejected
    );
    assert_eq!(
        assembler.store().waiting_for_resume_count(),
        1,
        "冲突被拒的分包不清除等待状态"
    );
    let done = assembler.accept("COM1", &seg(3, 3), 2_700);
    assert_eq!(done.status, AssemblyStatus::Completed);
    assert_eq!(assembler.store().waiting_for_resume_count(), 0);
}
