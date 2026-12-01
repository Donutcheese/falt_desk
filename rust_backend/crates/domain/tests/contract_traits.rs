//! T00 接口返回形式的可编译契约测试。
//!
//! 签名来自 contracts/rust-traits-v1.rs；这里只提供占位类型与最小实现，
//! 证明同步 / 异步两类返回形式在稳定 Rust 下可实现、可组合、Future 满足 Send。
//! 不依赖 tokio / async-trait，用标准库自建 block_on。

#![allow(dead_code)]

use std::collections::HashMap;
use std::future::Future;
use std::pin::pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Wake, Waker};
use std::time::{Duration, Instant};

/// 占位类型。T01 起由 domain / protocol-core 的真实结构替换。
mod types {
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Frame(pub Vec<u8>);
    #[derive(Debug, Clone)]
    pub struct ProtocolProfile(pub &'static str);
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct MonitorSegment {
        pub segment_1based: u16,
        pub total_segments: u16,
    }
    #[derive(Debug, Clone, Copy)]
    pub enum AckStatus {
        Ok,
        Retry,
    }
    #[derive(Debug, PartialEq, Eq)]
    pub struct ProtocolError(pub &'static str);
    #[derive(Debug, PartialEq, Eq)]
    pub enum AssemblyEvent {
        Accepted { received: u16 },
        Duplicate,
        Completed { segments: u16 },
        Rejected,
        Expired,
    }
    #[derive(Debug, PartialEq, Eq)]
    pub struct AssemblyError(pub &'static str);
    #[derive(Debug, Clone)]
    pub struct LinkConfig {
        pub link_id: LinkId,
        pub endpoint: String,
    }
    #[derive(Debug, Clone, PartialEq, Eq, Hash)]
    pub struct LinkId(pub String);
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct LinkSnapshot {
        pub link_id: LinkId,
        pub open: bool,
    }
    #[derive(Debug, PartialEq, Eq)]
    pub struct LinkError(pub &'static str);
    #[derive(Debug, Clone)]
    pub struct DeviceCommand {
        pub link_id: LinkId,
        pub command_id: String,
    }
    #[derive(Debug, PartialEq, Eq)]
    pub struct CommandReceipt {
        pub command_id: String,
        pub status: &'static str,
    }
    #[derive(Debug, Clone, PartialEq, Eq, Hash)]
    pub struct WaveId(pub String);
    #[derive(Debug, Clone)]
    pub struct RegisterWaveRequest {
        pub idempotency_key: String,
        pub declared_sample_count: u64,
        pub assembled_sample_count: u64,
    }
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct WaveRecord {
        pub wave_id: WaveId,
    }
    #[derive(Debug, PartialEq, Eq)]
    pub struct StoreError(pub &'static str);
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct WaveMetadata {
        pub wave_id: WaveId,
        pub sample_count: u64,
    }
    #[derive(Debug, PartialEq, Eq)]
    pub struct WaveError(pub &'static str);
    #[derive(Debug, Clone)]
    pub struct WindowRequest {
        pub wave_id: WaveId,
        pub start: u64,
        pub len: u64,
    }
    #[derive(Debug, PartialEq, Eq)]
    pub struct WindowResult {
        pub start: u64,
        pub len: u64,
    }
}

mod contract {
    use super::types::*;
    include!("../../../../contracts/rust-traits-v1.rs");
}

use contract::{
    Assembler, BuildMonitorAckFn, DecodeMonitorFn, FrameParser, LinkSupervisor, WaveRepository,
    WaveService,
};
use types::*;

struct NoopWake;

impl Wake for NoopWake {
    fn wake(self: Arc<Self>) {}
}

/// 最小执行器：占位实现不挂起，轮询一次即完成。
fn block_on<F: Future>(future: F) -> F::Output {
    let waker = Waker::from(Arc::new(NoopWake));
    let mut context = Context::from_waker(&waker);
    let mut future = pin!(future);
    loop {
        if let Poll::Ready(value) = future.as_mut().poll(&mut context) {
            return value;
        }
    }
}

fn assert_send<T: Send>(_: &T) {}

/// 固定 4 字节一帧，残帧跨 chunk 拼接。
#[derive(Default)]
struct FixedParser {
    pending: Vec<u8>,
}

impl FrameParser for FixedParser {
    fn feed(&mut self, chunk: &[u8]) -> Vec<Frame> {
        self.pending.extend_from_slice(chunk);
        let whole = self.pending.len() / 4 * 4;
        let frames = self.pending[..whole]
            .chunks_exact(4)
            .map(|bytes| Frame(bytes.to_vec()))
            .collect();
        self.pending.drain(..whole);
        frames
    }
}

fn decode_monitor(
    frame: &Frame,
    _profile: &ProtocolProfile,
) -> Result<MonitorSegment, ProtocolError> {
    match frame.0.as_slice() {
        [_, _, index, total] if *index >= 1 && index <= total => Ok(MonitorSegment {
            segment_1based: u16::from(*index),
            total_segments: u16::from(*total),
        }),
        _ => Err(ProtocolError("segment_index")),
    }
}

fn build_monitor_ack(
    frame: &Frame,
    status: AckStatus,
    _profile: &ProtocolProfile,
) -> Result<Vec<u8>, ProtocolError> {
    let code = match status {
        AckStatus::Ok => 0x00,
        AckStatus::Retry => 0x01,
    };
    Ok(vec![frame.0[0], code])
}

const _: DecodeMonitorFn = decode_monitor;
const _: BuildMonitorAckFn = build_monitor_ack;

struct WindowedAssembler {
    seen: Vec<u16>,
    started: Option<Instant>,
    timeout: Duration,
}

impl Assembler for WindowedAssembler {
    fn accept(
        &mut self,
        segment: MonitorSegment,
        now: Instant,
    ) -> Result<AssemblyEvent, AssemblyError> {
        let started = *self.started.get_or_insert(now);
        if now.duration_since(started) > self.timeout {
            self.seen.clear();
            return Ok(AssemblyEvent::Expired);
        }
        if segment.segment_1based > segment.total_segments {
            return Err(AssemblyError("segment_out_of_range"));
        }
        if self.seen.contains(&segment.segment_1based) {
            return Ok(AssemblyEvent::Duplicate);
        }
        self.seen.push(segment.segment_1based);
        let received = self.seen.len() as u16;
        if received == segment.total_segments {
            return Ok(AssemblyEvent::Completed { segments: received });
        }
        Ok(AssemblyEvent::Accepted { received })
    }
}

#[derive(Default)]
struct MemoryLinks {
    links: Mutex<HashMap<LinkId, bool>>,
}

/// 实现方直接写 async fn；编译器检查其 Future 满足 trait 要求的 Send。
impl LinkSupervisor for MemoryLinks {
    async fn open(&self, config: LinkConfig) -> Result<LinkSnapshot, LinkError> {
        let mut links = self.links.lock().map_err(|_| LinkError("poisoned"))?;
        if links.get(&config.link_id) == Some(&true) {
            return Err(LinkError("already_open"));
        }
        links.insert(config.link_id.clone(), true);
        Ok(LinkSnapshot {
            link_id: config.link_id,
            open: true,
        })
    }

    async fn close(&self, link_id: LinkId) -> Result<LinkSnapshot, LinkError> {
        let mut links = self.links.lock().map_err(|_| LinkError("poisoned"))?;
        match links.get_mut(&link_id) {
            Some(open) => {
                *open = false;
                Ok(LinkSnapshot {
                    link_id,
                    open: false,
                })
            }
            None => Err(LinkError("not_found")),
        }
    }

    async fn submit(&self, command: DeviceCommand) -> Result<CommandReceipt, LinkError> {
        let links = self.links.lock().map_err(|_| LinkError("poisoned"))?;
        if links.get(&command.link_id) != Some(&true) {
            return Err(LinkError("link_unavailable"));
        }
        Ok(CommandReceipt {
            command_id: command.command_id,
            status: "queued",
        })
    }
}

#[derive(Default)]
struct MemoryWaves {
    by_key: Mutex<HashMap<String, WaveRecord>>,
    metadata: Mutex<HashMap<WaveId, WaveMetadata>>,
}

/// 实现方也可显式返回 async 块，与 trait 签名逐字一致。
// 这里故意用 `impl Future` + `async move` 的写法演示「手写返回类型」的合法实现，
// clippy 会建议改成 `async fn`，但那正好演示不到这一点，所以按用例意图放行。
#[allow(clippy::manual_async_fn)]
impl WaveRepository for MemoryWaves {
    fn register(
        &self,
        request: RegisterWaveRequest,
    ) -> impl Future<Output = Result<WaveRecord, StoreError>> + Send {
        async move {
            if request.assembled_sample_count > request.declared_sample_count {
                return Err(StoreError("count_relation"));
            }
            let mut by_key = self.by_key.lock().map_err(|_| StoreError("poisoned"))?;
            if let Some(existing) = by_key.get(&request.idempotency_key) {
                return Ok(existing.clone());
            }
            let wave_id = WaveId(format!("wave-{}", by_key.len() + 1));
            let record = WaveRecord {
                wave_id: wave_id.clone(),
            };
            by_key.insert(request.idempotency_key, record.clone());
            self.metadata
                .lock()
                .map_err(|_| StoreError("poisoned"))?
                .insert(
                    wave_id.clone(),
                    WaveMetadata {
                        wave_id,
                        sample_count: request.assembled_sample_count,
                    },
                );
            Ok(record)
        }
    }
}

impl WaveService for MemoryWaves {
    async fn metadata(&self, wave_id: WaveId) -> Result<WaveMetadata, WaveError> {
        let metadata = self.metadata.lock().map_err(|_| WaveError("poisoned"))?;
        metadata
            .get(&wave_id)
            .cloned()
            .ok_or(WaveError("not_found"))
    }

    async fn window(&self, request: WindowRequest) -> Result<WindowResult, WaveError> {
        let metadata = self.metadata(request.wave_id.clone()).await?;
        let end = request
            .start
            .checked_add(request.len)
            .ok_or(WaveError("window_overflow"))?;
        if request.len == 0 || end > metadata.sample_count {
            return Err(WaveError("window_out_of_range"));
        }
        Ok(WindowResult {
            start: request.start,
            len: request.len,
        })
    }
}

/// 泛型组合：静态分发，不需要 dyn 或装箱。
async fn register_then_window<S: WaveRepository + WaveService>(
    service: &S,
    request: RegisterWaveRequest,
) -> Result<WindowResult, WaveError> {
    let record = service
        .register(request)
        .await
        .map_err(|_| WaveError("register_failed"))?;
    service
        .window(WindowRequest {
            wave_id: record.wave_id,
            start: 0,
            len: 16,
        })
        .await
}

#[test]
fn sync_frame_decode_ack_and_assembly() {
    let profile = ProtocolProfile("flutter_ceju_current_v1");
    let mut parser = FixedParser::default();
    assert!(parser.feed(&[0xAA, 0x01]).is_empty());
    let frames = parser.feed(&[0x01, 0x02, 0xAA, 0x01, 0x02, 0x02, 0xAA]);
    assert_eq!(frames.len(), 2);
    assert_eq!(parser.pending, vec![0xAA]);

    let decode: DecodeMonitorFn = decode_monitor;
    let ack: BuildMonitorAckFn = build_monitor_ack;
    let first = decode(&frames[0], &profile).unwrap();
    let second = decode(&frames[1], &profile).unwrap();
    assert_eq!(
        decode(&Frame(vec![0, 0, 3, 2]), &profile),
        Err(ProtocolError("segment_index"))
    );
    assert_eq!(
        ack(&frames[0], AckStatus::Ok, &profile).unwrap(),
        vec![0xAA, 0x00]
    );

    let now = Instant::now();
    let mut assembler = WindowedAssembler {
        seen: Vec::new(),
        started: None,
        timeout: Duration::from_secs(5),
    };
    assert_eq!(
        assembler.accept(first.clone(), now),
        Ok(AssemblyEvent::Accepted { received: 1 })
    );
    assert_eq!(assembler.accept(first, now), Ok(AssemblyEvent::Duplicate));
    assert_eq!(
        assembler.accept(second, now),
        Ok(AssemblyEvent::Completed { segments: 2 })
    );
    let late = MonitorSegment {
        segment_1based: 1,
        total_segments: 2,
    };
    assert_eq!(
        assembler.accept(late, now + Duration::from_secs(6)),
        Ok(AssemblyEvent::Expired)
    );
}

#[test]
fn async_link_supervisor_futures_are_send() {
    let links = MemoryLinks::default();
    let link_id = LinkId("link-1".into());
    let open = links.open(LinkConfig {
        link_id: link_id.clone(),
        endpoint: "COM3".into(),
    });
    assert_send(&open);
    assert_eq!(
        block_on(open),
        Ok(LinkSnapshot {
            link_id: link_id.clone(),
            open: true
        })
    );
    let duplicate = block_on(links.open(LinkConfig {
        link_id: link_id.clone(),
        endpoint: "COM3".into(),
    }));
    assert_eq!(duplicate, Err(LinkError("already_open")));
    let command = DeviceCommand {
        link_id: link_id.clone(),
        command_id: "cmd-1".into(),
    };
    let submit = links.submit(command.clone());
    assert_send(&submit);
    assert_eq!(block_on(submit).unwrap().status, "queued");
    assert!(!block_on(links.close(link_id.clone())).unwrap().open);
    assert_eq!(
        block_on(links.submit(command)),
        Err(LinkError("link_unavailable"))
    );
}

#[test]
fn async_wave_services_compose_across_threads() {
    let waves = Arc::new(MemoryWaves::default());
    let request = RegisterWaveRequest {
        idempotency_key: "k-1".into(),
        declared_sample_count: 2048,
        assembled_sample_count: 2048,
    };
    let shared = Arc::clone(&waves);
    let handle =
        std::thread::spawn(move || block_on(register_then_window(shared.as_ref(), request)));
    assert_eq!(
        handle.join().unwrap(),
        Ok(WindowResult { start: 0, len: 16 })
    );

    let replay = block_on(waves.register(RegisterWaveRequest {
        idempotency_key: "k-1".into(),
        declared_sample_count: 2048,
        assembled_sample_count: 2048,
    }));
    assert_eq!(replay.unwrap().wave_id, WaveId("wave-1".into()));
    let overfull = waves.register(RegisterWaveRequest {
        idempotency_key: "k-2".into(),
        declared_sample_count: 2048,
        assembled_sample_count: 2049,
    });
    assert_send(&overfull);
    assert_eq!(block_on(overfull), Err(StoreError("count_relation")));
    let metadata = waves.metadata(WaveId("wave-1".into()));
    assert_send(&metadata);
    assert_eq!(block_on(metadata).unwrap().sample_count, 2048);
    let beyond = WindowRequest {
        wave_id: WaveId("wave-1".into()),
        start: 2040,
        len: 16,
    };
    assert_eq!(
        block_on(waves.window(beyond)),
        Err(WaveError("window_out_of_range"))
    );
    assert_eq!(
        block_on(waves.metadata(WaveId("missing".into()))),
        Err(WaveError("not_found"))
    );
}
