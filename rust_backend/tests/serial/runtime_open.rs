//! 运行时多链路管理：create/open/close/重开、打开任务回收、多链路隔离与设备级准入。
//! 假传输与假打开器，不打开串口或套接字。

#[path = "support/mod.rs"]
mod support;

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::io;
use std::pin::pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex};
use std::task::{Context, Poll, Wake, Waker};
use std::thread::{self, ThreadId};
use std::time::{Duration, Instant};

use ingest::links::driver::Transport;
use ingest::links::handle::{service_channel, SERVICE_QUEUE_CAP};
use ingest::links::manager::{
    endpoint_key, LinkManager, LinkNote, ManagedTransport, OpenOutcome, Opener, MAX_LINKS,
};
use ingest::links::model::{
    link_error_code, CommandStatus, DeviceCommand, LinkConfig, LinkPhase, ReconnectState,
    SubmitRequest,
};
use ingest::links::runtime::{CloseOutcome, LinkRuntime};
use ingest::links::service::LinkSupervisor;
use ingest::links::supervisor::SubmitError;
use support::{device_hex, load_case, unhex, PROBE_DEVICE};

const OTHER_DEVICE: &str = "DEV-PROBE-0000002";

#[derive(Clone, Default)]
struct PipeSide {
    inbound: Arc<Mutex<VecDeque<u8>>>,
    written: Arc<Mutex<Vec<u8>>>,
    read_error: Arc<Mutex<Option<io::ErrorKind>>>,
    dropped_on: Arc<Mutex<Option<ThreadId>>>,
}

impl PipeSide {
    fn push(&self, bytes: &[u8]) {
        self.inbound.lock().unwrap().extend(bytes.iter().copied());
    }

    fn written(&self) -> Vec<u8> {
        self.written.lock().unwrap().clone()
    }
}

struct Pipe(PipeSide);

impl Transport for Pipe {
    fn read_available(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if let Some(kind) = self.0.read_error.lock().unwrap().take() {
            return Err(io::Error::new(kind, "pipe"));
        }
        let mut inbound = self.0.inbound.lock().unwrap();
        if inbound.is_empty() {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "idle"));
        }
        let n = buf.len().min(inbound.len());
        for slot in buf.iter_mut().take(n) {
            *slot = inbound.pop_front().unwrap();
        }
        Ok(n)
    }

    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.written.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl ManagedTransport for Pipe {}

impl Drop for Pipe {
    fn drop(&mut self) {
        *self.0.dropped_on.lock().unwrap() = Some(thread::current().id());
    }
}

#[derive(Default)]
struct Gate {
    open: Mutex<bool>,
    cv: Condvar,
}

impl Gate {
    fn release(&self) {
        *self.open.lock().unwrap() = true;
        self.cv.notify_all();
    }

    fn wait(&self) {
        let mut open = self.open.lock().unwrap();
        while !*open {
            open = self.cv.wait(open).unwrap();
        }
    }
}

#[derive(Clone)]
enum Step {
    Succeed,
    Fail(&'static str),
    GatedSucceed(Arc<Gate>),
}

#[derive(Clone, Default)]
struct FakeOpener {
    steps: Arc<Mutex<HashMap<String, VecDeque<Step>>>>,
    opened: Arc<Mutex<Vec<(String, PipeSide)>>>,
    calls: Arc<AtomicUsize>,
}

impl FakeOpener {
    fn plan(&self, endpoint: &str, step: Step) {
        self.steps
            .lock()
            .unwrap()
            .entry(endpoint.to_string())
            .or_default()
            .push_back(step);
    }

    fn sides(&self, endpoint: &str) -> Vec<PipeSide> {
        self.opened
            .lock()
            .unwrap()
            .iter()
            .filter(|(name, _)| name == endpoint)
            .map(|(_, side)| side.clone())
            .collect()
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl Opener<Pipe> for FakeOpener {
    fn open(&self, config: &LinkConfig) -> io::Result<Pipe> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let step = self
            .steps
            .lock()
            .unwrap()
            .get_mut(&config.endpoint)
            .and_then(VecDeque::pop_front)
            .unwrap_or(Step::Succeed);
        match step {
            Step::Fail(message) => return Err(io::Error::other(message)),
            Step::GatedSucceed(gate) => gate.wait(),
            Step::Succeed => {}
        }
        let side = PipeSide::default();
        self.opened
            .lock()
            .unwrap()
            .push((config.endpoint.clone(), side.clone()));
        Ok(Pipe(side))
    }
}

type Manager = LinkManager<Pipe, FakeOpener>;

fn tcp(endpoint: &str, device: &str) -> LinkConfig {
    LinkConfig::tcp("", endpoint, device)
}

fn heartbeat(device: &str) -> Vec<u8> {
    protocol_core::build_frame(device, protocol_core::FRAME_WORK_STATUS, protocol_core::WS_HEARTBEAT, &[]).unwrap()
}

fn manual_ack(device: &str) -> Vec<u8> {
    protocol_core::build_frame(device, protocol_core::FRAME_CONTROL_ACK, 0x55, &[0u8; 600]).unwrap()
}

fn manual(device: &str) -> DeviceCommand {
    DeviceCommand::Manual {
        device_id: device.into(),
        protocol_device_id_hex: device_hex(device),
        packet_type: 0x0B,
    }
}

fn request(link_id: &str, key: &str, device: &str) -> SubmitRequest {
    SubmitRequest {
        link_id: link_id.into(),
        principal: "tester".into(),
        idempotency_key: key.into(),
        command: manual(device),
    }
}

fn phase(manager: &Manager, link_id: &str) -> LinkPhase {
    manager.link(link_id).unwrap().snapshot.phase
}

/// 推进到条件成立。打开任务在真实线程上返回，所以用有界的真实等待，时钟由测试给出。
fn turn_until(manager: &mut Manager, now: &mut i64, what: &str, mut done: impl FnMut(&Manager) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let _ = manager.turn(*now);
        if done(manager) {
            return;
        }
        assert!(Instant::now() < deadline, "等待超时：{what}");
        *now += 1;
        thread::sleep(Duration::from_millis(2));
    }
}

fn open_to_transport(manager: &mut Manager, now: &mut i64, link_id: &str) {
    let (_, outcome) = manager.open(link_id, *now).unwrap();
    assert_eq!(outcome, OpenOutcome::Accepted);
    turn_until(manager, now, "transport_open", |m| phase(m, link_id) == LinkPhase::TransportOpen);
}

fn bind_evidence(manager: &mut Manager, now: &mut i64, opener: &FakeOpener, endpoint: &str, link_id: &str, device: &str) {
    opener.sides(endpoint).last().unwrap().push(&heartbeat(device));
    turn_until(manager, now, "证据绑定", |m| m.link(link_id).unwrap().observed_device_raw_hex.is_some());
}

#[test]
fn create_只登记配置不调用打开器() {
    let opener = FakeOpener::default();
    let mut manager = Manager::new(opener.clone());
    let snapshot = manager.create(tcp("127.0.0.1:5000", PROBE_DEVICE), 7).unwrap();
    assert_eq!(snapshot.phase, LinkPhase::Configured);
    assert_eq!(snapshot.reconnect, None);
    assert_eq!(snapshot.configured_at_ms, 7);
    assert!(uuid::Uuid::parse_str(&snapshot.link_id).is_ok(), "{}", snapshot.link_id);
    for now in 8..40 {
        let _ = manager.turn(now);
    }
    thread::sleep(Duration::from_millis(20));
    assert_eq!(opener.calls(), 0, "create 不得触发打开");
    assert_eq!(phase(&manager, &snapshot.link_id), LinkPhase::Configured);
}

#[test]
fn 同端点按规范化判重且关闭后仍然重复() {
    let mut manager = Manager::new(FakeOpener::default());
    manager.create(LinkConfig::serial("", "COM9", PROBE_DEVICE), 0).unwrap();
    let dup = manager
        .create(LinkConfig::serial("", r"\\.\COM9", OTHER_DEVICE), 0)
        .unwrap_err();
    assert_eq!(dup.code, link_error_code::DUPLICATE_ENDPOINT);
    if cfg!(windows) {
        let lower = manager.create(LinkConfig::serial("", "com9", OTHER_DEVICE), 0).unwrap_err();
        assert_eq!(lower.code, link_error_code::DUPLICATE_ENDPOINT);
    }
    let first = manager.create(tcp("LOCALHOST:5000", PROBE_DEVICE), 0).unwrap();
    let dup_tcp = manager.create(tcp("localhost:5000", OTHER_DEVICE), 0).unwrap_err();
    assert_eq!(dup_tcp.code, link_error_code::DUPLICATE_ENDPOINT);
    let (closing, outcome) = manager.close(&first.link_id, 1).unwrap();
    assert_eq!(outcome, CloseOutcome::Accepted);
    assert_eq!(closing.phase, LinkPhase::Closing);
    assert_eq!(phase(&manager, &first.link_id), LinkPhase::Disconnected);
    let after_close = manager.create(tcp("localhost:5000", OTHER_DEVICE), 2).unwrap_err();
    assert_eq!(after_close.code, link_error_code::DUPLICATE_ENDPOINT);
    assert_eq!(
        endpoint_key(&tcp("LOCALHOST:5000", PROBE_DEVICE)).unwrap(),
        endpoint_key(&tcp("localhost:5000", PROBE_DEVICE)).unwrap()
    );
}

#[test]
fn 非法配置被拒绝() {
    let mut manager = Manager::new(FakeOpener::default());
    let mut bad_baud = LinkConfig::serial("", "COM3", PROBE_DEVICE);
    bad_baud.baud_rate = 12345;
    assert_eq!(manager.create(bad_baud, 0).unwrap_err().code, link_error_code::INVALID_CONFIG);
    assert_eq!(manager.create(tcp("no-port", PROBE_DEVICE), 0).unwrap_err().code, link_error_code::INVALID_CONFIG);
    assert_eq!(manager.create(tcp("h:0", PROBE_DEVICE), 0).unwrap_err().code, link_error_code::INVALID_CONFIG);
    assert_eq!(manager.create(tcp("h:5000", ""), 0).unwrap_err().code, link_error_code::INVALID_CONFIG);
    assert!(manager.links().is_empty());
}

#[test]
fn 链路数达到上限后拒绝创建() {
    let mut manager = Manager::new(FakeOpener::default());
    for index in 0..MAX_LINKS {
        manager.create(tcp(&format!("127.0.0.1:{}", 6000 + index), PROBE_DEVICE), 0).unwrap();
    }
    let error = manager.create(tcp("127.0.0.1:7000", PROBE_DEVICE), 0).unwrap_err();
    assert_eq!(error.code, link_error_code::LINK_CAPACITY_EXHAUSTED);
    assert_eq!(manager.links().len(), MAX_LINKS);
}

#[test]
fn open_逐状态裁决且关闭未完成时拒绝重开() {
    let opener = FakeOpener::default();
    let mut manager = Manager::new(opener.clone());
    let mut now = 0;
    assert_eq!(manager.open("missing", now).unwrap_err().code, link_error_code::LINK_NOT_FOUND);

    let id = manager.create(tcp("127.0.0.1:5001", PROBE_DEVICE), now).unwrap().link_id;
    let gate = Arc::new(Gate::default());
    opener.plan("127.0.0.1:5001", Step::GatedSucceed(Arc::clone(&gate)));
    let (accepted, outcome) = manager.open(&id, now).unwrap();
    assert_eq!(outcome, OpenOutcome::Accepted);
    assert_eq!(accepted.phase, LinkPhase::Configured);
    assert_eq!(accepted.reconnect, Some(ReconnectState::Scheduled));
    let (_, again) = manager.open(&id, now).unwrap();
    assert_eq!(again, OpenOutcome::AlreadyOpen, "已排定未开始也不重复受理");
    turn_until(&mut manager, &mut now, "opening", |m| phase(m, &id) == LinkPhase::Opening && m.open_tasks() == 1);
    let before = manager.runtime(&id).unwrap().next_attempt_at_ms();
    let (_, opening) = manager.open(&id, now).unwrap();
    assert_eq!(opening, OpenOutcome::AlreadyOpen);
    assert_eq!(manager.runtime(&id).unwrap().next_attempt_at_ms(), before);

    let (closing, close) = manager.close(&id, now).unwrap();
    assert_eq!(close, CloseOutcome::Accepted);
    assert_eq!(closing.phase, LinkPhase::Closing);
    for _ in 0..5 {
        let _ = manager.turn(now);
        now += 1;
    }
    assert_eq!(phase(&manager, &id), LinkPhase::Closing, "打开任务未返回时不能写成已断开");
    let snapshot = manager.link(&id).unwrap().snapshot;
    assert_eq!(snapshot.transport_closed_at_ms, None);
    assert_eq!(snapshot.resources_released_at_ms, None);
    assert_eq!(manager.open(&id, now).unwrap_err().code, link_error_code::LINK_CLOSING);
    let (_, repeat) = manager.close(&id, now).unwrap();
    assert_eq!(repeat, CloseOutcome::AlreadyClosing);

    gate.release();
    turn_until(&mut manager, &mut now, "回收后断开", |m| phase(m, &id) == LinkPhase::Disconnected);
    assert_eq!(manager.open_tasks(), 0);
    let (_, reopened) = manager.open(&id, now).unwrap();
    assert_eq!(reopened, OpenOutcome::Accepted);
    turn_until(&mut manager, &mut now, "重开后传输打开", |m| phase(m, &id) == LinkPhase::TransportOpen);
    let (_, open_again) = manager.open(&id, now).unwrap();
    assert_eq!(open_again, OpenOutcome::AlreadyOpen);
}

#[test]
fn 退避中的故障不被_open_改写计时() {
    let opener = FakeOpener::default();
    let mut manager = Manager::new(opener.clone());
    let mut now = 100;
    let id = manager.create(tcp("127.0.0.1:5002", PROBE_DEVICE), now).unwrap().link_id;
    opener.plan("127.0.0.1:5002", Step::Fail("refused"));
    manager.open(&id, now).unwrap();
    turn_until(&mut manager, &mut now, "fault", |m| phase(m, &id) == LinkPhase::Fault);
    let runtime = manager.runtime(&id).unwrap();
    assert_eq!(runtime.snapshot().reconnect, Some(ReconnectState::BackingOff));
    let due = runtime.next_attempt_at_ms();
    assert!(due.is_some());
    let (_, outcome) = manager.open(&id, now).unwrap();
    assert_eq!(outcome, OpenOutcome::AlreadyOpen);
    assert_eq!(manager.runtime(&id).unwrap().next_attempt_at_ms(), due);
    assert!(manager
        .take_notes()
        .iter()
        .any(|note| matches!(note, LinkNote::OpenFailed { error, .. } if error.contains("refused"))));
}

#[test]
fn 一条链路打开阻塞时另一条照常读取并写出_ack() {
    let opener = FakeOpener::default();
    let mut manager = Manager::new(opener.clone());
    let mut now = 0;
    let slow = manager.create(tcp("127.0.0.1:5101", PROBE_DEVICE), now).unwrap().link_id;
    let fast = manager.create(tcp("127.0.0.1:5102", OTHER_DEVICE), now).unwrap().link_id;
    let gate = Arc::new(Gate::default());
    opener.plan("127.0.0.1:5101", Step::GatedSucceed(Arc::clone(&gate)));
    manager.open(&slow, now).unwrap();
    open_to_transport(&mut manager, &mut now, &fast);
    assert_eq!(phase(&manager, &slow), LinkPhase::Opening);

    let case = load_case("dart-v1", "dynamic_4151.split_4096_55");
    let head = unhex(case["input"]["chunks_hex"][0].as_str().unwrap());
    let tail = unhex(case["input"]["chunks_hex"][1].as_str().unwrap());
    let ack = unhex(case["output"]["frames"][0]["ack_hex"].as_str().unwrap());
    let side = opener.sides("127.0.0.1:5102").pop().unwrap();
    side.push(&head);
    side.push(&tail);
    turn_until(&mut manager, &mut now, "快链路 ACK", |_| side.written().windows(ack.len()).any(|w| w == ack.as_slice()));
    assert_eq!(phase(&manager, &slow), LinkPhase::Opening, "慢链路仍在打开");
    gate.release();
    turn_until(&mut manager, &mut now, "慢链路打开", |m| phase(m, &slow) == LinkPhase::TransportOpen);
}

#[test]
fn 关闭期间迟到的成功在所有者线程释放且不回到传输打开() {
    let opener = FakeOpener::default();
    let mut manager = Manager::new(opener.clone());
    let mut now = 0;
    let id = manager.create(tcp("127.0.0.1:5201", PROBE_DEVICE), now).unwrap().link_id;
    let gate = Arc::new(Gate::default());
    opener.plan("127.0.0.1:5201", Step::GatedSucceed(Arc::clone(&gate)));
    manager.open(&id, now).unwrap();
    turn_until(&mut manager, &mut now, "opening", |m| m.open_tasks() == 1);
    let generation = manager.runtime(&id).unwrap().opening_generation().unwrap();
    manager.close(&id, now).unwrap();
    gate.release();
    turn_until(&mut manager, &mut now, "断开", |m| phase(m, &id) == LinkPhase::Disconnected);
    let side = opener.sides("127.0.0.1:5201").pop().unwrap();
    assert_eq!(*side.dropped_on.lock().unwrap(), Some(thread::current().id()), "迟到传输应在所有者线程丢弃");
    let runtime = manager.runtime(&id).unwrap();
    assert!(runtime.acknowledged_releases().contains(&generation));
    let snapshot = runtime.snapshot();
    assert!(snapshot.transport_closed_at_ms.is_some());
    assert!(snapshot.resources_released_at_ms.is_some());
    assert!(manager
        .take_notes()
        .iter()
        .any(|note| matches!(note, LinkNote::StaleOpen { succeeded: true, .. })));
    for _ in 0..10 {
        let _ = manager.turn(now);
        now += 1;
    }
    assert_eq!(phase(&manager, &id), LinkPhase::Disconnected);
    assert!(side.written().is_empty(), "迟到传输上不能写任何字节");
}

#[test]
fn 重开清空关闭时间_保留配置时间_退避从一秒重新开始_并只用新传输() {
    let opener = FakeOpener::default();
    let mut manager = Manager::new(opener.clone());
    let mut now = 10;
    let id = manager.create(tcp("127.0.0.1:5301", PROBE_DEVICE), now).unwrap().link_id;
    open_to_transport(&mut manager, &mut now, &id);
    let old_generation = manager.link(&id).unwrap().generation;
    manager.close(&id, now).unwrap();
    let closed = manager.link(&id).unwrap().snapshot;
    assert!(closed.close_accepted_at_ms.is_some());
    assert!(closed.transport_closed_at_ms.is_some());
    assert!(closed.resources_released_at_ms.is_some());
    let (_, repeat) = manager.close(&id, now + 5).unwrap();
    assert_eq!(repeat, CloseOutcome::AlreadyDisconnected);
    assert_eq!(manager.link(&id).unwrap().snapshot.close_accepted_at_ms, closed.close_accepted_at_ms);

    opener.plan("127.0.0.1:5301", Step::Fail("first retry fails"));
    now += 100;
    let (snapshot, outcome) = manager.open(&id, now).unwrap();
    assert_eq!(outcome, OpenOutcome::Accepted);
    assert_eq!(snapshot.configured_at_ms, 10);
    assert_eq!(snapshot.close_accepted_at_ms, None);
    assert_eq!(snapshot.transport_closed_at_ms, None);
    assert_eq!(snapshot.resources_released_at_ms, None);
    assert!(snapshot.auto_reconnect);
    assert!(manager.link(&id).unwrap().generation > old_generation);
    turn_until(&mut manager, &mut now, "首次重试失败", |m| phase(m, &id) == LinkPhase::Fault);
    let runtime = manager.runtime(&id).unwrap();
    let failed_at = runtime.snapshot().last_error_at_ms.unwrap();
    assert_eq!(runtime.next_attempt_at_ms(), Some(failed_at + 1000), "退避从 1000ms 重新开始");

    now = failed_at + 1000;
    turn_until(&mut manager, &mut now, "退避后打开", |m| phase(m, &id) == LinkPhase::TransportOpen);
    let sides = opener.sides("127.0.0.1:5301");
    assert_eq!(sides.len(), 2);
    let ack_before_old = sides[0].written().len();
    let case = load_case("dart-v1", "dynamic_4151.split_4096_55");
    let ack = unhex(case["output"]["frames"][0]["ack_hex"].as_str().unwrap());
    sides[1].push(&unhex(case["input"]["chunks_hex"][0].as_str().unwrap()));
    sides[1].push(&unhex(case["input"]["chunks_hex"][1].as_str().unwrap()));
    turn_until(&mut manager, &mut now, "新传输 ACK", |_| sides[1].written().windows(ack.len()).any(|w| w == ack.as_slice()));
    assert_eq!(sides[0].written().len(), ack_before_old, "旧传输不能再写");
}

#[test]
fn 已断开时关闭也关掉自动重连且不改关闭时间() {
    let mut runtime = LinkRuntime::new(LinkConfig::tcp("x", "127.0.0.1:1", PROBE_DEVICE), 0);
    runtime.start(0);
    assert_eq!(runtime.close(5), CloseOutcome::Accepted);
    runtime.on_transport_closed(6);
    runtime.on_resources_released(7);
    assert_eq!(runtime.snapshot().phase, LinkPhase::Disconnected);
    assert_eq!(runtime.close(9), CloseOutcome::AlreadyDisconnected);
    let snapshot = runtime.snapshot();
    assert!(!snapshot.auto_reconnect);
    assert_eq!(snapshot.reconnect, None);
    assert_eq!(runtime.next_attempt_at_ms(), None);
    assert_eq!(snapshot.close_accepted_at_ms, Some(5));
    assert!(runtime.reopen(10).is_ok());
    assert!(runtime.snapshot().auto_reconnect, "重开恢复配置的自动重连");
    assert!(runtime.reopen(11).is_err(), "只有 disconnected 可以重开");
}

#[test]
fn 关闭返回接受瞬间的快照_下一次读取才是断开() {
    let opener = FakeOpener::default();
    let mut manager = Manager::new(opener.clone());
    let mut now = 0;
    let id = manager.create(tcp("127.0.0.1:5401", PROBE_DEVICE), now).unwrap().link_id;
    open_to_transport(&mut manager, &mut now, &id);
    let (snapshot, outcome) = manager.close(&id, now).unwrap();
    assert_eq!(outcome, CloseOutcome::Accepted);
    assert_eq!(snapshot.phase, LinkPhase::Closing);
    assert_eq!(snapshot.transport_closed_at_ms, None);
    assert_eq!(snapshot.resources_released_at_ms, None);
    assert!(!snapshot.auto_reconnect);
    let view = manager.link(&id).unwrap();
    assert_eq!(view.snapshot.phase, LinkPhase::Disconnected);
    assert_eq!(view.close_outcome, Some(CloseOutcome::Accepted));
    let calls = opener.calls();
    for _ in 0..20 {
        let _ = manager.turn(now);
        now += 1000;
    }
    thread::sleep(Duration::from_millis(20));
    assert_eq!(opener.calls(), calls, "关闭后不再打开");
}

#[test]
fn 两条链路收发和故障互不影响() {
    let opener = FakeOpener::default();
    let mut manager = Manager::new(opener.clone());
    let mut now = 0;
    let a = manager.create(tcp("127.0.0.1:5501", PROBE_DEVICE), now).unwrap().link_id;
    let b = manager.create(tcp("127.0.0.1:5502", OTHER_DEVICE), now).unwrap().link_id;
    open_to_transport(&mut manager, &mut now, &a);
    open_to_transport(&mut manager, &mut now, &b);
    bind_evidence(&mut manager, &mut now, &opener, "127.0.0.1:5502", &b, OTHER_DEVICE);
    let (receipt_b, _) = manager.submit(request(&b, "kb", OTHER_DEVICE), now).unwrap();
    let side_a = opener.sides("127.0.0.1:5501").pop().unwrap();
    let side_b = opener.sides("127.0.0.1:5502").pop().unwrap();
    turn_until(&mut manager, &mut now, "B 命令写出", |m| {
        m.receipt(&receipt_b.command_id).unwrap().status == CommandStatus::Sent
    });
    let b_written = side_b.written().len();

    let case = load_case("dart-v1", "dynamic_4151.split_4096_55");
    let ack = unhex(case["output"]["frames"][0]["ack_hex"].as_str().unwrap());
    side_a.push(&unhex(case["input"]["chunks_hex"][0].as_str().unwrap()));
    side_a.push(&unhex(case["input"]["chunks_hex"][1].as_str().unwrap()));
    turn_until(&mut manager, &mut now, "A ACK", |_| side_a.written().windows(ack.len()).any(|w| w == ack.as_slice()));
    assert_eq!(side_b.written().len(), b_written, "A 的 ACK 不能写到 B");

    let b_view = manager.link(&b).unwrap();
    *side_a.read_error.lock().unwrap() = Some(io::ErrorKind::ConnectionReset);
    turn_until(&mut manager, &mut now, "A 故障", |m| phase(m, &a) == LinkPhase::Fault);
    let b_after = manager.link(&b).unwrap();
    assert_eq!(b_after.generation, b_view.generation);
    assert_eq!(b_after.snapshot.phase, LinkPhase::TransportOpen);
    assert_eq!(b_after.observed_device_raw_hex, b_view.observed_device_raw_hex);
    assert_eq!(manager.receipt(&receipt_b.command_id).unwrap().status, CommandStatus::Sent);
}

#[test]
fn 同设备两条链路合计最多一条活动命令_应答不跨链路消费() {
    let opener = FakeOpener::default();
    let mut manager = Manager::new(opener.clone());
    let mut now = 0;
    let a = manager.create(tcp("127.0.0.1:5601", PROBE_DEVICE), now).unwrap().link_id;
    let b = manager.create(tcp("127.0.0.1:5602", PROBE_DEVICE), now).unwrap().link_id;
    let c = manager.create(tcp("127.0.0.1:5603", OTHER_DEVICE), now).unwrap().link_id;
    for (id, endpoint, device) in [
        (&a, "127.0.0.1:5601", PROBE_DEVICE),
        (&b, "127.0.0.1:5602", PROBE_DEVICE),
        (&c, "127.0.0.1:5603", OTHER_DEVICE),
    ] {
        open_to_transport(&mut manager, &mut now, id);
        bind_evidence(&mut manager, &mut now, &opener, endpoint, id, device);
    }
    let (first, replayed) = manager.submit(request(&a, "ka", PROBE_DEVICE), now).unwrap();
    assert!(!replayed);
    assert_eq!(first.status, CommandStatus::Queued);
    assert_eq!(
        manager.submit(request(&b, "kb", PROBE_DEVICE), now).unwrap_err(),
        SubmitError::LinkBusy,
        "Queued 时同设备另一链路被拒"
    );
    let (replay, replayed) = manager.submit(request(&a, "ka", PROBE_DEVICE), now).unwrap();
    assert!(replayed);
    assert_eq!(replay.command_id, first.command_id);
    let (other, _) = manager.submit(request(&c, "kc", OTHER_DEVICE), now).unwrap();
    assert_eq!(other.status, CommandStatus::Queued, "其它设备不受阻塞");

    turn_until(&mut manager, &mut now, "A Sent", |m| m.receipt(&first.command_id).unwrap().status == CommandStatus::Sent);
    assert_eq!(
        manager.submit(request(&b, "kb", PROBE_DEVICE), now).unwrap_err(),
        SubmitError::LinkBusy,
        "Sent 时同设备另一链路被拒"
    );
    opener.sides("127.0.0.1:5602").pop().unwrap().push(&manual_ack(PROBE_DEVICE));
    for _ in 0..20 {
        let _ = manager.turn(now);
        now += 1;
    }
    assert_eq!(
        manager.receipt(&first.command_id).unwrap().status,
        CommandStatus::Sent,
        "B 的同形态应答不能消费 A 的 pending"
    );
    assert_eq!(manager.submit(request(&b, "kb", PROBE_DEVICE), now).unwrap_err(), SubmitError::LinkBusy);

    opener.sides("127.0.0.1:5601").pop().unwrap().push(&manual_ack(PROBE_DEVICE));
    turn_until(&mut manager, &mut now, "A succeeded", |m| {
        m.receipt(&first.command_id).unwrap().status == CommandStatus::Succeeded
    });
    let (b_receipt, _) = manager.submit(request(&b, "kb", PROBE_DEVICE), now).unwrap();
    assert_eq!(b_receipt.status, CommandStatus::Queued, "A 收口后 B 才能准入");
}

#[test]
fn 命令号跨链路唯一_幂等键按链路隔离() {
    let opener = FakeOpener::default();
    let mut manager = Manager::new(opener.clone());
    let mut now = 0;
    let a = manager.create(tcp("127.0.0.1:5701", PROBE_DEVICE), now).unwrap().link_id;
    let c = manager.create(tcp("127.0.0.1:5702", OTHER_DEVICE), now).unwrap().link_id;
    open_to_transport(&mut manager, &mut now, &a);
    bind_evidence(&mut manager, &mut now, &opener, "127.0.0.1:5701", &a, PROBE_DEVICE);
    open_to_transport(&mut manager, &mut now, &c);
    bind_evidence(&mut manager, &mut now, &opener, "127.0.0.1:5702", &c, OTHER_DEVICE);
    let (ra, replay_a) = manager.submit(request(&a, "same-key", PROBE_DEVICE), now).unwrap();
    let (rc, replay_c) = manager.submit(request(&c, "same-key", OTHER_DEVICE), now).unwrap();
    assert!(!replay_a && !replay_c, "不同链路同幂等键不算重放");
    assert_ne!(ra.command_id, rc.command_id);
    assert_eq!(manager.receipt(&ra.command_id).unwrap().link_id, a);
    assert_eq!(manager.receipt(&rc.command_id).unwrap().link_id, c);
    assert_eq!(
        manager.submit(request("missing", "k", PROBE_DEVICE), now).unwrap_err(),
        SubmitError::LinkNotFound
    );
}

#[test]
fn 串口帧格式只接受_8n1_无流控() {
    use ingest::links::model::SerialFraming;
    assert!(SerialFraming::default().validate().is_ok());
    let seven = SerialFraming {
        data_bits: 7,
        ..SerialFraming::default()
    };
    assert_eq!(seven.validate().unwrap_err().code, link_error_code::UNSUPPORTED_SERIAL_OPTION);
    let rts = SerialFraming {
        flow_control: "rts_cts".into(),
        ..SerialFraming::default()
    };
    assert_eq!(rts.validate().unwrap_err().code, link_error_code::UNSUPPORTED_SERIAL_OPTION);
}

#[test]
fn 运行模式方法只在运行解析里出现_单链路解析保持原样() {
    use ingest::links::control_stdio::{parse_request_line, parse_runtime_request_line, ControlMethod, Incoming};
    let create = r#"{"request_id":"c","method":"create","params":{"transport":"tcp","host":"127.0.0.1","port":1,"device_id":"DEV-PROBE-0000001","profile":"flutter_ceju_current_v1","encoding":"by_packet_type","manual_rate_hz":null,"auto_reconnect":true}}"#;
    assert!(matches!(parse_runtime_request_line(create), Incoming::Request { method: ControlMethod::Create(_), .. }));
    assert!(matches!(parse_request_line(create), Incoming::Rejected { code: "unknown_method", .. }));
    let legacy_close = r#"{"request_id":"x","method":"close","params":{}}"#;
    assert!(matches!(parse_request_line(legacy_close), Incoming::Request { method: ControlMethod::Close, .. }));
    assert!(matches!(parse_runtime_request_line(legacy_close), Incoming::Rejected { code: "invalid_request", .. }));
    let tcp_with_baud = r#"{"request_id":"c","method":"create","params":{"transport":"tcp","host":"h","port":1,"device_id":"D","profile":"flutter_ceju_current_v1","encoding":"by_packet_type","manual_rate_hz":null,"auto_reconnect":true,"baud_rate":9600}}"#;
    assert!(matches!(parse_runtime_request_line(tcp_with_baud), Incoming::Rejected { code: "invalid_request", .. }));
    let no_reconnect = r#"{"request_id":"c","method":"create","params":{"transport":"tcp","host":"h","port":1,"device_id":"D","profile":"flutter_ceju_current_v1","encoding":"by_packet_type","manual_rate_hz":null}}"#;
    assert!(matches!(parse_runtime_request_line(no_reconnect), Incoming::Rejected { code: "invalid_request", .. }));
    let escaped = r#"{"request_id":"q","method":"open","m\u0065thod":"close","params":{"link_id":"a"}}"#;
    assert!(matches!(parse_runtime_request_line(escaped), Incoming::Rejected { code: "invalid_request", .. }));
    let serial = r#"{"request_id":"s","method":"create","params":{"transport":"serial","endpoint":"COM3","device_id":"D","profile":"flutter_ceju_current_v1","encoding":"by_packet_type","manual_rate_hz":null,"auto_reconnect":false,"data_bits":7}}"#;
    match parse_runtime_request_line(serial) {
        Incoming::Request { method: ControlMethod::Create(create), .. } => {
            assert_eq!(create.framing.data_bits, 7);
            assert!(!create.config.auto_reconnect);
            assert_eq!(create.framing.validate().unwrap_err().code, link_error_code::UNSUPPORTED_SERIAL_OPTION);
        }
        other => panic!("{other:?}"),
    }
}

struct NoopWake;

impl Wake for NoopWake {
    fn wake(self: Arc<Self>) {}
}

fn poll_once<F: Future>(future: std::pin::Pin<&mut F>) -> Poll<F::Output> {
    let waker = Waker::from(Arc::new(NoopWake));
    let mut cx = Context::from_waker(&waker);
    future.poll(&mut cx)
}

#[test]
fn 句柄队列满时立即返回_所有者停止后返回已停止() {
    let (handle, inbox) = service_channel();
    let mut pending = Vec::new();
    for index in 0..SERVICE_QUEUE_CAP {
        let mut future = Box::pin(handle.close(format!("l{index}")));
        assert!(poll_once(future.as_mut()).is_pending());
        pending.push(future);
    }
    let mut overflow = pin!(handle.close("overflow".into()));
    match poll_once(overflow.as_mut()) {
        Poll::Ready(Err(error)) => assert_eq!(error.code, link_error_code::CONTROL_QUEUE_FULL),
        other => panic!("队列满应立即失败: {:?}", other.is_ready()),
    }
    drop(inbox);
    for mut future in pending {
        match poll_once(future.as_mut()) {
            Poll::Ready(Err(error)) => assert_eq!(error.code, link_error_code::SUPERVISOR_STOPPED),
            other => panic!("所有者停止后应返回: {:?}", other.is_ready()),
        }
    }
    let mut after = pin!(handle.close("late".into()));
    match poll_once(after.as_mut()) {
        Poll::Ready(Err(error)) => assert_eq!(error.code, link_error_code::SUPERVISOR_STOPPED),
        other => panic!("所有者停止后应立即失败: {:?}", other.is_ready()),
    }
}

#[test]
fn 生产_trait_经_tokio_完成_open_submit_close() {
    let opener = FakeOpener::default();
    let (handle, inbox) = service_channel();
    let (stop_tx, stop_rx) = mpsc::channel::<()>();
    let owner_opener = opener.clone();
    let owner = thread::spawn(move || {
        let mut manager = Manager::new(owner_opener);
        let mut now = 0;
        while stop_rx.try_recv().is_err() {
            inbox.serve(&mut manager, now, 16);
            let _ = manager.turn(now);
            now += 1;
            thread::sleep(Duration::from_millis(1));
        }
    });
    let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
    let config = LinkConfig::tcp("", "127.0.0.1:5801", PROBE_DEVICE);
    let opened = runtime.block_on(handle.open(config.clone())).unwrap();
    assert_eq!(opened.phase, LinkPhase::Configured);
    assert_eq!(opened.reconnect, Some(ReconnectState::Scheduled));
    let link_id = opened.link_id.clone();
    let deadline = Instant::now() + Duration::from_secs(3);
    while opener.sides("127.0.0.1:5801").is_empty() {
        assert!(Instant::now() < deadline, "打开任务没有执行");
        thread::sleep(Duration::from_millis(5));
    }
    opener.sides("127.0.0.1:5801")[0].push(&heartbeat(PROBE_DEVICE));
    let submit = || {
        runtime.block_on(handle.submit(SubmitRequest {
            link_id: link_id.clone(),
            principal: "svc".into(),
            idempotency_key: "k1".into(),
            command: manual(PROBE_DEVICE),
        }))
    };
    let mut receipt = submit();
    while matches!(&receipt, Err(error) if error.code == "link_unavailable") && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(5));
        receipt = submit();
    }
    let receipt = receipt.unwrap();
    assert_eq!(receipt.status, CommandStatus::Queued);
    assert_eq!(receipt.link_id, link_id);

    let same = LinkConfig { link_id: link_id.clone(), ..config.clone() };
    let again = runtime.block_on(handle.open(same)).unwrap();
    assert_eq!(again.phase, LinkPhase::TransportOpen, "同配置再次 open 只返回当前状态");
    let conflict = LinkConfig {
        link_id: link_id.clone(),
        device_id: OTHER_DEVICE.into(),
        ..config
    };
    assert_eq!(runtime.block_on(handle.open(conflict)).unwrap_err().code, link_error_code::CONFIG_CONFLICT);

    let closing = runtime.block_on(handle.close(link_id.clone())).unwrap();
    assert_eq!(closing.phase, LinkPhase::Closing);
    assert_eq!(closing.transport_closed_at_ms, None);
    assert_eq!(runtime.block_on(handle.close("missing".into())).unwrap_err().code, link_error_code::LINK_NOT_FOUND);
    stop_tx.send(()).unwrap();
    owner.join().unwrap();
}
