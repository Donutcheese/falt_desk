//! 正式进程：`--runtime --control-stdio` 运行中创建、打开、关闭、重开两条 TCP 链路。
//! 只用本机 TCP 假设备和 std，不打开串口，不使用平台专有接口。

#[path = "support/mod.rs"]
mod support;

use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;
use support::{device_hex, load_case, unhex, PROBE_DEVICE};

/// 只回收本测试启动的进程：失败或超时时终止并有界等待。
struct Owned {
    child: Child,
    reaped: bool,
}

impl Drop for Owned {
    fn drop(&mut self) {
        if self.reaped {
            return;
        }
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

struct Runtime {
    owned: Owned,
    stdin: Option<ChildStdin>,
    lines: Arc<Mutex<Vec<String>>>,
    stderr: Arc<Mutex<Vec<u8>>>,
}

impl Runtime {
    fn start() -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_fault-platform-ingest"))
            .args(["--runtime", "--control-stdio", "--connect-timeout-ms", "1000"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let mut stderr_pipe = child.stderr.take().unwrap();
        let lines = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&lines);
        thread::spawn(move || {
            for text in BufReader::new(stdout).lines().map_while(Result::ok) {
                sink.lock().unwrap().push(text);
            }
        });
        let stderr = Arc::new(Mutex::new(Vec::new()));
        let err_sink = Arc::clone(&stderr);
        thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = stderr_pipe.read_to_end(&mut buf);
            err_sink.lock().unwrap().extend_from_slice(&buf);
        });
        Self {
            owned: Owned { child, reaped: false },
            stdin: Some(stdin),
            lines,
            stderr,
        }
    }

    fn call(&mut self, id: &str, method: &str, params: Value) -> Value {
        let body = serde_json::json!({"request_id": id, "method": method, "params": params});
        let stdin = self.stdin.as_mut().unwrap();
        stdin.write_all(body.to_string().as_bytes()).unwrap();
        stdin.write_all(b"\n").unwrap();
        stdin.flush().unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if let Some(found) = self.lines.lock().unwrap().iter().rev().find_map(|line| {
                let value: Value = serde_json::from_str(line).ok()?;
                (value["type"] == "control_response" && value["request_id"] == id).then_some(value)
            }) {
                return found;
            }
            assert!(Instant::now() < deadline, "等待响应 {id} 超时");
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn link(&mut self, tag: &str, link_id: &str) -> Value {
        self.call(tag, "get_link", serde_json::json!({"link_id": link_id}))
    }

    fn wait_phase(&mut self, tag: &str, link_id: &str, phase: &str) -> Value {
        let deadline = Instant::now() + Duration::from_secs(4);
        let mut round = 0;
        loop {
            round += 1;
            let view = self.link(&format!("{tag}-{round}"), link_id);
            if view["result"]["phase"] == phase {
                return view;
            }
            assert!(Instant::now() < deadline, "等待 {link_id} 进入 {phase} 超时: {view}");
            thread::sleep(Duration::from_millis(30));
        }
    }

    fn finish(mut self) -> (Option<i32>, String) {
        drop(self.stdin.take());
        let deadline = Instant::now() + Duration::from_secs(5);
        let code = loop {
            match self.owned.child.try_wait() {
                Ok(Some(status)) => {
                    self.owned.reaped = true;
                    break status.code();
                }
                Ok(None) if Instant::now() >= deadline => panic!("关闭 stdin 后进程没有在期限内退出"),
                Ok(None) => thread::sleep(Duration::from_millis(10)),
                Err(error) => panic!("查询子进程失败: {error}"),
            }
        };
        thread::sleep(Duration::from_millis(100));
        let stderr = String::from_utf8_lossy(&self.stderr.lock().unwrap()).to_string();
        (code, stderr)
    }
}

fn listener() -> (TcpListener, String) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = listener.local_addr().unwrap().to_string();
    (listener, endpoint)
}

fn accept_within(listener: &TcpListener, limit: Duration) -> Option<TcpStream> {
    let deadline = Instant::now() + limit;
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                stream.set_nonblocking(false).unwrap();
                stream.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
                return Some(stream);
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                if Instant::now() >= deadline {
                    return None;
                }
                thread::sleep(Duration::from_millis(10));
            }
            Err(error) => panic!("accept 失败: {error}"),
        }
    }
}

fn drain(stream: &mut TcpStream, limit: Duration) -> Vec<u8> {
    let deadline = Instant::now() + limit;
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    while Instant::now() < deadline {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => out.extend_from_slice(&buf[..n]),
            Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(_) => break,
        }
    }
    out
}

fn read_until(stream: &mut TcpStream, needle: &[u8], limit: Duration) -> Vec<u8> {
    let deadline = Instant::now() + limit;
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    while Instant::now() < deadline && !out.windows(needle.len()).any(|w| w == needle) {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => out.extend_from_slice(&buf[..n]),
            Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(_) => break,
        }
    }
    out
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn heartbeat() -> Vec<u8> {
    protocol_core::build_frame(PROBE_DEVICE, protocol_core::FRAME_WORK_STATUS, protocol_core::WS_HEARTBEAT, &[]).unwrap()
}

fn manual_ack() -> Vec<u8> {
    protocol_core::build_frame(PROBE_DEVICE, protocol_core::FRAME_CONTROL_ACK, 0x55, &[0u8; 600]).unwrap()
}

struct Wave {
    head: Vec<u8>,
    tail: Vec<u8>,
    ack: Vec<u8>,
}

fn wave() -> Wave {
    let case = load_case("dart-v1", "dynamic_4151.split_4096_55");
    Wave {
        head: unhex(case["input"]["chunks_hex"][0].as_str().unwrap()),
        tail: unhex(case["input"]["chunks_hex"][1].as_str().unwrap()),
        ack: unhex(case["output"]["frames"][0]["ack_hex"].as_str().unwrap()),
    }
}

fn send_wave(stream: &mut TcpStream, wave: &Wave) -> Vec<u8> {
    stream.write_all(&wave.head).unwrap();
    stream.write_all(&wave.tail).unwrap();
    read_until(stream, &wave.ack, Duration::from_secs(3))
}

fn create(rt: &mut Runtime, id: &str, endpoint: &str) -> Value {
    // 运行模式的 create 参数就是 /api/v2/links 的链路配置体：tcp 要 host/port。
    let addr = endpoint.parse().expect("endpoint 必须能解析成 host:port");
    rt.call(id, "create", support::tcp_create_params(addr))
}

#[test]
fn 运行中创建_打开_关闭_重开两条隔离链路() {
    let (listen_a, endpoint_a) = listener();
    let (listen_b, endpoint_b) = listener();
    let mut rt = Runtime::start();
    let wave = wave();

    // 1. 启动后没有链路；create 只登记，不连接。
    let empty = rt.call("l0", "list_links", serde_json::json!({}));
    assert_eq!(empty["result"]["links"].as_array().unwrap().len(), 0, "{empty}");
    let a = create(&mut rt, "ca", &endpoint_a);
    let b = create(&mut rt, "cb", &endpoint_b);
    assert_eq!(a["ok"], true, "{a}");
    assert_eq!(a["result"]["phase"], "configured");
    assert_eq!(b["result"]["phase"], "configured");
    let a_id = a["result"]["link_id"].as_str().unwrap().to_string();
    let b_id = b["result"]["link_id"].as_str().unwrap().to_string();
    assert!(accept_within(&listen_a, Duration::from_millis(400)).is_none(), "create 不得连接");
    assert!(accept_within(&listen_b, Duration::from_millis(100)).is_none(), "create 不得连接");

    // 2. 同端点重复创建。
    let dup = create(&mut rt, "dup", &endpoint_a);
    assert_eq!(dup["ok"], false);
    assert_eq!(dup["error"]["code"], "duplicate_endpoint", "{dup}");

    // 3. 打开两条，各 accept 一次。
    let open_a = rt.call("oa", "open", serde_json::json!({"link_id": a_id}));
    assert_eq!(open_a["result"]["open_outcome"], "accepted", "{open_a}");
    let open_b = rt.call("ob", "open", serde_json::json!({"link_id": b_id}));
    assert_eq!(open_b["result"]["open_outcome"], "accepted", "{open_b}");
    let mut sock_a = accept_within(&listen_a, Duration::from_secs(3)).expect("A 应连接");
    let mut sock_b = accept_within(&listen_b, Duration::from_secs(3)).expect("B 应连接");
    let a_open = rt.wait_phase("wa", &a_id, "transport_open");
    rt.wait_phase("wb", &b_id, "transport_open");
    let a_generation = a_open["result"]["generation"].as_u64().unwrap();
    assert!(accept_within(&listen_a, Duration::from_millis(100)).is_none(), "A 只连一次");

    // 4. ACK 只写到各自的套接字。
    sock_a.write_all(&heartbeat()).unwrap();
    let got_a = send_wave(&mut sock_a, &wave);
    assert!(contains(&got_a, &wave.ack), "A 应收到 ACK");
    assert!(drain(&mut sock_b, Duration::from_millis(200)).is_empty(), "B 不得收到 A 的 ACK");
    sock_b.write_all(&heartbeat()).unwrap();
    let got_b = send_wave(&mut sock_b, &wave);
    assert!(contains(&got_b, &wave.ack), "B 应收到 ACK");
    assert!(drain(&mut sock_a, Duration::from_millis(200)).is_empty(), "A 不得收到 B 的 ACK");

    // 5. 关闭 A：响应是接受瞬间的快照；之后断开且不重连；B 继续收波。
    let close_a = rt.call("xa", "close", serde_json::json!({"link_id": a_id}));
    assert_eq!(close_a["result"]["phase"], "closing", "{close_a}");
    assert_eq!(close_a["result"]["close_outcome"], "accepted");
    assert!(close_a["result"]["transport_closed_at_ms"].is_null());
    assert!(close_a["result"]["resources_released_at_ms"].is_null());
    let closed = rt.wait_phase("da", &a_id, "disconnected");
    let accepted_at = closed["result"]["close_accepted_at_ms"].clone();
    assert!(closed["result"]["transport_closed_at_ms"].as_i64().is_some(), "{closed}");
    assert!(accept_within(&listen_a, Duration::from_secs(6)).is_none(), "关闭后超过退避上限也不得重连");
    let again_b = send_wave(&mut sock_b, &wave);
    assert!(contains(&again_b, &wave.ack), "A 关闭后 B 仍应 ACK");

    // 6. 重复关闭。
    let repeat = rt.call("xa2", "close", serde_json::json!({"link_id": a_id}));
    assert_eq!(repeat["result"]["close_outcome"], "already_disconnected", "{repeat}");
    assert_eq!(repeat["result"]["close_accepted_at_ms"], accepted_at);

    // 7. 重开 A：新代次、关闭时间清空、只在新连接上收发。
    let reopen = rt.call("ra", "open", serde_json::json!({"link_id": a_id}));
    assert_eq!(reopen["result"]["open_outcome"], "accepted", "{reopen}");
    assert!(reopen["result"]["close_accepted_at_ms"].is_null(), "{reopen}");
    assert!(reopen["result"]["transport_closed_at_ms"].is_null());
    assert!(reopen["result"]["resources_released_at_ms"].is_null());
    let mut sock_a2 = accept_within(&listen_a, Duration::from_secs(3)).expect("重开应重新连接");
    let reopened = rt.wait_phase("wa2", &a_id, "transport_open");
    assert!(reopened["result"]["generation"].as_u64().unwrap() > a_generation, "{reopened}");
    assert!(accept_within(&listen_a, Duration::from_millis(100)).is_none(), "重开只连一次");
    sock_a2.write_all(&heartbeat()).unwrap();
    let got_a2 = send_wave(&mut sock_a2, &wave);
    assert!(contains(&got_a2, &wave.ack), "新连接应收到 ACK");
    assert!(drain(&mut sock_a, Duration::from_millis(200)).is_empty(), "旧连接不能再收到字节");

    // 9. 同设备两条链路：A 的手动命令不被 B 的同形态应答消费，B 也不能并行准入。
    let deadline = Instant::now() + Duration::from_secs(3);
    while rt.link("ev", &a_id)["result"]["observed_device_raw_hex"].is_null() {
        assert!(Instant::now() < deadline, "A 没有绑定设备证据");
        thread::sleep(Duration::from_millis(20));
    }
    let manual = serde_json::json!({"kind": "manual", "device_id": PROBE_DEVICE, "protocol_device_id_hex": device_hex(PROBE_DEVICE), "packet_type": 11});
    let submit_a = rt.call("sa", "submit", serde_json::json!({"link_id": a_id, "idempotency_key": "ka", "command": manual}));
    assert_eq!(submit_a["ok"], true, "{submit_a}");
    let command_id = submit_a["result"]["command_id"].as_str().unwrap().to_string();
    let written = read_until(&mut sock_a2, &[0x03, 0x0B], Duration::from_secs(3));
    assert!(contains(&written, &[0x03, 0x0B]), "A 应写出手动命令");
    let submit_b = rt.call("sb", "submit", serde_json::json!({"link_id": b_id, "idempotency_key": "kb", "command": manual}));
    assert_eq!(submit_b["error"]["code"], "link_busy", "同设备另一链路不能并行: {submit_b}");
    sock_b.write_all(&manual_ack()).unwrap();
    thread::sleep(Duration::from_millis(300));
    let still = rt.call("ga", "get_command", serde_json::json!({"link_id": a_id, "command_id": command_id}));
    assert_eq!(still["result"]["status"], "sent", "B 的应答不能消费 A: {still}");
    sock_a2.write_all(&manual_ack()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut round = 0;
    loop {
        round += 1;
        let done = rt.call(&format!("gd{round}"), "get_command", serde_json::json!({"link_id": a_id, "command_id": command_id}));
        if done["result"]["status"] == "succeeded" {
            break;
        }
        assert!(Instant::now() < deadline, "A 的命令没有确认: {done}");
        thread::sleep(Duration::from_millis(30));
    }
    let wrong_link = rt.call("gw", "get_command", serde_json::json!({"link_id": b_id, "command_id": command_id}));
    assert_eq!(wrong_link["error"]["code"], "not_found", "{wrong_link}");

    // 8. 关闭 A 后同端点仍是重复。
    rt.call("xa3", "close", serde_json::json!({"link_id": a_id}));
    rt.wait_phase("da3", &a_id, "disconnected");
    let dup_after = create(&mut rt, "dup2", &endpoint_a);
    assert_eq!(dup_after["error"]["code"], "duplicate_endpoint", "{dup_after}");
    let listed = rt.call("l1", "list_links", serde_json::json!({}));
    assert_eq!(listed["result"]["links"].as_array().unwrap().len(), 2, "{listed}");

    // 10. 关闭 B，关闭 stdin 后退出 0。
    rt.call("xb", "close", serde_json::json!({"link_id": b_id}));
    rt.wait_phase("db", &b_id, "disconnected");
    let (code, stderr) = rt.finish();
    assert_eq!(code, Some(0), "stderr: {stderr}");
    // 运行模式启动会按 docx 段 78 打一条「链路数上限」提示（给出环境变量名与允许范围），
    // 这是唯一允许出现在 stderr 的行；除此之外必须是空的，否则就是诊断输出串进了
    // 控制面进程的 stderr。
    let unexpected: Vec<&str> = stderr
        .lines()
        .filter(|line| !line.trim().is_empty())
        .filter(|line| !line.starts_with("链路数上限 "))
        .collect();
    assert!(unexpected.is_empty(), "stderr 只允许启动上限提示: {unexpected:?}");
}

#[test]
fn 运行模式参数不改变单链路模式() {
    let output = Command::new(env!("CARGO_BIN_EXE_fault-platform-ingest"))
        .args(["--runtime"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2), "--runtime 必须配 --control-stdio");
    let output = Command::new(env!("CARGO_BIN_EXE_fault-platform-ingest"))
        .args(["--runtime", "--control-stdio", "--tcp", "127.0.0.1:9"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2), "--runtime 不能与 --tcp 同用");
}
