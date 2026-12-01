//! 正式进程的本机 stdio 控制。不打开真实串口。

#[path = "support/mod.rs"]
mod support;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
#[cfg(windows)]
use std::os::windows::io::AsRawHandle;
#[cfg(target_os = "linux")]
use std::os::unix::io::AsRawFd;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use ingest::links::cli::{select_mode, IngestMode};
use serde_json::Value;
use support::{device_hex, PROBE_DEVICE};

const OTHER_DEVICE: &str = "DEV-OTHER-0000002";

struct Session {
    child: Child,
    stdin: Option<std::process::ChildStdin>,
    lines: Arc<Mutex<Vec<String>>>,
    device: std::net::TcpStream,
}

impl Session {
    fn request(&mut self, id: &str, body: &str) -> Value {
        let stdin = self.stdin.as_mut().unwrap();
        writeln!(stdin, "{body}").unwrap();
        stdin.flush().unwrap();
        self.wait_response(id, Duration::from_secs(3))
    }

    fn wait_response(&self, id: &str, timeout: Duration) -> Value {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            let lines = self.lines.lock().unwrap();
            if let Some(found) = lines.iter().rev().find_map(|line| {
                let value: Value = serde_json::from_str(line).ok()?;
                if value["type"] == "control_response" && value["request_id"] == id {
                    Some(value)
                } else {
                    None
                }
            }) {
                return found;
            }
            drop(lines);
            thread::sleep(Duration::from_millis(20));
        }
        panic!("等待响应 {id} 超时");
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        reap_child(&mut self.child, &mut None);
    }
}

/// 只回收本测试启动的子进程。失败或超时时终止它，并用有限等待取回退出码。
struct TestChild {
    child: Child,
    reaped: Option<Option<i32>>,
}

impl TestChild {
    fn new(child: Child) -> Self {
        Self {
            child,
            reaped: None,
        }
    }

    fn running(&mut self) -> bool {
        if self.reaped.is_some() {
            return false;
        }
        match self.child.try_wait() {
            Ok(Some(status)) => {
                self.reaped = Some(status.code());
                false
            }
            Ok(None) => true,
            Err(error) => panic!("查询子进程失败: {error}"),
        }
    }

    /// `Ok` 是进程已经结束时的退出码。`Err` 表示期限到了仍在运行，调用方的 Drop 会终止它。
    fn wait_bounded(&mut self, timeout: Duration) -> Result<Option<i32>, Option<i32>> {
        let started = Instant::now();
        loop {
            if let Some(code) = self.reaped {
                return Ok(code);
            }
            match self.child.try_wait() {
                Ok(Some(status)) => {
                    let code = status.code();
                    self.reaped = Some(code);
                    return Ok(code);
                }
                Ok(None) if started.elapsed() >= timeout => return Err(None),
                Ok(None) => thread::sleep(Duration::from_millis(10)),
                Err(error) => panic!("查询子进程失败: {error}"),
            }
        }
    }
}

impl Drop for TestChild {
    fn drop(&mut self) {
        reap_child(&mut self.child, &mut self.reaped);
    }
}

fn reap_child(child: &mut Child, reaped: &mut Option<Option<i32>>) {
    if reaped.is_some() {
        return;
    }
    let _ = child.kill();
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        match child.try_wait() {
            Ok(Some(status)) => {
                *reaped = Some(status.code());
                return;
            }
            Ok(None) => thread::sleep(Duration::from_millis(10)),
            Err(_) => return,
        }
    }
}

struct PipeFill {
    available: u32,
    capacity: u32,
}

#[cfg(windows)]
fn stdout_pipe_fill(pipe: &impl AsRawHandle) -> PipeFill {
    #[link(name = "kernel32")]
    extern "system" {
        fn PeekNamedPipe(
            handle: *mut std::ffi::c_void,
            buffer: *mut u8,
            buffer_size: u32,
            bytes_read: *mut u32,
            total_bytes_avail: *mut u32,
            bytes_left: *mut u32,
        ) -> i32;
        fn GetNamedPipeInfo(
            handle: *mut std::ffi::c_void,
            flags: *mut u32,
            out_buffer_size: *mut u32,
            in_buffer_size: *mut u32,
            max_instances: *mut u32,
        ) -> i32;
    }
    let handle = pipe.as_raw_handle();
    let mut available = 0u32;
    let mut outbound = 0u32;
    let mut inbound = 0u32;
    // SAFETY: 句柄是本测试仍持有的子进程标准输出读端，两个查询都不写缓冲区。
    let peeked = unsafe {
        PeekNamedPipe(
            handle,
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            &mut available,
            std::ptr::null_mut(),
        )
    };
    let informed = unsafe {
        GetNamedPipeInfo(
            handle,
            std::ptr::null_mut(),
            &mut outbound,
            &mut inbound,
            std::ptr::null_mut(),
        )
    };
    assert!(peeked != 0 && informed != 0, "无法查询标准输出管道");
    PipeFill {
        available,
        capacity: inbound.max(outbound),
    }
}

#[cfg(target_os = "linux")]
fn stdout_pipe_fill(pipe: &impl AsRawFd) -> PipeFill {
    use std::os::raw::{c_int, c_ulong};
    extern "C" {
        fn ioctl(fd: c_int, request: c_ulong, ...) -> c_int;
        fn fcntl(fd: c_int, cmd: c_int, ...) -> c_int;
    }
    const FIONREAD: c_ulong = 0x541B;
    const F_GETPIPE_SZ: c_int = 1032;
    let fd = pipe.as_raw_fd();
    let mut available = 0i32;
    // SAFETY: FIONREAD 只读管道已缓冲字节数，不修改读指针。
    let ok = unsafe { ioctl(fd, FIONREAD, &mut available as *mut i32) };
    assert_eq!(ok, 0, "无法查询标准输出管道");
    let capacity = unsafe { fcntl(fd, F_GETPIPE_SZ) };
    assert!(capacity > 0, "无法读取标准输出管道容量");
    PipeFill {
        available: available.max(0) as u32,
        capacity: capacity as u32,
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
compile_error!("control_stdio 测试需要 Windows 或 Linux 管道查询");

fn read_stdout_line(
    pipe: &mut std::process::ChildStdout,
    pending: &mut Vec<u8>,
    deadline: Instant,
) -> Option<String> {
    loop {
        if let Some(pos) = pending.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = pending.drain(..=pos).collect();
            return Some(
                String::from_utf8_lossy(&line)
                    .trim_end_matches(['\r', '\n'])
                    .to_string(),
            );
        }
        if Instant::now() >= deadline {
            return None;
        }
        let fill = stdout_pipe_fill(pipe);
        if fill.available == 0 {
            thread::sleep(Duration::from_millis(10));
            continue;
        }
        let mut buf = vec![0u8; fill.available.min(4096) as usize];
        match pipe.read(&mut buf) {
            Ok(0) => return None,
            Ok(n) => pending.extend_from_slice(&buf[..n]),
            Err(_) => return None,
        }
    }
}

fn undelivered_count(text: &str) -> Option<usize> {
    let marker = "仍有 ";
    let start = text.find(marker)? + marker.len();
    let digits: String = text[start..]
        .chars()
        .take_while(|ch| ch.is_ascii_digit())
        .collect();
    digits.parse().ok()
}

fn ingest_bin() -> std::path::PathBuf {
    let exe = std::env::current_exe().unwrap();
    exe.parent()
        .and_then(|path| path.parent())
        .unwrap()
        .join("fault-platform-ingest.exe")
}

fn start() -> Session {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let mut child = Command::new(ingest_bin())
        .args([
            "--tcp",
            &address.to_string(),
            "--device-id",
            PROBE_DEVICE,
            "--connect-timeout-ms",
            "1000",
            "--control-stdio",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let lines = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&lines);
    thread::spawn(move || {
        for text in BufReader::new(stdout).lines().map_while(Result::ok) {
            sink.lock().unwrap().push(text);
        }
    });
    let (device, _) = listener.accept().unwrap();
    device
        .set_read_timeout(Some(Duration::from_millis(200)))
        .unwrap();
    device
        .set_write_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    Session {
        child,
        stdin: Some(stdin),
        lines,
        device,
    }
}

fn heartbeat() -> Vec<u8> {
    protocol_core::build_frame(
        PROBE_DEVICE,
        protocol_core::FRAME_WORK_STATUS,
        protocol_core::WS_HEARTBEAT,
        &[],
    )
    .unwrap()
}

fn manual_body(id: &str, key: &str, device: &str, packet: u8) -> String {
    format!(
        r#"{{"request_id":"{id}","method":"submit","params":{{"idempotency_key":"{key}","command":{{"kind":"manual","device_id":"{device}","protocol_device_id_hex":"{hex}","packet_type":{packet}}}}}}}"#,
        hex = device_hex(device),
    )
}

fn read_available(stream: &mut std::net::TcpStream) -> Vec<u8> {
    let mut all = Vec::new();
    let mut buf = [0u8; 1024];
    let deadline = Instant::now() + Duration::from_millis(600);
    while Instant::now() < deadline {
        match stream.read(&mut buf) {
            Ok(0) | Err(_) => thread::sleep(Duration::from_millis(20)),
            Ok(n) => all.extend_from_slice(&buf[..n]),
        }
    }
    all
}

#[test]
fn 控制开关只附在串口或_tcp_模式上() {
    let args = |list: &[&str]| {
        list.iter()
            .map(|item| (*item).to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        select_mode(&args(&["--tcp", "127.0.0.1:9", "--control-stdio"])),
        IngestMode::TcpClient
    );
    assert_eq!(
        select_mode(&args(&["--serial", "COM7", "--control-stdio"])),
        IngestMode::Serial
    );
    assert!(matches!(
        select_mode(&args(&["--control-stdio"])),
        IngestMode::Rejected(_)
    ));
}

#[test]
fn 无证据拒绝_真实帧后命令只写一次并在应答后成功() {
    let mut session = start();
    let denied = session.request(
        "deny",
        &manual_body("deny", "no-evidence", PROBE_DEVICE, 11),
    );
    assert_eq!(denied["ok"], false);
    assert_eq!(denied["error"]["code"], "link_unavailable");
    assert_eq!(denied["error"]["message"], "no_protocol_evidence");
    assert!(
        read_available(&mut session.device).is_empty(),
        "无证据时设备侧必须是 0 字节"
    );
    session.device.write_all(&heartbeat()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut bound = session.request(
        "see",
        r#"{"request_id":"see","method":"get_link","params":{}}"#,
    );
    while bound["result"]["observed_device_raw_hex"].is_null() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(30));
        bound = session.request(
            "see",
            r#"{"request_id":"see","method":"get_link","params":{}}"#,
        );
    }
    assert!(
        bound["result"]["observed_device_raw_hex"].is_string(),
        "{bound}"
    );
    assert!(bound["result"]["device_online"].is_null());
    assert!(bound["result"]["protocol_confirmed"].is_null());
    let queued = session.request("sub", &manual_body("sub", "manual-001", PROBE_DEVICE, 11));
    assert_eq!(queued["ok"], true, "{queued}");
    assert_eq!(queued["result"]["status"], "queued");
    let command_id = queued["result"]["command_id"].as_str().unwrap().to_string();
    let written = read_available(&mut session.device);
    assert!(
        written.windows(2).any(|pair| pair == [0x03, 0x0B]),
        "命令应写出一次: {written:?}"
    );
    let again = read_available(&mut session.device);
    assert!(
        again.is_empty(),
        "同一命令不得再写，额外 {} 字节",
        again.len()
    );
    let sent = session.request("get1", &format!(r#"{{"request_id":"get1","method":"get_command","params":{{"command_id":"{command_id}"}}}}"#));
    assert_eq!(sent["result"]["status"], "sent");
    assert!(sent["result"]["sent_at_ms"].as_i64().is_some());
    let ack = protocol_core::build_frame(
        PROBE_DEVICE,
        protocol_core::FRAME_CONTROL_ACK,
        0x55,
        &[0u8; 600],
    )
    .unwrap();
    session.device.write_all(&ack).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut done = session.request("get2", &format!(r#"{{"request_id":"get2","method":"get_command","params":{{"command_id":"{command_id}"}}}}"#));
    while done["result"]["status"] != "succeeded" && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(50));
        done = session.request("get3", &format!(r#"{{"request_id":"get3","method":"get_command","params":{{"command_id":"{command_id}"}}}}"#));
    }
    assert_eq!(done["result"]["status"], "succeeded", "{done}");
    assert_eq!(done["result"]["confirmation"]["command_id"], command_id);
    assert!(done["result"]["confirmation"]["observed_at_ms"]
        .as_i64()
        .is_some());
}

#[test]
fn 排队取消不写出_发送后取消保留发送时间且不追加停止帧() {
    let mut session = start();
    session.device.write_all(&heartbeat()).unwrap();
    thread::sleep(Duration::from_millis(200));
    let _ = read_available(&mut session.device);
    let queued_line = manual_body("sub", "cancel-q", PROBE_DEVICE, 9);
    let stdin = session.stdin.as_mut().unwrap();
    write!(
        stdin,
        "{queued_line}\n{{\"request_id\":\"can\",\"method\":\"cancel\",\"params\":{{\"command_id\":\"c1-000001\"}}}}\n"
    )
    .unwrap();
    stdin.flush().unwrap();
    let queued = session.wait_response("sub", Duration::from_secs(2));
    assert_eq!(queued["result"]["command_id"], "c1-000001", "{queued}");
    let cancelled = session.wait_response("can", Duration::from_secs(2));
    assert_eq!(cancelled["result"]["status"], "cancelled");
    assert!(cancelled["result"]["sent_at_ms"].is_null());
    thread::sleep(Duration::from_millis(300));
    let bytes = read_available(&mut session.device);
    assert!(bytes.is_empty(), "排队取消后设备侧仍是 0 字节: {bytes:?}");
    let sent_submit = session.request("sub2", &manual_body("sub2", "cancel-s", PROBE_DEVICE, 10));
    let sent_id = sent_submit["result"]["command_id"]
        .as_str()
        .unwrap()
        .to_string();
    let written = read_available(&mut session.device);
    assert!(!written.is_empty());
    let after = session.request(
        "can2",
        &format!(
            r#"{{"request_id":"can2","method":"cancel","params":{{"command_id":"{sent_id}"}}}}"#
        ),
    );
    assert_eq!(after["result"]["status"], "cancelled");
    let sent_at = after["result"]["sent_at_ms"].clone();
    assert!(sent_at.as_i64().is_some());
    let repeat = session.request(
        "can3",
        &format!(
            r#"{{"request_id":"can3","method":"cancel","params":{{"command_id":"{sent_id}"}}}}"#
        ),
    );
    assert_eq!(repeat["result"]["sent_at_ms"], sent_at);
    assert_eq!(
        repeat["result"]["finished_at_ms"],
        after["result"]["finished_at_ms"]
    );
    assert_eq!(read_available(&mut session.device).len(), 0);
    let terminal = session.request("sub3", &manual_body("sub3", "done", PROBE_DEVICE, 11));
    let done_id = terminal["result"]["command_id"].as_str().unwrap();
    let ack = protocol_core::build_frame(
        PROBE_DEVICE,
        protocol_core::FRAME_CONTROL_ACK,
        0x55,
        &[0u8; 600],
    )
    .unwrap();
    session.device.write_all(&ack).unwrap();
    thread::sleep(Duration::from_millis(400));
    let refuse = session.request(
        "can4",
        &format!(
            r#"{{"request_id":"can4","method":"cancel","params":{{"command_id":"{done_id}"}}}}"#
        ),
    );
    assert_eq!(refuse["ok"], false);
    assert_eq!(refuse["error"]["code"], "command_finished");
}

#[test]
fn 幂等重放冲突错设备与到期都不成功() {
    let mut session = start();
    session.device.write_all(&heartbeat()).unwrap();
    thread::sleep(Duration::from_millis(200));
    let first = session.request("a", &manual_body("a", "same", PROBE_DEVICE, 9));
    let replay = session.request("b", &manual_body("b", "same", PROBE_DEVICE, 9));
    assert_eq!(replay["result"]["replayed"], true);
    assert_eq!(
        replay["result"]["command_id"],
        first["result"]["command_id"]
    );
    let conflict = session.request("c", &manual_body("c", "same", PROBE_DEVICE, 10));
    assert_eq!(conflict["error"]["code"], "idempotency_conflict");
    let command_id = first["result"]["command_id"].as_str().unwrap();
    let _ = session.request("cancel-first", &format!(r#"{{"request_id":"cancel-first","method":"cancel","params":{{"command_id":"{command_id}"}}}}"#));
    let wrong = session.request("d", &manual_body("d", "other", OTHER_DEVICE, 9));
    assert_eq!(wrong["error"]["code"], "device_mismatch");
    let fresh = session.request(
        "fresh",
        &manual_body("fresh", "wait-timeout", PROBE_DEVICE, 9),
    );
    thread::sleep(Duration::from_secs(11));
    let id = fresh["result"]["command_id"].as_str().unwrap();
    let timed = session.request(
        "e",
        &format!(r#"{{"request_id":"e","method":"get_command","params":{{"command_id":"{id}"}}}}"#),
    );
    assert_eq!(timed["result"]["status"], "timed_out", "{timed}");
    assert!(timed["result"]["confirmation"].is_null());
}

#[test]
fn 断线重连后旧证据不能继续准入() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let mut owned = TestChild::new(
        Command::new(ingest_bin())
            .args([
                "--tcp",
                &address.to_string(),
                "--device-id",
                PROBE_DEVICE,
                "--connect-timeout-ms",
                "800",
                "--control-stdio",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut stdin = owned.child.stdin.take().unwrap();
    let stdout = owned.child.stdout.take().unwrap();
    let lines = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&lines);
    thread::spawn(move || {
        for text in BufReader::new(stdout).lines().map_while(Result::ok) {
            sink.lock().unwrap().push(text);
        }
    });
    let (mut first, _) = listener.accept().unwrap();
    first.write_all(&heartbeat()).unwrap();
    thread::sleep(Duration::from_millis(300));
    writeln!(
        stdin,
        "{}",
        manual_body("ok", "before-drop", PROBE_DEVICE, 9)
    )
    .unwrap();
    drop(first);
    let (mut second, _) = listener.accept().unwrap();
    second
        .set_read_timeout(Some(Duration::from_millis(200)))
        .unwrap();
    writeln!(
        stdin,
        "{}",
        manual_body("late", "after-drop", PROBE_DEVICE, 9)
    )
    .unwrap();
    thread::sleep(Duration::from_millis(400));
    let text = lines.lock().unwrap().join("\n");
    assert!(text.contains("no_protocol_evidence"), "{text}");
    second.write_all(&heartbeat()).unwrap();
    thread::sleep(Duration::from_millis(300));
    writeln!(
        stdin,
        "{}",
        manual_body("again", "after-frame", PROBE_DEVICE, 9)
    )
    .unwrap();
    thread::sleep(Duration::from_millis(500));
    let text = lines.lock().unwrap().join("\n");
    assert!(text.contains("\"request_id\":\"again\""), "{text}");
    assert!(text.contains("\"status\":\"queued\""), "{text}");
    let _ = owned;
}

#[test]
fn 五种命令都能映射并写出_坏行不阻塞后续查询() {
    let mut session = start();
    session.device.write_all(&heartbeat()).unwrap();
    thread::sleep(Duration::from_millis(200));
    let debug = protocol_core::build_frame(PROBE_DEVICE, 0x03, 0x01, &[]).unwrap();
    let debug_hex = debug
        .iter()
        .map(|byte| format!("{byte:02X}"))
        .collect::<String>();
    let commands = [
        format!(
            r#"{{"kind":"param_read","device_id":"{PROBE_DEVICE}","protocol_device_id_hex":"{}"}}"#,
            device_hex(PROBE_DEVICE)
        ),
        format!(
            r#"{{"kind":"reset","device_id":"{PROBE_DEVICE}","protocol_device_id_hex":"{}"}}"#,
            device_hex(PROBE_DEVICE)
        ),
        format!(
            r#"{{"kind":"param_set","device_id":"{PROBE_DEVICE}","protocol_device_id_hex":"{}","parameters":[{}]}}"#,
            device_hex(PROBE_DEVICE),
            (1..=10)
                .map(|code| format!(r#"{{"code":{code},"value":{code}}}"#))
                .collect::<Vec<_>>()
                .join(",")
        ),
        format!(
            r#"{{"kind":"manual","device_id":"{PROBE_DEVICE}","protocol_device_id_hex":"{}","packet_type":9}}"#,
            device_hex(PROBE_DEVICE)
        ),
        format!(
            r#"{{"kind":"debug_frame","device_id":"{PROBE_DEVICE}","protocol_device_id_hex":"{}","frame_hex":"{debug_hex}"}}"#,
            device_hex(PROBE_DEVICE)
        ),
    ];
    for (index, command) in commands.iter().enumerate() {
        let id = format!("k{index}");
        let response = session.request(&id, &format!(r#"{{"request_id":"{id}","method":"submit","params":{{"idempotency_key":"kind-{index}","command":{command}}}}}"#));
        assert_eq!(response["ok"], true, "{response}");
        let bytes = read_available(&mut session.device);
        assert!(!bytes.is_empty(), "第 {index} 种命令没有写出");
        let command_id = response["result"]["command_id"].as_str().unwrap();
        let cancel_id = format!("c{index}");
        let cancelled = session.request(&cancel_id, &format!(r#"{{"request_id":"{cancel_id}","method":"cancel","params":{{"command_id":"{command_id}"}}}}"#));
        assert_eq!(cancelled["ok"], true, "{cancelled}");
    }
    let stdin = session.stdin.as_mut().unwrap();
    stdin
        .write_all(b"{not-json\n{\"request_id\":\"bad\",\"method\":\"nope\",\"params\":{}}\n")
        .unwrap();
    stdin.flush().unwrap();
    let link = session.request(
        "alive",
        r#"{"request_id":"alive","method":"get_link","params":{}}"#,
    );
    assert_eq!(link["ok"], true, "{link}");
}

#[test]
fn 半行超长和不读取标准输出时设备应答仍继续() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let mut owned = TestChild::new(
        Command::new(ingest_bin())
            .args([
                "--tcp",
                &address.to_string(),
                "--device-id",
                PROBE_DEVICE,
                "--connect-timeout-ms",
                "1000",
                "--control-stdio",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut stdin = owned.child.stdin.take().unwrap();
    let stdout = owned.child.stdout.take().unwrap();
    let (mut device, _) = listener.accept().unwrap();
    device
        .set_read_timeout(Some(Duration::from_millis(200)))
        .unwrap();
    stdin.write_all(br#"{"request_id":"half""#).unwrap();
    stdin.flush().unwrap();
    let case = support::load_case("dart-v1", "dynamic_4151.split_4096_55");
    let head = support::unhex(case["input"]["chunks_hex"][0].as_str().unwrap());
    let tail = support::unhex(case["input"]["chunks_hex"][1].as_str().unwrap());
    let ack = support::unhex(case["output"]["frames"][0]["ack_hex"].as_str().unwrap());
    device.write_all(&head).unwrap();
    device.write_all(&tail).unwrap();
    let mut received = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(3);
    while received.len() < ack.len() && Instant::now() < deadline {
        let mut buf = [0u8; 128];
        if let Ok(n) = device.read(&mut buf) {
            received.extend_from_slice(&buf[..n]);
        }
    }
    assert!(
        received
            .windows(ack.len())
            .any(|window| window == ack.as_slice()),
        "不读取标准输出时应答仍应写出"
    );
    let lines = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&lines);
    thread::spawn(move || {
        for text in BufReader::new(stdout).lines().map_while(Result::ok) {
            sink.lock().unwrap().push(text);
        }
    });
    let mut huge = vec![b'y'; 256 * 1024];
    huge.push(b'\n');
    stdin.write_all(&huge).unwrap();
    stdin
        .write_all(br#"{"request_id":"half","method":"get_link","params":{}}"#)
        .unwrap();
    stdin.write_all(b"\n").unwrap();
    stdin.flush().unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut saw = false;
    while Instant::now() < deadline {
        if lines
            .lock()
            .unwrap()
            .iter()
            .any(|line| line.contains("\"request_id\":\"half\""))
        {
            saw = true;
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert!(saw, "超长行之后的查询没有响应");
    let _ = owned;
}

#[test]
fn 主动关闭后进程仍可查询且超过退避上限不再打开() {
    let mut session = start();
    let before = session.request(
        "link",
        r#"{"request_id":"link","method":"get_link","params":{}}"#,
    );
    assert_eq!(before["result"]["phase"], "transport_open");
    let closed = session.request(
        "bye",
        r#"{"request_id":"bye","method":"close","params":{}}"#,
    );
    assert_eq!(closed["ok"], true, "{closed}");
    assert_eq!(closed["result"]["phase"], "disconnected");
    assert_eq!(closed["result"]["close_outcome"], "accepted");
    let accepted_at = closed["result"]["close_accepted_at_ms"].clone();
    thread::sleep(Duration::from_secs(6));
    assert!(
        session.child.try_wait().unwrap().is_none(),
        "关闭后进程必须仍然存活"
    );
    let again = session.request(
        "link2",
        r#"{"request_id":"link2","method":"get_link","params":{}}"#,
    );
    assert_eq!(again["result"]["phase"], "disconnected");
    assert_ne!(again["result"]["phase"], "opening");
    assert_ne!(again["result"]["reconnect"], "backing_off");
    assert_eq!(again["result"]["close_accepted_at_ms"], accepted_at);
    let repeat = session.request(
        "bye2",
        r#"{"request_id":"bye2","method":"close","params":{}}"#,
    );
    assert_eq!(repeat["result"]["close_outcome"], "already_disconnected");
    assert_eq!(repeat["result"]["close_accepted_at_ms"], accepted_at);
    drop(session.stdin.take());
    let started = Instant::now();
    let code = loop {
        match session.child.try_wait() {
            Ok(Some(status)) => break status.code(),
            Ok(None) if started.elapsed() >= Duration::from_secs(5) => {
                panic!("关闭后 EOF 退出超时")
            }
            Ok(None) => thread::sleep(Duration::from_millis(10)),
            Err(error) => panic!("查询子进程失败: {error}"),
        }
    };
    assert_eq!(code, Some(0));
    std::mem::forget(session);
}

fn batch_then_eof(close_at: usize, bad_line: bool) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let mut owned = TestChild::new(
        Command::new(ingest_bin())
            .args([
                "--tcp",
                &address.to_string(),
                "--device-id",
                PROBE_DEVICE,
                "--connect-timeout-ms",
                "1000",
                "--control-stdio",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let (_peer, _) = listener.accept().unwrap();
    let mut body = String::new();
    let mut expected = 24usize;
    if bad_line {
        body.push_str("{bad}\n");
        expected += 1;
    }
    for index in 0..24 {
        if index == close_at {
            body.push_str(&format!(
                r#"{{"request_id":"q{index}","method":"close","params":{{}}}}"#
            ));
        } else {
            body.push_str(&format!(
                r#"{{"request_id":"q{index}","method":"get_link","params":{{}}}}"#
            ));
        }
        body.push('\n');
    }
    owned
        .child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(body.as_bytes())
        .unwrap();
    drop(owned.child.stdin.take());
    let stdout = owned.child.stdout.take().unwrap();
    let stderr = owned.child.stderr.take().unwrap();
    let stdout_task = thread::spawn(move || {
        let mut buf = Vec::new();
        let mut stdout = stdout;
        let _ = stdout.read_to_end(&mut buf);
        buf
    });
    let stderr_task = thread::spawn(move || stderr_to_vec(stderr));
    let code = match owned.wait_bounded(Duration::from_secs(5)) {
        Ok(code) => code,
        Err(_) => {
            let cleaned = {
                reap_child(&mut owned.child, &mut owned.reaped);
                owned.reaped.flatten()
            };
            let _ = stdout_task.join();
            let _ = stderr_task.join();
            panic!("EOF 退出超时，清理退出码={cleaned:?}");
        }
    };
    let stdout_bytes = stdout_task.join().expect("读取标准输出失败");
    let stderr_bytes = stderr_task.join().expect("读取标准错误失败");
    let text = String::from_utf8_lossy(&stdout_bytes);
    let err = String::from_utf8_lossy(&stderr_bytes);
    assert_eq!(code, Some(0), "{err}");
    let responses = text
        .lines()
        .filter(|line| {
            line.contains("\"type\":\"control_response\"")
                || line.contains("\"type\": \"control_response\"")
        })
        .count();
    assert_eq!(responses, expected, "{text}");
}

#[test]
fn 超过十六条的已入队请求在_eof_后仍全部响应() {
    batch_then_eof(0, false);
    batch_then_eof(12, true);
    batch_then_eof(23, false);
}

#[test]
fn 标准输出写满后采集继续且恢复读取后能退出() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let mut owned = TestChild::new(
        Command::new(ingest_bin())
            .args([
                "--tcp",
                &address.to_string(),
                "--device-id",
                PROBE_DEVICE,
                "--connect-timeout-ms",
                "1000",
                "--control-stdio",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut stdin = owned.child.stdin.take().unwrap();
    let stdout = owned.child.stdout.take().unwrap();
    let (mut device, _) = listener.accept().unwrap();
    device
        .set_read_timeout(Some(Duration::from_millis(200)))
        .unwrap();
    let mut flood = String::new();
    for index in 0..80 {
        flood.push_str(&format!(
            r#"{{"request_id":"f{index}","method":"get_link","params":{{}}}}"#
        ));
        flood.push('\n');
    }
    stdin.write_all(flood.as_bytes()).unwrap();
    stdin.flush().unwrap();
    thread::sleep(Duration::from_millis(200));
    let case = support::load_case("dart-v1", "dynamic_4151.split_4096_55");
    let head = support::unhex(case["input"]["chunks_hex"][0].as_str().unwrap());
    let tail = support::unhex(case["input"]["chunks_hex"][1].as_str().unwrap());
    let ack = support::unhex(case["output"]["frames"][0]["ack_hex"].as_str().unwrap());
    device.write_all(&head).unwrap();
    device.write_all(&tail).unwrap();
    let mut received = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(3);
    while received.len() < ack.len() && Instant::now() < deadline {
        let mut buf = [0u8; 128];
        if let Ok(n) = device.read(&mut buf) {
            received.extend_from_slice(&buf[..n]);
        }
    }
    assert!(
        received
            .windows(ack.len())
            .any(|window| window == ack.as_slice()),
        "管道写满后 ACK 仍应写出"
    );
    let lines = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&lines);
    thread::spawn(move || {
        for text in BufReader::new(stdout).lines().map_while(Result::ok) {
            sink.lock().unwrap().push(text);
        }
    });
    let response_deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < response_deadline {
        if lines
            .lock()
            .unwrap()
            .iter()
            .any(|line| line.contains("\"request_id\":\"f0\""))
        {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert!(lines
        .lock()
        .unwrap()
        .iter()
        .any(|line| line.contains("\"request_id\":\"f0\"") && line.contains("\"ok\":true")));
    stdin
        .write_all(b"{\"request_id\":\"bye\",\"method\":\"close\",\"params\":{}}\n")
        .unwrap();
    drop(stdin);
    let code = owned
        .wait_bounded(Duration::from_secs(5))
        .unwrap_or_else(|_| panic!("恢复读取后退出超时"));
    assert_eq!(code, Some(0));
}

/// 关闭读端制造 BrokenPipe。这不是管道写满：断管后不再接收新的 close，采集继续。
#[test]
fn 输出读端关闭后采集继续且不把断管当成功退出() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let mut owned = TestChild::new(
        Command::new(ingest_bin())
            .args([
                "--tcp",
                &address.to_string(),
                "--device-id",
                PROBE_DEVICE,
                "--connect-timeout-ms",
                "1000",
                "--control-stdio",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut stdin = owned.child.stdin.take().unwrap();
    let stdout = owned.child.stdout.take().unwrap();
    let (mut device, _) = listener.accept().unwrap();
    device
        .set_read_timeout(Some(Duration::from_millis(200)))
        .unwrap();
    device.write_all(&heartbeat()).unwrap();
    let case = support::load_case("dart-v1", "dynamic_4151.split_4096_55");
    let head = support::unhex(case["input"]["chunks_hex"][0].as_str().unwrap());
    let tail = support::unhex(case["input"]["chunks_hex"][1].as_str().unwrap());
    let ack = support::unhex(case["output"]["frames"][0]["ack_hex"].as_str().unwrap());
    drop(stdout);
    device.write_all(&head).unwrap();
    device.write_all(&tail).unwrap();
    let mut received = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(3);
    while received.len() < ack.len() && Instant::now() < deadline {
        let mut buf = [0u8; 128];
        if let Ok(n) = device.read(&mut buf) {
            received.extend_from_slice(&buf[..n]);
        }
    }
    assert!(
        received
            .windows(ack.len())
            .any(|window| window == ack.as_slice()),
        "输出关闭后 ACK 仍应写出"
    );
    assert!(owned.running(), "链路仍打开时不能因输出失败退出");
    stdin
        .write_all(b"{\"request_id\":\"bye\",\"method\":\"close\",\"params\":{}}\n")
        .unwrap();
    drop(stdin);
    thread::sleep(Duration::from_millis(300));
    assert!(owned.running(), "输出已失败时不能处理新的 close，采集继续");
}

/// 先确认 close 已接受且阶段为 disconnected，再停读并保持读端。管道写满后才允许判定未交付退出。
#[test]
fn 读端保留且管道写满时已关闭进程在排空期限内失败退出() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let mut owned = TestChild::new(
        Command::new(ingest_bin())
            .args([
                "--tcp",
                &address.to_string(),
                "--device-id",
                PROBE_DEVICE,
                "--connect-timeout-ms",
                "1000",
                "--control-stdio",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut stdin = owned.child.stdin.take().unwrap();
    let mut stdout = owned.child.stdout.take().unwrap();
    let stderr = owned.child.stderr.take().unwrap();
    let _device = listener.accept().unwrap();
    stdin
        .write_all(b"{\"request_id\":\"bye\",\"method\":\"close\",\"params\":{}}\n")
        .unwrap();
    stdin.flush().unwrap();
    let mut pending = Vec::new();
    let confirm_deadline = Instant::now() + Duration::from_secs(3);
    let mut accepted = false;
    while Instant::now() < confirm_deadline {
        let Some(line) = read_stdout_line(&mut stdout, &mut pending, confirm_deadline) else {
            break;
        };
        if !line.contains("\"request_id\":\"bye\"") {
            continue;
        }
        let value: Value =
            serde_json::from_str(&line).unwrap_or_else(|_| panic!("close 响应不是 JSON: {line}"));
        assert_eq!(value["ok"], true, "{line}");
        assert_eq!(value["result"]["phase"], "disconnected", "{line}");
        assert_eq!(value["result"]["close_outcome"], "accepted", "{line}");
        accepted = true;
        break;
    }
    assert!(accepted, "close 尚未被接受");
    let mut sent = 0usize;
    let mut last_fill = stdout_pipe_fill(&stdout);
    let fill_deadline = Instant::now() + Duration::from_secs(3);
    while last_fill.capacity == 0 || last_fill.available < last_fill.capacity {
        if sent >= 2_000 || Instant::now() >= fill_deadline {
            break;
        }
        for _ in 0..32 {
            let line =
                format!("{{\"request_id\":\"q{sent}\",\"method\":\"get_link\",\"params\":{{}}}}\n");
            stdin.write_all(line.as_bytes()).unwrap();
            sent += 1;
        }
        stdin.flush().unwrap();
        let burst_deadline = Instant::now() + Duration::from_millis(300);
        while Instant::now() < burst_deadline {
            last_fill = stdout_pipe_fill(&stdout);
            if last_fill.capacity > 0 && last_fill.available >= last_fill.capacity {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
    let saw_full = last_fill.capacity > 0 && last_fill.available >= last_fill.capacity;
    assert!(
        saw_full,
        "读端仍在但管道未写满 available={} capacity={} sent={sent}",
        last_fill.available, last_fill.capacity
    );
    drop(stdin);
    let started = Instant::now();
    let code = loop {
        match owned.child.try_wait() {
            Ok(Some(status)) => {
                let exit_code = status.code();
                owned.reaped = Some(exit_code);
                break exit_code;
            }
            Ok(None) if started.elapsed() >= Duration::from_secs(4) => break None,
            Ok(None) => thread::sleep(Duration::from_millis(10)),
            Err(error) => panic!("查询子进程失败: {error}"),
        }
    };
    let timed_out = code.is_none();
    if timed_out {
        reap_child(&mut owned.child, &mut owned.reaped);
    }
    let err_bytes = stderr_to_vec(stderr);
    let text = String::from_utf8_lossy(&err_bytes);
    let elapsed_ms = started.elapsed().as_millis();
    if timed_out {
        panic!(
            "堵住后退出超过期限，清理退出码={:?}，管道 available={} capacity={} 写满={saw_full}，stderr={text}",
            owned.reaped.flatten(),
            last_fill.available,
            last_fill.capacity
        );
    }
    assert!(
        saw_full,
        "读端仍在但管道未写满 available={} capacity={}，stderr={text}",
        last_fill.available, last_fill.capacity
    );
    assert!(
        elapsed_ms >= 800,
        "退出过快，不像排空期限 elapsed_ms={elapsed_ms} stderr={text}"
    );
    assert_eq!(code, Some(4), "{text}");
    let left = undelivered_count(&text).unwrap_or(0);
    assert!(left >= 1 && text.contains("未交付"), "{text}");
    let _ = stdout;
}

fn stderr_to_vec(mut stderr: std::process::ChildStderr) -> Vec<u8> {
    let mut buf = Vec::new();
    let _ = stderr.read_to_end(&mut buf);
    buf
}
