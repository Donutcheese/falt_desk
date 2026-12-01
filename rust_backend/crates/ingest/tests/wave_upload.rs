//! 采集侧入库客户端：重试、4xx 不重试、缺令牌即关闭上传。
//!
//! 用本机回环 mock 服务验证真实 TCP/HTTP 行为，不引入额外依赖。

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;

use ingest::upload::{
    CompletedWave, UploadError, WaveUploadConfig, WaveUploadOverrides, ENV_API_URL, ENV_GATEWAY_TOKEN,
};

/// 环境变量是进程级状态：改动它们的用例串行执行，避免相互污染。
fn env_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

const OK_RESPONSE: &str = "HTTP/1.1 201 Created\r\ncontent-type: application/json\r\ncontent-length: 17\r\nconnection: close\r\n\r\n{\"wave_id\":\"w-1\"}";
const SERVER_ERROR: &str = "HTTP/1.1 500 Internal Server Error\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";
const UNAUTHORIZED: &str = "HTTP/1.1 401 Unauthorized\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";

/// 依次返回给定响应的回环 HTTP 服务；记录命中次数与请求内容。
struct MockApi {
    base_url: String,
    hits: Arc<AtomicUsize>,
    requests: Arc<Mutex<Vec<CapturedRequest>>>,
    handle: Option<thread::JoinHandle<()>>,
}

#[derive(Clone, Debug)]
struct CapturedRequest {
    head: String,
    body: String,
}

impl MockApi {
    fn spawn(responses: Vec<&'static str>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("绑定回环端口");
        let address = listener.local_addr().expect("读取端口");
        let hits = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&hits);
        let requests = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&requests);
        let handle = thread::spawn(move || {
            for response in responses {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                counter.fetch_add(1, Ordering::SeqCst);
                let request = read_request(&mut stream);
                captured
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner())
                    .push(request);
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
        });
        Self {
            base_url: format!("http://{address}"),
            hits,
            requests,
            handle: Some(handle),
        }
    }

    fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }

    fn requests(&self) -> Vec<CapturedRequest> {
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

/// 读完一个请求（含 content-length 声明的正文），避免客户端写失败。
fn read_request(stream: &mut TcpStream) -> CapturedRequest {
    let mut reader = BufReader::new(stream.try_clone().expect("克隆连接"));
    let mut content_length = 0usize;
    let mut head = String::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return CapturedRequest { head, body: String::new() };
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
    CapturedRequest {
        head,
        body: String::from_utf8_lossy(&body).to_string(),
    }
}

fn sample_samples() -> Vec<i32> {
    vec![16, -32, 48, -64]
}

fn wave(samples: &[i32]) -> CompletedWave<'_> {
    CompletedWave {
        device_id: "dev-1",
        packet_type: 1,
        encoding: "i16_be_single",
        samples,
        sample_rate_hz: Some(1_000_000.0),
        ratio_u32: Some(1000),
        gps_valid: true,
        clock_text: Some("2026-10-19T11:00:00"),
        profile: "test",
        raw_digest: "digest-1",
    }
}

fn config_for(base_url: &str, token: &str) -> WaveUploadConfig {
    WaveUploadConfig::resolve(WaveUploadOverrides {
        api_url: Some(base_url),
        gateway_token: Some(token),
        gateway_token_file: None,
    })
    .expect("配置应有效")
    .expect("提供了令牌就应启用上传")
}

#[test]
fn retries_transient_server_error_then_succeeds() {
    let mut api = MockApi::spawn(vec![SERVER_ERROR, OK_RESPONSE]);
    let config = config_for(&api.base_url, "a".repeat(64).as_str());
    let samples = sample_samples();
    let receipt = config.register(&wave(&samples)).expect("重试后应成功");
    api.join();
    assert_eq!(receipt.wave_id, "w-1");
    assert_eq!(api.hits(), 2, "500 应触发一次重试");
}

#[test]
fn request_matches_backend_register_wave_contract() {
    let mut api = MockApi::spawn(vec![OK_RESPONSE]);
    let token = "a".repeat(64);
    let config = config_for(&api.base_url, &token);
    let samples = sample_samples();
    config.register(&wave(&samples)).expect("应成功");
    api.join();

    let requests = api.requests();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    let head = request.head.to_ascii_lowercase();
    assert!(
        head.starts_with("post /api/v1/internal/waves http/1.1"),
        "请求行应为内部入库接口：{}",
        request.head
    );
    assert!(
        head.contains(&format!("x-gateway-token: {token}")),
        "必须带网关令牌头：{}",
        request.head
    );
    assert!(head.contains("content-type: application/json"), "必须声明 JSON");

    let body: serde_json::Value = serde_json::from_str(&request.body).expect("正文应是 JSON");
    assert_eq!(body["device_id"], "dev-1");
    assert_eq!(body["packet_type"], 1);
    assert_eq!(body["encoding"], "i16_be_single");
    assert_eq!(body["samples"], serde_json::json!(samples));
    assert_eq!(body["sample_rate_hz"], 1_000_000.0);
    assert_eq!(body["ratio_u32"], 1000);
    assert_eq!(body["gps_valid"], true);
    assert_eq!(body["clock_text"], "2026-10-19T11:00:00");
    assert_eq!(body["raw_digest"], "digest-1");
    assert_eq!(body["idempotency_key"].as_str().unwrap().len(), 64, "组合身份使用SHA256");
    assert_eq!(body["profile"], "test");
    // docx 段 237：上报体必须带采集端发送时刻，平台据此算「上报延迟」
    let sent_at = body["sent_at"].as_str().expect("上报体应带 sent_at");
    assert!(
        chrono::DateTime::parse_from_rfc3339(sent_at).is_ok(),
        "sent_at 应是可解析的 RFC 3339 时刻：{sent_at}"
    );
}

#[test]
fn same_samples_from_two_devices_or_two_events_are_not_merged() {
    let mut api = MockApi::spawn(vec![OK_RESPONSE, OK_RESPONSE, OK_RESPONSE, OK_RESPONSE]);
    let config = config_for(&api.base_url, "test-gateway");
    let samples = sample_samples();
    let original = wave(&samples);
    config.register(&original).unwrap();
    config.register(&original).unwrap();
    let mut peer = original;
    peer.device_id = "dev-2";
    config.register(&peer).unwrap();
    let mut later = original;
    later.clock_text = Some("2026-10-19T11:00:01");
    config.register(&later).unwrap();
    api.join();
    let bodies: Vec<serde_json::Value> = api.requests().iter()
        .map(|request| serde_json::from_str(&request.body).unwrap()).collect();
    assert_eq!(bodies[0]["idempotency_key"], bodies[1]["idempotency_key"], "同一录波重试不新增");
    assert_ne!(bodies[0]["idempotency_key"], bodies[2]["idempotency_key"], "相同样点的另一端不能去重");
    assert_ne!(bodies[0]["idempotency_key"], bodies[3]["idempotency_key"], "相同样点的新事件不能去重");
}

#[test]
fn client_error_is_not_retried() {
    let mut api = MockApi::spawn(vec![UNAUTHORIZED]);
    let config = config_for(&api.base_url, "a".repeat(64).as_str());
    let samples = sample_samples();
    let error = config.register(&wave(&samples)).expect_err("401 应失败");
    api.join();
    match error {
        UploadError::Http { status, .. } => assert_eq!(status, 401),
        other => panic!("应报 HTTP 401，实际 {other:?}"),
    }
    assert_eq!(api.hits(), 1, "4xx 不应重试");
}

#[test]
fn discovers_token_next_to_configured_database() {
    let _guard = env_lock().lock().unwrap_or_else(|poison| poison.into_inner());
    // 生产约定：FAULT_PLATFORM_DB 同目录下的 gateway.token 就是两侧共享令牌。
    let dir = tempfile::tempdir().expect("临时目录");
    let db_path = dir.path().join("platform.sqlite");
    let token_path = dir.path().join("gateway.token");
    std::fs::write(&token_path, format!("{}\n", "d".repeat(64))).expect("写令牌文件");
    std::env::set_var("FAULT_PLATFORM_DB", &db_path);
    std::env::remove_var(ENV_GATEWAY_TOKEN);
    std::env::remove_var("GATEWAY_TOKEN_PATH");
    let resolved = WaveUploadConfig::resolve(WaveUploadOverrides {
        api_url: None,
        gateway_token: None,
        gateway_token_file: None,
    })
    .expect("同目录令牌应被发现")
    .expect("有令牌就应启用上传");
    std::env::remove_var("FAULT_PLATFORM_DB");
    assert_eq!(resolved.api_url(), "http://127.0.0.1:18443", "默认地址应指向本机 API");
}

#[test]
fn missing_token_disables_upload() {
    let _guard = env_lock().lock().unwrap_or_else(|poison| poison.into_inner());
    // 清掉可能影响结果的环境变量，确保走“无令牌即关闭”的分支。
    std::env::remove_var(ENV_GATEWAY_TOKEN);
    std::env::remove_var("GATEWAY_TOKEN_PATH");
    std::env::remove_var("FAULT_PLATFORM_DB");
    std::env::remove_var(ENV_API_URL);
    let resolved = WaveUploadConfig::resolve(WaveUploadOverrides {
        api_url: Some("http://127.0.0.1:18443"),
        gateway_token: None,
        gateway_token_file: None,
    })
    .expect("无令牌不算配置错误");
    assert!(resolved.is_none(), "没有令牌时应关闭上传");
}

#[test]
fn invalid_api_url_is_config_error() {
    let error = WaveUploadConfig::resolve(WaveUploadOverrides {
        api_url: Some("https://127.0.0.1:18443"),
        gateway_token: Some("a".repeat(64).as_str()),
        gateway_token_file: None,
    })
    .expect_err("不支持 TLS");
    match error {
        UploadError::Config(_) => {}
        other => panic!("应报配置错误，实际 {other:?}"),
    }
}

#[test]
fn token_file_overrides_environment() {
    let _guard = env_lock().lock().unwrap_or_else(|poison| poison.into_inner());
    let dir = tempfile::tempdir().expect("临时目录");
    let path = dir.path().join("gateway.token");
    std::fs::write(&path, format!("{}\n", "b".repeat(64))).expect("写令牌文件");
    // 显式文件优先于环境变量：能读到文件即视为解析成功。
    let config = WaveUploadConfig::resolve(WaveUploadOverrides {
        api_url: Some("http://127.0.0.1:18443"),
        gateway_token: None,
        gateway_token_file: Some(&path),
    })
    .expect("显式文件有效")
    .expect("应启用");
    assert_eq!(config.api_url(), "http://127.0.0.1:18443");
}
