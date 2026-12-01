//! docx 段 227：采集端把链路事件真正发到平台内部接口。
//!
//! 这里走真实 TCP/HTTP（本机回环 mock），验证环境变量安装、事件映射、
//! 批体形状与 `X-Gateway-Token` 三个环节连起来可用；API 侧的落库与查询由
//! `backend/crates/api/tests/link_events_contract.rs` 覆盖。

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use ingest::link_events::{self, ENV_DISABLED};
use ingest::upload::{ENV_API_URL, ENV_GATEWAY_TOKEN};
use serde_json::{json, Value};

const OK_RESPONSE: &str = "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 30\r\nconnection: close\r\n\r\n{\"accepted\":1,\"received\":1}\r\n";

struct MockApi {
    base_url: String,
    hits: Arc<AtomicUsize>,
    requests: Arc<Mutex<Vec<(String, String)>>>,
    handle: Option<thread::JoinHandle<()>>,
}

impl MockApi {
    fn spawn() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("绑定回环端口");
        let address = listener.local_addr().expect("读取端口");
        let hits = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&hits);
        let requests = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&requests);
        let handle = thread::spawn(move || {
            // 本用例只产生 1 条事件、1 次 POST；读到就退出，便于 join 收尾。
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            // 先完整收下请求再计数，避免 `wait_hits` 提前返回、`requests()` 仍为空。
            let (head, body) = read_request(&mut stream);
            captured
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .push((head, body));
            counter.fetch_add(1, Ordering::SeqCst);
            let _ = stream.write_all(OK_RESPONSE.as_bytes());
            let _ = stream.flush();
        });
        Self {
            base_url: format!("http://{address}"),
            hits,
            requests,
            handle: Some(handle),
        }
    }

    fn wait_hits(&self, expected: usize, timeout: Duration) -> usize {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if self.hits.load(Ordering::SeqCst) >= expected {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        self.hits.load(Ordering::SeqCst)
    }

    fn requests(&self) -> Vec<(String, String)> {
        self.requests
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone()
    }

    fn join(&mut self) {
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn read_request(stream: &mut TcpStream) -> (String, String) {
    let mut reader = BufReader::new(stream.try_clone().expect("克隆连接"));
    let mut content_length = 0usize;
    let mut head = String::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return (head, String::new());
        }
        head.push_str(&line);
        let trimmed = line.trim_end();
        if trimmed.is_empty() {
            break;
        }
        if let Some(value) = trimmed.strip_prefix("content-length: ") {
            content_length = value.trim().parse().unwrap_or(0);
        }
    }
    let mut body = vec![0u8; content_length];
    let _ = reader.read_exact(&mut body);
    (
        head,
        String::from_utf8_lossy(&body).to_string(),
    )
}

/// 环境变量是进程级状态，本文件只有一个用例，仍在结束时还原，避免影响同进程内其它用例。
#[test]
fn link_state_is_reported_to_internal_endpoint() {
    let mut api = MockApi::spawn();
    std::env::set_var(ENV_API_URL, &api.base_url);
    std::env::set_var(ENV_GATEWAY_TOKEN, "gateway-token");
    std::env::remove_var(ENV_DISABLED);

    assert!(link_events::install_from_env(), "有网关令牌时应启用上报");
    assert!(link_events::enabled());

    // 首次连上与重连成功都应上报，且按链路类型分类。
    link_events::observe_value(
        &json!({
            "event": "link_state",
            "link_id": "link-a",
            "transport": "serial",
            "phase": "transport_open",
            "generation": 1,
            "error": null,
        }),
        None,
    );

    assert_eq!(
        api.wait_hits(1, Duration::from_secs(5)),
        1,
        "上报线程应在 5 秒内发出请求"
    );
    let requests = api.requests();
    let (head, body) = requests.first().expect("应捕获到一次请求");
    assert!(
        head.starts_with("POST /api/v2/internal/link-events HTTP/1.1"),
        "请求行应指向通讯事件接口：{head}"
    );
    assert!(
        head.to_ascii_lowercase()
            .contains("x-gateway-token: gateway-token"),
        "应带网关令牌：{head}"
    );
    let payload: Value = serde_json::from_str(body).expect("请求体是合法 JSON");
    let records = payload["records"].as_array().expect("records 是数组");
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["link_id"], json!("link-a"));
    assert_eq!(records[0]["event"], json!("connected"));
    assert_eq!(records[0]["transport"], json!("serial"));
    assert!(records[0]["occurred_at"].as_str().unwrap_or("").contains('T'));

    api.join();
    std::env::remove_var(ENV_API_URL);
    std::env::remove_var(ENV_GATEWAY_TOKEN);
}
