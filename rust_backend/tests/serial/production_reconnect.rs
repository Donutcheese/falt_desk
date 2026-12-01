//! 正式 ingest 进程的 TCP 故障、退避和重连。
//! 对端关掉自己的连接；生产代码里不插入假故障。不打开 COM。

#[path = "support/mod.rs"]
mod support;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;
use support::{load_case, unhex, PROBE_DEVICE};

fn ingest_bin() -> std::path::PathBuf {
    let exe = std::env::current_exe().unwrap();
    let bin = exe
        .parent()
        .and_then(|path| path.parent())
        .unwrap()
        .join("fault-platform-ingest.exe");
    assert!(bin.is_file(), "缺少 {}", bin.display());
    bin
}

fn waveform() -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let case = load_case("dart-v1", "dynamic_4151.split_4096_55");
    let head = unhex(case["input"]["chunks_hex"][0].as_str().unwrap());
    let tail = unhex(case["input"]["chunks_hex"][1].as_str().unwrap());
    let ack = unhex(case["output"]["frames"][0]["ack_hex"].as_str().unwrap());
    (head, tail, ack)
}

struct Running {
    child: Child,
    lines: Arc<Mutex<Vec<String>>>,
}

impl Running {
    fn spawn(addr: &str, raw_dir: &std::path::Path) -> Self {
        let mut child = Command::new(ingest_bin())
            .args([
                "--tcp",
                addr,
                "--device-id",
                PROBE_DEVICE,
                "--connect-timeout-ms",
                "800",
                "--raw-dir",
                &raw_dir.display().to_string(),
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("启动正式 ingest");
        let stdout = child.stdout.take().expect("stdout");
        let lines = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&lines);
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                sink.lock().unwrap().push(line);
            }
        });
        Self { child, lines }
    }

    fn snapshot(&self) -> Vec<String> {
        self.lines.lock().unwrap().clone()
    }

    fn wait_for(&mut self, timeout: Duration, mut ready: impl FnMut(&[String]) -> bool) -> Vec<String> {
        let deadline = Instant::now() + timeout;
        loop {
            let lines = self.snapshot();
            if ready(&lines) {
                return lines;
            }
            if self.child.try_wait().ok().flatten().is_some() {
                return lines;
            }
            if Instant::now() >= deadline {
                return lines;
            }
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn stop(mut self) -> Option<i32> {
        let _ = self.child.kill();
        self.child.wait().ok().and_then(|status| status.code())
    }
}

fn json_lines(lines: &[String]) -> Vec<Value> {
    lines
        .iter()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

fn states(rows: &[Value]) -> Vec<Value> {
    rows.iter()
        .filter(|row| row["event"] == "link_state")
        .cloned()
        .collect()
}

fn completed(rows: &[Value]) -> Vec<Value> {
    rows.iter()
        .filter(|row| row["event"] == "frame" && row["completed"] == true)
        .cloned()
        .collect()
}

fn backing_off(rows: &[Value]) -> Vec<Value> {
    states(rows)
        .into_iter()
        .filter(|row| row["phase"] == "fault" && row["reconnect"] == "backing_off")
        .collect()
}

fn read_exact(stream: &mut TcpStream, len: usize) -> Vec<u8> {
    let mut got = Vec::new();
    let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
    let deadline = Instant::now() + Duration::from_secs(3);
    while got.len() < len && Instant::now() < deadline {
        let mut buf = [0u8; 256];
        if let Ok(n) = stream.read(&mut buf) {
            if n == 0 {
                break;
            }
            got.extend_from_slice(&buf[..n]);
        }
    }
    got
}

fn send_wave(stream: &mut TcpStream, head: &[u8], tail: &[u8], ack: &[u8]) {
    stream.write_all(head).unwrap();
    stream.write_all(tail).unwrap();
    stream.flush().unwrap();
    let got = read_exact(stream, ack.len());
    assert_eq!(got, ack, "正式进程必须回冻结 ACK");
}

#[test]
fn 正式进程记录连接状态且空读不是故障() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let raw = std::env::temp_dir().join(format!("ingest-reconnect-idle-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&raw);
    std::fs::create_dir_all(&raw).unwrap();
    let mut running = Running::spawn(&addr.to_string(), &raw);
    let (stream, _) = listener.accept().unwrap();
    let lines = running.wait_for(Duration::from_secs(3), |lines| {
        json_lines(lines).iter().any(|row| {
            row["event"] == "link_state" && row["phase"] == "transport_open"
        })
    });
    let rows = json_lines(&lines);
    let open = states(&rows)
        .into_iter()
        .find(|row| row["phase"] == "transport_open")
        .expect("打开后必须能从正式入口看到 link_state");
    assert!(open["device_online"].is_null());
    assert!(open["protocol_confirmed"].is_null());
    thread::sleep(Duration::from_millis(200));
    let idle = json_lines(&running.snapshot());
    assert!(
        !idle.iter().any(|row| row["event"] == "read_failed"),
        "暂无数据不得记成读故障: {idle:?}"
    );
    assert!(
        !idle
            .iter()
            .any(|row| row["event"] == "link_state" && row["phase"] == "fault"),
        "暂无数据不得进入 Fault"
    );
    drop(stream);
    drop(listener);
    let _ = running.stop();
    let _ = std::fs::remove_dir_all(&raw);
}

#[test]
fn 正式tcp断线后退避重连并再次收波() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let raw = std::env::temp_dir().join(format!("ingest-reconnect-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&raw);
    std::fs::create_dir_all(&raw).unwrap();
    let mut running = Running::spawn(&addr.to_string(), &raw);
    let (head, tail, ack) = waveform();

    let (mut stream, _) = listener.accept().unwrap();
    stream
        .set_read_timeout(Some(Duration::from_millis(50)))
        .unwrap();
    send_wave(&mut stream, &head, &tail, &ack);
    let first = running.wait_for(Duration::from_secs(3), |lines| {
        completed(&json_lines(lines)).len() == 1
    });
    assert_eq!(completed(&json_lines(&first)).len(), 1, "{first:?}");

    stream.write_all(&head).unwrap();
    stream.flush().unwrap();
    stream.shutdown(Shutdown::Both).unwrap();
    drop(stream);
    drop(listener);

    let faulted = running.wait_for(Duration::from_secs(20), |lines| {
        backing_off(&json_lines(lines))
            .iter()
            .filter_map(|row| row["wait_ms"].as_i64())
            .collect::<Vec<_>>()
            .windows(4)
            .any(|window| window == [1_000, 2_000, 4_000, 5_000])
    });
    let rows = json_lines(&faulted);
    let waits: Vec<i64> = backing_off(&rows)
        .iter()
        .filter_map(|row| row["wait_ms"].as_i64())
        .collect();
    assert!(
        waits.windows(4).any(|window| window == [1_000, 2_000, 4_000, 5_000]),
        "退避必须按 1/2/4/5 秒，实际 {waits:?}\n{faulted:?}"
    );
    assert_eq!(completed(&rows).len(), 1, "半包不得变成完整波形: {faulted:?}");
    let fault_rows = backing_off(&rows);
    let first_fault = fault_rows[0].clone();
    let generation = first_fault["generation"].as_u64().unwrap();
    let scheduled = first_fault["next_attempt_at_ms"].as_i64().unwrap();
    let repeats = states(&rows)
        .into_iter()
        .filter(|row| {
            row["generation"].as_u64() == Some(generation)
                && row["next_attempt_at_ms"].as_i64() == Some(scheduled)
        })
        .count();
    assert_eq!(repeats, 1, "同一次故障不得重复改代次或推迟首次退避");

    let openings: Vec<i64> = states(&rows)
        .into_iter()
        .filter(|row| row["phase"] == "opening")
        .filter_map(|row| row["t_ms"].as_i64())
        .collect();
    let faults: Vec<(i64, i64)> = backing_off(&rows)
        .iter()
        .filter_map(|row| Some((row["t_ms"].as_i64()?, row["next_attempt_at_ms"].as_i64()?)))
        .collect();
    for (fault_at, due) in faults.iter().take(3) {
        let next_open = openings.iter().find(|stamp| **stamp >= *fault_at);
        let Some(opened_at) = next_open else {
            continue;
        };
        assert!(
            *opened_at + 50 >= *due && *opened_at <= *due + 500,
            "下一次打开必须落在计划时刻附近: fault={fault_at} due={due} open={opened_at}"
        );
    }

    let restored = TcpListener::bind(addr).expect("恢复监听");
    let (mut again, _) = restored.accept().unwrap();
    again
        .set_read_timeout(Some(Duration::from_millis(50)))
        .unwrap();
    let reopened = running.wait_for(Duration::from_secs(8), |lines| {
        json_lines(lines).iter().any(|row| {
            row["event"] == "link_state"
                && row["phase"] == "transport_open"
                && row["generation"].as_u64().unwrap_or(0) > generation
        })
    });
    assert!(
        json_lines(&reopened).iter().any(|row| {
            row["event"] == "link_state" && row["phase"] == "transport_open"
        }),
        "恢复监听后必须打开新代次: {reopened:?}"
    );
    thread::sleep(Duration::from_millis(250));
    let quiet = json_lines(&running.snapshot());
    let quiet_faults = backing_off(&quiet).len();
    thread::sleep(Duration::from_millis(200));
    assert_eq!(
        backing_off(&json_lines(&running.snapshot())).len(),
        quiet_faults,
        "新连接的空读不得沿用旧故障"
    );

    send_wave(&mut again, &head, &tail, &ack);
    let second = running.wait_for(Duration::from_secs(3), |lines| {
        completed(&json_lines(lines)).len() == 2
    });
    let done = completed(&json_lines(&second));
    assert_eq!(done.len(), 2, "{second:?}");
    assert_eq!(done[0]["samples_sha256"], done[1]["samples_sha256"]);
    assert!(done[0]["samples"].as_u64().unwrap_or(0) > 0);

    again.shutdown(Shutdown::Both).unwrap();
    drop(again);
    let again_fault = running.wait_for(Duration::from_secs(3), |lines| {
        backing_off(&json_lines(lines))
            .iter()
            .any(|row| row["wait_ms"].as_i64() == Some(1_000) && row["generation"].as_u64().unwrap_or(0) > generation)
    });
    let fresh_rows = backing_off(&json_lines(&again_fault));
    let fresh = fresh_rows
        .iter()
        .rev()
        .find(|row| row["wait_ms"].as_i64() == Some(1_000))
        .expect("新故障仍要上报")
        .clone();
    let fresh_generation = fresh["generation"].as_u64().unwrap();
    let fresh_due = fresh["next_attempt_at_ms"].as_i64().unwrap();
    thread::sleep(Duration::from_millis(200));
    let observed = json_lines(&running.snapshot());
    assert!(
        states(&observed).iter().any(|row| {
            row["generation"].as_u64() == Some(fresh_generation)
                && row["next_attempt_at_ms"].as_i64() == Some(fresh_due)
        })
    );
    assert_eq!(
        states(&observed)
            .iter()
            .filter(|row| {
                row["generation"].as_u64() == Some(fresh_generation)
                    && row["phase"] == "fault"
                    && row["next_attempt_at_ms"].as_i64() == Some(fresh_due)
            })
            .count(),
        1,
        "重复观察不得改写首次重连安排"
    );

    let code = running.stop();
    assert!(code.is_some(), "必须取到子进程退出码");
    let _ = std::fs::remove_dir_all(&raw);
}
