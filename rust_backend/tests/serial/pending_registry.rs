//! T03-R02 pending 登记表：设备/链路/类型/载荷匹配、通用参数信封（3+6k 大端 count）、
//! 已获准通道/状态收窄、真歧义保留、10 秒释放与晚到/倒退/i64 边界；每个异常应答帧
//! 恰一条可归因 warning。时间只用 support::FakeClock，打印起点与推进，不真实 sleep。
//! 控制帧一律经 protocol-core 解析（support::control_ack），不写第二套 parser。

#[path = "support/mod.rs"]
mod support;

use ingest::links::pending::{
    PendingEntry, PendingKind, PendingMatch, PendingOutcome, PendingRegistry,
    MANUAL_PENDING_TIMEOUT_MS,
};
use support::{control_ack, device_raw, param_read_ack_payload, FakeClock, PROBE_DEVICE};

const OTHER_DEVICE: &str = "DEV-PROBE-0000002";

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

/// 构造状态 0x00、大端 count=k 的合法参数信封（3+6k 字节）。
fn param_envelope(k: u16) -> Vec<u8> {
    let mut payload = vec![0x00];
    payload.extend_from_slice(&k.to_be_bytes());
    for i in 0..k {
        payload.extend_from_slice(&(i + 1).to_be_bytes());
        payload.extend_from_slice(&(u32::from(i) * 100).to_be_bytes());
    }
    assert_eq!(payload.len(), 3 + 6 * usize::from(k));
    payload
}

#[test]
fn wrong_device_not_consumed_and_warned() {
    let mut registry = PendingRegistry::new();
    registry.register(entry("cmd-m", PROBE_DEVICE, PendingKind::Manual(0x09), 0));
    let foreign = control_ack(OTHER_DEVICE, 0x55, &[0u8; 600]);
    assert_eq!(
        registry.on_control_frame("link-1", &foreign, 100),
        PendingMatch::NotMatched
    );
    assert!(registry.is_pending("cmd-m"), "错设备应答不得消费 pending");
    assert_eq!(registry.warnings().len(), 1, "应记一条设备不符 warning");
    println!("[pending] wrong_device ok");
}

#[test]
fn wrong_link_not_consumed_and_warned() {
    let mut registry = PendingRegistry::new();
    registry.register(entry("cmd-m", PROBE_DEVICE, PendingKind::Manual(0x09), 0));
    let frame = control_ack(PROBE_DEVICE, 0x55, &[0u8; 600]);
    assert_eq!(
        registry.on_control_frame("link-2", &frame, 100),
        PendingMatch::NotMatched,
        "错链路应答不得消费 pending"
    );
    assert!(registry.is_pending("cmd-m"));
    assert_eq!(registry.warnings().len(), 1, "应记一条链路不符 warning");
    println!("[pending] wrong_link ok");
}

#[test]
fn both_side_mismatch_single_warning() {
    let mut registry = PendingRegistry::new();
    registry.register(entry("cmd-m", OTHER_DEVICE, PendingKind::Manual(0x09), 0));
    let frame = control_ack(PROBE_DEVICE, 0x55, &[0u8; 600]);
    assert_eq!(
        registry.on_control_frame("link-2", &frame, 10),
        PendingMatch::NotMatched
    );
    assert_eq!(registry.warnings().len(), 1, "双侧不符仍只记一条");
    println!("[pending] both_mismatch ok");
}

#[test]
fn manual_0x55_600_consumed_succeeded() {
    let mut registry = PendingRegistry::new();
    registry.register(entry("cmd-m", PROBE_DEVICE, PendingKind::Manual(0x0A), 0));
    let frame = control_ack(PROBE_DEVICE, 0x55, &[0u8; 600]);
    assert_eq!(
        registry.on_control_frame("link-1", &frame, 120),
        consumed("cmd-m", PendingOutcome::Succeeded)
    );
    assert!(!registry.is_pending("cmd-m"));
    assert!(registry.warnings().is_empty(), "成功不得产生告警");
    println!("[pending] manual_0x55_600 ok");
}

#[test]
fn manual_0x05_10_consumed_succeeded() {
    let mut registry = PendingRegistry::new();
    registry.register(entry("cmd-m", PROBE_DEVICE, PendingKind::Manual(0x0B), 0));
    let frame = control_ack(PROBE_DEVICE, 0x05, &[0u8; 10]);
    assert_eq!(
        registry.on_control_frame("link-1", &frame, 60),
        consumed("cmd-m", PendingOutcome::Succeeded)
    );
    assert!(!registry.is_pending("cmd-m"));
    println!("[pending] manual_0x05_10 ok");
}

#[test]
fn manual_four_combinations_consumed() {
    // packet 0x55/0x05 × 载荷 10/600 四组合均消费已获准 manual。
    for (packet, len) in [(0x55u8, 10usize), (0x55, 600), (0x05, 10), (0x05, 600)] {
        let mut registry = PendingRegistry::new();
        registry.register(entry("cmd-m", PROBE_DEVICE, PendingKind::Manual(0x09), 0));
        let frame = control_ack(PROBE_DEVICE, packet, &vec![0u8; len]);
        assert_eq!(
            registry.on_control_frame("link-1", &frame, 10),
            consumed("cmd-m", PendingOutcome::Succeeded),
            "packet 0x{packet:02x} len {len} 应消费"
        );
    }
    println!("[pending] manual_combinations ok");
}

#[test]
fn manual_wrong_payload_length_warned_not_matched() {
    let mut registry = PendingRegistry::new();
    registry.register(entry("cmd-m", PROBE_DEVICE, PendingKind::Manual(0x09), 0));
    let odd = control_ack(PROBE_DEVICE, 0x05, &[0u8; 7]);
    assert_eq!(
        registry.on_control_frame("link-1", &odd, 10),
        PendingMatch::NotMatched,
        "7 字节不得匹配"
    );
    assert!(registry.is_pending("cmd-m"));
    assert_eq!(registry.warnings().len(), 1, "类型/长度错记一条");
    println!("[pending] manual_wrong_len ok");
}

#[test]
fn manual_disallowed_channel_not_consumed_and_warned() {
    // 未获准手动通道（0x35/0x05 作 pending 通道）不得被消费，只记录。
    for channel in [0x35u8, 0x05] {
        let mut registry = PendingRegistry::new();
        registry.register(entry(
            "cmd-x",
            PROBE_DEVICE,
            PendingKind::Manual(channel),
            0,
        ));
        let frame = control_ack(PROBE_DEVICE, 0x55, &[0u8; 600]);
        assert_eq!(
            registry.on_control_frame("link-1", &frame, 10),
            PendingMatch::NotMatched,
            "Manual(0x{channel:02x}) 不得消费"
        );
        assert!(registry.is_pending("cmd-x"));
        assert_eq!(registry.warnings().len(), 1, "未获准通道记一条");
    }
    println!("[pending] manual_disallowed ok");
}

#[test]
fn param_read_failure_one_byte_consumed_failed() {
    let mut registry = PendingRegistry::new();
    registry.register(entry("cmd-p", PROBE_DEVICE, PendingKind::ParamRead, 0));
    let frame = control_ack(PROBE_DEVICE, 0x05, &[0x03]);
    match registry.on_control_frame("link-1", &frame, 30) {
        PendingMatch::Consumed {
            command_id,
            outcome: PendingOutcome::Failed(_),
        } => assert_eq!(command_id, "cmd-p"),
        other => panic!("非零状态恰 1 字节应消费为失败，实际 {other:?}"),
    }
    println!("[pending] param_fail_1byte ok");
}

#[test]
fn param_read_envelope_k0_k1_k10_succeeded() {
    // 通用信封：状态 0x00 + 大端 count + 6*count 项，长度严格 3+6k；63 只是 k=10 实例。
    for k in [0u16, 1, 10] {
        let mut registry = PendingRegistry::new();
        registry.register(entry("cmd-p", PROBE_DEVICE, PendingKind::ParamRead, 0));
        let frame = control_ack(PROBE_DEVICE, 0x05, &param_envelope(k));
        assert_eq!(
            registry.on_control_frame("link-1", &frame, 40),
            consumed("cmd-p", PendingOutcome::Succeeded),
            "k={k} 合法信封应消费为成功"
        );
    }
    println!("[pending] param_envelope ok");
}

#[test]
fn param_read_invalid_envelopes_warn_and_keep_pending() {
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("空载荷", vec![]),
        ("仅状态00", vec![0x00]),
        ("非零状态多字节", vec![0x01, 0x00, 0x0A]),
        ("count0却63字节", {
            let mut p = param_read_ack_payload();
            p[1] = 0x00;
            p[2] = 0x00;
            p
        }),
        ("count10却9字节", {
            let mut p = param_envelope(1);
            p[1] = 0x00;
            p[2] = 0x0A;
            p
        }),
        ("count小端错序", {
            let mut p = param_read_ack_payload();
            p[1] = 0x0A;
            p[2] = 0x00;
            p
        }),
        ("截断", {
            let mut p = param_envelope(10);
            p.truncate(62);
            p
        }),
    ];
    for (label, payload) in cases {
        let mut registry = PendingRegistry::new();
        registry.register(entry("cmd-p", PROBE_DEVICE, PendingKind::ParamRead, 0));
        let frame = control_ack(PROBE_DEVICE, 0x05, &payload);
        assert_eq!(
            registry.on_control_frame("link-1", &frame, 10),
            PendingMatch::NotMatched,
            "{label} 不得消费"
        );
        assert!(registry.is_pending("cmd-p"), "{label} 应保持 pending");
        assert_eq!(registry.warnings().len(), 1, "{label} 恰一条记录");
    }
    println!("[pending] param_invalid ok");
}

#[test]
fn shape_crossover_not_misjudged() {
    let mut registry = PendingRegistry::new();
    registry.register(entry("m", PROBE_DEVICE, PendingKind::Manual(0x09), 0));
    registry.register(entry("p", PROBE_DEVICE, PendingKind::ParamRead, 0));
    registry.register(entry("r", PROBE_DEVICE, PendingKind::Reset, 0));
    // 63 字节参数形态：manual/reset 形态不符，param 唯一候选被消费。
    let param_shape = control_ack(PROBE_DEVICE, 0x05, &param_read_ack_payload());
    assert_eq!(
        registry.on_control_frame("link-1", &param_shape, 10),
        consumed("p", PendingOutcome::Succeeded),
        "63 字节只匹配 param 候选"
    );
    assert!(registry.is_pending("m"));
    assert!(registry.is_pending("r"));
    // manual 形态（600 字节 0x55）只消费 m。
    let manual_shape = control_ack(PROBE_DEVICE, 0x55, &[0u8; 600]);
    assert_eq!(
        registry.on_control_frame("link-1", &manual_shape, 20),
        consumed("m", PendingOutcome::Succeeded)
    );
    // reset 形态（0x01 + 0x00）只消费 r。
    let reset_shape = control_ack(PROBE_DEVICE, 0x01, &[0x00]);
    assert_eq!(
        registry.on_control_frame("link-1", &reset_shape, 30),
        consumed("r", PendingOutcome::Succeeded)
    );
    assert!(registry.is_empty());
    assert!(registry.warnings().is_empty(), "全程成功不得有告警");
    println!("[pending] crossover ok");
}

#[test]
fn reset_00_succeeded_ff_failed() {
    let mut registry = PendingRegistry::new();
    registry.register(entry("r1", PROBE_DEVICE, PendingKind::Reset, 0));
    let ok = control_ack(PROBE_DEVICE, 0x01, &[0x00]);
    assert_eq!(
        registry.on_control_frame("link-1", &ok, 10),
        consumed("r1", PendingOutcome::Succeeded)
    );
    registry.register(entry("r2", PROBE_DEVICE, PendingKind::Reset, 0));
    let ff = control_ack(PROBE_DEVICE, 0x01, &[0xFF]);
    match registry.on_control_frame("link-1", &ff, 20) {
        PendingMatch::Consumed {
            outcome: PendingOutcome::Failed(_),
            ..
        } => {}
        other => panic!("0xFF 复位应答应判失败，实际 {other:?}"),
    }
    println!("[pending] reset_shapes ok");
}

#[test]
fn reset_unknown_status_or_length_warned_not_consumed() {
    for (label, payload) in [
        ("未知状态0x01", vec![0x01u8]),
        ("未知状态0x7F", vec![0x7F]),
        ("非法长度2字节", vec![0x00, 0x01]),
    ] {
        let mut registry = PendingRegistry::new();
        registry.register(entry("r3", PROBE_DEVICE, PendingKind::Reset, 0));
        let frame = control_ack(PROBE_DEVICE, 0x01, &payload);
        assert_eq!(
            registry.on_control_frame("link-1", &frame, 30),
            PendingMatch::NotMatched,
            "{label} 不得消费"
        );
        assert!(registry.is_pending("r3"), "{label} 应保持 pending");
        assert_eq!(registry.warnings().len(), 1, "{label} 恰一条记录");
    }
    println!("[pending] reset_unknown ok");
}

#[test]
fn no_pending_and_non_consuming_kinds_warn_once_per_frame() {
    let mut registry = PendingRegistry::new();
    let frame = control_ack(PROBE_DEVICE, 0x55, &[0u8; 600]);
    assert_eq!(
        registry.on_control_frame("link-1", &frame, 10),
        PendingMatch::NotMatched,
        "无 pending 不消费"
    );
    assert_eq!(registry.warnings().len(), 1, "无 pending 记一条");

    registry.register(entry("d", PROBE_DEVICE, PendingKind::DebugFrame, 0));
    registry.register(entry("s", PROBE_DEVICE, PendingKind::ParamSet, 0));
    for (i, packet) in [0x55u8, 0x05, 0x01].iter().enumerate() {
        let shape = control_ack(PROBE_DEVICE, *packet, &[0u8; 600]);
        assert_eq!(
            registry.on_control_frame("link-1", &shape, 20),
            PendingMatch::NotMatched,
            "DebugFrame/ParamSet 不吞任何应答形态"
        );
        assert_eq!(registry.warnings().len(), 2 + i, "每异常帧恰一条");
    }
    assert!(registry.is_pending("d") && registry.is_pending("s"));

    // 非控制应答帧型也记一条且不消费。
    let mut raw = control_ack(PROBE_DEVICE, 0x55, &[0u8; 600]);
    raw.frame_type = 0x01;
    assert_eq!(
        registry.on_control_frame("link-1", &raw, 30),
        PendingMatch::NotMatched
    );
    assert_eq!(registry.warnings().len(), 5, "错 frame_type 记一条");
    println!("[pending] no_pending_kinds ok");
}

#[test]
fn success_no_spurious_warning_with_unrelated_entries() {
    let mut registry = PendingRegistry::new();
    registry.register(entry("d", PROBE_DEVICE, PendingKind::DebugFrame, 0));
    registry.register(entry("cmd-m", PROBE_DEVICE, PendingKind::Manual(0x09), 0));
    let frame = control_ack(PROBE_DEVICE, 0x55, &[0u8; 600]);
    assert_eq!(
        registry.on_control_frame("link-1", &frame, 10),
        consumed("cmd-m", PendingOutcome::Succeeded)
    );
    assert!(
        registry.warnings().is_empty(),
        "合法唯一成功候选不因无关 entry 发假告警"
    );
    println!("[pending] no_spurious ok");
}

#[test]
fn true_ambiguity_preserves_both_candidates() {
    let mut registry = PendingRegistry::new();
    registry.register(entry("m1", PROBE_DEVICE, PendingKind::Manual(0x09), 0));
    registry.register(entry("m2", PROBE_DEVICE, PendingKind::Manual(0x0A), 0));
    let frame = control_ack(PROBE_DEVICE, 0x55, &[0u8; 600]);
    assert_eq!(
        registry.on_control_frame("link-1", &frame, 10),
        PendingMatch::Ambiguous,
        "两条 manual 都匹配时判歧义"
    );
    assert!(
        registry.is_pending("m1") && registry.is_pending("m2"),
        "候选完整保留"
    );
    assert_eq!(registry.warnings().len(), 1, "一条歧义告警");
    // 唯一候选时正常消费。
    assert!(registry.remove("m1"));
    assert_eq!(
        registry.on_control_frame("link-1", &frame, 20),
        consumed("m2", PendingOutcome::Succeeded)
    );
    assert!(registry.is_empty());
    println!("[pending] ambiguity ok");
}

#[test]
fn expired_candidate_not_part_of_ambiguity() {
    let clock = FakeClock::new("pending.expired_ambiguity", 0);
    let mut registry = PendingRegistry::new();
    registry.register(entry(
        "m-old",
        PROBE_DEVICE,
        PendingKind::Manual(0x09),
        clock.now(),
    ));
    clock.set(10_000);
    registry.register(entry(
        "m-new",
        PROBE_DEVICE,
        PendingKind::Manual(0x0A),
        clock.now(),
    ));
    clock.set(10_500);
    // m-old 已超 10 s（即使未显式 expire）不得参与歧义。
    let frame = control_ack(PROBE_DEVICE, 0x55, &[0u8; 600]);
    assert_eq!(
        registry.on_control_frame("link-1", &frame, clock.now()),
        consumed("m-new", PendingOutcome::Succeeded)
    );
    assert!(registry.is_pending("m-old"), "过期候选留待 expire 清理");
    println!("[pending] expired_not_ambiguous ok");
}

#[test]
fn late_expired_response_warned_and_entry_kept() {
    let clock = FakeClock::new("pending.late", 0);
    let mut registry = PendingRegistry::new();
    registry.register(entry(
        "cmd-m",
        PROBE_DEVICE,
        PendingKind::Manual(0x09),
        clock.now(),
    ));
    clock.set(10_500);
    let late = control_ack(PROBE_DEVICE, 0x55, &[0u8; 600]);
    assert_eq!(
        registry.on_control_frame("link-1", &late, clock.now()),
        PendingMatch::NotMatched,
        "晚到过期候选只记录不消费"
    );
    assert!(
        registry.is_pending("cmd-m"),
        "不得偷偷删除导致 expire 事件丢失"
    );
    assert_eq!(registry.warnings().len(), 1, "晚到记一条");
    // 显式 expire 仍返回一次事件。
    assert_eq!(registry.expire(clock.now()).len(), 1);
    assert!(registry.expire(clock.now()).is_empty());
    println!("[pending] late_warned ok");
}

#[test]
fn expire_once_late_response_and_boundaries() {
    let clock = FakeClock::new("pending.expire", 1_000);
    let mut registry = PendingRegistry::new();
    registry.register(entry(
        "cmd-m",
        PROBE_DEVICE,
        PendingKind::Manual(0x09),
        clock.now(),
    ));
    clock.set(1_000 + MANUAL_PENDING_TIMEOUT_MS - 1);
    assert!(registry.expire(clock.now()).is_empty(), "9999ms 不得释放");
    assert!(registry.is_pending("cmd-m"));
    clock.set(1_000 + MANUAL_PENDING_TIMEOUT_MS);
    let expired = registry.expire(clock.now());
    assert_eq!(expired.len(), 1, "10000ms 释放一次");
    assert_eq!(expired[0].command_id, "cmd-m");
    assert_eq!(expired[0].expired_at_ms, clock.now());
    assert!(
        registry.expire(clock.now()).is_empty(),
        "重复 expire 不得重复上报"
    );
    // 晚到应答：无 pending，只记录不消费。
    let late = control_ack(PROBE_DEVICE, 0x55, &[0u8; 600]);
    assert_eq!(
        registry.on_control_frame("link-1", &late, clock.now() + 500),
        PendingMatch::NotMatched
    );
    assert_eq!(registry.warnings().len(), 1, "无 pending 晚到记一条");
    assert!(!registry.is_pending("cmd-m"));

    // 倒退时钟：now 早于注册时刻不得释放。
    let mut registry = PendingRegistry::new();
    registry.register(entry(
        "back",
        PROBE_DEVICE,
        PendingKind::Manual(0x09),
        10_000,
    ));
    assert!(registry.expire(5_000).is_empty(), "倒退时钟不释放");
    assert!(registry.is_pending("back"));

    // i64 边界：saturating 年龄计算不 panic、不误判。
    let mut registry = PendingRegistry::new();
    registry.register(entry(
        "min",
        PROBE_DEVICE,
        PendingKind::Manual(0x09),
        i64::MIN,
    ));
    assert_eq!(
        registry.expire(i64::MAX).len(),
        1,
        "i64::MIN 注册在 i64::MAX 到期"
    );
    let mut registry = PendingRegistry::new();
    registry.register(entry(
        "max",
        PROBE_DEVICE,
        PendingKind::Manual(0x09),
        i64::MAX,
    ));
    assert!(
        registry.expire(i64::MIN).is_empty(),
        "i64::MAX 注册在 i64::MIN 不到期"
    );
    println!("[pending] expire_boundaries ok");
}

#[test]
fn non_manual_kinds_never_expire() {
    let clock = FakeClock::new("pending.non_manual", 0);
    let mut registry = PendingRegistry::new();
    registry.register(entry(
        "p",
        PROBE_DEVICE,
        PendingKind::ParamRead,
        clock.now(),
    ));
    registry.register(entry("r", PROBE_DEVICE, PendingKind::Reset, clock.now()));
    registry.register(entry(
        "d",
        PROBE_DEVICE,
        PendingKind::DebugFrame,
        clock.now(),
    ));
    registry.register(entry("s", PROBE_DEVICE, PendingKind::ParamSet, clock.now()));
    clock.set(i64::MAX);
    assert!(
        registry.expire(clock.now()).is_empty(),
        "非 manual 不自动超时（C29 暂定口径）"
    );
    assert_eq!(registry.len(), 4);
    println!("[pending] non_manual_no_expire ok");
}

#[test]
fn repeat_response_after_consumed_not_consumed_twice() {
    let mut registry = PendingRegistry::new();
    registry.register(entry("cmd-m", PROBE_DEVICE, PendingKind::Manual(0x09), 0));
    let frame = control_ack(PROBE_DEVICE, 0x55, &[0u8; 600]);
    assert_eq!(
        registry.on_control_frame("link-1", &frame, 10),
        consumed("cmd-m", PendingOutcome::Succeeded)
    );
    assert_eq!(
        registry.on_control_frame("link-1", &frame, 20),
        PendingMatch::NotMatched,
        "消费后重复应答不得二次消费"
    );
    assert_eq!(registry.warnings().len(), 1, "重复应答记一条");
    println!("[pending] no_double_consume ok");
}

#[test]
fn pending_registry_is_send_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<PendingRegistry>();
    println!("[pending] send_sync ok");
}
