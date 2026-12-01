//! docx 段 227：通讯故障日志的采集端一侧。
//!
//! 采集端在事件产生的同时把链路事件（连接、断开、重连、报文过滤、命令丢弃）
//! 投递给一个独立上报线程：owner 循环只做 `try_send`，绝不在 5ms 驱动循环里等网络。
//! 平台侧按时间线落库（`/api/v2/links/comm-logs` 可查），时间以采集端上报的时刻为准。
//!
//! 约定：
//! - 事件是日志而不是业务数据，**不重试、不落盘**：发不出去就记失败计数并在 stderr 留一行；
//! - 队列满时丢弃并计数，宁可丢日志也不拖慢波形处理；
//! - 路径与波形登记分开（`/api/v2/internal/link-events`），波形入库失败不影响事件时间线。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::upload::{self, WaveUploadConfig};

/// 平台内部接口：采集端上报通讯事件。
pub const REPORT_PATH: &str = "/api/v2/internal/link-events";
/// `FAULT_PLATFORM_LINK_EVENTS=0` 关闭上报（默认开启，未配置网关令牌时自动关闭）。
pub const ENV_DISABLED: &str = "FAULT_PLATFORM_LINK_EVENTS";
/// 允许上报的事件名，与 API 白名单一致。
pub const EVENTS: [&str; 8] = [
    "connected",
    "disconnected",
    "connect_failed",
    "reconnect_scheduled",
    "reconnect_succeeded",
    "closed",
    "frame_filtered",
    "command_discarded",
];

/// 队列容量：一次断线风暴最多攒这么多条，超出的丢弃并计数。
const QUEUE_CAPACITY: usize = 256;
/// 单批上限与攒批窗口：首条到达后再等这么久，尽量把同一拍的事件合并成一次 HTTP。
const BATCH_SIZE: usize = 20;
const BATCH_WINDOW: Duration = Duration::from_millis(300);
/// 事件上报的超时：比波形上传短，宁可丢一条日志也不占着线程。
const POST_TIMEOUT: Duration = Duration::from_secs(2);
/// detail 截断长度，避免一帧的证据串撑爆日志表。
const MAX_DETAIL_CHARS: usize = 400;

/// 一条准备上报的通讯事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkEvent {
    pub link_id: String,
    pub device_id: Option<String>,
    pub transport: String,
    pub event: String,
    pub phase: Option<String>,
    pub reason: Option<String>,
    pub detail: Option<String>,
    pub occurred_at: String,
}

impl LinkEvent {
    pub fn to_json(&self) -> Value {
        json!({
            "link_id": self.link_id,
            "device_id": self.device_id,
            "transport": self.transport,
            "event": self.event,
            "phase": self.phase,
            "reason": self.reason,
            "detail": self.detail,
            "occurred_at": self.occurred_at,
        })
    }
}

/// 上报与丢弃计数，供 `--status`/日志观察，不做业务判定。
#[derive(Debug, Default)]
pub struct LinkEventStats {
    posted: AtomicU64,
    failed: AtomicU64,
    dropped: AtomicU64,
}

impl LinkEventStats {
    pub fn posted(&self) -> u64 {
        self.posted.load(Ordering::Relaxed)
    }

    pub fn failed(&self) -> u64 {
        self.failed.load(Ordering::Relaxed)
    }

    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

/// 独立上报线程的句柄。clone 之后共享连接参数与计数。
#[derive(Debug, Clone)]
pub struct LinkEventReporter {
    /// `Sender` 本身不是 `Sync`，用互斥锁包一层；发送不阻塞，锁持有时间极短。
    sender: Arc<Mutex<SyncSender<LinkEvent>>>,
    stats: Arc<LinkEventStats>,
}

impl LinkEventReporter {
    /// 启动上报线程。线程随所有 `Sender` 析构而退出（进程结束时不需要额外收尾）。
    pub fn start(config: WaveUploadConfig) -> Self {
        let (sender, receiver) = sync_channel::<LinkEvent>(QUEUE_CAPACITY);
        let stats = Arc::new(LinkEventStats::default());
        let worker_stats = Arc::clone(&stats);
        std::thread::Builder::new()
            .name("ingest-link-events".to_string())
            .spawn(move || worker(config, receiver, worker_stats))
            .expect("通讯事件上报线程创建失败");
        Self {
            sender: Arc::new(Mutex::new(sender)),
            stats,
        }
    }

    /// 投递一条事件。队列已满或线程退出只计数，绝不阻塞调用方。
    pub fn report(&self, event: LinkEvent) {
        let sender = self
            .sender
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match sender.try_send(event) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {
                self.stats.dropped.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    pub fn stats(&self) -> Arc<LinkEventStats> {
        Arc::clone(&self.stats)
    }
}

/// 进程级句柄：只在启动时安装一次，各处调用 `observe_*` 时无需传参。
static REPORTER: OnceLock<Option<LinkEventReporter>> = OnceLock::new();

fn disabled_by_env() -> bool {
    std::env::var(ENV_DISABLED)
        .map(|value| {
            let value = value.trim();
            value == "0" || value.eq_ignore_ascii_case("false") || value.eq_ignore_ascii_case("off")
        })
        .unwrap_or(false)
}

/// 按环境变量安装进程级上报线程；返回是否启用。
///
/// 幂等：重复调用返回首次结果。没有网关令牌（上传未配置）时静默禁用——
/// 采集端可以离线只落盘，不能因为日志上报而拒绝启动。
pub fn install_from_env() -> bool {
    if let Some(existing) = REPORTER.get() {
        return existing.is_some();
    }
    let reporter = if disabled_by_env() {
        None
    } else {
        match WaveUploadConfig::resolve(Default::default()) {
            Ok(Some(config)) => Some(LinkEventReporter::start(config)),
            Ok(None) => None,
            Err(error) => {
                eprintln!("通讯事件上报未启用：{error}");
                None
            }
        }
    };
    let enabled = reporter.is_some();
    let _ = REPORTER.set(reporter);
    enabled
}

/// 是否已启用进程级上报（不触发安装）。
pub fn enabled() -> bool {
    matches!(REPORTER.get(), Some(Some(_)))
}

/// 测试用：替换/清除进程级句柄。生产路径只经 `install_from_env`。
pub fn install_reporter(reporter: Option<LinkEventReporter>) {
    let _ = REPORTER.set(reporter);
}

/// 观测一行采集端事件 JSON（`log_line` / `push_runtime_event` 的出口）。
pub fn observe_line(line: &str, fallback_link_id: Option<&str>) {
    let Some(Some(reporter)) = REPORTER.get() else {
        return;
    };
    let Ok(value) = serde_json::from_str::<Value>(line) else {
        return;
    };
    report_value(reporter, &value, fallback_link_id);
}

/// 观测一个采集端事件对象（已经解析好 JSON 的调用点用这个，省一次序列化）。
pub fn observe_value(value: &Value, fallback_link_id: Option<&str>) {
    let Some(Some(reporter)) = REPORTER.get() else {
        return;
    };
    report_value(reporter, value, fallback_link_id);
}

fn report_value(reporter: &LinkEventReporter, value: &Value, fallback_link_id: Option<&str>) {
    // 事件里的 `transport` 由 `link_state` 携带；其它事件没有，按 unknown 记，不猜。
    let transport = text(value, "transport").unwrap_or_else(|| "unknown".to_string());
    if let Some(event) = map_event(value, &transport, fallback_link_id) {
        reporter.report(event);
    }
}

/// 把采集端既有事件映射成平台通讯日志事件；不需要记录的事件返回 `None`。
///
/// 只映射「链路状态真的变了」和「报文/命令被过滤」这两类事实，不把每拍心跳刷成日志。
pub fn map_event(
    value: &Value,
    transport: &str,
    fallback_link_id: Option<&str>,
) -> Option<LinkEvent> {
    let kind = text(value, "event")?;
    let link_id = text(value, "link_id")
        .or_else(|| fallback_link_id.map(str::to_string))?
        .trim()
        .to_string();
    if link_id.is_empty() {
        return None;
    }
    let device_id = text(value, "device_id");
    let phase = text(value, "phase");
    let error = text(value, "error");
    let reconnect = text(value, "reconnect");

    let (event, reason, detail) = match kind.as_str() {
        "link_state" => {
            let phase_text = phase.clone()?;
            let generation = value.get("generation").and_then(Value::as_u64).unwrap_or(0);
            let wait_ms = value.get("wait_ms").and_then(Value::as_i64);
            let event = match phase_text.as_str() {
                "transport_open" => {
                    // 首次连上和重连成功是两件事，界面上的「恢复」要靠后者判断。
                    if generation > 1 {
                        "reconnect_succeeded"
                    } else {
                        "connected"
                    }
                }
                "disconnected" => match reconnect.as_deref() {
                    Some("scheduled") | Some("backing_off") => "reconnect_scheduled",
                    _ => "disconnected",
                },
                "fault" => "connect_failed",
                "closing" => "closed",
                _ => return None,
            };
            let detail = match wait_ms {
                Some(wait) if wait >= 0 => {
                    format!("phase={phase_text} generation={generation} wait_ms={wait}")
                }
                _ => format!("phase={phase_text} generation={generation}"),
            };
            let reason = match event {
                "reconnect_scheduled" => reconnect.clone().or_else(|| error.clone()),
                _ => error.clone(),
            };
            (event, reason, Some(detail))
        }
        "open_failed" => (
            "connect_failed",
            error.clone(),
            Some("打开传输失败".to_string()),
        ),
        "read_failed" => (
            "disconnected",
            error.clone(),
            Some("读线程报告链路故障".to_string()),
        ),
        "frame_stats" => {
            // docx 段 42：帧头/校验码过滤计数。detail 存 JSON，报表侧直接解析累计值。
            let counter = |key: &str| value.get(key).and_then(Value::as_u64).unwrap_or(0);
            let detail = serde_json::json!({
                "bytes_in": counter("bytes_in"),
                "frames_ok": counter("frames_ok"),
                "checksum_failures": counter("checksum_failures"),
                "resyncs": counter("resyncs"),
                "desync_bytes": counter("desync_bytes"),
                "overflows": counter("overflows"),
            })
            .to_string();
            ("frame_stats", None, Some(detail))
        }
        "frame" => {
            // 业务校验未通过：帧被过滤、不组包。没有 error_code 的帧只是数据。
            let code = text(value, "error_code")?;
            (
                "frame_filtered",
                Some(code.clone()),
                Some(format!("业务校验未通过：{code}")),
            )
        }
        other if other.contains("discard") => (
            "command_discarded",
            text(value, "reason"),
            Some(format!("命令未下发：{other}")),
        ),
        _ => return None,
    };

    Some(LinkEvent {
        link_id,
        device_id,
        transport: transport.to_string(),
        event: event.to_string(),
        phase,
        // 原因串可能带系统错误原文，和 detail 一样截断，避免单条日志撑爆表。
        reason: reason.map(|value| truncate(&value, MAX_DETAIL_CHARS)),
        detail: detail.map(|value| truncate(&value, MAX_DETAIL_CHARS)),
        occurred_at: chrono::Utc::now().to_rfc3339(),
    })
}

fn text(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

fn truncate(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut truncated: String = text.chars().take(max_chars).collect();
    truncated.push('…');
    truncated
}

/// 上报线程主体：攒批 → POST 一次 → 记计数。没有重试，失败就是失败。
fn worker(config: WaveUploadConfig, receiver: Receiver<LinkEvent>, stats: Arc<LinkEventStats>) {
    loop {
        let first = match receiver.recv() {
            Ok(event) => event,
            Err(_) => return,
        };
        let mut batch = vec![first];
        let deadline = Instant::now() + BATCH_WINDOW;
        while batch.len() < BATCH_SIZE {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            match receiver.recv_timeout(remaining) {
                Ok(event) => batch.push(event),
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }

        let body = batch_body(&batch);
        let outcome = upload::post_internal_json(
            config.api_url(),
            REPORT_PATH,
            config.gateway_token(),
            &body,
            POST_TIMEOUT,
        );
        match outcome {
            Ok(status) if (200..300).contains(&status) => {
                stats.posted.fetch_add(batch.len() as u64, Ordering::Relaxed);
            }
            Ok(status) => {
                stats.failed.fetch_add(batch.len() as u64, Ordering::Relaxed);
                eprintln!("通讯事件上报被拒绝：status={status} 条数={}", batch.len());
            }
            Err(error) => {
                stats.failed.fetch_add(batch.len() as u64, Ordering::Relaxed);
                eprintln!("通讯事件上报失败：{error} 条数={}", batch.len());
            }
        }
    }
}

/// 组批请求体：`{"records":[...]}`，与契约 `LinkEventBatch` 一致。
pub fn batch_body(batch: &[LinkEvent]) -> String {
    json!({
        "records": batch.iter().map(LinkEvent::to_json).collect::<Vec<_>>(),
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;

    #[test]
    fn maps_link_state_transitions_to_comm_events() {
        let connected = json!({
            "event": "link_state",
            "link_id": "link-a",
            "phase": "transport_open",
            "generation": 1,
            "error": null,
        });
        let event = map_event(&connected, "serial", None).expect("首次连上应记录");
        assert_eq!(event.event, "connected");
        assert_eq!(event.link_id, "link-a");
        assert_eq!(event.phase.as_deref(), Some("transport_open"));
        assert!(event.detail.as_deref().unwrap_or("").contains("generation=1"));

        let mut reconnected = connected.clone();
        reconnected["generation"] = json!(3);
        let event = map_event(&reconnected, "tcp", None).expect("重连成功应记录");
        assert_eq!(event.event, "reconnect_succeeded");
        assert_eq!(event.transport, "tcp");

        let scheduled = json!({
            "event": "link_state",
            "link_id": "link-a",
            "phase": "disconnected",
            "generation": 2,
            "reconnect": "backing_off",
            "wait_ms": 1500,
            "error": "driver_link_fault",
        });
        let event = map_event(&scheduled, "serial", None).expect("退避等待应记录");
        assert_eq!(event.event, "reconnect_scheduled");
        assert_eq!(event.reason.as_deref(), Some("backing_off"));
        assert!(event.detail.as_deref().unwrap_or("").contains("wait_ms=1500"));

        let offline = json!({
            "event": "link_state",
            "link_id": "link-a",
            "phase": "disconnected",
            "generation": 2,
            "reconnect": "idle",
            "error": "driver_link_fault",
        });
        let event = map_event(&offline, "serial", None).expect("断开应记录");
        assert_eq!(event.event, "disconnected");
        assert_eq!(event.reason.as_deref(), Some("driver_link_fault"));

        let fault = json!({"event": "link_state", "link_id": "link-a", "phase": "fault"});
        assert_eq!(
            map_event(&fault, "serial", None).map(|event| event.event),
            Some("connect_failed".to_string())
        );

        let opening = json!({"event": "link_state", "link_id": "link-a", "phase": "opening"});
        assert!(map_event(&opening, "serial", None).is_none(), "打开中不写日志");
    }

    #[test]
    fn maps_failures_and_filtered_frames() {
        let open_failed = json!({
            "event": "open_failed",
            "link_id": "link-b",
            "error": "connection_refused",
            "device_id": "DEV-1",
        });
        let event = map_event(&open_failed, "tcp", None).expect("打开失败应记录");
        assert_eq!(event.event, "connect_failed");
        assert_eq!(event.reason.as_deref(), Some("connection_refused"));
        assert_eq!(event.device_id.as_deref(), Some("DEV-1"));

        let read_failed = json!({"event": "read_failed", "link_id": "link-b", "error": "io"});
        assert_eq!(
            map_event(&read_failed, "tcp", None).map(|event| event.event),
            Some("disconnected".to_string())
        );

        let filtered = json!({
            "event": "frame",
            "link_id": "link-b",
            "error_code": "monitor_packet_type",
            "completed": false,
        });
        let event = map_event(&filtered, "tcp", None).expect("校验失败帧应记录");
        assert_eq!(event.event, "frame_filtered");
        assert_eq!(event.reason.as_deref(), Some("monitor_packet_type"));

        let good_frame = json!({"event": "frame", "link_id": "link-b", "completed": true});
        assert!(map_event(&good_frame, "tcp", None).is_none(), "正常帧不写日志");

        let discarded = json!({"event": "command_discarded", "link_id": "link-b"});
        assert_eq!(
            map_event(&discarded, "tcp", None).map(|event| event.event),
            Some("command_discarded".to_string())
        );

        let start = json!({"event": "start", "mode": "runtime"});
        assert!(map_event(&start, "tcp", None).is_none(), "启动事件不写通讯日志");
    }

    #[test]
    fn falls_back_to_single_link_id_and_truncates_reason() {
        let long_error = "x".repeat(MAX_DETAIL_CHARS + 50);
        let value = json!({"event": "read_failed", "error": long_error});
        assert!(map_event(&value, "unknown", None).is_none(), "无链路标识不记录");
        let event = map_event(&value, "unknown", Some("COM3")).expect("单链路模式用回退标识");
        assert_eq!(event.link_id, "COM3");
        let reason = event.reason.unwrap_or_default();
        assert_eq!(reason.chars().count(), MAX_DETAIL_CHARS + 1);
        assert!(reason.ends_with('…'));
        assert_eq!(event.detail.as_deref(), Some("读线程报告链路故障"));
    }

    #[test]
    fn maps_frame_stats_with_cumulative_counters() {
        // docx 段 42：帧头/校验码过滤计数要进通讯日志，且计数原样保留不被截断成文案。
        let value = json!({
            "event": "frame_stats",
            "link_id": "link-a",
            "transport": "serial",
            "frames_ok": 120,
            "checksum_failures": 3,
            "resyncs": 7,
            "desync_bytes": 41,
            "bytes_in": 81920,
            "overflows": 1,
        });
        let event = map_event(&value, "serial", None).expect("分帧计数应记录");
        assert_eq!(event.event, "frame_stats");
        assert_eq!(event.link_id, "link-a");
        assert!(event.reason.is_none(), "正常统计不带失败原因");
        let detail: Value =
            serde_json::from_str(event.detail.as_deref().expect("计数放在 detail JSON 里"))
                .expect("detail 应是 JSON");
        assert_eq!(detail["frames_ok"], json!(120));
        assert_eq!(detail["checksum_failures"], json!(3));
        assert_eq!(detail["resyncs"], json!(7));
        assert_eq!(detail["desync_bytes"], json!(41));
        assert_eq!(detail["bytes_in"], json!(81920));
        assert_eq!(detail["overflows"], json!(1));

        let no_link = json!({"event": "frame_stats", "frames_ok": 1});
        assert!(map_event(&no_link, "serial", None).is_none(), "无链路标识不记录");
    }

    #[test]
    fn batch_body_matches_contract_shape() {
        let event = LinkEvent {
            link_id: "link-a".to_string(),
            device_id: None,
            transport: "serial".to_string(),
            event: "connected".to_string(),
            phase: Some("transport_open".to_string()),
            reason: None,
            detail: None,
            occurred_at: "2026-10-19T08:00:00+00:00".to_string(),
        };
        let body: Value = serde_json::from_str(&batch_body(&[event])).expect("批体应是合法 JSON");
        let records = body["records"].as_array().expect("records 是数组");
        assert_eq!(records.len(), 1);
        assert_eq!(records[0]["event"], json!("connected"));
        assert_eq!(records[0]["transport"], json!("serial"));
        assert!(records[0].get("device_id").is_some());
    }

    #[test]
    fn reporter_posts_batch_to_internal_endpoint() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("绑定测试端口");
        let port = listener.local_addr().expect("取本地地址").port();
        let (tx, rx) = mpsc::channel::<String>();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("接受上报连接");
            let request = read_request(&mut stream);
            stream
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 20\r\n\r\n{\"accepted\":2,\"received\":2}")
                .expect("写响应");
            let _ = tx.send(request);
        });

        let config = WaveUploadConfig::resolve(upload::WaveUploadOverrides {
            api_url: Some(&format!("http://127.0.0.1:{port}")),
            gateway_token: Some("gateway-token"),
            gateway_token_file: None,
        })
        .expect("配置可解析")
        .expect("有令牌即启用");
        let reporter = LinkEventReporter::start(config);
        for link_id in ["link-a", "link-b"] {
            reporter.report(LinkEvent {
                link_id: link_id.to_string(),
                device_id: None,
                transport: "serial".to_string(),
                event: "connected".to_string(),
                phase: None,
                reason: None,
                detail: None,
                occurred_at: "2026-10-19T08:00:00+00:00".to_string(),
            });
        }
        let request = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("上报线程应在 5 秒内发出请求");
        server.join().expect("测试服务端正常结束");

        assert!(
            request.starts_with("POST /api/v2/internal/link-events "),
            "请求行应指向内部事件接口：{request}"
        );
        assert!(
            request.to_ascii_lowercase().contains("x-gateway-token: gateway-token"),
            "带上网关令牌"
        );
        let body_index = request.find("\r\n\r\n").expect("应有空行分隔") + 4;
        let body: Value =
            serde_json::from_str(&request[body_index..]).expect("请求体应是合法 JSON");
        assert_eq!(body["records"].as_array().map(Vec::len), Some(2));
        let stats = reporter.stats();
        let deadline = Instant::now() + Duration::from_secs(2);
        while stats.posted() < 2 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(stats.posted(), 2);
        assert_eq!(stats.failed(), 0);
        assert_eq!(stats.dropped(), 0);
    }

    fn read_request(stream: &mut std::net::TcpStream) -> String {
        let mut raw = Vec::new();
        let mut buffer = [0u8; 2048];
        let mut expected = None;
        loop {
            let read = stream.read(&mut buffer).expect("读取请求");
            if read == 0 {
                break;
            }
            raw.extend_from_slice(&buffer[..read]);
            let text = String::from_utf8_lossy(&raw).to_string();
            if expected.is_none() {
                if let Some(index) = text.find("\r\n\r\n") {
                    let head = text[..index].to_ascii_lowercase();
                    let length = head
                        .lines()
                        .find_map(|line| line.strip_prefix("content-length:"))
                        .and_then(|value| value.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    expected = Some(index + 4 + length);
                }
            }
            if let Some(expected) = expected {
                if raw.len() >= expected {
                    break;
                }
            }
        }
        String::from_utf8_lossy(&raw).to_string()
    }
}
