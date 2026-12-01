//! T03 链路生命周期红批：重连退避、关闭裁决、transport_open≠在线、打开失败、端口合并、
//! TCP 客户端、CLI 模式选择。计划：donut/t00-env@159743b
//! docs/superpowers/plans/2026-10-06-grok-team-completion.md:185-192。
//! 时间相关用例只用假时钟；唯一的真实套接字用例见 `t03_tcp_client_*`（有界实时，≤3 s）。

#[path = "support/mod.rs"]
mod support;

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::Command;
use std::time::{Duration, Instant};

use ingest::links::backoff::{ReconnectBackoff, RECONNECT_DELAYS_MS};
use ingest::links::cli::{select_mode, IngestMode, LEGACY_TCP_SERVER_FLAG};
use ingest::links::driver::{LinkDriver, Transport};
use ingest::links::model::{LinkConfig, LinkPhase};
use ingest::links::ports::{assemble_ports, merge_ports, serialcomm_scope, LinkPort, PortSource};
use ingest::links::runtime::{CloseOutcome, LinkRuntime, OpenError, TransportOpener};
use ingest::links::tcp::{self, connect};
use support::{load_case, unhex, FakeClock};

/// 按脚本返回打开结果；脚本耗尽后用 `fallback`。
struct ScriptedOpener {
    script: VecDeque<Result<(), OpenError>>,
    fallback: Result<(), OpenError>,
    calls: usize,
}

impl ScriptedOpener {
    fn new(script: Vec<Result<(), OpenError>>, fallback: Result<(), OpenError>) -> Self {
        Self {
            script: script.into(),
            fallback,
            calls: 0,
        }
    }
}

impl TransportOpener for ScriptedOpener {
    fn open(&mut self, _config: &LinkConfig) -> Result<(), OpenError> {
        self.calls += 1;
        self.script
            .pop_front()
            .unwrap_or_else(|| self.fallback.clone())
    }
}

fn busy() -> OpenError {
    OpenError::Busy("Access is denied. (os error 5)".into())
}

fn config() -> LinkConfig {
    LinkConfig::serial("link-1", "COM7", "WFL25-20260705001")
}

#[test]
fn t03_backoff_delays_are_1_2_4_5_5_and_reset_after_success() {
    let mut backoff = ReconnectBackoff::new();
    let delays: Vec<u64> = (0..6).map(|_| backoff.next_delay_ms()).collect();
    assert_eq!(RECONNECT_DELAYS_MS, [1_000, 2_000, 4_000, 5_000]);
    assert_eq!(delays, vec![1_000, 2_000, 4_000, 5_000, 5_000, 5_000]);
    backoff.reset();
    assert_eq!(backoff.next_delay_ms(), 1_000, "成功后应从 1 秒重新开始");
}

/// 打开失败 5 次后成功；20 s 时传输丢失，重连从 1 s 重新退避。
#[test]
fn t03_runtime_reconnect_attempt_times_follow_backoff_fake_clock() {
    let clock = FakeClock::new("lifecycle.reconnect", 0);
    let mut opener = ScriptedOpener::new(
        vec![
            Err(busy()),
            Err(busy()),
            Err(busy()),
            Err(busy()),
            Err(busy()),
            Ok(()),
        ],
        Err(busy()),
    );
    let mut runtime = LinkRuntime::new(config(), clock.now());
    runtime.start(clock.now());
    while clock.now() <= 24_000 {
        if clock.now() == 20_000 {
            runtime.on_transport_lost("read failed", clock.now());
        }
        runtime.tick(&mut opener, clock.now());
        clock.advance(500);
    }
    assert_eq!(
        runtime.attempts(),
        &[0, 1_000, 3_000, 7_000, 12_000, 17_000, 21_000, 23_000],
        "尝试时刻应为 0 后按 1/2/4/5/5 s 退避，成功后断线从 1 s 重新开始"
    );
}

#[test]
fn t03_close_suppresses_reconnect_and_rejects_late_open_fake_clock() {
    let clock = FakeClock::new("lifecycle.close", 0);
    let mut opener = ScriptedOpener::new(vec![], Err(busy()));
    let mut runtime = LinkRuntime::new(config(), clock.now());
    runtime.start(clock.now());
    while clock.now() < 2_500 {
        runtime.tick(&mut opener, clock.now());
        clock.advance(500);
    }
    let attempts_before = runtime.attempts().to_vec();

    assert_eq!(runtime.close(clock.now()), CloseOutcome::Accepted);
    let snap = runtime.snapshot();
    assert_eq!(
        snap.phase,
        LinkPhase::Closing,
        "关闭接受后 phase 应为 closing"
    );
    assert_eq!(snap.close_accepted_at_ms, Some(2_500));
    assert!(!snap.auto_reconnect, "关闭后 auto_reconnect 应为 false");
    assert_eq!(
        snap.transport_closed_at_ms, None,
        "关闭响应里不得填未观察到的传输关闭时间"
    );
    assert_eq!(snap.resources_released_at_ms, None);

    while clock.now() < 60_000 {
        clock.advance(1_000);
        runtime.tick(&mut opener, clock.now());
    }
    assert_eq!(
        runtime.attempts(),
        attempts_before.as_slice(),
        "关闭后不得再重连"
    );
    assert_eq!(runtime.close(clock.now()), CloseOutcome::AlreadyClosing);
    assert_eq!(
        runtime.snapshot().close_accepted_at_ms,
        Some(2_500),
        "重复关闭不改 close_accepted_at"
    );

    // 关闭与打开同点裁决：先开始打开，再接受关闭，迟到的打开成功回调须被拒绝。
    let clock2 = FakeClock::new("lifecycle.late_open", 0);
    let mut late = LinkRuntime::new(config(), clock2.now());
    late.start(clock2.now());
    let generation = late.begin_open(clock2.now()).expect("应开始一次打开");
    clock2.advance(10);
    assert_eq!(late.close(clock2.now()), CloseOutcome::Accepted);
    clock2.advance(10);
    assert!(
        !late.complete_open(generation, Ok(()), clock2.now()),
        "关闭后迟到的打开回调应被拒绝"
    );
    assert_eq!(late.snapshot().phase, LinkPhase::Closing);
    assert_eq!(late.begin_open(clock2.now()), None, "关闭后不得再开始打开");
}

#[test]
fn t03_transport_open_is_not_device_online() {
    let clock = FakeClock::new("lifecycle.transport_open", 0);
    let mut opener = ScriptedOpener::new(vec![Ok(())], Ok(()));
    let mut runtime = LinkRuntime::new(config(), clock.now());
    runtime.start(clock.now());
    runtime.tick(&mut opener, clock.now());
    let snap = runtime.snapshot();
    assert_eq!(snap.phase, LinkPhase::TransportOpen);
    assert_eq!(snap.phase_changed_at_ms, Some(0));
    assert_eq!(snap.device_online, None, "端口打开不能推断设备在线");
    assert_eq!(snap.device_online_evidence, None);
    assert_eq!(snap.protocol_confirmed, None, "端口打开不能推断协议确认");
    assert_eq!(snap.protocol_evidence, None);
}

#[test]
fn t03_open_busy_or_denied_enters_fault_with_last_error() {
    for error in [busy(), OpenError::Denied("Permission denied".into())] {
        let clock = FakeClock::new("lifecycle.open_fault", 0);
        let mut opener = ScriptedOpener::new(vec![Err(error.clone())], Err(error.clone()));
        let mut runtime = LinkRuntime::new(config(), clock.now());
        runtime.start(clock.now());
        runtime.tick(&mut opener, clock.now());
        let snap = runtime.snapshot();
        assert_eq!(snap.phase, LinkPhase::Fault, "{error:?} 应进入 fault");
        assert!(
            snap.last_error
                .as_deref()
                .is_some_and(|e| e.contains(error.message())),
            "last_error 应包含系统错误文本，实际 {:?}",
            snap.last_error
        );
        assert_eq!(snap.last_error_at_ms, Some(0));
        assert_eq!(snap.device_online, None);
    }
}

#[test]
fn t03_port_list_merges_system_serialcomm_manual() {
    let system = vec![("COM3".to_string(), "USB-SERIAL CH340".to_string())];
    let serialcomm = vec!["COM3".to_string(), "COM7".to_string()];
    let manual = vec!["COM9".to_string(), "com3".to_string()];
    let ports = merge_ports(&system, &serialcomm, &manual);
    let port = |name: &str, description: &str, source, available| LinkPort {
        name: name.into(),
        description: description.into(),
        source,
        available,
    };
    assert_eq!(
        ports,
        vec![
            port("COM3", "USB-SERIAL CH340", PortSource::System, true),
            port("COM7", "", PortSource::WindowsSerialcomm, true),
            port("COM9", "", PortSource::Manual, false),
        ],
        "按名字去重（不分大小写），system > windows_serialcomm > manual，手输 available=false"
    );
}

#[test]
fn t03_port_list_manual_only_is_listed_unavailable() {
    let ports = merge_ports(&[], &[], &["/dev/ttyUSB9".to_string()]);
    assert_eq!(ports.len(), 1);
    assert_eq!(ports[0].source, PortSource::Manual);
    assert!(!ports[0].available, "手输端口 available 恒为 false");
}

/// 有界实时用例：本机回环 TCP。客户端连接设备侧监听端口，每帧完整即 ACK，不等对端关闭。
#[test]
fn t03_tcp_client_acks_each_frame_without_waiting_for_close() {
    let case = load_case("dart-v1", "dynamic_4151.split_4096_55");
    let head = unhex(case["input"]["chunks_hex"][0].as_str().unwrap());
    let tail = unhex(case["input"]["chunks_hex"][1].as_str().unwrap());
    let ack = unhex(case["output"]["frames"][0]["ack_hex"].as_str().unwrap());

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let client = ingest::links::tcp::connect(&addr, Duration::from_secs(1));
    assert!(
        client.is_ok(),
        "TCP 客户端应能连接 {addr}: {:?}",
        client.as_ref().err()
    );
    let (mut device, _) = listener.accept().unwrap();
    device
        .set_read_timeout(Some(Duration::from_millis(50)))
        .unwrap();
    let mut driver = LinkDriver::new(addr.clone(), client.unwrap());

    let deadline = Instant::now() + Duration::from_secs(3);
    let mut received = Vec::new();
    let mut now_ms = 0;
    for round in 0..2 {
        device.write_all(&head).unwrap();
        device.write_all(&tail).unwrap();
        device.flush().unwrap();
        while received.len() < ack.len() * (round + 1) && Instant::now() < deadline {
            now_ms += 10;
            driver.tick(now_ms).unwrap();
            let mut buf = [0u8; 64];
            if let Ok(n) = device.read(&mut buf) {
                received.extend_from_slice(&buf[..n]);
            }
        }
    }
    let mut expected = ack.clone();
    expected.extend_from_slice(&ack);
    assert_eq!(received, expected, "两帧各得一次 ACK，且连接保持打开");
}

/// CTO 裁决：旧 TCP 服务端只能由显式标志选择。纯参数解析，不绑定任何端口。
#[test]
fn t03_cli_legacy_tcp_server_requires_explicit_flag() {
    let args = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert_eq!(
        select_mode(&args(&[LEGACY_TCP_SERVER_FLAG])),
        IngestMode::LegacyTcpServer
    );
    assert_ne!(
        select_mode(&args(&[])),
        IngestMode::LegacyTcpServer,
        "无参数不得进入旧 TCP 服务端（18444）"
    );
    assert_eq!(select_mode(&args(&[])), IngestMode::Usage);
    assert_eq!(
        select_mode(&args(&["--serial", "COM7"])),
        IngestMode::Serial
    );
    assert_eq!(select_mode(&args(&["--help"])), IngestMode::Help);
    assert_eq!(select_mode(&args(&["--list-ports"])), IngestMode::ListPorts);
    assert_eq!(
        select_mode(&args(&["--serial", "COM7", LEGACY_TCP_SERVER_FLAG])),
        IngestMode::Rejected("参数冲突")
    );
    assert_eq!(
        select_mode(&args(&["--not-a-mode"])),
        IngestMode::Rejected("未知参数")
    );
    assert!(matches!(
        select_mode(&args(&["--serial"])),
        IngestMode::Rejected(_)
    ));
}

#[test]
fn t03_auto_reconnect_false_does_not_retry() {
    let mut cfg = config();
    cfg.auto_reconnect = false;
    let mut opener = ScriptedOpener::new(vec![], Err(busy()));
    let mut runtime = LinkRuntime::new(cfg, 0);
    runtime.start(0);
    runtime.tick(&mut opener, 0);
    runtime.tick(&mut opener, 60_000);
    assert_eq!(runtime.attempts(), &[0]);
    assert_eq!(runtime.snapshot().phase, LinkPhase::Fault);
    assert!(!runtime.snapshot().auto_reconnect);
}

#[test]
fn t03_start_and_close_do_not_bypass_close_or_repeat_open() {
    let mut runtime = LinkRuntime::new(config(), 0);
    runtime.start(0);
    runtime.start(0);
    let generation = runtime.begin_open(0).unwrap();
    runtime.start(10);
    assert_eq!(
        runtime.generation(),
        generation,
        "打开中的再次 start 不另开代次"
    );
    assert_eq!(runtime.snapshot().phase, LinkPhase::Opening);
    assert_eq!(runtime.close(20), CloseOutcome::Accepted);
    runtime.start(30);
    assert_eq!(runtime.begin_open(30), None);
    assert_eq!(runtime.snapshot().phase, LinkPhase::Closing);
    assert_eq!(runtime.attempts(), &[0]);
}

#[test]
fn t03_open_success_then_close_and_stale_generation() {
    let mut opener = ScriptedOpener::new(vec![Ok(())], Ok(()));
    let mut runtime = LinkRuntime::new(config(), 0);
    runtime.start(0);
    runtime.tick(&mut opener, 0);
    runtime.record_protocol_evidence("WFL25-20260705001", 1);
    runtime.record_device_online("", 1);
    assert_eq!(runtime.snapshot().protocol_confirmed, Some(true));
    assert_eq!(runtime.snapshot().device_online, None, "空证据不能标成在线");
    let stale = runtime.begin_open(2).unwrap();
    let current = runtime.begin_open(3).unwrap();
    assert!(
        !runtime.complete_open(stale, Ok(()), 4),
        "旧代次成功不能覆盖当前打开"
    );
    assert_eq!(runtime.snapshot().phase, LinkPhase::Opening);
    assert_eq!(
        runtime.snapshot().resources_released_at_ms,
        None,
        "旧代次成功还没有释放观察，不能填写释放时间"
    );
    let release = runtime
        .take_open_release()
        .expect("迟到成功必须把清理责任交给调用方");
    assert_eq!(release.generation(), stale);
    assert!(runtime.release_open(release, 4));
    assert_eq!(runtime.acknowledged_releases(), &[stale]);
    assert_eq!(
        runtime.snapshot().resources_released_at_ms,
        None,
        "旧代次释放不能写进当前连接"
    );
    assert!(runtime.complete_open(current, Ok(()), 5));
    assert_eq!(runtime.snapshot().phase, LinkPhase::TransportOpen);
    assert_eq!(
        runtime.snapshot().protocol_evidence,
        None,
        "新代次不得沿用上一连接的协议证据"
    );
    runtime.record_protocol_evidence("again", 6);
    assert_eq!(runtime.close(7), CloseOutcome::Accepted);
    assert_eq!(runtime.snapshot().protocol_confirmed, None);
    assert_eq!(runtime.snapshot().transport_closed_at_ms, None);
    runtime.on_transport_closed(8);
    assert_eq!(runtime.snapshot().transport_closed_at_ms, Some(8));
    runtime.on_transport_closed(9);
    assert_eq!(runtime.snapshot().transport_closed_at_ms, Some(8));
}

#[test]
fn t03_clock_rewind_and_large_jump_attempt_once() {
    let mut opener = ScriptedOpener::new(vec![], Err(busy()));
    let mut runtime = LinkRuntime::new(config(), 0);
    runtime.start(0);
    assert!(runtime.tick(&mut opener, 0));
    assert!(
        !runtime.tick(&mut opener, 0),
        "同一时刻重复 tick 不补一次尝试"
    );
    assert!(!runtime.tick(&mut opener, -1_000), "时间回退不补跑");
    assert_eq!(runtime.attempts(), &[0]);
    assert!(runtime.tick(&mut opener, 1_000_000));
    assert_eq!(runtime.attempts(), &[0, 1_000_000]);
    assert!(!runtime.tick(&mut opener, 1_000_000));
    assert_eq!(opener.calls, 2, "大跨度只执行一次到期尝试");
}

#[test]
fn t03_loss_clears_evidence_and_restarts_backoff() {
    let mut opener = ScriptedOpener::new(vec![Ok(())], Err(busy()));
    let mut runtime = LinkRuntime::new(config(), 0);
    runtime.start(0);
    runtime.tick(&mut opener, 0);
    runtime.record_protocol_evidence("confirmed", 1);
    runtime.record_device_online("heartbeat", 1);
    runtime.on_transport_lost("read failed", 2_000);
    let snap = runtime.snapshot();
    assert_eq!(snap.phase, LinkPhase::Fault);
    assert_eq!(snap.protocol_confirmed, None);
    assert_eq!(snap.protocol_evidence, None);
    assert_eq!(snap.device_online, None);
    assert_eq!(snap.last_error.as_deref(), Some("read failed"));
    assert_eq!(snap.last_error_at_ms, Some(2_000));
    runtime.tick(&mut opener, 2_000);
    runtime.tick(&mut opener, 3_000);
    assert_eq!(runtime.attempts(), &[0, 3_000]);
}

#[test]
fn t03_not_found_and_other_keep_the_real_error() {
    for error in [
        OpenError::NotFound("port missing".into()),
        OpenError::Other("driver fault".into()),
    ] {
        let mut opener = ScriptedOpener::new(vec![Err(error.clone())], Err(error.clone()));
        let mut runtime = LinkRuntime::new(config(), 5);
        runtime.start(5);
        runtime.tick(&mut opener, 5);
        let snap = runtime.snapshot();
        assert_eq!(snap.phase, LinkPhase::Fault);
        assert_eq!(snap.last_error.as_deref(), Some(error.message()));
        assert_eq!(snap.last_error_at_ms, Some(5));
        assert_eq!(snap.device_online, None);
    }
}

#[test]
fn t03_port_merge_empty_case_and_source_conflict() {
    assert!(merge_ports(&[], &[], &[]).is_empty());
    assert!(merge_ports(
        &[(" ".into(), String::new())],
        &[String::new()],
        &["  ".into()]
    )
    .is_empty());
    let ports = merge_ports(
        &[("Com3".into(), "system".into())],
        &["COM3".into(), "com7".into()],
        &["COM3".into(), "COM7".into(), "com9".into()],
    );
    assert_eq!(ports[0].name, "Com3");
    assert_eq!(ports[0].source, PortSource::System);
    assert_eq!(ports[0].description, "system");
    assert_eq!(ports[1].name, "com7");
    assert_eq!(ports[1].source, PortSource::WindowsSerialcomm);
    assert_eq!(ports[2].name, "com9");
    assert!(!ports[2].available);
    assert_eq!(ports.len(), 3);
    let degraded = assemble_ports(
        Err("枚举被拒绝"),
        Ok(&["COM4".into()]),
        &["COM4".into(), "COM8".into()],
    );
    assert_eq!(degraded.diagnostics.len(), 1);
    assert!(degraded.diagnostics[0].contains("枚举被拒绝"));
    assert_eq!(degraded.ports.len(), 2);
    assert_eq!(degraded.ports[0].source, PortSource::WindowsSerialcomm);
    assert_eq!(degraded.ports[1].source, PortSource::Manual);
    if cfg!(windows) {
        assert_eq!(serialcomm_scope(), "windows-registry-readonly");
        match ingest::links::ports::read_windows_serialcomm() {
            Ok(names) => assert!(names.iter().all(|name| !name.trim().is_empty())),
            Err(message) => assert!(!message.is_empty(), "注册表失败必须留下诊断"),
        }
    } else {
        assert_eq!(serialcomm_scope(), "unsupported-platform");
        assert!(ingest::links::ports::read_windows_serialcomm()
            .unwrap()
            .is_empty());
    }
}

#[test]
fn t03_tcp_half_sticky_eof_and_connect_failure() {
    let case = load_case("dart-v1", "dynamic_4151.split_4096_55");
    let head = unhex(case["input"]["chunks_hex"][0].as_str().unwrap());
    let tail = unhex(case["input"]["chunks_hex"][1].as_str().unwrap());
    let ack = unhex(case["output"]["frames"][0]["ack_hex"].as_str().unwrap());

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let client = connect(&addr.to_string(), Duration::from_millis(500)).unwrap();
    let (mut device, _) = listener.accept().unwrap();
    device
        .set_read_timeout(Some(Duration::from_millis(30)))
        .unwrap();
    let mut driver = LinkDriver::new(addr.to_string(), client);

    device.write_all(&head).unwrap();
    device.flush().unwrap();
    let deadline = Instant::now() + Duration::from_millis(400);
    let mut now_ms = 0;
    let mut early = Vec::new();
    while Instant::now() < deadline {
        now_ms += 10;
        driver.tick(now_ms).unwrap();
        let mut buf = [0u8; 64];
        if let Ok(n) = device.read(&mut buf) {
            early.extend_from_slice(&buf[..n]);
        }
    }
    assert!(early.is_empty(), "半帧不得 ACK，实际 {}", early.len());

    device.write_all(&tail).unwrap();
    device.write_all(&head).unwrap();
    device.write_all(&tail).unwrap();
    device.flush().unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut received = Vec::new();
    while received.len() < ack.len() * 2 && Instant::now() < deadline {
        now_ms += 10;
        driver.tick(now_ms).unwrap();
        let mut buf = [0u8; 128];
        if let Ok(n) = device.read(&mut buf) {
            received.extend_from_slice(&buf[..n]);
        }
    }
    let mut expected = ack.clone();
    expected.extend_from_slice(&ack);
    assert_eq!(received, expected, "粘包的两帧都要 ACK，且不重发");
    let stable = received.len();
    driver.tick(now_ms + 10).unwrap();
    let mut extra = [0u8; 64];
    if let Ok(n) = device.read(&mut extra) {
        received.extend_from_slice(&extra[..n]);
    }
    assert_eq!(received.len(), stable, "没有新帧时不得再写 ACK");

    drop(device);
    let mut runtime = LinkRuntime::new(config(), 0);
    runtime.start(0);
    let mut opener = ScriptedOpener::new(vec![Ok(())], Ok(()));
    runtime.tick(&mut opener, 0);
    runtime.record_protocol_evidence("live", 1);
    let mut lost = false;
    for step in 1..30 {
        if tcp::tick_client(&mut driver, &mut runtime, 100 + step).is_err() {
            lost = true;
            break;
        }
    }
    assert!(lost, "对端关闭必须表现为传输丢失，而不是一直读到空");
    assert_eq!(runtime.snapshot().phase, LinkPhase::Fault);
    assert_eq!(runtime.snapshot().protocol_confirmed, None);

    let closed = TcpListener::bind("127.0.0.1:0").unwrap();
    let closed_addr = closed.local_addr().unwrap().to_string();
    drop(closed);
    let started = Instant::now();
    let failed = connect(&closed_addr, Duration::from_millis(300));
    assert!(failed.is_err(), "没有监听端时必须连接失败");
    assert!(started.elapsed() < Duration::from_secs(2));
}

fn ingest_bin() -> std::path::PathBuf {
    let exe = std::env::current_exe().expect("测试可执行文件");
    let debug_dir = exe
        .parent()
        .and_then(|path| path.parent())
        .expect("target/debug");
    let bin = debug_dir.join("fault-platform-ingest.exe");
    assert!(
        bin.is_file(),
        "缺少 {}。lifecycle 目标没有注入 CARGO_BIN_EXE，需先编出该二进制",
        bin.display()
    );
    bin
}

#[test]
fn t03_cli_process_usage_help_and_bad_args() {
    let bin = ingest_bin();
    let usage = Command::new(&bin).output().unwrap();
    assert_ne!(usage.status.code(), Some(0), "无参数不得零退出");
    let usage_text = String::from_utf8_lossy(&usage.stderr);
    assert!(usage_text.contains("无参数不监听端口"), "{usage_text}");
    assert!(!usage_text.contains("TCP 监听"));

    let help = Command::new(&bin).arg("--help").output().unwrap();
    assert_eq!(help.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&help.stdout).contains("用法"));

    let unknown = Command::new(&bin)
        .arg("--not-a-real-flag")
        .output()
        .unwrap();
    assert_eq!(unknown.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&unknown.stderr).contains("未知参数"));

    let missing = Command::new(&bin).arg("--serial").output().unwrap();
    assert_ne!(missing.status.code(), Some(0));
    assert!(!String::from_utf8_lossy(&missing.stderr).contains("TCP 监听"));

    let listed = Command::new(&bin).arg("--list-ports").output().unwrap();
    assert_eq!(listed.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&listed.stdout).contains("ports"));
}

struct FailSecondWrite {
    inbound: Vec<u8>,
    pos: usize,
    writes: usize,
    written: Vec<u8>,
}

impl Transport for FailSecondWrite {
    fn read_available(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.pos >= self.inbound.len() {
            return Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "idle"));
        }
        let n = buf.len().min(self.inbound.len() - self.pos);
        buf[..n].copy_from_slice(&self.inbound[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }

    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.writes += 1;
        if self.writes >= 2 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "injected",
            ));
        }
        self.written.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn t03_send_fault_notifies_runtime_once_and_keeps_successful_frames() {
    let case = load_case("dart-v1", "dynamic_4151.split_4096_55");
    let mut frame = unhex(case["input"]["chunks_hex"][0].as_str().unwrap());
    frame.extend(unhex(case["input"]["chunks_hex"][1].as_str().unwrap()));
    let mut inbound = frame.clone();
    inbound.extend_from_slice(&frame);
    let transport = FailSecondWrite {
        inbound,
        pos: 0,
        writes: 0,
        written: Vec::new(),
    };
    let mut driver = LinkDriver::new("COM7", transport);
    let mut opener = ScriptedOpener::new(vec![Ok(())], Err(busy()));
    let mut runtime = LinkRuntime::new(config(), 0);
    runtime.start(0);
    runtime.tick(&mut opener, 0);
    let result = tcp::tick_client(&mut driver, &mut runtime, 10).expect("写失败仍返回已成功帧");
    assert!(
        result.iter().any(|event| event.ack_written),
        "本拍已经写出的帧必须留下"
    );
    assert!(driver.tx().is_faulted());
    assert_eq!(runtime.snapshot().phase, LinkPhase::Fault);
    let generation = runtime.generation();
    let written = driver.transport().written.len();
    assert!(written > 0, "第一帧必须已经写出");
    let again = tcp::tick_client(&mut driver, &mut runtime, 11).unwrap();
    assert!(again.iter().all(|event| !event.ack_written));
    assert_eq!(runtime.generation(), generation, "重复故障不得再推进代次");
    assert_eq!(
        driver.transport().written.len(),
        written,
        "故障后不得继续写"
    );
    assert!(
        runtime.tick(&mut opener, 1_010),
        "第一次收口排定的退避不能被推迟"
    );
    assert_eq!(runtime.attempts(), &[0, 1_010]);
}

#[test]
fn t03_late_open_release_is_explicit_and_close_reaches_disconnected() {
    let mut late = LinkRuntime::new(config(), 0);
    late.start(0);
    let generation = late.begin_open(0).unwrap();
    assert_eq!(late.close(1), CloseOutcome::Accepted);
    assert!(!late.complete_open(generation, Ok(()), 2));
    assert_eq!(late.snapshot().resources_released_at_ms, None);
    assert_eq!(late.snapshot().transport_closed_at_ms, None);
    let release = late.take_open_release().unwrap();
    assert_eq!(release.generation(), generation);
    assert!(late.release_open(release, 3));
    assert_eq!(late.snapshot().resources_released_at_ms, Some(3));
    assert_eq!(late.snapshot().phase, LinkPhase::Closing);
    let old = generation;
    late.observe_transport_closed(old, 4);
    assert_eq!(
        late.snapshot().transport_closed_at_ms,
        None,
        "旧代次不能完成当前关闭"
    );
    late.on_transport_closed(5);
    assert_eq!(late.snapshot().phase, LinkPhase::Disconnected);
    assert_eq!(late.snapshot().phase_changed_at_ms, Some(5));
    assert_eq!(late.snapshot().transport_closed_at_ms, Some(5));
    late.on_transport_closed(9);
    late.on_resources_released(9);
    assert_eq!(late.snapshot().transport_closed_at_ms, Some(5));
    assert_eq!(late.snapshot().resources_released_at_ms, Some(3));
    assert_eq!(late.close(6), CloseOutcome::AlreadyDisconnected);
    assert_eq!(late.snapshot().close_accepted_at_ms, Some(1));

    let mut opener = ScriptedOpener::new(vec![Ok(())], Ok(()));
    let mut reverse = LinkRuntime::new(config(), 0);
    reverse.start(0);
    reverse.tick(&mut opener, 0);
    reverse.on_transport_closed(1);
    assert_eq!(reverse.snapshot().transport_closed_at_ms, None);
    assert_eq!(reverse.close(2), CloseOutcome::Accepted);
    reverse.on_resources_released(3);
    assert_eq!(reverse.snapshot().phase, LinkPhase::Closing);
    assert_eq!(reverse.snapshot().transport_closed_at_ms, None);
    reverse.on_transport_closed(4);
    assert_eq!(reverse.snapshot().phase, LinkPhase::Disconnected);
    assert_eq!(reverse.snapshot().phase_changed_at_ms, Some(4));
    reverse.on_resources_released(8);
    assert_eq!(reverse.snapshot().resources_released_at_ms, Some(3));
}

struct KindRead {
    kind: std::io::ErrorKind,
}

impl Transport for KindRead {
    fn read_available(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
        Err(std::io::Error::new(self.kind, "scripted-read"))
    }

    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn t03_recovered_read_does_not_reuse_old_failure() {
    let mut opener = ScriptedOpener::new(vec![Ok(()), Ok(())], Err(busy()));
    let mut runtime = LinkRuntime::new(config(), 0);
    runtime.start(0);
    runtime.tick(&mut opener, 0);
    let mut driver = LinkDriver::new(
        "COM7",
        KindRead {
            kind: std::io::ErrorKind::BrokenPipe,
        },
    );
    assert!(tcp::tick_client(&mut driver, &mut runtime, 1).is_err());
    assert_eq!(runtime.snapshot().phase, LinkPhase::Fault);
    let history = driver
        .last_io_error()
        .expect("旧故障文字可以留下")
        .to_string();

    driver.recover_link();
    assert_eq!(driver.read_failure(), None, "恢复后当前读取故障必须清空");
    driver.transport_mut().kind = std::io::ErrorKind::TimedOut;
    assert!(runtime.tick(&mut opener, 1_001));
    assert_eq!(runtime.snapshot().phase, LinkPhase::TransportOpen);
    let idle = tcp::tick_client(&mut driver, &mut runtime, 1_002).unwrap();
    assert!(idle.is_empty());
    assert_eq!(driver.read_failure(), None);
    assert_eq!(driver.last_io_error(), Some(history.as_str()));
    assert_eq!(
        runtime.snapshot().phase,
        LinkPhase::TransportOpen,
        "暂无数据不能把旧读取故障再报成当前故障"
    );

    driver.transport_mut().kind = std::io::ErrorKind::ConnectionReset;
    assert!(tcp::tick_client(&mut driver, &mut runtime, 2_000).is_err());
    assert_eq!(runtime.snapshot().phase, LinkPhase::Fault);
    let generation = runtime.generation();
    assert!(tcp::tick_client(&mut driver, &mut runtime, 2_001).is_err());
    assert_eq!(runtime.generation(), generation, "同一新故障不得再推进代次");
    assert!(
        runtime.tick(&mut opener, 3_000),
        "重复观察不得把第一次排定的退避推迟"
    );
    assert_eq!(runtime.attempts(), &[0, 1_001, 3_000]);
}
