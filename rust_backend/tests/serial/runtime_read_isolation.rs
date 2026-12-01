//! 运行模式读取隔离：每链路读任务、有界字节队列、真实释放观察，以及多链路 ACK 不再被空闲链路的阻塞读拖慢。
//! 单元部分用假读源和假写端；正式进程部分只用本机 TCP。

#[path = "support/mod.rs"]
mod support;

use std::collections::{HashMap, VecDeque};
use std::io::{self, ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use ingest::links::driver::Transport;
use ingest::links::manager::{LinkManager, ManagedTransport, OpenOutcome, Opener};
use ingest::links::model::{link_error_code, LinkConfig, LinkPhase};
use ingest::links::read_task::{
    QueuedTransport, RawRead, RawReader, WakeSignal, MAX_QUEUED_BYTES,
    MAX_QUEUED_CHUNKS, READ_CHUNK_BYTES,
};
use ingest::links::runtime::CloseOutcome;
use ingest::links::transport::ProductionOpener;
use serde_json::Value;
use support::{load_case, unhex, PROBE_DEVICE};

// ---------- 假读源与假写端 ----------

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

enum Step {
    Data(Vec<u8>),
    Eof,
    Fail(ErrorKind),
    /// 模拟一次阻塞在操作系统里的读，直到闸门打开才返回。
    Block(Arc<Gate>),
}

struct ScriptReader {
    steps: Receiver<Step>,
    exited: Arc<AtomicBool>,
}

impl Drop for ScriptReader {
    fn drop(&mut self) {
        self.exited.store(true, Ordering::SeqCst);
    }
}

impl RawReader for ScriptReader {
    fn read_raw(&mut self, buf: &mut [u8]) -> RawRead {
        match self.steps.recv_timeout(Duration::from_millis(10)) {
            Ok(Step::Data(bytes)) => {
                assert!(bytes.len() <= buf.len(), "测试读源的单块不超过读缓冲");
                buf[..bytes.len()].copy_from_slice(&bytes);
                RawRead::Data(bytes.len())
            }
            Ok(Step::Eof) => RawRead::Eof,
            Ok(Step::Fail(kind)) => RawRead::Failed(io::Error::new(kind, "script")),
            Ok(Step::Block(gate)) => {
                gate.wait();
                RawRead::Idle
            }
            Err(RecvTimeoutError::Timeout) | Err(RecvTimeoutError::Disconnected) => RawRead::Idle,
        }
    }
}

#[derive(Clone, Default)]
struct Written {
    bytes: Arc<Mutex<Vec<u8>>>,
    fail: Arc<AtomicBool>,
}

impl Written {
    fn get(&self) -> Vec<u8> {
        self.bytes.lock().unwrap().clone()
    }
}

struct FakeWriter(Written);

impl Transport for FakeWriter {
    fn read_available(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
        panic!("运行模式写端不能被读取");
    }

    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.0.fail.load(Ordering::SeqCst) {
            return Err(io::Error::new(ErrorKind::BrokenPipe, "write"));
        }
        self.0.bytes.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

type Queued = QueuedTransport<FakeWriter>;

struct Handles {
    steps: Sender<Step>,
    written: Written,
    reader_exited: Arc<AtomicBool>,
}

fn queued() -> (Queued, Handles) {
    let (steps, rx) = mpsc::channel();
    let written = Written::default();
    let reader_exited = Arc::new(AtomicBool::new(false));
    let transport = QueuedTransport::new(
        FakeWriter(written.clone()),
        ScriptReader {
            steps: rx,
            exited: Arc::clone(&reader_exited),
        },
    );
    (
        transport,
        Handles {
            steps,
            written,
            reader_exited,
        },
    )
}

#[derive(Clone, Default)]
struct ScriptOpener {
    ready: Arc<Mutex<HashMap<String, VecDeque<Queued>>>>,
}

impl ScriptOpener {
    fn plan(&self, endpoint: &str) -> Handles {
        let (transport, handles) = queued();
        self.ready
            .lock()
            .unwrap()
            .entry(endpoint.to_string())
            .or_default()
            .push_back(transport);
        handles
    }
}

impl Opener<Queued> for ScriptOpener {
    fn open(&self, config: &LinkConfig) -> io::Result<Queued> {
        self.ready
            .lock()
            .unwrap()
            .get_mut(&config.endpoint)
            .and_then(VecDeque::pop_front)
            .ok_or_else(|| io::Error::new(ErrorKind::ConnectionRefused, "no planned transport"))
    }
}

type Manager = LinkManager<Queued, ScriptOpener>;

fn wave() -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let case = load_case("dart-v1", "dynamic_4151.split_4096_55");
    (
        unhex(case["input"]["chunks_hex"][0].as_str().unwrap()),
        unhex(case["input"]["chunks_hex"][1].as_str().unwrap()),
        unhex(case["output"]["frames"][0]["ack_hex"].as_str().unwrap()),
    )
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn phase(manager: &Manager, id: &str) -> LinkPhase {
    manager.link(id).unwrap().snapshot.phase
}

fn turn_until(manager: &mut Manager, now: &mut i64, what: &str, mut done: impl FnMut(&Manager) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let _ = manager.turn(*now);
        if done(manager) {
            return;
        }
        assert!(Instant::now() < deadline, "等待超时：{what}");
        *now += 1;
        manager.wait_for_input(Duration::from_millis(2));
    }
}

fn open_link(manager: &mut Manager, opener: &ScriptOpener, now: &mut i64, endpoint: &str) -> (String, Handles) {
    let handles = opener.plan(endpoint);
    let id = manager
        .create(LinkConfig::tcp("", endpoint, PROBE_DEVICE), *now)
        .unwrap()
        .link_id;
    manager.open(&id, *now).unwrap();
    turn_until(manager, now, "transport_open", |m| phase(m, &id) == LinkPhase::TransportOpen);
    (id, handles)
}

fn wait_flag(flag: &AtomicBool, what: &str) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while !flag.load(Ordering::SeqCst) {
        assert!(Instant::now() < deadline, "等待超时：{what}");
        thread::sleep(Duration::from_millis(2));
    }
}

fn read_all(transport: &mut Queued, want: usize, buf_len: usize) -> Vec<u8> {
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut out = Vec::new();
    let mut buf = vec![0u8; buf_len];
    while out.len() < want {
        match transport.read_available(&mut buf) {
            Ok(n) => out.extend_from_slice(&buf[..n]),
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                assert!(Instant::now() < deadline, "读取超时，已得 {} 字节", out.len());
                thread::sleep(Duration::from_millis(1));
            }
            Err(error) => panic!("意外错误 {error}"),
        }
    }
    out
}

// ---------- 队列与读任务 ----------

#[test]
fn 小缓冲分块读取保持字节顺序() {
    let (mut transport, handles) = queued();
    transport.start(&WakeSignal::default()).unwrap();
    let (head, tail, _) = wave();
    let mut expected = Vec::new();
    for piece in head.chunks(1000).chain(tail.chunks(7)) {
        handles.steps.send(Step::Data(piece.to_vec())).unwrap();
        expected.extend_from_slice(piece);
    }
    let got = read_all(&mut transport, expected.len(), 13);
    assert_eq!(got, expected);
    let mut buf = [0u8; 16];
    assert_eq!(transport.read_available(&mut buf).unwrap_err().kind(), ErrorKind::WouldBlock, "空队列不是 EOF");
}

#[test]
fn 队列满只背压不丢字节_高水位不超上限() {
    let (mut transport, handles) = queued();
    transport.start(&WakeSignal::default()).unwrap();
    let mut expected = Vec::new();
    for index in 0..(MAX_QUEUED_CHUNKS * 2) {
        let chunk = vec![(index % 251) as u8; READ_CHUNK_BYTES];
        expected.extend_from_slice(&chunk);
        handles.steps.send(Step::Data(chunk)).unwrap();
    }
    thread::sleep(Duration::from_millis(200));
    let water = transport.high_water();
    assert!(water.chunks <= MAX_QUEUED_CHUNKS, "{water:?}");
    assert!(water.bytes <= MAX_QUEUED_BYTES, "{water:?}");
    assert_eq!(water.chunks, MAX_QUEUED_CHUNKS, "读任务应当把队列填满后停下");
    let got = read_all(&mut transport, expected.len(), READ_CHUNK_BYTES);
    assert_eq!(got.len(), expected.len());
    assert!(got == expected, "背压后字节顺序与内容必须不变");
}

#[test]
fn 数据之后的_eof_与错误按顺序交付且重复返回() {
    for (terminal, kind) in [(Step::Eof, ErrorKind::UnexpectedEof), (Step::Fail(ErrorKind::ConnectionReset), ErrorKind::ConnectionReset)] {
        let (mut transport, handles) = queued();
        transport.start(&WakeSignal::default()).unwrap();
        handles.steps.send(Step::Data(b"abc".to_vec())).unwrap();
        handles.steps.send(terminal).unwrap();
        let got = read_all(&mut transport, 3, 64);
        assert_eq!(got, b"abc", "终止前的数据必须先交付");
        let mut buf = [0u8; 8];
        let deadline = Instant::now() + Duration::from_secs(2);
        let error = loop {
            match transport.read_available(&mut buf) {
                Err(error) if error.kind() == ErrorKind::WouldBlock => {
                    assert!(Instant::now() < deadline);
                    thread::sleep(Duration::from_millis(1));
                }
                Err(error) => break error,
                Ok(n) => panic!("终止后不应再有 {n} 字节"),
            }
        };
        assert_eq!(error.kind(), kind);
        assert_eq!(transport.read_available(&mut buf).unwrap_err().kind(), kind, "终止结果重复返回");
        wait_flag(&handles.reader_exited, "终止后读任务退出");
        assert!(transport.release_handle().is_released());
    }
}

#[test]
fn 读超时不是断线() {
    let (mut transport, handles) = queued();
    transport.start(&WakeSignal::default()).unwrap();
    thread::sleep(Duration::from_millis(60));
    let mut buf = [0u8; 8];
    assert_eq!(transport.read_available(&mut buf).unwrap_err().kind(), ErrorKind::WouldBlock);
    handles.steps.send(Step::Data(b"z".to_vec())).unwrap();
    assert_eq!(read_all(&mut transport, 1, 8), b"z");
    assert!(!transport.release_handle().is_released(), "读超时后读任务继续运行");
}

#[test]
fn 关闭时满队列的读任务能退出() {
    let (mut transport, handles) = queued();
    transport.start(&WakeSignal::default()).unwrap();
    for _ in 0..(MAX_QUEUED_CHUNKS + 4) {
        handles.steps.send(Step::Data(vec![1; READ_CHUNK_BYTES])).unwrap();
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    while transport.high_water().chunks < MAX_QUEUED_CHUNKS {
        assert!(Instant::now() < deadline, "队列没有写满");
        thread::sleep(Duration::from_millis(2));
    }
    thread::sleep(Duration::from_millis(30));
    let release = transport.release_handle();
    assert!(!release.is_released(), "队列满时读任务停在入队等待，尚未退出");
    assert!(!handles.reader_exited.load(Ordering::SeqCst));
    drop(transport);
    wait_flag(&handles.reader_exited, "满队列关闭后读任务退出");
    let deadline = Instant::now() + Duration::from_secs(2);
    while !release.is_released() {
        assert!(Instant::now() < deadline, "释放观察没有出现");
        thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn 丢弃适配器不等于读任务已释放() {
    let (mut transport, handles) = queued();
    transport.start(&WakeSignal::default()).unwrap();
    let gate = Arc::new(Gate::default());
    handles.steps.send(Step::Block(Arc::clone(&gate))).unwrap();
    thread::sleep(Duration::from_millis(50));
    let release = transport.release_handle();
    drop(transport);
    thread::sleep(Duration::from_millis(100));
    assert!(!release.is_released(), "底层读仍阻塞时不能记为已释放");
    assert!(!handles.reader_exited.load(Ordering::SeqCst));
    gate.release();
    wait_flag(&handles.reader_exited, "闸门打开后读任务退出");
    let deadline = Instant::now() + Duration::from_secs(2);
    while !release.is_released() {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn 所有者读取不等待底层_io() {
    let (mut transport, handles) = queued();
    transport.start(&WakeSignal::default()).unwrap();
    let gate = Arc::new(Gate::default());
    handles.steps.send(Step::Block(Arc::clone(&gate))).unwrap();
    thread::sleep(Duration::from_millis(30));
    let mut buf = [0u8; 64];
    let started = Instant::now();
    for _ in 0..100 {
        assert_eq!(transport.read_available(&mut buf).unwrap_err().kind(), ErrorKind::WouldBlock);
    }
    assert!(started.elapsed() < Duration::from_millis(20), "100 次非阻塞读用了 {:?}", started.elapsed());
    gate.release();
}

// ---------- 管理器 ----------

#[test]
fn 对照_直接阻塞读会拖住其它链路() {
    // 修复前的结构：所有者直接调用会阻塞的读。这里只证明失败原因来自阻塞读本身。
    struct SlowRead;
    impl Transport for SlowRead {
        fn read_available(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
            thread::sleep(Duration::from_millis(30));
            Err(io::Error::new(ErrorKind::TimedOut, "slow"))
        }
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    impl ManagedTransport for SlowRead {}
    #[derive(Clone)]
    struct SlowOpener;
    impl Opener<SlowRead> for SlowOpener {
        fn open(&self, _config: &LinkConfig) -> io::Result<SlowRead> {
            Ok(SlowRead)
        }
    }
    let mut manager: LinkManager<SlowRead, SlowOpener> = LinkManager::new(SlowOpener);
    let id = manager.create(LinkConfig::tcp("", "127.0.0.1:1", PROBE_DEVICE), 0).unwrap().link_id;
    manager.open(&id, 0).unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut now = 0;
    while manager.link(&id).unwrap().snapshot.phase != LinkPhase::TransportOpen {
        let _ = manager.turn(now);
        now += 1;
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(2));
    }
    let started = Instant::now();
    let _ = manager.turn(now);
    assert!(started.elapsed() >= Duration::from_millis(25), "阻塞读会让一轮至少等待一次读超时");
}

#[test]
fn 读源阻塞的链路不拖慢另一链路的_ack_和控制请求() {
    let opener = ScriptOpener::default();
    let mut manager = Manager::new(opener.clone());
    let mut now = 0;
    let (_a, a) = open_link(&mut manager, &opener, &mut now, "127.0.0.1:6101");
    let (b_id, b) = open_link(&mut manager, &opener, &mut now, "127.0.0.1:6102");
    let gate = Arc::new(Gate::default());
    a.steps.send(Step::Block(Arc::clone(&gate))).unwrap();
    thread::sleep(Duration::from_millis(20));
    let (head, tail, ack) = wave();
    b.steps.send(Step::Data(head)).unwrap();
    b.steps.send(Step::Data(tail)).unwrap();
    let started = Instant::now();
    turn_until(&mut manager, &mut now, "B ACK", |_| contains(&b.written.get(), &ack));
    assert!(started.elapsed() < Duration::from_millis(200), "B 的 ACK 用了 {:?}", started.elapsed());
    let control = Instant::now();
    let c = manager.create(LinkConfig::tcp("", "127.0.0.1:6103", PROBE_DEVICE), now).unwrap().link_id;
    let (_, outcome) = manager.open(&c, now).unwrap();
    assert_eq!(outcome, OpenOutcome::Accepted);
    let view = manager.link(&b_id).unwrap();
    assert_eq!(view.snapshot.phase, LinkPhase::TransportOpen);
    let start_turn = Instant::now();
    let _ = manager.turn(now);
    assert!(start_turn.elapsed() < Duration::from_millis(20), "一轮不应等待阻塞的读");
    assert!(control.elapsed() < Duration::from_millis(50));
    gate.release();
}

#[test]
fn 读任务未退出时关闭停在_closing_且拒绝重开_退出后才断开并可重开() {
    let opener = ScriptOpener::default();
    let mut manager = Manager::new(opener.clone());
    let mut now = 0;
    let (id, old) = open_link(&mut manager, &opener, &mut now, "127.0.0.1:6201");
    let gate = Arc::new(Gate::default());
    old.steps.send(Step::Block(Arc::clone(&gate))).unwrap();
    let (head, tail, ack) = wave();
    old.steps.send(Step::Data(head.clone())).unwrap();
    old.steps.send(Step::Data(tail.clone())).unwrap();
    thread::sleep(Duration::from_millis(30));
    assert_eq!(manager.read_tasks(), 1);

    let (snapshot, outcome) = manager.close(&id, now).unwrap();
    assert_eq!(outcome, CloseOutcome::Accepted);
    assert_eq!(snapshot.phase, LinkPhase::Closing);
    for _ in 0..10 {
        let _ = manager.turn(now);
        now += 1;
        thread::sleep(Duration::from_millis(5));
    }
    let view = manager.link(&id).unwrap().snapshot;
    assert_eq!(view.phase, LinkPhase::Closing, "读任务未退出不能写成已断开");
    assert_eq!(view.resources_released_at_ms, None);
    assert_eq!(view.transport_closed_at_ms, None);
    assert_eq!(manager.open(&id, now).unwrap_err().code, link_error_code::LINK_CLOSING);
    assert!(!manager.quiescent());

    gate.release();
    turn_until(&mut manager, &mut now, "读任务退出后断开", |m| phase(m, &id) == LinkPhase::Disconnected);
    assert!(old.reader_exited.load(Ordering::SeqCst));
    assert_eq!(manager.read_tasks(), 0);
    assert!(!contains(&old.written.get(), &ack), "关闭后旧队列里的迟到字节不能产生 ACK");

    let new = opener.plan("127.0.0.1:6201");
    let (_, reopened) = manager.open(&id, now).unwrap();
    assert_eq!(reopened, OpenOutcome::Accepted);
    turn_until(&mut manager, &mut now, "重开", |m| phase(m, &id) == LinkPhase::TransportOpen);
    new.steps.send(Step::Data(head)).unwrap();
    new.steps.send(Step::Data(tail)).unwrap();
    turn_until(&mut manager, &mut now, "新连接 ACK", |_| contains(&new.written.get(), &ack));
    assert!(!contains(&old.written.get(), &ack), "新代次的 ACK 只写到新连接");
}

#[test]
fn 写失败故障后旧读任务退出前不打开新连接() {
    let opener = ScriptOpener::default();
    let mut manager = Manager::new(opener.clone());
    let mut now = 0;
    let (id, old) = open_link(&mut manager, &opener, &mut now, "127.0.0.1:6301");
    old.written.fail.store(true, Ordering::SeqCst);
    let _replacement = opener.plan("127.0.0.1:6301");
    // 旧读任务交付一帧后阻塞；这帧的 ACK 写失败让链路进入故障，而读任务仍未退出。
    let (head, tail, _) = wave();
    let gate2 = Arc::new(Gate::default());
    old.steps.send(Step::Data(head)).unwrap();
    old.steps.send(Step::Data(tail)).unwrap();
    old.steps.send(Step::Block(Arc::clone(&gate2))).unwrap();
    turn_until(&mut manager, &mut now, "写失败进入故障", |m| phase(m, &id) == LinkPhase::Fault);
    let due = manager.runtime(&id).unwrap().next_attempt_at_ms().expect("排定重连");
    now = due + 10;
    for _ in 0..20 {
        let _ = manager.turn(now);
        now += 1;
        thread::sleep(Duration::from_millis(3));
    }
    assert_eq!(phase(&manager, &id), LinkPhase::Fault, "旧读任务未退出不得打开新连接");
    assert_eq!(manager.open_tasks(), 0);
    assert_eq!(manager.read_tasks(), 1);
    gate2.release();
    turn_until(&mut manager, &mut now, "旧读任务退出后重连", |m| phase(m, &id) == LinkPhase::TransportOpen);
    assert!(old.reader_exited.load(Ordering::SeqCst));
    assert_eq!(manager.read_tasks(), 1, "同一链路最多一个读任务");
}

#[test]
fn 反复关闭重开不累积读任务() {
    let opener = ScriptOpener::default();
    let mut manager = Manager::new(opener.clone());
    let mut now = 0;
    let (id, _first) = open_link(&mut manager, &opener, &mut now, "127.0.0.1:6401");
    for _ in 0..20 {
        assert!(manager.read_tasks() <= 1);
        manager.close(&id, now).unwrap();
        turn_until(&mut manager, &mut now, "断开", |m| phase(m, &id) == LinkPhase::Disconnected);
        assert_eq!(manager.read_tasks(), 0);
        let _next = opener.plan("127.0.0.1:6401");
        manager.open(&id, now).unwrap();
        turn_until(&mut manager, &mut now, "重开", |m| phase(m, &id) == LinkPhase::TransportOpen);
        assert_eq!(manager.read_tasks(), 1);
    }
}

#[test]
fn 热链路持续输入不饿死另一链路() {
    let opener = ScriptOpener::default();
    let mut manager = Manager::new(opener.clone());
    let mut now = 0;
    let (_hot_id, hot) = open_link(&mut manager, &opener, &mut now, "127.0.0.1:6501");
    let (_cold_id, cold) = open_link(&mut manager, &opener, &mut now, "127.0.0.1:6502");
    let stop = Arc::new(AtomicBool::new(false));
    let flood_stop = Arc::clone(&stop);
    let flood = thread::spawn(move || {
        while !flood_stop.load(Ordering::SeqCst) {
            if hot.steps.send(Step::Data(vec![0xAA; READ_CHUNK_BYTES])).is_err() {
                break;
            }
        }
    });
    thread::sleep(Duration::from_millis(50));
    let (head, tail, ack) = wave();
    cold.steps.send(Step::Data(head)).unwrap();
    cold.steps.send(Step::Data(tail)).unwrap();
    let started = Instant::now();
    turn_until(&mut manager, &mut now, "冷链路 ACK", |_| contains(&cold.written.get(), &ack));
    assert!(started.elapsed() < Duration::from_millis(500), "冷链路等待 {:?}", started.elapsed());
    stop.store(true, Ordering::SeqCst);
    flood.join().unwrap();
}

#[test]
fn 生产打开器串口配置准入_打开在不存在的设备节点上失败() {
    // T03-SERIAL-A：运行模式不再拒绝串口「配置准入」；「打开失败」由真实 open 路径承担。
    // COM247 是不存在的设备节点——本用例不打开实际 COM；COM 开通仍未验证（票 B）。
    let mut manager: LinkManager<ingest::links::transport::RuntimeTransport, ProductionOpener> =
        LinkManager::new(ProductionOpener {
            connect_timeout: Duration::from_millis(200),
        });
    let created = manager
        .create(LinkConfig::serial("", "COM247", PROBE_DEVICE), 0)
        .expect("串口配置必须被准入");
    assert_eq!(manager.links().len(), 1, "登记后不得是空");
    manager.open(&created.link_id, 0).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let phase = loop {
        let phase = manager.link(&created.link_id).unwrap().snapshot.phase;
        if phase == LinkPhase::Fault {
            break phase;
        }
        assert!(Instant::now() < deadline, "打开没有收口为故障：{phase:?}");
        let _ = manager.turn(0);
        thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(phase, LinkPhase::Fault);
    let notes = manager.take_notes();
    assert!(
        notes.iter().any(|note| matches!(
            note,
            ingest::links::manager::LinkNote::OpenFailed { link_id, error, .. }
                if link_id == &created.link_id && !error.contains("暂不支持") && !error.contains("transport_unsupported")
        )),
        "打开失败备注必须是真实打开错误而非准入拒绝：{notes:?}"
    );
    assert_eq!(manager.read_tasks(), 0, "打开失败不得派读任务");
}

// ---------- 正式进程 ----------

struct Proc {
    child: std::process::Child,
    lines: Arc<Mutex<Vec<Value>>>,
    counter: usize,
}

impl Drop for Proc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if let Ok(Some(_)) = self.child.try_wait() {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Proc {
    fn start() -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_fault-platform-ingest"))
            .args(["--runtime", "--control-stdio", "--connect-timeout-ms", "1000"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let lines = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&lines);
        thread::spawn(move || {
            use std::io::BufRead;
            for line in std::io::BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Ok(value) = serde_json::from_str::<Value>(&line) {
                    if value["type"] == "control_response" {
                        sink.lock().unwrap().push(value);
                    }
                }
            }
        });
        Self { child, lines, counter: 0 }
    }

    fn call(&mut self, method: &str, params: Value) -> Value {
        self.counter += 1;
        let id = format!("r{}", self.counter);
        let body = serde_json::json!({"request_id": id, "method": method, "params": params});
        let stdin = self.child.stdin.as_mut().unwrap();
        stdin.write_all(format!("{body}\n").as_bytes()).unwrap();
        stdin.flush().unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if let Some(found) = self.lines.lock().unwrap().iter().find(|v| v["request_id"] == id.as_str()).cloned() {
                return found;
            }
            assert!(Instant::now() < deadline, "{method} 响应超时");
            thread::sleep(Duration::from_millis(2));
        }
    }
}

fn exchange(stream: &mut TcpStream, head: &[u8], tail: &[u8], ack: &[u8]) -> Duration {
    stream.write_all(head).unwrap();
    stream.write_all(tail).unwrap();
    let started = Instant::now();
    let mut got = Vec::new();
    let mut buf = [0u8; 256];
    while got.len() < ack.len() {
        match stream.read(&mut buf[..ack.len() - got.len()]) {
            Ok(0) => panic!("连接被关闭"),
            Ok(n) => got.extend_from_slice(&buf[..n]),
            Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                assert!(started.elapsed() < Duration::from_secs(3), "ACK 超时");
            }
            Err(error) => panic!("读取失败 {error}"),
        }
    }
    assert_eq!(got, ack);
    started.elapsed()
}

#[test]
fn 正式进程_八条链路中七条空闲时最后一条的_ack_不被拖慢() {
    let (head, tail, ack) = wave();
    let mut proc = Proc::start();
    let mut listeners = Vec::new();
    let mut streams = Vec::new();
    for _ in 0..8 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let created = proc.call("create", support::tcp_create_params(addr));
        let id = created["result"]["link_id"].as_str().unwrap().to_string();
        proc.call("open", serde_json::json!({"link_id": id}));
        let (stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
        stream.set_nodelay(true).unwrap();
        streams.push(stream);
        listeners.push(listener);
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let listed = proc.call("list_links", serde_json::json!({}));
        if listed["result"]["links"].as_array().unwrap().iter().all(|v| v["phase"] == "transport_open") {
            assert_eq!(listed["result"]["read_tasks"], 8, "{listed}");
            break;
        }
        assert!(Instant::now() < deadline, "八条链路没有全部打开");
        thread::sleep(Duration::from_millis(20));
    }
    let last = streams.last_mut().unwrap();
    let mut samples: Vec<Duration> = (0..60).map(|_| exchange(last, &head, &tail, &ack)).collect();
    samples.sort();
    let p95 = samples[(samples.len() * 95) / 100 - 1];
    // 修复前同口径基线：8 条链路 idle_last 的 P95 为 44ms，每增加一条空闲链路约 5ms。
    assert!(p95 < Duration::from_millis(15), "P95 {p95:?}，样本 {samples:?}");
    let listed = proc.call("list_links", serde_json::json!({}));
    assert!(listed["result"]["read_queue_high_water_bytes"].as_u64().unwrap() <= MAX_QUEUED_BYTES as u64);
    assert_eq!(listed["result"]["read_tasks_live"], 8, "子进程只有这 8 个读任务: {listed}");
    // 子进程里只有本测试创建的链路，进程级读任务计数在受控范围内。
    let ids: Vec<String> = listed["result"]["links"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["link_id"].as_str().unwrap().to_string())
        .collect();
    for id in &ids {
        proc.call("close", serde_json::json!({"link_id": id}));
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let listed = proc.call("list_links", serde_json::json!({}));
        let all_down = listed["result"]["links"].as_array().unwrap().iter().all(|v| v["phase"] == "disconnected");
        if all_down {
            assert_eq!(listed["result"]["read_tasks"], 0, "{listed}");
            assert_eq!(listed["result"]["read_tasks_live"], 0, "全部断开后进程级读任务应回落到 0: {listed}");
            break;
        }
        assert!(Instant::now() < deadline, "关闭后没有全部断开: {listed}");
        thread::sleep(Duration::from_millis(20));
    }
}

fn open_one(proc: &mut Proc, listener: &TcpListener) -> (String, TcpStream) {
    let addr = listener.local_addr().unwrap();
    let created = proc.call("create", support::tcp_create_params(addr));
    let id = created["result"]["link_id"].as_str().unwrap().to_string();
    proc.call("open", serde_json::json!({"link_id": id}));
    let (stream, _) = listener.accept().unwrap();
    stream.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
    wait_phase(proc, &id, "transport_open");
    (id, stream)
}

fn wait_phase(proc: &mut Proc, id: &str, phase: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let view = proc.call("get_link", serde_json::json!({"link_id": id}));
        if view["result"]["phase"] == phase {
            return view;
        }
        assert!(Instant::now() < deadline, "等待 {phase} 超时: {view}");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn 正式进程_迟到尾字节只在尾到达后_ack_一次() {
    let (head, tail, ack) = wave();
    let mut proc = Proc::start();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let (_id, mut stream) = open_one(&mut proc, &listener);
    stream.write_all(&head).unwrap();
    let mut early = Vec::new();
    let mut buf = [0u8; 256];
    let until = Instant::now() + Duration::from_millis(300);
    while Instant::now() < until {
        if let Ok(n) = stream.read(&mut buf) {
            early.extend_from_slice(&buf[..n]);
        }
    }
    assert!(early.is_empty(), "半帧不能 ACK: {early:?}");
    let elapsed = exchange(&mut stream, &[], &tail, &ack);
    assert!(elapsed < Duration::from_millis(100), "尾到达后 ACK 用了 {elapsed:?}");
    let mut extra = Vec::new();
    let until = Instant::now() + Duration::from_millis(200);
    while Instant::now() < until {
        if let Ok(n) = stream.read(&mut buf) {
            extra.extend_from_slice(&buf[..n]);
        }
    }
    assert!(extra.is_empty(), "一帧只 ACK 一次: {extra:?}");
}

#[test]
fn 正式进程_设备侧断开后故障_读任务退出后按退避重连() {
    let (head, tail, ack) = wave();
    let mut proc = Proc::start();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let (id, stream) = open_one(&mut proc, &listener);
    let first = proc.call("get_link", serde_json::json!({"link_id": id}))["result"]["generation"].as_u64().unwrap();
    drop(stream);
    let fault = wait_phase(&mut proc, &id, "fault");
    assert_eq!(fault["result"]["reconnect"], "backing_off", "{fault}");
    listener.set_nonblocking(false).unwrap();
    let (mut again, _) = listener.accept().unwrap();
    again.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
    let reopened = wait_phase(&mut proc, &id, "transport_open");
    assert!(reopened["result"]["generation"].as_u64().unwrap() > first);
    let listed = proc.call("list_links", serde_json::json!({}));
    assert_eq!(listed["result"]["read_tasks"], 1, "重连后同一链路只有一个读任务: {listed}");
    let elapsed = exchange(&mut again, &head, &tail, &ack);
    assert!(elapsed < Duration::from_millis(100));
}

#[test]
fn 正式进程_串口创建被准入_打开在不存在的设备节点失败() {
    // 准入与打开失败的分离在子进程层的形状；COM247 不打开实际 COM，COM 开通仍未验证（票 B）。
    let mut proc = Proc::start();
    let created = proc.call("create", support::serial_create_params("COM247"));
    assert_eq!(created["ok"], true, "串口配置必须被准入：{created}");
    let id = created["result"]["link_id"].as_str().unwrap().to_string();
    let opened = proc.call("open", serde_json::json!({"link_id": id}));
    assert_eq!(opened["ok"], true, "{opened}");
    let deadline = Instant::now() + Duration::from_secs(8);
    let view = loop {
        let view = proc.call("get_link", serde_json::json!({"link_id": id}));
        let phase = view["result"]["phase"].clone();
        if phase == "fault" || phase == "transport_open" {
            break view;
        }
        assert!(Instant::now() < deadline, "串口打开没有收口：{view}");
        thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(view["result"]["phase"], "fault", "不存在设备节点必须打开失败：{view}");
    let error = view["result"]["last_error"].as_str().unwrap_or_default();
    assert!(!error.contains("暂不支持") && !error.contains("transport_unsupported"), "错误不得是准入拒绝：{error}");
}
