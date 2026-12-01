//! T03-SERIAL-A 正式路径集成：`RuntimeTransport` 串口变体经真实命名管道进入
//! `LinkManager` 生命周期（closing→disconnected→重开、满队列释放、打开失败收口），
//! 以及正式子进程的「配置准入与打开失败分离」。
//!
//! 管道实例由 py312 受控子进程创建（缺 feature 已报告，见 `runtime_serial_io.rs` 模块头）；
//! 票 A 不打开实际 COM：子进程只对不存在的设备节点 `COM247` 验证打开失败路径。
//! COM 开通仍未验证（票 B 的 VSPD 实测负责）。

#![cfg(windows)]

#[path = "support/mod.rs"]
mod support;
#[path = "support/pipe_harness.rs"]
mod pipe_harness;

use std::io::{ErrorKind, Read, Write};
use std::collections::VecDeque;
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use pipe_harness::PipeHarness;

use ingest::links::manager::{LinkManager, Opener, OpenOutcome};
use ingest::links::model::{link_error_code, LinkConfig, LinkError, LinkPhase, LinkTransport};
use ingest::links::read_task::{live_read_tasks, READ_CHUNK_BYTES};
use ingest::links::serial_runtime::open_pipe_transport;
use ingest::links::transport::RuntimeTransport;
use serde_json::{json, Value};
use support::{load_case, unhex, PROBE_DEVICE};

static SEQ: AtomicU64 = AtomicU64::new(1);

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn wave() -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let case = load_case("dart-v1", "dynamic_4151.split_4096_55");
    (
        unhex(case["input"]["chunks_hex"][0].as_str().unwrap()),
        unhex(case["input"]["chunks_hex"][1].as_str().unwrap()),
        unhex(case["output"]["frames"][0]["ack_hex"].as_str().unwrap()),
    )
}

// ---------- 测试打开器：串口端点即管道全名；`scripted:` 前缀取预置传输 ----------

#[derive(Clone, Default)]
struct PipeSerialOpener {
    scripted: Arc<Mutex<std::collections::HashMap<String, VecDeque<RuntimeTransport>>>>,
}

impl PipeSerialOpener {
    fn plan(&self, endpoint: &str, transport: RuntimeTransport) {
        self.scripted
            .lock()
            .unwrap()
            .entry(endpoint.to_string())
            .or_default()
            .push_back(transport);
    }
}

impl Opener<RuntimeTransport> for PipeSerialOpener {
    fn admit(&self, _config: &LinkConfig) -> Result<(), LinkError> {
        Ok(())
    }

    fn open(&self, config: &LinkConfig) -> std::io::Result<RuntimeTransport> {
        match config.transport {
            LinkTransport::Serial => {
                if let Some(scripted) = self
                    .scripted
                    .lock()
                    .unwrap()
                    .get_mut(&config.endpoint)
                    .and_then(VecDeque::pop_front)
                {
                    return Ok(scripted);
                }
                Ok(RuntimeTransport::Serial(open_pipe_transport(&config.endpoint)?))
            }
            LinkTransport::Tcp => Err(std::io::Error::new(
                ErrorKind::Unsupported,
                "本工装只提供串口载体",
            )),
        }
    }
}

type Manager = LinkManager<RuntimeTransport, PipeSerialOpener>;

fn phase(manager: &Manager, id: &str) -> LinkPhase {
    manager.link(id).unwrap().snapshot.phase
}

fn turn_until(manager: &mut Manager, now: &mut i64, what: &str, mut done: impl FnMut(&Manager) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(8);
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

#[test]
fn 串口链路经管道完成_wave_ack_关闭合取释放后可重开() {
    let harness = PipeHarness::start("main", 16384, 8192);
    let endpoint = harness.name().to_string();
    let (head, tail, ack) = wave();
    let mut manager = Manager::new(PipeSerialOpener::default());
    let mut now = 0i64;
    let id = manager
        .create(LinkConfig::serial("", &endpoint, PROBE_DEVICE), now)
        .unwrap()
        .link_id;
    manager.open(&id, now).unwrap();
    turn_until(&mut manager, &mut now, "串口 transport_open", |m| {
        phase(m, &id) == LinkPhase::TransportOpen
    });
    assert_eq!(manager.read_tasks(), 1, "打开后本链路应有一个未退出的读任务");
    harness.send_to_client(&head);
    harness.send_to_client(&tail);
    // ACK 只在所有者回合写出：等待循环必须持续驱动 manager.turn。
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let _ = manager.turn(now);
        now += 1;
        if contains(&harness.collected_from_client(), &ack) {
            break;
        }
        assert!(Instant::now() < deadline, "串口链路上没有写出 ACK");
        manager.wait_for_input(Duration::from_millis(2));
    }
    // S3 形态：closing 期间对同一 link_id 的 open 一律拒绝为 link_closing。
    manager.close(&id, now).unwrap();
    let closing_error = manager.open(&id, now).unwrap_err();
    assert_eq!(closing_error.code, link_error_code::LINK_CLOSING);
    // 合取释放：读任务退出且写侧句柄关闭后才进 disconnected，并留下两项关闭观察。
    turn_until(&mut manager, &mut now, "串口 disconnected", |m| {
        phase(m, &id) == LinkPhase::Disconnected
    });
    let snap = manager.link(&id).unwrap().snapshot;
    assert!(snap.transport_closed_at_ms.is_some(), "传输关闭时间必须记录");
    assert!(snap.resources_released_at_ms.is_some(), "资源释放时间必须记录");
    assert_eq!(manager.read_tasks(), 0);
    // S4 形态：disconnected 后对原 link_id 重开成功、代次递增（服务端自动重连同名管道）。
    let before = manager.link(&id).unwrap().generation;
    let (_snapshot, outcome) = manager.open(&id, now).unwrap();
    assert_eq!(outcome, OpenOutcome::Accepted);
    turn_until(&mut manager, &mut now, "重开 transport_open", |m| {
        phase(m, &id) == LinkPhase::TransportOpen
    });
    assert!(manager.link(&id).unwrap().generation > before, "重开代次必须递增");
    let (head2, tail2, ack2) = wave();
    harness.send_to_client(&head2);
    harness.send_to_client(&tail2);
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let _ = manager.turn(now);
        now += 1;
        if contains(&harness.collected_from_client(), &ack2) {
            break;
        }
        assert!(Instant::now() < deadline, "重开后的串口链路没有写出 ACK");
        manager.wait_for_input(Duration::from_millis(2));
    }
    // S5 形态：原配置仍在时 create 同一端点仍然冲突，不得当成重开路径。
    let conflict = manager
        .create(LinkConfig::serial("", &endpoint, PROBE_DEVICE), now)
        .unwrap_err();
    assert_eq!(conflict.code, link_error_code::DUPLICATE_ENDPOINT);
}

#[test]
fn 满队列关闭_读退出且合取释放后进入断开() {
    let harness = PipeHarness::start("fullq", 65534, 512);
    let endpoint = harness.name().to_string();
    let mut manager = Manager::new(PipeSerialOpener::default());
    let mut now = 0i64;
    let id = manager
        .create(LinkConfig::serial("", &endpoint, PROBE_DEVICE), now)
        .unwrap()
        .link_id;
    manager.open(&id, now).unwrap();
    turn_until(&mut manager, &mut now, "打开", |m| {
        phase(m, &id) == LinkPhase::TransportOpen
    });
    // 用不含帧头 (0x55 0x66) 的图案填满 16×4096；读任务填满队列后停在入队等待。
    for index in 0..18u8 {
        harness.send_to_client(&vec![0x31u8.wrapping_add(index); READ_CHUNK_BYTES]);
    }
    let deadline = Instant::now() + Duration::from_secs(6);
    loop {
        // 读任务自行入队；等待其填满后由一次回合读取累计高水位（随后回合会消费，不影响断言）。
        thread::sleep(Duration::from_millis(50));
        let _ = manager.turn(now);
        now += 1;
        if manager.queue_high_water().chunks >= 16 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "队列没有写满：{:?}",
            manager.queue_high_water()
        );
    }
    manager.close(&id, now).unwrap();
    turn_until(&mut manager, &mut now, "满队列关闭后断开", |m| {
        phase(m, &id) == LinkPhase::Disconnected
    });
    let snap = manager.link(&id).unwrap().snapshot;
    assert!(snap.resources_released_at_ms.is_some(), "7.2 节合取释放必须成立");
    assert_eq!(manager.read_tasks(), 0);
}

#[test]
fn 打开失败计入收口_不派读任务也不装驱动() {
    // 无人监听的管道名：CreateFileW 立即失败（不打开实际 COM）。
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let endpoint = format!(r"\\.\pipe\t03_serial_a_absent_{n}");
    let mut manager = Manager::new(PipeSerialOpener::default());
    let mut now = 0i64;
    let id = manager
        .create(LinkConfig::serial("", &endpoint, PROBE_DEVICE), now)
        .unwrap()
        .link_id;
    manager.open(&id, now).unwrap();
    turn_until(&mut manager, &mut now, "打开失败进 fault", |m| {
        phase(m, &id) == LinkPhase::Fault
    });
    let notes = manager.take_notes();
    assert!(
        notes.iter().any(|note| matches!(
            note,
            ingest::links::manager::LinkNote::OpenFailed { link_id, .. } if link_id == &id
        )),
        "应有 OpenFailed 备注：{notes:?}"
    );
    assert_eq!(manager.read_tasks(), 0, "打开失败不得派读任务");
    assert_eq!(live_read_tasks(), 0, "本测试不应留下读任务");
    let snapshot = manager.link(&id).unwrap().snapshot;
    assert!(!snapshot.last_error.unwrap_or_default().contains("暂不支持"));
}

#[test]
fn s_a1_卡住的写经manager回合退役收割_不阻塞所有者与其它链路() {
    // 走真实 LinkManager::turn 的 S-A1 回归（审核要求 4）。A 用假系统调用层构造
    // **生产同一类型**的 RuntimeTransport::Serial（写取消=Stuck：终结必须晚于退役判定），
    // B 用真实命名管道载体；两层在同一 manager 里交叉验证。
    // 断言：A 写失败→driver 故障丢弃的回合耗时远小于 250ms+退役窗口（析构不得等待）；
    // B 的 ACK 不被 A 拖住；退役槽未收割期间 A 不派新打开任务、close 停在 closing、
    // open 拒绝 link_closing；放行终结后 manager 零等待收割，A 才收口断开；
    // 写只提交一次、只终结一次（无第二写者/无双交付）；释放后 A 可重开且代次递增。
    use ingest::links::serial_runtime::testing::{self, CancelEffect, FakeConfig, FakeCore};

    let core_a = FakeCore::new(FakeConfig {
        write_cancel: CancelEffect::Stuck,
        ..FakeConfig::default()
    });
    let opener = PipeSerialOpener::default();
    let endpoint_a = r"\\.\pipe\scripted:s_a1_a".to_string();
    opener.plan(
        &endpoint_a,
        RuntimeTransport::Serial(testing::fake_queued(&core_a)),
    );
    let harness_b = PipeHarness::start("sa1b", 8192, 8192);
    let mut manager = Manager::new(opener.clone());
    let mut now = 0i64;
    let id_a = manager
        .create(LinkConfig::serial("", &endpoint_a, PROBE_DEVICE), now)
        .unwrap()
        .link_id;
    let id_b = manager
        .create(LinkConfig::serial("", harness_b.name(), PROBE_DEVICE), now)
        .unwrap()
        .link_id;
    manager.open(&id_a, now).unwrap();
    manager.open(&id_b, now).unwrap();
    turn_until(&mut manager, &mut now, "A/B 打开", |m| {
        phase(m, &id_a) == LinkPhase::TransportOpen && phase(m, &id_b) == LinkPhase::TransportOpen
    });
    let (head, tail, ack) = wave();
    // A 的输入走假读源；A 的 ACK 写出挂起（Stuck）。B 全程真实管道。
    core_a.push_read(&head);
    core_a.push_read(&tail);
    harness_b.send_to_client(&head);
    harness_b.send_to_client(&tail);
    let start = Instant::now();
    let mut worst_turn = Duration::ZERO;
    let (mut a_fault, mut b_ack) = (false, false);
    while Instant::now() - start < Duration::from_secs(6) && !(a_fault && b_ack) {
        let turn_start = Instant::now();
        let _ = manager.turn(now);
        now += 1;
        worst_turn = worst_turn.max(turn_start.elapsed());
        a_fault = phase(&manager, &id_a) == LinkPhase::Fault;
        b_ack = contains(&harness_b.collected_from_client(), &ack);
        if !(a_fault && b_ack) {
            manager.wait_for_input(Duration::from_millis(2));
        }
    }
    assert!(b_ack, "B 链路的 ACK 没有写出：A 的卡写拖住了唯一所有者");
    assert!(a_fault, "A 链路应当因写失败进入故障");
    assert!(
        worst_turn < Duration::from_millis(800),
        "S-A1：故障丢弃 driver 的回合最长 {worst_turn:?}（析构内等待会卡死唯一所有者）"
    );
    // 退役槽未收割期间：A 不得派新打开任务；close 停在 closing，open 拒绝 link_closing。
    let _ = manager.turn(now);
    now += 1;
    assert_eq!(manager.open_tasks(), 0, "退役槽未清空不得派新打开任务");
    manager.close(&id_a, now).unwrap();
    assert_eq!(
        phase(&manager, &id_a),
        LinkPhase::Closing,
        "写请求未终结不得进 disconnected"
    );
    let closing_error = manager.open(&id_a, now).unwrap_err();
    assert_eq!(closing_error.code, link_error_code::LINK_CLOSING);
    // 放行终结；此后 manager 回合经释放探针零等待收割退役槽，A 才能收口断开。
    core_a.allow_write_complete(ack.len());
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let _ = manager.turn(now);
        now += 1;
        if phase(&manager, &id_a) == LinkPhase::Disconnected {
            break;
        }
        assert!(Instant::now() < deadline, "退役槽收割后 A 没有进入 disconnected");
        manager.wait_for_input(Duration::from_millis(2));
    }
    let snap = manager.link(&id_a).unwrap().snapshot;
    assert!(snap.resources_released_at_ms.is_some(), "7.2 节合取释放必须成立");
    let log = core_a.log();
    assert_eq!(
        log.iter().filter(|line| line.starts_with("write_submitted(")).count(),
        1,
        "退役槽占用期间不得有第二次写：{log:?}"
    );
    assert_eq!(
        log.iter().filter(|line| line.as_str() == "write_terminated").count(),
        1,
        "写终结只处理一次：{log:?}"
    );
    assert!(!log.iter().any(|line| line.contains("close_with_pending_irp")), "禁止未终结先关：{log:?}");
    // 释放后可重开、代次递增；重开传输走立即完成的写。
    let core_a2 = FakeCore::new(FakeConfig {
        write_immediate: Some(4096),
        ..FakeConfig::default()
    });
    assert!(manager.config(&id_a).is_some(), "配置在 disconnected 后仍保留");
    opener.plan(
        &endpoint_a,
        RuntimeTransport::Serial(testing::fake_queued(&core_a2)),
    );
    let before = manager.link(&id_a).unwrap().generation;
    manager.open(&id_a, now).unwrap();
    turn_until(&mut manager, &mut now, "A 重开", |m| {
        phase(m, &id_a) == LinkPhase::TransportOpen
    });
    assert!(manager.link(&id_a).unwrap().generation > before);
}

// ---------- 正式子进程：配置准入与打开失败分离（不打开实际 COM） ----------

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
        let body = json!({"request_id": id, "method": method, "params": params});
        let stdin = self.child.stdin.as_mut().unwrap();
        stdin.write_all(format!("{body}\n").as_bytes()).unwrap();
        stdin.flush().unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(found) = self
                .lines
                .lock()
                .unwrap()
                .iter()
                .find(|v| v["request_id"] == id.as_str())
                .cloned()
            {
                return found;
            }
            assert!(Instant::now() < deadline, "{method} 响应超时");
            thread::sleep(Duration::from_millis(2));
        }
    }
}

#[test]
fn 正式进程_串口配置准入成功_打开失败与准入分离_同进程_tcp_正常() {
    let mut proc = Proc::start();
    // 配置准入：串口创建成功（T03-SERIAL-A 门禁移除拒绝）。COM247 不打开实际端口：
    // 期望是不存在设备节点上的打开失败。COM 开通仍未验证，由票 B VSPD 实测。
    let created = proc.call(
        "create",
        support::serial_create_params("COM247"),
    );
    assert_eq!(created["ok"], true, "串口配置应被准入：{created}");
    let serial_id = created["result"]["link_id"].as_str().unwrap().to_string();
    let opened = proc.call("open", json!({"link_id": serial_id}));
    assert_eq!(opened["ok"], true, "{opened}");
    let deadline = Instant::now() + Duration::from_secs(8);
    let view = loop {
        let view = proc.call("get_link", json!({"link_id": serial_id}));
        let phase = view["result"]["phase"].clone();
        if phase == "fault" || phase == "transport_open" {
            break view;
        }
        assert!(Instant::now() < deadline, "串口打开没有收口：{view}");
        thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(
        view["result"]["phase"], "fault",
        "COM247 必须走打开失败而不是成功（本票不打开实际 COM）：{view}"
    );
    let error = view["result"]["last_error"].as_str().unwrap_or_default();
    assert!(!error.is_empty(), "打开失败必须有错误说明");
    assert!(!error.contains("暂不支持"), "错误不得再是准入拒绝：{error}");
    assert!(!error.contains("transport_unsupported"), "错误不得再是准入拒绝：{error}");
    // 平台/传输隔离：同一进程里 TCP 链路照常完成一次 ACK 交换。
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let tcp_created = proc.call("create", support::tcp_create_params(addr));
    let tcp_id = tcp_created["result"]["link_id"].as_str().unwrap().to_string();
    proc.call("open", json!({"link_id": tcp_id}));
    let (mut stream, _) = listener.accept().unwrap();
    stream.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
    stream.set_nodelay(true).unwrap();
    let (head, tail, ack) = wave();
    stream.write_all(&head).unwrap();
    stream.write_all(&tail).unwrap();
    let mut got = Vec::new();
    let mut buf = [0u8; 256];
    let deadline = Instant::now() + Duration::from_secs(5);
    while got.len() < ack.len() {
        match stream.read(&mut buf[..ack.len() - got.len()]) {
            Ok(0) => panic!("连接被关闭"),
            Ok(n) => got.extend_from_slice(&buf[..n]),
            Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                assert!(Instant::now() < deadline, "ACK 超时")
            }
            Err(error) => panic!("读取失败 {error}"),
        }
    }
    assert_eq!(got, ack, "同进程 TCP 回归必须逐点一致");
    // 串口故障链路可以关闭收口（fault → disconnected），不影响 TCP。
    let closed = proc.call("close", json!({"link_id": serial_id}));
    assert_eq!(closed["ok"], true, "{closed}");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let listed = proc.call("list_links", json!({}));
        let current = listed["result"]["links"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["link_id"] == serial_id.as_str())
            .unwrap()["phase"]
            .clone();
        if current == "disconnected" {
            break;
        }
        assert!(Instant::now() < deadline, "串口故障链路没有断开：{listed}");
        thread::sleep(Duration::from_millis(20));
    }
    let tcp_view = proc.call("get_link", json!({"link_id": tcp_id}));
    assert_eq!(tcp_view["result"]["phase"], "transport_open", "串口关闭不得影响 TCP 链路");
}
