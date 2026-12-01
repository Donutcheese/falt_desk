//! 受控命名管道工装（票 A 无 COM 门禁，Windows 专用）。
//!
//! 管道实例由 py312 子进程用 ctypes 直接调用 Win32 API 创建
//! （`t03_pipe_server.py`）；本模块只负责启动子进程、读 `READY <port>`、
//! 建立 127.0.0.1 控制通道并执行行协议（`SEND/POLL/PING/EXIT`）。
//! 只回收本工装启动的子进程；不读取任何密钥。
#![allow(dead_code)]

use std::io::{BufRead, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

static SEQ: AtomicU64 = AtomicU64::new(1);

pub struct PipeHarness {
    name: String,
    control_reader: Arc<Mutex<std::io::BufReader<TcpStream>>>,
    control_writer: TcpStream,
    from_client: Arc<Mutex<Vec<u8>>>,
    child: Mutex<Option<Child>>,
}

fn python_exe() -> PathBuf {
    if let Ok(custom) = std::env::var("T03_PYTHON") {
        return PathBuf::from(custom);
    }
    PathBuf::from(r"C:\Users\jinni\miniforge3\envs\py312\python.exe")
}

fn script_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/serial/support/t03_pipe_server.py")
}

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn from_hex(text: &str) -> Vec<u8> {
    (0..text.len() / 2)
        .map(|i| u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).unwrap())
        .collect()
}

impl PipeHarness {
    /// 启动管道服务端子进程。`output_capacity` 是「服务端→客户端」缓冲，
    /// `input_capacity` 是「客户端→服务端」缓冲。
    pub fn start(label: &str, output_capacity: u16, input_capacity: u16) -> Self {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let name = format!(r"\\.\pipe\t03_a_{label}_{n}_{}", std::process::id());
        let mut child = Command::new(python_exe())
            .arg(script_path())
            .arg(&name)
            .arg((output_capacity as u32).to_string())
            .arg((input_capacity as u32).to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap_or_else(|error| panic!("启动 py312 管道服务端失败 {name}: {error}"));
        let stdout = child.stdout.take().unwrap();
        let mut stdout = std::io::BufReader::new(stdout);
        let mut line = String::new();
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            line.clear();
            let read = stdout.read_line(&mut line).unwrap_or(0);
            assert!(read > 0 || Instant::now() < deadline, "管道服务端没有输出 READY");
            if line.starts_with("READY ") {
                break;
            }
        }
        let port = line["READY ".len()..].trim().parse::<u16>().unwrap();
        let stream = loop {
            match TcpStream::connect(("127.0.0.1", port)) {
                Ok(connected) => break connected,
                Err(error) => {
                    assert!(Instant::now() < deadline, "控制通道连不上：{error}");
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        };
        let reader = stream.try_clone().unwrap();
        Self {
            name,
            control_reader: Arc::new(Mutex::new(std::io::BufReader::new(reader))),
            control_writer: stream,
            from_client: Arc::new(Mutex::new(Vec::new())),
            child: Mutex::new(Some(child)),
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    fn command(&self, line: &str) -> String {
        let mut writer = &self.control_writer;
        writer.write_all(format!("{line}\n").as_bytes()).unwrap();
        writer.flush().unwrap();
        let mut response = String::new();
        self.control_reader
            .lock()
            .unwrap()
            .read_line(&mut response)
            .unwrap();
        response.trim_end().to_string()
    }

    /// 服务端把 `bytes` 写入管道（客户端读方向）；异步入队。
    pub fn send_to_client(&self, bytes: &[u8]) {
        let response = self.command(&format!("SEND {}", to_hex(bytes)));
        assert_eq!(response, "QUEUED", "{response}");
    }

    /// 轮询客户端写入管道、服务端收到的全部字节（ACK 检查用）。
    pub fn collected_from_client(&self) -> Vec<u8> {
        let response = self.command("POLL");
        let payload = if let Some(rest) = response.strip_prefix("HEX ") {
            rest
        } else if response == "HEX" {
            ""
        } else {
            panic!("意外应答 {response}");
        };
        if !payload.is_empty() {
            self.from_client.lock().unwrap().extend_from_slice(&from_hex(payload));
        }
        self.from_client.lock().unwrap().clone()
    }

    pub fn wait_from_client_contains(&self, needle: &[u8], what: &str) {
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            let got = self.collected_from_client();
            if got.windows(needle.len()).any(|w| w == needle) {
                return;
            }
            assert!(Instant::now() < deadline, "等待超时：{what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    pub fn ping(&self) -> bool {
        self.command("PING") == "PONG"
    }

    /// 挂起服务端读线程：客户端→服务端方向的管道输入缓冲会填满，
    /// 客户端随后的写出请求真正挂起（S-A1 反例与回归用）。
    pub fn gate_reader(&self) {
        assert_eq!(self.command("GATE"), "OK");
    }

    pub fn release_reader(&self) {
        assert_eq!(self.command("UNGATE"), "OK");
    }

    /// `ms` 毫秒后由服务端自动放行读线程（S-A1 回归：卡写窗口结束后延迟终结）。
    pub fn gate_reader_then_release_after(&self, ms: u64) {
        self.gate_reader();
        assert_eq!(self.command(&format!("LATER {ms}")), "OK");
    }

    fn terminate(&mut self) {
        let _ = self.command("EXIT");
        if let Some(mut child) = self.child.lock().unwrap().take() {
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                if matches!(child.try_wait(), Ok(Some(_))) {
                    break;
                }
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

impl Drop for PipeHarness {
    fn drop(&mut self) {
        self.terminate();
    }
}
