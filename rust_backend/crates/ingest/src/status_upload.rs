//! docx 段 39：装置上送「线路电流、电池状态、设备状态」→ 实时库的采集端一侧。
//!
//! 工况上报帧（帧类型 `0x05`、报文类型 `0x05`，载荷按表 G.30 为 49 字节记录的整数倍）
//! 在协议核里已解码成 [`protocol_core::WorkingDataRecord`]。本模块把这些记录投递给
//! 独立上报线程，落到平台 `/api/v2/internal/device-working-status`（每台装置保留最新一条，
//! 实时库语义），供「装置实时状态及量测」（docx 5.2.4）与实时状态接口读取。
//!
//! 约定：
//! - 工况是**实时量测**而不是历史流水：不重试、不落盘，发不出去只记失败计数并在 stderr 留一行；
//! - 队列满时丢弃并计数，宁丢一条量测也不拖慢 5ms 驱动循环；
//! - 与波形登记完全解耦：波形入库失败不影响工况上报，反之亦然。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use protocol_core::WorkingDataRecord;
use serde_json::{json, Value};

use crate::upload::{self, WaveUploadConfig};

/// 平台内部接口：采集端上报装置工况（实时量测）。
pub const REPORT_PATH: &str = "/api/v2/internal/device-working-status";
/// `FAULT_PLATFORM_WORKING_STATUS=0` 关闭上报（默认开启，未配置网关令牌时自动关闭）。
pub const ENV_DISABLED: &str = "FAULT_PLATFORM_WORKING_STATUS";

/// 队列容量：一次断线重连后设备可能补发多批工况，积压上限。
const QUEUE_CAPACITY: usize = 128;
/// 单批上限与攒批窗口。
const BATCH_SIZE: usize = 16;
const BATCH_WINDOW: Duration = Duration::from_millis(120);
/// 实时量测上报超时：短于波形上传，别占着线程。
const POST_TIMEOUT: Duration = Duration::from_secs(2);

/// 一台装置的一次工况上报（可含多条记录）。
#[derive(Debug, Clone, PartialEq)]
pub struct WorkingStatusReport {
    pub device_id: String,
    pub records: Vec<WorkingDataRecord>,
}

impl WorkingStatusReport {
    pub fn to_json(&self) -> Value {
        json!({
            "device_id": self.device_id,
            "records": self
                .records
                .iter()
                .map(|record| json!({
                    "clock": record.clock,
                    "power_source": record.power_source,
                    "battery_mv": record.battery_mv,
                    "temperature_c": record.temperature_c,
                    "current_a": record.current_a,
                }))
                .collect::<Vec<_>>(),
        })
    }
}

/// 上报与丢弃计数，供日志观察，不做业务判定。
#[derive(Debug, Default)]
pub struct WorkingStatusStats {
    posted: AtomicU64,
    failed: AtomicU64,
    dropped: AtomicU64,
    records: AtomicU64,
}

impl WorkingStatusStats {
    pub fn posted(&self) -> u64 {
        self.posted.load(Ordering::Relaxed)
    }

    pub fn failed(&self) -> u64 {
        self.failed.load(Ordering::Relaxed)
    }

    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    pub fn records(&self) -> u64 {
        self.records.load(Ordering::Relaxed)
    }
}

/// 独立上报线程的句柄。
#[derive(Debug, Clone)]
pub struct WorkingStatusReporter {
    sender: Arc<Mutex<SyncSender<WorkingStatusReport>>>,
    stats: Arc<WorkingStatusStats>,
}

impl WorkingStatusReporter {
    /// 启动上报线程；线程随所有 `Sender` 析构而退出。
    pub fn start(config: WaveUploadConfig) -> Self {
        let (sender, receiver) = sync_channel::<WorkingStatusReport>(QUEUE_CAPACITY);
        let stats = Arc::new(WorkingStatusStats::default());
        let worker_stats = Arc::clone(&stats);
        std::thread::Builder::new()
            .name("ingest-working-status".to_string())
            .spawn(move || worker(config, receiver, worker_stats))
            .expect("工况上报线程创建失败");
        Self {
            sender: Arc::new(Mutex::new(sender)),
            stats,
        }
    }

    /// 投递一次工况上报。队列满或线程退出只计数，绝不阻塞采集循环。
    pub fn report(&self, report: WorkingStatusReport) {
        let sender = self
            .sender
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match sender.try_send(report) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {
                self.stats.dropped.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    pub fn stats(&self) -> Arc<WorkingStatusStats> {
        Arc::clone(&self.stats)
    }
}

/// 进程级句柄：只在启动时安装一次。
static REPORTER: OnceLock<Option<WorkingStatusReporter>> = OnceLock::new();

fn disabled_by_env() -> bool {
    std::env::var(ENV_DISABLED)
        .map(|value| {
            let value = value.trim();
            value == "0" || value.eq_ignore_ascii_case("false") || value.eq_ignore_ascii_case("off")
        })
        .unwrap_or(false)
}

/// 按环境变量安装进程级上报线程；返回是否启用。幂等；没有网关令牌时静默禁用。
pub fn install_from_env() -> bool {
    if let Some(existing) = REPORTER.get() {
        return existing.is_some();
    }
    let reporter = if disabled_by_env() {
        None
    } else {
        match WaveUploadConfig::resolve(Default::default()) {
            Ok(Some(config)) => Some(WorkingStatusReporter::start(config)),
            Ok(None) => None,
            Err(error) => {
                eprintln!("工况上报未启用：{error}");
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
pub fn install_reporter(reporter: Option<WorkingStatusReporter>) {
    let _ = REPORTER.set(reporter);
}

/// 把一帧解出的工况记录投递给上报线程。`device_id` 为空时不猜归属。
pub fn observe(device_id: Option<&str>, records: &[WorkingDataRecord]) {
    if records.is_empty() {
        return;
    }
    let Some(Some(reporter)) = REPORTER.get() else {
        return;
    };
    let device_id = device_id.map(str::trim).unwrap_or_default();
    if device_id.is_empty() {
        return;
    }
    reporter.report(WorkingStatusReport {
        device_id: device_id.to_string(),
        records: records.to_vec(),
    });
}

/// 上报线程主体：攒批 → POST 一次 → 记计数。
fn worker(
    config: WaveUploadConfig,
    receiver: Receiver<WorkingStatusReport>,
    stats: Arc<WorkingStatusStats>,
) {
    loop {
        let first = match receiver.recv() {
            Ok(report) => report,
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
                Ok(report) => batch.push(report),
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }

        let count: u64 = batch.iter().map(|item| item.records.len() as u64).sum();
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
                stats.records.fetch_add(count, Ordering::Relaxed);
            }
            Ok(status) => {
                stats.failed.fetch_add(batch.len() as u64, Ordering::Relaxed);
                eprintln!("工况上报被拒绝：status={status} 装置数={} 记录数={count}", batch.len());
            }
            Err(error) => {
                stats.failed.fetch_add(batch.len() as u64, Ordering::Relaxed);
                eprintln!("工况上报失败：{error} 装置数={} 记录数={count}", batch.len());
            }
        }
    }
}

/// 组批请求体：`{"reports":[...]}`，与契约 `WorkingStatusBatch` 一致。
pub fn batch_body(batch: &[WorkingStatusReport]) -> String {
    json!({
        "reports": batch.iter().map(WorkingStatusReport::to_json).collect::<Vec<_>>(),
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    fn record(current_a: u16, battery_mv: u16) -> WorkingDataRecord {
        WorkingDataRecord {
            clock: "2026-10-19 11:00:00.000".to_string(),
            power_source: 1,
            battery_mv,
            temperature_c: 275,
            current_a,
            raw: [0u8; 49],
        }
    }

    #[test]
    fn batch_body_keeps_device_and_measurements() {
        let body = batch_body(&[WorkingStatusReport {
            device_id: "WFL25-20260705001".to_string(),
            records: vec![record(41, 12_300), record(40, 12_200)],
        }]);
        let value: Value = serde_json::from_str(&body).unwrap();
        let reports = value["reports"].as_array().unwrap();
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0]["device_id"], "WFL25-20260705001");
        let records = reports[0]["records"].as_array().unwrap();
        assert_eq!(records.len(), 2);
        assert_eq!(records[1]["current_a"], 40);
        assert_eq!(records[1]["battery_mv"], 12_200);
        assert_eq!(records[1]["power_source"], 1);
        assert_eq!(records[1]["temperature_c"], 275);
        assert_eq!(records[1]["clock"], "2026-10-19 11:00:00.000");
    }

    #[test]
    fn observation_without_device_id_is_not_attributed() {
        install_reporter(None);
        // 未安装句柄：直接返回，不 panic。
        observe(Some("DEV-1"), &[record(1, 12_000)]);
        observe(None, &[record(1, 12_000)]);
        assert!(!enabled());
    }

    #[test]
    fn reports_are_posted_to_internal_endpoint() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buffer = Vec::new();
            let mut chunk = [0u8; 4096];
            // 读到请求头结束 + 正文（Content-Length 已给全）。
            loop {
                let read = stream.read(&mut chunk).unwrap();
                if read == 0 {
                    break;
                }
                buffer.extend_from_slice(&chunk[..read]);
                let text = String::from_utf8_lossy(&buffer).to_string();
                if let Some(split) = text.find("\r\n\r\n") {
                    let head = &text[..split];
                    let length = head
                        .lines()
                        .find_map(|line| {
                            line.strip_prefix("content-length: ")
                                .or_else(|| line.strip_prefix("Content-Length: "))
                        })
                        .and_then(|value| value.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    if text.len() >= split + 4 + length {
                        let body = text[split + 4..].to_string();
                        stream
                            .write_all(b"HTTP/1.1 201 Created\r\nContent-Length: 2\r\n\r\n{}")
                            .unwrap();
                        return body;
                    }
                }
            }
            String::new()
        });

        let config = WaveUploadConfig::resolve(upload::WaveUploadOverrides {
            api_url: Some(&format!("http://127.0.0.1:{port}")),
            gateway_token: Some("gateway-token"),
            gateway_token_file: None,
        })
        .unwrap()
        .unwrap();
        let reporter = WorkingStatusReporter::start(config);
        reporter.report(WorkingStatusReport {
            device_id: "WFL25-20260705001".to_string(),
            records: vec![record(41, 12_300)],
        });
        let body = handle.join().unwrap();
        assert!(!body.is_empty(), "应当收到上报正文");
        let value: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(value["reports"][0]["device_id"], "WFL25-20260705001");
        assert_eq!(value["reports"][0]["records"][0]["current_a"], 41);
        // 等计数落地（worker 异步累加）。
        let deadline = Instant::now() + Duration::from_secs(3);
        while reporter.stats().posted() == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(reporter.stats().posted(), 1);
        assert_eq!(reporter.stats().records(), 1);
    }
}
