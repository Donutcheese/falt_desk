//! T03 命令生命周期红批：下行帧字节、发送队列、pending 登记表、命令监督。
//! 计划：donut/t00-env@159743b docs/superpowers/plans/2026-10-06-grok-team-completion.md:185-192
//! 与 :423。时间只用假时钟（support::FakeClock）。

#[path = "support/mod.rs"]
mod support;

use std::collections::BTreeMap;

use ingest::links::frames::{
    build_complete_param_set_frame, build_manual_frame, build_param_read_frame,
    build_param_set_frame, build_reset_frame, encode_time_of_day, validate_debug_frame,
    FrameBuildError, MANUAL_PACKET_TYPES,
};
use ingest::links::model::{CommandKind, CommandStatus, DeviceCommand, LinkConfig, LinkPhase};
use ingest::links::pending::{
    PendingEntry, PendingKind, PendingMatch, PendingOutcome, PendingRegistry,
    MANUAL_PENDING_TIMEOUT_MS,
};
use ingest::links::supervisor::{CancelError, CancelOutcome, CommandSupervisor, SubmitError};
use ingest::links::tx::{TxPushError, TxQueue, TxWritten, ACK_QUEUE_CAP, COMMAND_QUEUE_CAP};
use serde_json::Value;
use support::{
    control_ack, device_hex, device_raw, load_case, manifest, param_read_ack_payload, parse_one,
    unhex, ChunkWriter, FakeClock, PROBE_DEVICE,
};

const OTHER_DEVICE: &str = "DEV-PROBE-0000002";

// ---------------------------------------------------------------- 下行帧字节

fn values_map(value: &Value) -> BTreeMap<u16, u32> {
    value
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.parse::<u16>().unwrap(), v.as_u64().unwrap() as u32))
        .collect()
}

fn run_host_control_case(case: &Value) -> Result<Value, FrameBuildError> {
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

/// 失败用例按 Dart 异常类型映射到 Rust 错误变体；设备标识错误还须文案一致。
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

/// dart-host-control 全部 14 个用例逐字节比对（每个夹具文件先核 manifest sha256）。
#[test]
fn t03_host_command_frames_match_dart_host_control_fixtures() {
    let manifest = manifest("dart-host-control");
    let control_packet = manifest["source_inputs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["path"] == "flutter_client/lib/protocol/gbt35721/control_packet.dart")
        .unwrap();
    println!(
        "[oracle] control_packet.dart sha256={}",
        control_packet["sha256"].as_str().unwrap()
    );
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
        let actual = run_host_control_case(&case);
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

/// 手动触发只接受 0x09/0x0A/0x0B；0x35（T03 范围外，CTO 裁决）与 0x05 拒绝。
#[test]
fn t03_manual_accepts_only_0x09_0x0a_0x0b_and_rejects_0x35_0x05() {
    for (packet_type, id) in
        MANUAL_PACKET_TYPES
            .iter()
            .zip(["manual.0x09", "manual.0x0a", "manual.0x0b"])
    {
        let case = load_case("dart-host-control", id);
        let expected = unhex(case["hex"].as_str().unwrap());
        assert_eq!(
            build_manual_frame(PROBE_DEVICE, *packet_type),
            Ok(expected),
            "{id}"
        );
    }
    assert_eq!(
        build_manual_frame(PROBE_DEVICE, 0x35),
        Err(FrameBuildError::UnsupportedManualChannel(0x35))
    );
    assert_eq!(
        build_manual_frame(PROBE_DEVICE, 0x05),
        Err(FrameBuildError::UnsupportedManualChannel(0x05))
    );
}

// ---------------------------------------------------------------- 发送队列

#[test]
fn t03_ack_preempts_queued_command_without_interleaving() {
    let command = vec![0xC0; 25];
    let ack = vec![0xA0; 26];
    let mut tx = TxQueue::new();
    tx.push_command("cmd-1", command.clone()).unwrap();
    tx.push_ack(ack.clone()).unwrap();
    let mut writer = ChunkWriter::new(7);
    assert_eq!(
        tx.write_next(&mut writer).unwrap(),
        Some(TxWritten::Ack),
        "ACK 优先"
    );
    assert_eq!(
        tx.write_next(&mut writer).unwrap(),
        Some(TxWritten::Command("cmd-1".into()))
    );
    let mut expected = ack;
    expected.extend_from_slice(&command);
    assert_eq!(writer.bytes, expected, "两帧整帧先后写出，字节不交错");
}

#[test]
fn t03_command_counts_as_written_only_after_full_write() {
    let frame = unhex(
        load_case("dart-host-control", "param_read.basic")["hex"]
            .as_str()
            .unwrap(),
    );
    let mut tx = TxQueue::new();
    tx.push_command("cmd-1", frame.clone()).unwrap();
    let mut writer = ChunkWriter::new(7);
    assert_eq!(
        tx.write_next(&mut writer).unwrap(),
        Some(TxWritten::Command("cmd-1".into()))
    );
    assert_eq!(writer.bytes, frame, "短写时须写完整帧才报告已发送");
    assert_eq!(tx.command_len(), 0);
}

#[test]
fn t03_command_queue_accepts_200_rejects_201st() {
    assert_eq!(COMMAND_QUEUE_CAP, 200);
    let mut tx = TxQueue::new();
    for i in 0..COMMAND_QUEUE_CAP {
        tx.push_command(&format!("cmd-{i}"), vec![0; 25]).unwrap();
    }
    assert_eq!(
        tx.push_command("cmd-200", vec![0; 25]),
        Err(TxPushError::CommandQueueFull)
    );
    assert_eq!(tx.command_len(), 200);
}

/// ACK 队列满（128，CONTRACTS.md:166 与 CTO 裁决）时拒绝新 ACK；调用方据此不 ACK、不组包（不写半帧、不阻塞）。
#[test]
fn t03_ack_queue_full_rejects_new_ack() {
    assert_eq!(ACK_QUEUE_CAP, 128);
    let mut tx = TxQueue::new();
    for _ in 0..ACK_QUEUE_CAP {
        tx.push_ack(vec![0; 26]).unwrap();
    }
    assert_eq!(tx.push_ack(vec![0; 26]), Err(TxPushError::AckQueueFull));
    assert_eq!(tx.ack_len(), 128);
}

// ---------------------------------------------------------------- pending 登记表

fn entry(command_id: &str, device: &str, kind: PendingKind, at: i64) -> PendingEntry {
    PendingEntry {
        command_id: command_id.into(),
        link_id: "link-1".into(),
        device_raw: device_raw(device),
        kind,
        registered_at_ms: at,
    }
}

fn consumed(command_id: &str, outcome: PendingOutcome) -> PendingMatch {
    PendingMatch::Consumed {
        command_id: command_id.into(),
        outcome,
    }
}

#[test]
fn t03_wrong_device_response_does_not_consume_pending_and_warns() {
    let mut registry = PendingRegistry::new();
    registry.register(entry("cmd-m", PROBE_DEVICE, PendingKind::Manual(0x09), 0));
    let foreign = control_ack(OTHER_DEVICE, 0x55, &[0u8; 600]);
    assert_eq!(
        registry.on_control_frame("link-1", &foreign, 100),
        PendingMatch::NotMatched
    );
    assert!(
        registry.is_pending("cmd-m"),
        "其他设备的应答不得消费 pending"
    );
    assert_eq!(registry.warnings().len(), 1, "应记一条设备不符 warning");
}

#[test]
fn t03_manual_response_0x55_600_from_same_device_succeeds() {
    let mut registry = PendingRegistry::new();
    registry.register(entry("cmd-m", PROBE_DEVICE, PendingKind::Manual(0x0A), 0));
    let frame = control_ack(PROBE_DEVICE, 0x55, &[0u8; 600]);
    assert_eq!(
        registry.on_control_frame("link-1", &frame, 120),
        consumed("cmd-m", PendingOutcome::Succeeded)
    );
    assert!(!registry.is_pending("cmd-m"));
}

#[test]
fn t03_manual_response_0x05_short_10_succeeds_and_param_read_shape_is_ignored() {
    let mut registry = PendingRegistry::new();
    registry.register(entry("cmd-m", PROBE_DEVICE, PendingKind::Manual(0x0B), 0));
    let param_shaped = control_ack(PROBE_DEVICE, 0x05, &param_read_ack_payload());
    assert_eq!(
        registry.on_control_frame("link-1", &param_shaped, 50),
        PendingMatch::NotMatched
    );
    assert!(
        registry.is_pending("cmd-m"),
        "63 字节参数读取应答不得完成 manual"
    );
    let short = control_ack(PROBE_DEVICE, 0x05, &[0u8; 10]);
    assert_eq!(
        registry.on_control_frame("link-1", &short, 60),
        consumed("cmd-m", PendingOutcome::Succeeded)
    );
}

/// 防御性路径：登记表层直接构造同设备多条 pending（正常情况下链路忙规则
/// （OpenAPI :635，同链路已有 queued/sent 即 409）会阻止这种状态），不放宽忙规则。
/// 0x04/0x05 按载荷长度区分：10/600 → manual，1/63 → param_read；两候选同形态匹配
/// → Ambiguous 不消费并记 warning；都不匹配的长度 → NotMatched。
#[test]
fn t03_ambiguous_0x04_0x05_registry_level_defensive_path() {
    let mut registry = PendingRegistry::new();
    registry.register(entry("cmd-m", PROBE_DEVICE, PendingKind::Manual(0x09), 0));
    registry.register(entry("cmd-p", PROBE_DEVICE, PendingKind::ParamRead, 0));

    // 7 字节既非 10/600 也非 1/63：无候选，NotMatched，两条保留。
    let odd = control_ack(PROBE_DEVICE, 0x05, &[0u8; 7]);
    assert_eq!(
        registry.on_control_frame("link-1", &odd, 10),
        PendingMatch::NotMatched
    );
    assert!(registry.is_pending("cmd-m") && registry.is_pending("cmd-p"));

    let short = control_ack(PROBE_DEVICE, 0x05, &[0u8; 10]);
    assert_eq!(
        registry.on_control_frame("link-1", &short, 20),
        consumed("cmd-m", PendingOutcome::Succeeded)
    );
    assert!(registry.is_pending("cmd-p"));

    let param = control_ack(PROBE_DEVICE, 0x05, &param_read_ack_payload());
    assert_eq!(
        registry.on_control_frame("link-1", &param, 30),
        consumed("cmd-p", PendingOutcome::Succeeded)
    );
    assert!(registry.is_empty());

    // 真歧义：两条 manual pending 同形态匹配，都不消费并记一条告警。
    let mut registry = PendingRegistry::new();
    registry.register(entry("cmd-m1", PROBE_DEVICE, PendingKind::Manual(0x09), 0));
    registry.register(entry("cmd-m2", PROBE_DEVICE, PendingKind::Manual(0x0A), 0));
    let both = control_ack(PROBE_DEVICE, 0x55, &[0u8; 600]);
    assert_eq!(
        registry.on_control_frame("link-1", &both, 40),
        PendingMatch::Ambiguous
    );
    assert!(registry.is_pending("cmd-m1") && registry.is_pending("cmd-m2"));
    assert_eq!(registry.warnings().len(), 1);
}

#[test]
fn t03_manual_pending_expires_at_10s_fake_clock() {
    assert_eq!(MANUAL_PENDING_TIMEOUT_MS, 10_000);
    let clock = FakeClock::new("commands.pending_expiry", 1_000);
    let mut registry = PendingRegistry::new();
    registry.register(entry(
        "cmd-m",
        PROBE_DEVICE,
        PendingKind::Manual(0x09),
        clock.now(),
    ));
    clock.set(10_999);
    assert!(
        registry.expire(clock.now()).is_empty(),
        "未满 10 s 不得释放"
    );
    clock.set(11_000);
    let expired = registry.expire(clock.now());
    assert_eq!(expired.len(), 1, "满 10 s 应释放");
    assert_eq!(expired[0].command_id, "cmd-m");
    assert_eq!(expired[0].expired_at_ms, 11_000);
    assert!(!registry.is_pending("cmd-m"));
}

/// 复位应答输入取自 ceju：
/// E:\gbt35721-\ceju_end\device.py:158-166（_handle_reset → build_control_ack(id, CONTROL_RESET, STATUS_OK)）
///   sha256 237b2ba83fc1e05c4b32bea47da347a06b4eecad828727421eb643a916c4fc27
/// E:\gbt35721-\ceju_end\protocol.py:315-326（build_control_ack → build_frame(id, 0x04, packet, [status]+extra)）
///   sha256 1b23ee617209d4b0b1fa472f03fc7ed7408af9226fbfd36627ac3622575bfc1f
/// 下列字节按上述 Python 逐字复算（校验和 = 字节和 & 0xFFFF；同算法复算 reset.basic 与夹具一致）。
const CEJU_RESET_ACK_OK_HEX: &str = "55664445562d50524f42452d30303030303031040100010004c3";
/// 负例：同一构造但状态 0xFF（ceju STATUS_FAILED 路径的状态字节）。
const CEJU_RESET_ACK_FF_HEX: &str = "55664445562d50524f42452d3030303030303104010001ff05c2";

#[test]
fn t03_reset_ack_ceju_0x00_succeeds_and_0xff_fails() {
    let ok = unhex(CEJU_RESET_ACK_OK_HEX);
    assert_eq!(
        protocol_core::build_frame(PROBE_DEVICE, 0x04, 0x01, &[0x00]).unwrap(),
        ok,
        "ceju 复算字节应与 protocol-core build_frame 一致"
    );
    let mut registry = PendingRegistry::new();
    registry.register(entry("cmd-r", PROBE_DEVICE, PendingKind::Reset, 0));
    assert_eq!(
        registry.on_control_frame("link-1", &parse_one(&ok), 40),
        consumed("cmd-r", PendingOutcome::Succeeded)
    );

    let mut registry = PendingRegistry::new();
    registry.register(entry("cmd-r2", PROBE_DEVICE, PendingKind::Reset, 0));
    match registry.on_control_frame("link-1", &parse_one(&unhex(CEJU_RESET_ACK_FF_HEX)), 40) {
        PendingMatch::Consumed {
            command_id,
            outcome: PendingOutcome::Failed(_),
        } => {
            assert_eq!(command_id, "cmd-r2")
        }
        other => panic!("0xFF 复位应答应判失败，实际 {other:?}"),
    }
}

// ---------------------------------------------------------------- 命令监督

const LINK: &str = "link-1";
const ALICE: &str = "user:alice";

/// 期望提交被拒绝；先断言再取错误，桩返回 Ok 时以断言失败结束（不是 unwrap panic）。
fn submit_err(
    result: Result<(ingest::links::model::CommandReceipt, bool), SubmitError>,
    label: &str,
) -> SubmitError {
    assert!(result.is_err(), "{label}：应拒绝，实际 {result:?}");
    result.unwrap_err()
}

fn supervisor() -> CommandSupervisor {
    let mut sup = CommandSupervisor::new();
    sup.upsert_link(
        LinkConfig::serial(LINK, "COM7", PROBE_DEVICE),
        LinkPhase::TransportOpen,
    );
    sup.set_protocol_evidence(LINK, device_raw(PROBE_DEVICE));
    sup
}

fn param_read() -> DeviceCommand {
    DeviceCommand::ParamRead {
        device_id: PROBE_DEVICE.into(),
        protocol_device_id_hex: device_hex(PROBE_DEVICE),
    }
}

fn manual(packet_type: u8) -> DeviceCommand {
    DeviceCommand::Manual {
        device_id: PROBE_DEVICE.into(),
        protocol_device_id_hex: device_hex(PROBE_DEVICE),
        packet_type,
    }
}

fn reset() -> DeviceCommand {
    DeviceCommand::Reset {
        device_id: PROBE_DEVICE.into(),
        protocol_device_id_hex: device_hex(PROBE_DEVICE),
    }
}

fn debug_frame(frame_hex: &str) -> DeviceCommand {
    DeviceCommand::DebugFrame {
        device_id: PROBE_DEVICE.into(),
        protocol_device_id_hex: device_hex(PROBE_DEVICE),
        frame_hex: frame_hex.into(),
    }
}

#[test]
fn t03_queued_is_not_sent_until_full_write_then_sent() {
    let clock = FakeClock::new("commands.queued_sent", 0);
    let mut sup = supervisor();
    let (receipt, replayed) = sup
        .submit(ALICE, LINK, "k1", param_read(), clock.now())
        .unwrap();
    assert!(!replayed);
    assert_eq!(receipt.status, CommandStatus::Queued);
    assert_eq!(receipt.kind, CommandKind::ParamRead);
    assert_eq!(receipt.sent_at_ms, None, "queued 不是 sent");
    clock.advance(5);
    let mut writer = ChunkWriter::new(7);
    assert_eq!(sup.pump_tx(LINK, &mut writer, clock.now()).unwrap(), 1);
    let expected = unhex(
        load_case("dart-host-control", "param_read.basic")["hex"]
            .as_str()
            .unwrap(),
    );
    assert_eq!(
        writer.bytes, expected,
        "写出的字节须是完整的 buildParamReadFrame"
    );
    let after = sup.receipt(&receipt.command_id).unwrap();
    assert_eq!(after.status, CommandStatus::Sent);
    assert_eq!(after.sent_at_ms, Some(5));
    assert_eq!(after.confirmation, None, "sent 不是确认");
}

#[test]
fn t03_second_command_on_busy_link_is_409_link_busy() {
    let mut sup = supervisor();
    sup.submit(ALICE, LINK, "k1", param_read(), 0).unwrap();
    let err = submit_err(sup.submit(ALICE, LINK, "k2", manual(0x09), 1), "链路忙");
    assert_eq!(err, SubmitError::LinkBusy);
    assert_eq!((err.http_status(), err.code()), (409, "link_busy"));
}

#[test]
fn t03_idempotent_replay_returns_first_receipt_without_resend() {
    let mut sup = supervisor();
    let (first, _) = sup.submit(ALICE, LINK, "k1", reset(), 0).unwrap();
    let mut writer = ChunkWriter::new(usize::MAX);
    sup.pump_tx(LINK, &mut writer, 1).unwrap();
    // 重放先于忙判断（check_order: idempotency_replay → busy）。
    let (again, replayed) = sup.submit(ALICE, LINK, "k1", reset(), 2).unwrap();
    assert!(replayed, "相同 key 相同请求体应是重放");
    assert_eq!(again.command_id, first.command_id);
    assert_eq!(
        again.status,
        CommandStatus::Sent,
        "重放返回首次命令的当前状态"
    );
    sup.pump_tx(LINK, &mut writer, 3).unwrap();
    assert_eq!(sup.frames_written(), 1, "重放不得再次写串口");
}

#[test]
fn t03_same_key_different_body_is_409_idempotency_conflict() {
    let mut sup = supervisor();
    sup.submit(ALICE, LINK, "k1", manual(0x09), 0).unwrap();
    let err = submit_err(
        sup.submit(ALICE, LINK, "k1", manual(0x0A), 1),
        "同 key 不同体",
    );
    assert_eq!(err, SubmitError::IdempotencyConflict);
    assert_eq!(
        (err.http_status(), err.code()),
        (409, "idempotency_conflict")
    );
}

#[test]
fn t03_link_not_transport_open_or_without_evidence_is_503() {
    let mut sup = supervisor();
    sup.set_link_phase(LINK, LinkPhase::Disconnected);
    let err = submit_err(
        sup.submit(ALICE, LINK, "k1", param_read(), 0),
        "链路非 transport_open",
    );
    assert!(
        matches!(err, SubmitError::LinkUnavailable(_)),
        "非 transport_open 应 503，实际 {err:?}"
    );
    assert_eq!(err.http_status(), 503);

    let mut sup = CommandSupervisor::new();
    sup.upsert_link(
        LinkConfig::serial(LINK, "COM7", PROBE_DEVICE),
        LinkPhase::TransportOpen,
    );
    let err = submit_err(
        sup.submit(ALICE, LINK, "k1", param_read(), 0),
        "无协议确认证据",
    );
    assert!(
        matches!(err, SubmitError::LinkUnavailable(_)),
        "无协议确认证据应 503，实际 {err:?}"
    );
}

#[test]
fn t03_device_mismatch_is_422() {
    let mut sup = supervisor();
    let wrong_business = DeviceCommand::ParamRead {
        device_id: OTHER_DEVICE.into(),
        protocol_device_id_hex: device_hex(PROBE_DEVICE),
    };
    assert_eq!(
        sup.submit(ALICE, LINK, "k1", wrong_business, 0),
        Err(SubmitError::DeviceMismatch)
    );
    let wrong_hex = DeviceCommand::ParamRead {
        device_id: PROBE_DEVICE.into(),
        protocol_device_id_hex: device_hex(OTHER_DEVICE),
    };
    let err = submit_err(sup.submit(ALICE, LINK, "k2", wrong_hex, 1), "声明 hex 不符");
    assert_eq!((err.http_status(), err.code()), (422, "device_mismatch"));
}

#[test]
fn t03_cancel_queued_prevents_send_and_repeat_keeps_finished_at() {
    let clock = FakeClock::new("commands.cancel", 0);
    let mut sup = supervisor();
    let (receipt, _) = sup
        .submit(ALICE, LINK, "k1", param_read(), clock.now())
        .unwrap();
    clock.advance(100);
    let (cancelled, outcome) = sup.cancel(&receipt.command_id, clock.now()).unwrap();
    assert_eq!(outcome, CancelOutcome::Accepted);
    assert_eq!(cancelled.status, CommandStatus::Cancelled);
    assert_eq!(cancelled.finished_at_ms, Some(100));
    assert_eq!(cancelled.sent_at_ms, None);
    clock.advance(100);
    let mut writer = ChunkWriter::new(usize::MAX);
    assert_eq!(
        sup.pump_tx(LINK, &mut writer, clock.now()).unwrap(),
        0,
        "取消先于发送则不再写出"
    );
    assert!(writer.bytes.is_empty());
    clock.advance(100);
    let (again, outcome) = sup.cancel(&receipt.command_id, clock.now()).unwrap();
    assert_eq!(outcome, CancelOutcome::AlreadyCancelled);
    assert_eq!(again.finished_at_ms, Some(100), "重复取消不改 finished_at");
}

#[test]
fn t03_manual_times_out_at_10s_and_late_response_cannot_succeed() {
    let clock = FakeClock::new("commands.manual_timeout", 0);
    let mut sup = supervisor();
    let (receipt, _) = sup
        .submit(ALICE, LINK, "k1", manual(0x09), clock.now())
        .unwrap();
    let mut writer = ChunkWriter::new(usize::MAX);
    sup.pump_tx(LINK, &mut writer, clock.now()).unwrap();
    clock.set(9_999);
    sup.tick(clock.now());
    assert_eq!(
        sup.receipt(&receipt.command_id).unwrap().status,
        CommandStatus::Sent
    );
    clock.set(10_000);
    sup.tick(clock.now());
    let timed_out = sup.receipt(&receipt.command_id).unwrap();
    assert_eq!(
        timed_out.status,
        CommandStatus::TimedOut,
        "manual pending 10 s 释放为 timed_out"
    );
    assert_eq!(timed_out.finished_at_ms, Some(10_000));
    assert!(timed_out.reason.is_some());

    clock.set(10_500);
    sup.on_rx_frame(
        LINK,
        &control_ack(PROBE_DEVICE, 0x55, &[0u8; 600]),
        clock.now(),
    );
    let late = sup.receipt(&receipt.command_id).unwrap();
    assert_eq!(
        late.status,
        CommandStatus::TimedOut,
        "迟到的应答不得改成 succeeded"
    );
    assert_eq!(late.confirmation, None);
    let cancel = sup.cancel(&receipt.command_id, clock.now());
    assert_eq!(
        cancel.as_ref().err(),
        Some(&CancelError::Finished(CommandStatus::TimedOut)),
        "timed_out 后取消应 409"
    );
    assert!(
        sup.submit(ALICE, LINK, "k2", manual(0x0A), clock.now())
            .is_ok(),
        "超时后链路不再忙"
    );
}

#[test]
fn t03_manual_matching_response_succeeds_with_confirmation() {
    let clock = FakeClock::new("commands.manual_success", 0);
    let mut sup = supervisor();
    let (receipt, _) = sup
        .submit(ALICE, LINK, "k1", manual(0x0B), clock.now())
        .unwrap();
    let mut writer = ChunkWriter::new(usize::MAX);
    sup.pump_tx(LINK, &mut writer, clock.now()).unwrap();
    clock.set(1_500);
    sup.on_rx_frame(
        LINK,
        &control_ack(OTHER_DEVICE, 0x55, &[0u8; 600]),
        clock.now(),
    );
    assert_eq!(
        sup.receipt(&receipt.command_id).unwrap().status,
        CommandStatus::Sent,
        "他设备应答不算确认"
    );
    clock.set(2_000);
    sup.on_rx_frame(
        LINK,
        &control_ack(PROBE_DEVICE, 0x55, &[0u8; 600]),
        clock.now(),
    );
    let done = sup.receipt(&receipt.command_id).unwrap();
    assert_eq!(done.status, CommandStatus::Succeeded);
    assert_eq!(
        done.finished_at_ms,
        Some(2_000),
        "结束时间等于观察到确认的时间"
    );
    let confirmation = done.confirmation.expect("succeeded 必须带确认");
    assert_eq!(confirmation.command_id, receipt.command_id);
    assert_eq!(confirmation.device_id, PROBE_DEVICE);
    assert_eq!(confirmation.link_id, LINK);
}

#[test]
fn t03_debug_frame_validation_rejects_bad_frames() {
    let bound = device_raw(PROBE_DEVICE);
    let reset_hex = load_case("dart-host-control", "reset.basic")["hex"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(validate_debug_frame(&unhex(&reset_hex), &bound), Ok(0x01));

    let monitor = protocol_core::build_frame(PROBE_DEVICE, 0x01, 0x01, &[0u8; 4]).unwrap();
    let reset_with_payload = protocol_core::build_frame(PROBE_DEVICE, 0x03, 0x01, &[0x00]).unwrap();
    let incomplete_set =
        protocol_core::build_frame(PROBE_DEVICE, 0x03, 0x03, &[0x00, 0x01, 0, 1, 0, 0, 0, 1])
            .unwrap();
    let other_device = unhex(
        load_case("dart-host-control", "device_id.short_padded")["hex"]
            .as_str()
            .unwrap(),
    );
    let oversize = protocol_core::build_frame(PROBE_DEVICE, 0x03, 0x01, &[0u8; 240]).unwrap();
    let mut bad_checksum = unhex(&reset_hex);
    *bad_checksum.last_mut().unwrap() ^= 0xFF;
    for (label, frame) in [
        ("非控制帧 0x01", monitor),
        ("复位带载荷", reset_with_payload),
        ("参数设置不完整", incomplete_set),
        ("设备标识不符", other_device),
        ("超过 256 字节", oversize),
        ("校验和错误", bad_checksum),
    ] {
        assert!(
            matches!(
                validate_debug_frame(&frame, &bound),
                Err(FrameBuildError::InvalidDebugFrame(_))
            ),
            "{label} 应被拒绝"
        );
    }
}

/// debug_frame 的成功应答未确认（x-debug-frame-rules.success_ack: unconfirmed），
/// 即使收到形似复位成功的应答也停留在 sent。
#[test]
fn t03_debug_frame_is_never_succeeded_by_ack() {
    let clock = FakeClock::new("commands.debug_frame", 0);
    let mut sup = supervisor();
    let reset_hex = load_case("dart-host-control", "reset.basic")["hex"]
        .as_str()
        .unwrap()
        .to_string();
    let (receipt, _) = sup
        .submit(ALICE, LINK, "k1", debug_frame(&reset_hex), clock.now())
        .unwrap();
    assert_eq!(receipt.kind, CommandKind::DebugFrame);
    let mut writer = ChunkWriter::new(usize::MAX);
    assert_eq!(sup.pump_tx(LINK, &mut writer, clock.now()).unwrap(), 1);
    clock.advance(200);
    sup.on_rx_frame(LINK, &parse_one(&unhex(CEJU_RESET_ACK_OK_HEX)), clock.now());
    let after = sup.receipt(&receipt.command_id).unwrap();
    assert_eq!(
        after.status,
        CommandStatus::Sent,
        "debug_frame 不得由应答判 succeeded"
    );
    assert_eq!(after.confirmation, None);
}

// ------------------------------------------------- T03-R03B-01 准入/幂等/Sent 登记

use std::io::{self, Write};

/// 首次短写 8 字节、第二次调用失败的写入器（模拟中途断链）。
struct MidFailWriter {
    bytes: Vec<u8>,
}

impl Write for MidFailWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if !self.bytes.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "mid-write failure",
            ));
        }
        let n = buf.len().min(8);
        self.bytes.extend_from_slice(&buf[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// write 全部成功但 flush 失败的写入器。
struct FlushFailWriter {
    bytes: Vec<u8>,
}

impl Write for FlushFailWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.bytes.extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Err(io::Error::new(io::ErrorKind::BrokenPipe, "flush failure"))
    }
}

fn param_set(pairs: &[(u16, u32)]) -> DeviceCommand {
    DeviceCommand::ParamSet {
        device_id: PROBE_DEVICE.into(),
        protocol_device_id_hex: device_hex(PROBE_DEVICE),
        values: pairs.iter().copied().collect(),
    }
}

fn complete_param_set() -> DeviceCommand {
    param_set(
        &(1u16..=10)
            .map(|id| (id, u32::from(id) * 100))
            .collect::<Vec<_>>(),
    )
}

#[test]
fn t03_r03b_admission_precedence_replay_before_busy_conflict_before_503() {
    let mut sup = supervisor();
    sup.submit(ALICE, LINK, "k1", reset(), 0).unwrap();
    let mut writer = ChunkWriter::new(usize::MAX);
    sup.pump_tx(LINK, &mut writer, 1).unwrap();
    // 链路已忙且非 open：重放（同 key 同体）先于 link_available 与 busy。
    sup.set_link_phase(LINK, LinkPhase::Disconnected);
    let (again, replayed) = sup.submit(ALICE, LINK, "k1", reset(), 2).unwrap();
    assert!(
        replayed && again.status == CommandStatus::Sent,
        "重放先于链路状态"
    );
    // 同 key 不同体：conflict 先于 busy/503。
    assert_eq!(
        sup.submit(ALICE, LINK, "k1", manual(0x09), 3),
        Err(SubmitError::IdempotencyConflict)
    );
    // 新 key 且链路忙：busy 先于 device_binding（命令体故意用错误业务 ID 也不得变 422）。
    sup.set_link_phase(LINK, LinkPhase::TransportOpen);
    let wrong_business = DeviceCommand::ParamRead {
        device_id: OTHER_DEVICE.into(),
        protocol_device_id_hex: device_hex(PROBE_DEVICE),
    };
    assert_eq!(
        sup.submit(ALICE, LINK, "k9", wrong_business, 4),
        Err(SubmitError::LinkBusy),
        "check_order: busy 先于 device_binding"
    );
}

#[test]
fn t03_r03b_principal_and_link_isolation() {
    let mut sup = supervisor();
    sup.upsert_link(
        LinkConfig::serial("link-2", "COM8", PROBE_DEVICE),
        LinkPhase::TransportOpen,
    );
    sup.set_protocol_evidence("link-2", device_raw(PROBE_DEVICE));
    let (alice, _) = sup.submit(ALICE, LINK, "k1", param_read(), 0).unwrap();
    // 不同主体同链路同 key：不串键（不是 conflict/replay），落到 busy。
    assert_eq!(
        sup.submit("user:bob", LINK, "k1", param_read(), 1),
        Err(SubmitError::LinkBusy)
    );
    // 不同链路同主体同 key：独立接受。
    let (bob_link2, replayed) = sup.submit(ALICE, "link-2", "k1", param_read(), 2).unwrap();
    assert!(!replayed);
    assert_ne!(bob_link2.command_id, alice.command_id);
    // 各自重放返回各自首次回执。
    let (again, replayed) = sup.submit(ALICE, LINK, "k1", param_read(), 3).unwrap();
    assert!(replayed && again.command_id == alice.command_id);
}

#[test]
fn t03_r03b_failed_admission_does_not_consume_key() {
    let mut sup = supervisor();
    let bad = DeviceCommand::ParamRead {
        device_id: PROBE_DEVICE.into(),
        protocol_device_id_hex: "zz".into(),
    };
    assert_eq!(
        sup.submit(ALICE, LINK, "k1", bad.clone(), 0),
        Err(SubmitError::Invalid(
            "protocol_device_id_hex 必须是 34 个 ASCII 十六进制字符".into()
        ))
    );
    // 失败准入不占键、不产生 queued 回执：新 key 提交不得报 busy（无活动回执残留）。
    let (other, replayed) = sup.submit(ALICE, LINK, "k-other", param_read(), 0).unwrap();
    assert!(!replayed);
    assert_eq!(other.status, CommandStatus::Queued);
    // 同 key 修正后重新提交：成功且不是重放（同链路已有 queued → 先释放忙：
    // k-other 已 queued，改用新 supervisor 验证修正路径）。
    let mut sup = supervisor();
    assert!(sup.submit(ALICE, LINK, "k1", bad.clone(), 0).is_err());
    let (receipt, replayed) = sup.submit(ALICE, LINK, "k1", param_read(), 1).unwrap();
    assert!(!replayed);
    assert_eq!(receipt.status, CommandStatus::Queued);
    // 现在同 key 同体才是重放。
    let (again, replayed) = sup.submit(ALICE, LINK, "k1", param_read(), 2).unwrap();
    assert!(replayed && again.command_id == receipt.command_id);
}

#[test]
fn t03_r03b_trusted_hex_forms_and_binding() {
    let mut sup = supervisor();
    // 小写 34 hex 合法且等于证据 → 接受。
    let lower = DeviceCommand::ParamRead {
        device_id: PROBE_DEVICE.into(),
        protocol_device_id_hex: device_hex(PROBE_DEVICE).to_lowercase(),
    };
    assert!(sup.submit(ALICE, LINK, "k1", lower, 0).is_ok());
    let mut writer = ChunkWriter::new(usize::MAX);
    sup.pump_tx(LINK, &mut writer, 1).unwrap();
    // 空白/非 HEX/错长度显式 Invalid（不回退 ASCII、不静默）。
    for (label, hex) in [
        ("empty", ""),
        ("blank", "  "),
        ("odd", &"A".repeat(33)),
        ("non-hex", &"z".repeat(34)),
    ] {
        let mut sup = supervisor();
        let cmd = DeviceCommand::ParamRead {
            device_id: PROBE_DEVICE.into(),
            protocol_device_id_hex: hex.into(),
        };
        let err = submit_err(sup.submit(ALICE, LINK, "k1", cmd, 0), label);
        assert!(
            matches!(err, SubmitError::Invalid(_)),
            "{label} 应 Invalid，实际 {err:?}"
        );
        assert_eq!(err.http_status(), 422);
    }
}

#[test]
fn t03_r03b_param_set_requires_complete_ten_items() {
    let mut sup = supervisor();
    let nine = param_set(&(1u16..=9).map(|id| (id, 1u32)).collect::<Vec<_>>());
    let err = submit_err(sup.submit(ALICE, LINK, "k1", nine, 0), "九项参数");
    assert!(matches!(err, SubmitError::Invalid(_)) && err.http_status() == 422);
    let (receipt, _) = sup
        .submit(ALICE, LINK, "k1", complete_param_set(), 1)
        .unwrap();
    assert_eq!(receipt.status, CommandStatus::Queued);
    let mut writer = ChunkWriter::new(usize::MAX);
    assert_eq!(sup.pump_tx(LINK, &mut writer, 2).unwrap(), 1);
    assert_eq!(
        sup.receipt(&receipt.command_id).unwrap().status,
        CommandStatus::Sent
    );
    assert_eq!(sup.pending().len(), 0, "ParamSet 本票不登记可消费 pending");
}

#[test]
fn t03_r03b_pending_registered_only_when_sent_and_repeat_pump_is_noop() {
    let clock = FakeClock::new("commands.r03b_pending", 0);
    let mut sup = supervisor();
    let (receipt, _) = sup
        .submit(ALICE, LINK, "k1", manual(0x09), clock.now())
        .unwrap();
    assert!(
        !sup.pending().is_pending(&receipt.command_id),
        "submit 不登记 pending"
    );
    let mut writer = ChunkWriter::new(usize::MAX);
    assert_eq!(sup.pump_tx(LINK, &mut writer, clock.now()).unwrap(), 1);
    assert!(
        sup.pending().is_pending(&receipt.command_id),
        "完整写出后才登记 pending"
    );
    let sent = sup.receipt(&receipt.command_id).unwrap();
    assert_eq!(sent.status, CommandStatus::Sent);
    assert_eq!(sent.sent_at_ms, Some(0));
    // 重复 pump：不重发、不重复登记。
    let before = sup.frames_written();
    assert_eq!(sup.pump_tx(LINK, &mut writer, clock.now()).unwrap(), 0);
    assert_eq!(sup.frames_written(), before);
    assert_eq!(sup.pending().len(), 1, "不得重复登记");
    assert!(
        writer.bytes.windows(25).count() > 0 && writer.bytes.len() == 25,
        "manual 帧只写一次"
    );
}

#[test]
fn t03_r03b_write_error_marks_failed_and_link_refuses_new_commands() {
    let mut sup = supervisor();
    let (receipt, _) = sup.submit(ALICE, LINK, "k1", reset(), 0).unwrap();
    let mut writer = FailingWriterProbe::new();
    let error = sup.pump_tx(LINK, &mut writer, 5).unwrap_err();
    assert!(writer.write_calls >= 1, "writer 被真实调用");
    let failed = sup.receipt(&receipt.command_id).unwrap();
    assert_eq!(failed.status, CommandStatus::Failed);
    assert_eq!(failed.sent_at_ms, None, "写失败不得登记 Sent");
    assert_eq!(failed.finished_at_ms, Some(5));
    assert_eq!(failed.confirmation, None);
    assert!(failed.reason.is_some(), "保存故障原因: {error}");
    assert_eq!(sup.pending().len(), 0, "写失败不登记 pending");
    // 链路拒绝新发：故障队列 push 被拒 → 503，且不产生新回执、不占幂等键。
    let err = submit_err(sup.submit(ALICE, LINK, "k2", reset(), 6), "故障链路");
    assert!(matches!(err, SubmitError::LinkUnavailable(_)) && err.http_status() == 503);
    // 同 key 重放仍返回 Failed 首次回执（失败回执保留在幂等记录里）。
    let (again, replayed) = sup.submit(ALICE, LINK, "k1", reset(), 7).unwrap();
    assert!(replayed && again.status == CommandStatus::Failed);
}

/// 记录调用次数的失败写入器。
struct FailingWriterProbe {
    write_calls: usize,
}

impl FailingWriterProbe {
    fn new() -> Self {
        Self { write_calls: 0 }
    }
}

impl Write for FailingWriterProbe {
    fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
        self.write_calls += 1;
        Err(io::Error::new(
            io::ErrorKind::BrokenPipe,
            "fake write failure",
        ))
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn t03_r03b_mid_write_and_flush_errors_are_visible_without_sent() {
    // 中途失败：部分字节已写出（不回滚），帧未完整 → 无 Sent、无 pending、回执 Failed。
    let mut sup = supervisor();
    let (receipt, _) = sup.submit(ALICE, LINK, "k1", param_read(), 0).unwrap();
    let mut mid = MidFailWriter { bytes: Vec::new() };
    assert!(sup.pump_tx(LINK, &mut mid, 3).is_err());
    assert!(!mid.bytes.is_empty(), "部分写出的字节是真实副作用");
    let failed = sup.receipt(&receipt.command_id).unwrap();
    assert_eq!(failed.status, CommandStatus::Failed);
    assert_eq!(failed.sent_at_ms, None);
    assert_eq!(sup.pending().len(), 0);
    // flush 失败：write 全成功但整帧未提交 → 同样不得 Sent。
    let mut sup = supervisor();
    let (receipt, _) = sup.submit(ALICE, LINK, "k1", reset(), 0).unwrap();
    let mut flush_fail = FlushFailWriter { bytes: Vec::new() };
    assert!(sup.pump_tx(LINK, &mut flush_fail, 4).is_err());
    assert!(!flush_fail.bytes.is_empty());
    assert_eq!(
        sup.receipt(&receipt.command_id).unwrap().status,
        CommandStatus::Failed
    );
    assert_eq!(sup.pending().len(), 0);
}

#[test]
fn t03_r03b_short_write_completes_before_sent_and_frames_counted() {
    let clock = FakeClock::new("commands.r03b_short", 0);
    let mut sup = supervisor();
    let (receipt, _) = sup
        .submit(ALICE, LINK, "k1", manual(0x0A), clock.now())
        .unwrap();
    let mut writer = ChunkWriter::new(7);
    assert_eq!(sup.pump_tx(LINK, &mut writer, clock.now()).unwrap(), 1);
    let expected = build_manual_frame(PROBE_DEVICE, 0x0A).unwrap();
    assert_eq!(writer.bytes, expected, "短写循环补齐后才算发出");
    assert_eq!(sup.frames_written(), 1);
    assert_eq!(
        sup.receipt(&receipt.command_id).unwrap().status,
        CommandStatus::Sent
    );
    // 已完成帧不回滚：故障写入器上第二个命令失败，不影响第一个的 Sent。
    let mut sup = supervisor();
    let (first, _) = sup.submit(ALICE, LINK, "k1", reset(), 0).unwrap();
    let mut ok_writer = ChunkWriter::new(usize::MAX);
    sup.pump_tx(LINK, &mut ok_writer, 1).unwrap();
    // 队列已空；再提交第二个命令（第一个已 Sent 仍占用忙规则）——先验证忙。
    assert_eq!(
        sup.submit(ALICE, LINK, "k2", reset(), 2),
        Err(SubmitError::LinkBusy)
    );
    assert_eq!(
        sup.receipt(&first.command_id).unwrap().status,
        CommandStatus::Sent
    );
}

// ------------------------------------------------- T03-R03B-01 round-2 漂移收口

#[test]
fn t03_r03b_phase_leaving_open_before_send_fails_without_writer_calls() {
    for leave in [
        LinkPhase::Disconnected,
        LinkPhase::Closing,
        LinkPhase::Fault,
        LinkPhase::Opening,
    ] {
        let mut sup = supervisor();
        let (receipt, _) = sup.submit(ALICE, LINK, "k1", reset(), 10).unwrap();
        sup.set_link_phase(LINK, leave);
        let failed = sup.receipt(&receipt.command_id).unwrap();
        assert_eq!(
            failed.status,
            CommandStatus::Failed,
            "{leave:?} 离开后未发送命令必须收口"
        );
        assert_eq!(failed.sent_at_ms, None);
        assert_eq!(failed.confirmation, None);
        assert!(
            failed.finished_at_ms.is_some() && failed.reason.is_some(),
            "reason/finished_at 可见"
        );
        assert_eq!(sup.pending().len(), 0, "失效不登记 pending");
        let mut writer = ChunkWriter::new(usize::MAX);
        assert_eq!(sup.pump_tx(LINK, &mut writer, 20).unwrap(), 0);
        assert_eq!(writer.calls, 0, "失效后不得调用 writer");
        assert!(writer.bytes.is_empty());
        // 恢复到原值也不复活、不自动重发旧危险命令。
        sup.set_link_phase(LINK, LinkPhase::TransportOpen);
        assert_eq!(sup.pump_tx(LINK, &mut writer, 30).unwrap(), 0);
        assert_eq!(writer.calls, 0);
        assert_eq!(
            sup.receipt(&receipt.command_id).unwrap().status,
            CommandStatus::Failed
        );
        // 忙已释放：新 key 可正常准入。
        let (fresh, replayed) = sup.submit(ALICE, LINK, "k2", reset(), 40).unwrap();
        assert!(!replayed);
        assert_eq!(fresh.status, CommandStatus::Queued);
        assert_eq!(
            sup.pump_tx(LINK, &mut writer, 50).unwrap(),
            1,
            "新命令正常发送"
        );
        assert_eq!(writer.calls, 1);
    }
}

#[test]
fn t03_r03b_evidence_rebind_before_send_converges_and_isolates_links() {
    let mut sup = supervisor();
    sup.upsert_link(
        LinkConfig::serial("link-2", "COM8", OTHER_DEVICE),
        LinkPhase::TransportOpen,
    );
    sup.set_protocol_evidence("link-2", device_raw(OTHER_DEVICE));
    let (cmd1, _) = sup.submit(ALICE, LINK, "k1", reset(), 0).unwrap();
    let (other, _) = sup
        .submit(
            ALICE,
            "link-2",
            "k9",
            DeviceCommand::Reset {
                device_id: OTHER_DEVICE.into(),
                protocol_device_id_hex: device_hex(OTHER_DEVICE),
            },
            0,
        )
        .unwrap();
    // A→B 重绑：link-1 未发送命令立即收口，link-2 不受影响。
    sup.set_protocol_evidence(LINK, device_raw(OTHER_DEVICE));
    let failed = sup.receipt(&cmd1.command_id).unwrap();
    assert_eq!(failed.status, CommandStatus::Failed, "证据改绑后旧命令失效");
    assert_eq!(failed.sent_at_ms, None);
    assert_eq!(sup.pending().len(), 0);
    assert_eq!(
        sup.receipt(&other.command_id).unwrap().status,
        CommandStatus::Queued,
        "其它链路隔离"
    );
    let mut writer = ChunkWriter::new(usize::MAX);
    assert_eq!(sup.pump_tx(LINK, &mut writer, 1).unwrap(), 0);
    assert_eq!(writer.calls, 0, "旧帧已删除，不调用 writer");
    // 同 key 重放返回原 Failed，不重发；同 key 不同体仍 409。
    let (again, replayed) = sup.submit(ALICE, LINK, "k1", reset(), 2).unwrap();
    assert!(replayed && again.status == CommandStatus::Failed);
    assert_eq!(
        sup.submit(ALICE, LINK, "k1", manual(0x09), 3),
        Err(SubmitError::IdempotencyConflict)
    );
    // 新有效上下文：以 B 证据重新准入并发送，pending 用实际帧的固定身份（B）。
    let cmd_b = DeviceCommand::Reset {
        device_id: PROBE_DEVICE.into(),
        protocol_device_id_hex: device_hex(OTHER_DEVICE),
    };
    let (b_receipt, _) = sup.submit(ALICE, LINK, "k2", cmd_b, 4).unwrap();
    assert_eq!(sup.pump_tx(LINK, &mut writer, 5).unwrap(), 1);
    assert_eq!(
        sup.receipt(&b_receipt.command_id).unwrap().status,
        CommandStatus::Sent
    );
    assert_eq!(sup.pending().len(), 1, "新命令登记一条 pending");
    // link-2 的命令仍可独立发送。
    let mut writer2 = ChunkWriter::new(usize::MAX);
    assert_eq!(sup.pump_tx("link-2", &mut writer2, 6).unwrap(), 1);
}

#[test]
fn t03_r03b_upsert_same_id_converges_queued_keeps_replay() {
    let mut sup = supervisor();
    let (receipt, _) = sup.submit(ALICE, LINK, "k1", param_read(), 0).unwrap();
    // 同 ID upsert：旧队列与未发送命令收口，不无声丢队列、不永久占忙。
    sup.upsert_link(
        LinkConfig::serial(LINK, "COM7", PROBE_DEVICE),
        LinkPhase::TransportOpen,
    );
    let failed = sup.receipt(&receipt.command_id).unwrap();
    assert_eq!(failed.status, CommandStatus::Failed);
    assert_eq!(failed.sent_at_ms, None);
    assert!(failed.reason.is_some() && failed.finished_at_ms.is_some());
    assert_eq!(sup.pending().len(), 0);
    let mut writer = ChunkWriter::new(usize::MAX);
    assert_eq!(sup.pump_tx(LINK, &mut writer, 1).unwrap(), 0);
    assert_eq!(writer.calls, 0);
    // 幂等回放保留：同 key 同体返回原 Failed 回执。
    let (again, replayed) = sup.submit(ALICE, LINK, "k1", param_read(), 2).unwrap();
    assert!(
        replayed && again.command_id == receipt.command_id && again.status == CommandStatus::Failed
    );
    // 新 key 在新上下文正常准入并发送（upsert 重建槽位后需重新协议确认，
    // 未确认前 submit 得 503 no_protocol_evidence）。
    assert!(matches!(
        sup.submit(ALICE, LINK, "k2", param_read(), 3),
        Err(SubmitError::LinkUnavailable(_))
    ));
    sup.set_protocol_evidence(LINK, device_raw(PROBE_DEVICE));
    let (fresh, _) = sup.submit(ALICE, LINK, "k2", param_read(), 3).unwrap();
    assert_eq!(sup.pump_tx(LINK, &mut writer, 4).unwrap(), 1);
    assert_eq!(
        sup.receipt(&fresh.command_id).unwrap().status,
        CommandStatus::Sent
    );
}

// ------------------------------------------------- T03-R03B-02 逻辑取消与手动超时终态

#[test]
fn t03_r03b2_cancel_queued_never_touches_writer() {
    let mut sup = supervisor();
    let (receipt, _) = sup.submit(ALICE, LINK, "k1", param_read(), 0).unwrap();
    let (cancelled, outcome) = sup.cancel(&receipt.command_id, 50).unwrap();
    assert_eq!(outcome, CancelOutcome::Accepted);
    assert_eq!(cancelled.status, CommandStatus::Cancelled);
    assert_eq!(cancelled.finished_at_ms, Some(50));
    assert_eq!(cancelled.sent_at_ms, None, "Queued 取消后 sent_at 仍 None");
    assert!(cancelled.reason.is_some() && cancelled.confirmation.is_none());
    let mut writer = ChunkWriter::new(usize::MAX);
    assert_eq!(sup.pump_tx(LINK, &mut writer, 60).unwrap(), 0);
    assert_eq!(writer.calls, 0, "取消的 queued 不得调用 writer");
    assert!(writer.bytes.is_empty());
    assert_eq!(sup.pending().len(), 0);
}

#[test]
fn t03_r03b2_cancel_sent_keeps_bytes_sent_at_and_removes_pending() {
    let mut sup = supervisor();
    let (receipt, _) = sup.submit(ALICE, LINK, "k1", manual(0x09), 0).unwrap();
    let mut writer = ChunkWriter::new(usize::MAX);
    sup.pump_tx(LINK, &mut writer, 10).unwrap();
    let sent_bytes = writer.bytes.clone();
    assert_eq!(sup.pending().len(), 1);
    let (cancelled, outcome) = sup.cancel(&receipt.command_id, 20).unwrap();
    assert_eq!(outcome, CancelOutcome::Accepted);
    assert_eq!(cancelled.status, CommandStatus::Cancelled);
    assert_eq!(cancelled.sent_at_ms, Some(10), "Sent 取消保留原 sent_at");
    assert_eq!(cancelled.finished_at_ms, Some(20));
    assert!(cancelled.reason.is_some() && cancelled.confirmation.is_none());
    assert_eq!(sup.pending().len(), 0, "取消移除 pending");
    // 不撤回已发字节、不发停止/撤回/补偿帧。
    assert_eq!(sup.pump_tx(LINK, &mut writer, 30).unwrap(), 0);
    assert_eq!(writer.bytes, sent_bytes);
    // 重复取消：AlreadyCancelled 且完整回执不变。
    let (again, outcome) = sup.cancel(&receipt.command_id, 40).unwrap();
    assert_eq!(outcome, CancelOutcome::AlreadyCancelled);
    assert_eq!(again, cancelled, "重复取消回执完全不变");
    // 幂等重放返回 Cancelled 当前回执，不复活不重发。
    let (replay, replayed) = sup.submit(ALICE, LINK, "k1", manual(0x09), 50).unwrap();
    assert!(replayed && replay.status == CommandStatus::Cancelled);
    assert_eq!(sup.pump_tx(LINK, &mut writer, 60).unwrap(), 0);
    assert_eq!(writer.bytes, sent_bytes);
}

#[test]
fn t03_r03b2_cancel_unknown_and_terminal_rejected() {
    let mut sup = supervisor();
    assert_eq!(
        sup.cancel("cmd-404404", 0).as_ref().err(),
        Some(&CancelError::NotFound)
    );
    // Failed（写故障收口）取消 → Finished(Failed)，状态不变。
    let (receipt, _) = sup.submit(ALICE, LINK, "k1", reset(), 0).unwrap();
    let mut failing = FailingWriterProbe::new();
    sup.pump_tx(LINK, &mut failing, 5).unwrap_err();
    assert_eq!(
        sup.cancel(&receipt.command_id, 6).as_ref().err(),
        Some(&CancelError::Finished(CommandStatus::Failed))
    );
    assert_eq!(
        sup.receipt(&receipt.command_id).unwrap().status,
        CommandStatus::Failed
    );
}

#[test]
fn t03_r03b2_cancel_isolated_per_command_and_frees_busy() {
    let mut sup = supervisor();
    sup.upsert_link(
        LinkConfig::serial("link-2", "COM8", PROBE_DEVICE),
        LinkPhase::TransportOpen,
    );
    sup.set_protocol_evidence("link-2", device_raw(PROBE_DEVICE));
    let (a, _) = sup.submit(ALICE, LINK, "k1", param_read(), 0).unwrap();
    let (b, _) = sup.submit(ALICE, "link-2", "k2", param_read(), 0).unwrap();
    let (cancelled, _) = sup.cancel(&a.command_id, 1).unwrap();
    assert_eq!(cancelled.status, CommandStatus::Cancelled);
    assert_eq!(
        sup.receipt(&b.command_id).unwrap().status,
        CommandStatus::Queued,
        "其它链路命令不受影响"
    );
    // 取消释放忙：同链路新 key 可准入。
    let (fresh, _) = sup.submit(ALICE, LINK, "k9", param_read(), 2).unwrap();
    assert_eq!(fresh.status, CommandStatus::Queued);
}

#[test]
fn t03_r03b2_manual_deadline_counts_from_sent_registration() {
    let clock = FakeClock::new("commands.r03b2_deadline", 0);
    let mut sup = supervisor();
    let (receipt, _) = sup
        .submit(ALICE, LINK, "k1", manual(0x09), clock.now())
        .unwrap();
    // 延迟 5 s 才完整写出：期限从登记时刻（5000）起算。
    let mut writer = ChunkWriter::new(usize::MAX);
    clock.set(5_000);
    sup.pump_tx(LINK, &mut writer, clock.now()).unwrap();
    clock.set(14_999);
    sup.tick(clock.now());
    let still = sup.receipt(&receipt.command_id).unwrap();
    assert_eq!(still.status, CommandStatus::Sent, "14999 未到期");
    assert_eq!(
        sup.submit(ALICE, LINK, "k2", manual(0x0A), clock.now()),
        Err(SubmitError::LinkBusy),
        "未到期仍占忙"
    );
    clock.set(15_000);
    sup.tick(clock.now());
    let timed_out = sup.receipt(&receipt.command_id).unwrap();
    assert_eq!(timed_out.status, CommandStatus::TimedOut);
    assert_eq!(timed_out.finished_at_ms, Some(15_000));
    assert_eq!(timed_out.sent_at_ms, Some(5_000), "sent_at 保持");
    assert!(timed_out.reason.is_some() && timed_out.confirmation.is_none());
    assert_eq!(sup.pending().len(), 0);
    // 超时释放忙：新 key 准入。
    let (fresh, _) = sup
        .submit(ALICE, LINK, "k2", manual(0x0A), clock.now())
        .unwrap();
    assert_eq!(fresh.status, CommandStatus::Queued);
    // 重复 tick 不改变终态与 finished_at；迟到 on_rx 不改（RX 桩，见报告边界）。
    clock.set(20_000);
    sup.tick(clock.now());
    sup.on_rx_frame(
        LINK,
        &control_ack(PROBE_DEVICE, 0x55, &[0u8; 600]),
        clock.now(),
    );
    let after = sup.receipt(&receipt.command_id).unwrap();
    assert_eq!(after.status, CommandStatus::TimedOut);
    assert_eq!(after.finished_at_ms, Some(15_000));
    // TimedOut 后取消 → Finished(TimedOut)。
    assert_eq!(
        sup.cancel(&receipt.command_id, 21_000).as_ref().err(),
        Some(&CancelError::Finished(CommandStatus::TimedOut))
    );
}

#[test]
fn t03_r03b2_queued_without_pending_never_times_out() {
    let mut sup = supervisor();
    let (receipt, _) = sup.submit(ALICE, LINK, "k1", manual(0x0B), 0).unwrap();
    // 未 pump：Queued 无 pending，即使远超 10 s 也不按 Manual Sent 超时处理。
    sup.tick(60_000);
    let queued = sup.receipt(&receipt.command_id).unwrap();
    assert_eq!(queued.status, CommandStatus::Queued, "Queued 无到期机制");
    assert_eq!(queued.finished_at_ms, None);
    // 倒退时钟不提前释放：pump 于 100000，tick 回拨。
    let mut writer = ChunkWriter::new(usize::MAX);
    sup.pump_tx(LINK, &mut writer, 100_000).unwrap();
    sup.tick(95_000);
    assert_eq!(
        sup.receipt(&receipt.command_id).unwrap().status,
        CommandStatus::Sent,
        "时钟倒退不得触发到期"
    );
    sup.tick(110_000);
    assert_eq!(
        sup.receipt(&receipt.command_id).unwrap().status,
        CommandStatus::TimedOut
    );
}

#[test]
fn t03_r03b2_cancel_and_expiry_ordering() {
    // cancel 先：tick 不改 Cancelled。
    let mut sup = supervisor();
    let (a, _) = sup.submit(ALICE, LINK, "k1", manual(0x09), 0).unwrap();
    let mut writer = ChunkWriter::new(usize::MAX);
    sup.pump_tx(LINK, &mut writer, 0).unwrap();
    sup.cancel(&a.command_id, 1).unwrap();
    sup.tick(30_000);
    assert_eq!(
        sup.receipt(&a.command_id).unwrap().status,
        CommandStatus::Cancelled
    );
    assert_eq!(sup.receipt(&a.command_id).unwrap().finished_at_ms, Some(1));
    // tick 先：cancel 返回 Finished(TimedOut)。
    let (b, _) = sup.submit(ALICE, LINK, "k2", manual(0x09), 0).unwrap();
    sup.pump_tx(LINK, &mut writer, 0).unwrap();
    sup.tick(10_000);
    assert_eq!(
        sup.receipt(&b.command_id).unwrap().status,
        CommandStatus::TimedOut
    );
    assert_eq!(
        sup.cancel(&b.command_id, 10_500).as_ref().err(),
        Some(&CancelError::Finished(CommandStatus::TimedOut))
    );
    // 重放保持同 command_id 与终态回执，不复活不重发。
    let (replay, replayed) = sup.submit(ALICE, LINK, "k2", manual(0x09), 11_000).unwrap();
    assert!(
        replayed && replay.command_id == b.command_id && replay.status == CommandStatus::TimedOut
    );
    assert_eq!(sup.pump_tx(LINK, &mut writer, 12_000).unwrap(), 0);
}

// ------------------------------------------------- T03-R03B-03 严格 RX 校验后消费 pending

use ingest::links::model::CommandConfirmation;

/// 已 Sent 命令 + 完整写出：返回 (supervisor, receipt, writer)。
fn sent_supervisor(
    command: DeviceCommand,
) -> (
    CommandSupervisor,
    ingest::links::model::CommandReceipt,
    Vec<u8>,
) {
    let mut sup = supervisor();
    let (receipt, _) = sup.submit(ALICE, LINK, "k1", command, 0).unwrap();
    let mut writer = ChunkWriter::new(usize::MAX);
    sup.pump_tx(LINK, &mut writer, 0).unwrap();
    (sup, receipt, writer.bytes)
}

#[test]
fn t03_r03b3_manual_three_channels_succeed_with_exact_confirmation() {
    for (packet, ack_packet, ack_len) in [
        (0x09u8, 0x55u8, 600usize),
        (0x0A, 0x05, 10),
        (0x0B, 0x55, 600),
    ] {
        let (mut sup, receipt, _) = sent_supervisor(manual(packet));
        sup.on_rx_frame(
            LINK,
            &control_ack(PROBE_DEVICE, ack_packet, &vec![0u8; ack_len]),
            500,
        );
        let done = sup.receipt(&receipt.command_id).unwrap();
        assert_eq!(
            done.status,
            CommandStatus::Succeeded,
            "manual 0x{packet:02X}"
        );
        assert_eq!(done.finished_at_ms, Some(500));
        assert_eq!(done.sent_at_ms, Some(0));
        assert_eq!(
            done.confirmation,
            Some(CommandConfirmation {
                command_id: receipt.command_id.clone(),
                link_id: LINK.into(),
                device_id: PROBE_DEVICE.into(),
                observed_at_ms: 500,
            })
        );
        // 重复 ACK：保持首次完整终态与时间，不重复确认。
        sup.on_rx_frame(
            LINK,
            &control_ack(PROBE_DEVICE, ack_packet, &vec![0u8; ack_len]),
            900,
        );
        let again = sup.receipt(&receipt.command_id).unwrap();
        assert_eq!(again, done, "重复 ACK 不改终态");
        // Succeeded 后取消 → Finished(Succeeded)。
        assert_eq!(
            sup.cancel(&receipt.command_id, 1000).as_ref().err(),
            Some(&CancelError::Finished(CommandStatus::Succeeded))
        );
    }
}

#[test]
fn t03_r03b3_reset_ok_succeeds_and_ff_fails_without_confirmation() {
    let (mut sup, receipt, _) = sent_supervisor(reset());
    sup.on_rx_frame(LINK, &parse_one(&unhex(CEJU_RESET_ACK_OK_HEX)), 300);
    let done = sup.receipt(&receipt.command_id).unwrap();
    assert_eq!(done.status, CommandStatus::Succeeded);
    assert_eq!(done.confirmation.unwrap().observed_at_ms, 300);

    let (mut sup, receipt, _) = sent_supervisor(reset());
    sup.on_rx_frame(LINK, &parse_one(&unhex(CEJU_RESET_ACK_FF_HEX)), 300);
    let failed = sup.receipt(&receipt.command_id).unwrap();
    assert_eq!(failed.status, CommandStatus::Failed);
    assert!(failed.reason.is_some() && failed.confirmation.is_none());
    assert_eq!(failed.sent_at_ms, Some(0), "失败保留 sent_at");
    // 失败后取消 → Finished(Failed)。
    assert_eq!(
        sup.cancel(&receipt.command_id, 400).as_ref().err(),
        Some(&CancelError::Finished(CommandStatus::Failed))
    );
    // 未知复位状态（0x02）不消费不确认。
    let (mut sup, receipt, _) = sent_supervisor(reset());
    let odd = control_ack(PROBE_DEVICE, 0x01, &[0x02]);
    sup.on_rx_frame(LINK, &odd, 300);
    assert_eq!(
        sup.receipt(&receipt.command_id).unwrap().status,
        CommandStatus::Sent
    );
    assert_eq!(sup.pending().len(), 1, "不消费未到期 pending");
}

#[test]
fn t03_r03b3_param_read_strict_decode_before_consume() {
    // 完整十项成功 → Succeeded。
    let (mut sup, receipt, _) = sent_supervisor(param_read());
    sup.on_rx_frame(
        LINK,
        &control_ack(PROBE_DEVICE, 0x05, &param_read_ack_payload()),
        400,
    );
    assert_eq!(
        sup.receipt(&receipt.command_id).unwrap().status,
        CommandStatus::Succeeded
    );
    // 合法非零单状态 → Failed，无 confirmation。
    let (mut sup, receipt, _) = sent_supervisor(param_read());
    sup.on_rx_frame(LINK, &control_ack(PROBE_DEVICE, 0x05, &[0x01]), 400);
    let failed = sup.receipt(&receipt.command_id).unwrap();
    assert_eq!(failed.status, CommandStatus::Failed);
    assert!(failed.confirmation.is_none());
    // 严格门禁负例：count≠10、重复 ID、未知 ID、失败带尾部——全部不消费，pending 与 Sent 保留，
    // 之后正确应答仍可完成。
    let mut count9 = vec![0x00, 0x00, 0x09];
    for id in 1..=9u16 {
        count9.extend_from_slice(&id.to_be_bytes());
        count9.extend_from_slice(&(u32::from(id) * 100).to_be_bytes());
    }
    let mut dup = param_read_ack_payload();
    dup[8..10].copy_from_slice(&1u16.to_be_bytes());
    let mut unknown = param_read_ack_payload();
    unknown[3..5].copy_from_slice(&0x0064u16.to_be_bytes());
    for (label, payload) in [
        ("count9", count9.clone()),
        ("dup-id", dup.clone()),
        ("unknown-id", unknown.clone()),
        ("fail-with-tail", vec![0x01, 0x02]),
    ] {
        let (mut sup, receipt, _) = sent_supervisor(param_read());
        sup.on_rx_frame(LINK, &control_ack(PROBE_DEVICE, 0x05, &payload), 400);
        let still = sup.receipt(&receipt.command_id).unwrap();
        assert_eq!(still.status, CommandStatus::Sent, "{label} 不得消费");
        assert_eq!(sup.pending().len(), 1, "{label} 必须保留 pending");
        // 正确应答随后仍可完成。
        sup.on_rx_frame(
            LINK,
            &control_ack(PROBE_DEVICE, 0x05, &param_read_ack_payload()),
            500,
        );
        assert_eq!(
            sup.receipt(&receipt.command_id).unwrap().status,
            CommandStatus::Succeeded,
            "{label} 后正确 ACK 仍可成功"
        );
    }
    // Manual 短帧（0x05 载荷 10）不得误交参数解码：manual pending 正常成功。
    let (mut sup, receipt, _) = sent_supervisor(manual(0x09));
    sup.on_rx_frame(LINK, &control_ack(PROBE_DEVICE, 0x05, &[0u8; 10]), 400);
    assert_eq!(
        sup.receipt(&receipt.command_id).unwrap().status,
        CommandStatus::Succeeded
    );
}

#[test]
fn t03_r03b3_envelope_revalidation_rejects_tampered_frames() {
    let good = protocol_core::build_frame(PROBE_DEVICE, 0x04, 0x01, &[0x00]).unwrap();
    let good_frame = parse_one(&good);
    // 手工拼装但 raw 被篡改/字段与 raw 不一致的 ParsedFrame 一律不消费。
    let mut tampered = good_frame.clone();
    tampered.checksum ^= 0xFFFF;
    let mut truncated_raw = good_frame.clone();
    truncated_raw.raw.truncate(good.len() - 3);
    let mut extra_tail_raw = good_frame.clone();
    extra_tail_raw.raw.extend_from_slice(&[0x00, 0x01]);
    let mut wrong_device_field = good_frame.clone();
    wrong_device_field.device_raw = device_raw(OTHER_DEVICE);
    for (label, frame) in [
        ("字段与 raw 不一致", tampered),
        ("raw 截断", truncated_raw),
        ("raw 尾部多余字节", extra_tail_raw),
        ("device_raw 与 raw 不符", wrong_device_field),
    ] {
        let (mut sup, receipt, _) = sent_supervisor(reset());
        sup.on_rx_frame(LINK, &frame, 300);
        assert_eq!(
            sup.receipt(&receipt.command_id).unwrap().status,
            CommandStatus::Sent,
            "{label} 必须被信封重验拒绝"
        );
        assert_eq!(sup.pending().len(), 1, "{label} 不得消费 pending");
    }
    // 多帧字节流：单帧 raw 字段无法表达两帧，构造 raw 含两帧 → 重验拒绝。
    let two = [&good[..], &good[..]].concat();
    let mut double_raw = good_frame.clone();
    double_raw.raw = two.to_vec();
    let (mut sup, receipt, _) = sent_supervisor(reset());
    sup.on_rx_frame(LINK, &double_raw, 300);
    assert_eq!(
        sup.receipt(&receipt.command_id).unwrap().status,
        CommandStatus::Sent
    );
    // 正确帧仍可完成。
    sup.on_rx_frame(LINK, &good_frame, 400);
    assert_eq!(
        sup.receipt(&receipt.command_id).unwrap().status,
        CommandStatus::Succeeded
    );
}

#[test]
fn t03_r03b3_expiry_is_advanced_by_rx_even_without_tick() {
    // 9999：仅 on_rx_frame 驱动也必须在期限内可确认。
    let (mut sup, receipt, _) = sent_supervisor(manual(0x09));
    sup.on_rx_frame(LINK, &control_ack(PROBE_DEVICE, 0x55, &[0u8; 600]), 9_999);
    assert_eq!(
        sup.receipt(&receipt.command_id).unwrap().status,
        CommandStatus::Succeeded
    );
    // 10000：到期先行，必须 TimedOut 且不得成功。
    let (mut sup, receipt, _) = sent_supervisor(manual(0x09));
    sup.on_rx_frame(LINK, &control_ack(PROBE_DEVICE, 0x55, &[0u8; 600]), 10_000);
    let timed_out = sup.receipt(&receipt.command_id).unwrap();
    assert_eq!(timed_out.status, CommandStatus::TimedOut);
    assert_eq!(timed_out.confirmation, None);
    assert_eq!(timed_out.finished_at_ms, Some(10_000));
}

#[test]
fn t03_r03b3_terminal_and_context_protection() {
    // 取消后迟到 ACK：保持 Cancelled。
    let (mut sup, receipt, _) = sent_supervisor(manual(0x09));
    sup.cancel(&receipt.command_id, 100).unwrap();
    sup.on_rx_frame(LINK, &control_ack(PROBE_DEVICE, 0x55, &[0u8; 600]), 200);
    assert_eq!(
        sup.receipt(&receipt.command_id).unwrap().status,
        CommandStatus::Cancelled
    );
    // 超时后迟到 ACK：保持 TimedOut（on_rx 驱动到期）。
    let (mut sup, receipt, _) = sent_supervisor(manual(0x09));
    sup.on_rx_frame(LINK, &control_ack(PROBE_DEVICE, 0x55, &[0u8; 600]), 20_000);
    let after = sup.receipt(&receipt.command_id).unwrap();
    assert_eq!(after.status, CommandStatus::TimedOut);
    assert_eq!(after.confirmation, None);
    // Queued（未发送）不受 RX 影响。
    let mut sup = supervisor();
    let (receipt, _) = sup.submit(ALICE, LINK, "k1", reset(), 0).unwrap();
    sup.on_rx_frame(LINK, &parse_one(&unhex(CEJU_RESET_ACK_OK_HEX)), 5);
    assert_eq!(
        sup.receipt(&receipt.command_id).unwrap().status,
        CommandStatus::Queued
    );
    // 错链路：link-2 的 ACK 不确认 link-1 命令。
    let (mut sup, receipt, _) = sent_supervisor(reset());
    let foreign = control_ack(PROBE_DEVICE, 0x01, &[0x00]);
    sup.on_rx_frame("link-none", &foreign, 300);
    assert_eq!(
        sup.receipt(&receipt.command_id).unwrap().status,
        CommandStatus::Sent
    );
    // 显示 ID 相同但 raw 不同（NUL 位置不同、过滤后显示一致）：真实帧构造，
    // 信封重验通过，但 entry 按 raw 严格匹配 → 不消费。
    let mut sup = supervisor();
    sup.upsert_link(
        LinkConfig::serial(LINK, "COM7", "DEV-A"),
        LinkPhase::TransportOpen,
    );
    sup.set_protocol_evidence(LINK, device_raw("DEV-A"));
    let short_reset = DeviceCommand::Reset {
        device_id: "DEV-A".into(),
        protocol_device_id_hex: device_hex("DEV-A"),
    };
    let (receipt, _) = sup.submit(ALICE, LINK, "k1", short_reset, 0).unwrap();
    let mut writer = ChunkWriter::new(usize::MAX);
    sup.pump_tx(LINK, &mut writer, 0).unwrap();
    // "DEV\0-A" + NUL*11：与 "DEV-A" + NUL*12 raw 不同、显示同为 "DEV-A"。
    let mut lookalike_raw = [0u8; 17];
    lookalike_raw[0..3].copy_from_slice(b"DEV");
    lookalike_raw[4..6].copy_from_slice(b"-A");
    let mut raw = vec![0x55, 0x66];
    raw.extend_from_slice(&lookalike_raw);
    raw.extend_from_slice(&[0x04, 0x01, 0x00, 0x01, 0x00]);
    let sum: u32 = raw.iter().map(|b| u32::from(*b)).sum();
    raw.extend_from_slice(&((sum & 0xFFFF) as u16).to_be_bytes());
    let lookalike_frame = parse_one(&raw);
    assert_eq!(lookalike_frame.device_id, "DEV-A", "显示 ID 相同");
    assert_ne!(lookalike_frame.device_raw, device_raw("DEV-A"), "raw 不同");
    sup.on_rx_frame(LINK, &lookalike_frame, 300);
    assert_eq!(
        sup.receipt(&receipt.command_id).unwrap().status,
        CommandStatus::Sent
    );
    // 正确 raw 的 ACK 仍可完成。
    sup.on_rx_frame(LINK, &control_ack("DEV-A", 0x01, &[0x00]), 400);
    assert_eq!(
        sup.receipt(&receipt.command_id).unwrap().status,
        CommandStatus::Succeeded
    );
    // 换代/改绑：Sent 后证据改绑 B，旧 A 的 ACK 不确认（上下文漂移）。
    let (mut sup, receipt, _) = sent_supervisor(reset());
    sup.set_protocol_evidence(LINK, device_raw(OTHER_DEVICE));
    sup.on_rx_frame(LINK, &parse_one(&unhex(CEJU_RESET_ACK_OK_HEX)), 300);
    assert_eq!(
        sup.receipt(&receipt.command_id).unwrap().status,
        CommandStatus::Sent,
        "改绑后旧上下文 ACK 不确认（未知结果留后票，不自动重发）"
    );
    // 链路非 open：不消费。
    sup.set_link_phase(LINK, LinkPhase::Disconnected);
    sup.on_rx_frame(LINK, &parse_one(&unhex(CEJU_RESET_ACK_OK_HEX)), 400);
    assert_eq!(
        sup.receipt(&receipt.command_id).unwrap().status,
        CommandStatus::Sent
    );
}

// ---------------------------------------- T03-R03B-03 round-2 上下文恢复不复活旧 Sent

#[test]
fn t03_r03b3r2_phase_roundtrip_does_not_regrant_old_sent() {
    // Reset/ParamRead/Manual 已 Sent 后：open→各非 open→open 并重新确认原始设备 A，
    // 恢复后投合法旧 ACK（离开期间从未送入）必须不产生 Succeeded/Failed、
    // 不消费旧 pending、不生成 confirmation、不改 sent_at。
    let acks: [(DeviceCommand, u8, Vec<u8>); 3] = [
        (reset(), 0x01, vec![0x00]),
        (param_read(), 0x05, param_read_ack_payload()),
        (manual(0x09), 0x55, vec![0u8; 600]),
    ];
    for leave in [
        LinkPhase::Disconnected,
        LinkPhase::Closing,
        LinkPhase::Fault,
        LinkPhase::Opening,
        LinkPhase::Configured,
    ] {
        for (command, packet, payload) in &acks {
            let (mut sup, receipt, _) = sent_supervisor(command.clone());
            sup.set_link_phase(LINK, leave);
            sup.set_link_phase(LINK, LinkPhase::TransportOpen);
            sup.set_protocol_evidence(LINK, device_raw(PROBE_DEVICE));
            sup.on_rx_frame(LINK, &control_ack(PROBE_DEVICE, *packet, payload), 500);
            let still = sup.receipt(&receipt.command_id).unwrap();
            assert_eq!(
                still.status,
                CommandStatus::Sent,
                "{leave:?} 往返后旧 ACK 不得确认"
            );
            assert_eq!(still.confirmation, None);
            assert_eq!(still.sent_at_ms, Some(0), "sent_at 不变");
            assert_eq!(sup.pending().len(), 1, "旧 pending 不被消费");
            // 失效的 Sent 仍可逻辑取消；取消后新 key 在当前上下文正常完成。
            sup.cancel(&receipt.command_id, 600).unwrap();
            let (fresh, _) = sup
                .submit(ALICE, LINK, "k-fresh", command.clone(), 700)
                .unwrap();
            let mut writer = ChunkWriter::new(usize::MAX);
            sup.pump_tx(LINK, &mut writer, 800).unwrap();
            sup.on_rx_frame(LINK, &control_ack(PROBE_DEVICE, *packet, payload), 900);
            assert_eq!(
                sup.receipt(&fresh.command_id).unwrap().status,
                CommandStatus::Succeeded,
                "取消后新命令在当前上下文正常确认"
            );
        }
    }
}

#[test]
fn t03_r03b3r2_evidence_ab_a_roundtrip_does_not_regrant_old_sent() {
    let (mut sup, receipt, _) = sent_supervisor(reset());
    sup.set_protocol_evidence(LINK, device_raw(OTHER_DEVICE));
    sup.set_protocol_evidence(LINK, device_raw(PROBE_DEVICE));
    sup.on_rx_frame(LINK, &parse_one(&unhex(CEJU_RESET_ACK_OK_HEX)), 500);
    let still = sup.receipt(&receipt.command_id).unwrap();
    assert_eq!(
        still.status,
        CommandStatus::Sent,
        "A→B→A 往返不得复活旧 Sent"
    );
    assert_eq!(still.confirmation, None);
    assert_eq!(sup.pending().len(), 1);
    // 其它链路有效 Sent 不被本链路失效影响。
    let mut sup2 = supervisor();
    sup2.upsert_link(
        LinkConfig::serial("link-2", "COM8", PROBE_DEVICE),
        LinkPhase::TransportOpen,
    );
    sup2.set_protocol_evidence("link-2", device_raw(PROBE_DEVICE));
    let (keep, _) = sup2.submit(ALICE, "link-2", "k1", reset(), 0).unwrap();
    let mut w2 = ChunkWriter::new(usize::MAX);
    sup2.pump_tx("link-2", &mut w2, 0).unwrap();
    sup2.set_link_phase(LINK, LinkPhase::Disconnected);
    sup2.set_link_phase(LINK, LinkPhase::TransportOpen);
    sup2.on_rx_frame("link-2", &parse_one(&unhex(CEJU_RESET_ACK_OK_HEX)), 300);
    assert_eq!(
        sup2.receipt(&keep.command_id).unwrap().status,
        CommandStatus::Succeeded,
        "跨链路隔离"
    );
    // 重复设置相同 open/相同证据无副作用：正常帧仍能成功且 confirmation 完整。
    let (mut sup3, receipt3, _) = sent_supervisor(reset());
    sup3.set_link_phase(LINK, LinkPhase::TransportOpen);
    sup3.set_protocol_evidence(LINK, device_raw(PROBE_DEVICE));
    sup3.on_rx_frame(LINK, &parse_one(&unhex(CEJU_RESET_ACK_OK_HEX)), 300);
    let done = sup3.receipt(&receipt3.command_id).unwrap();
    assert_eq!(done.status, CommandStatus::Succeeded);
    assert_eq!(done.confirmation.as_ref().unwrap().observed_at_ms, 300);
    // Manual 到期仍按原 TX 登记时刻：失效后 tick 到 10000 转 TimedOut。
    let (mut sup4, receipt4, _) = sent_supervisor(manual(0x09));
    sup4.set_link_phase(LINK, LinkPhase::Disconnected);
    sup4.set_link_phase(LINK, LinkPhase::TransportOpen);
    sup4.tick(10_000);
    let timed = sup4.receipt(&receipt4.command_id).unwrap();
    assert_eq!(timed.status, CommandStatus::TimedOut);
    assert_eq!(timed.finished_at_ms, Some(10_000));
}
