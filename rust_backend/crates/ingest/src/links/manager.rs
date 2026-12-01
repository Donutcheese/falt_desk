//! 运行时多链路管理。所有链路状态只由持有 `LinkManager` 的线程修改。
//!
//! - `create` 只校验和登记配置，不打开传输；`open` 才排定首次打开。
//! - 打开是阻塞调用，交给每次一个的线程；结果按 `(link_id, 代次)` 回到所有者，过期结果在所有者线程上释放。
//! - 每条链路同时最多一个打开任务。任务未返回时关闭停在 `closing`，不提前写断开或释放时间。
//! - 运行模式传输的读在专用读任务上完成；所有者只非阻塞地取队列。读任务没有真正退出前，
//!   关闭不进入 `disconnected`，同一链路也不再打开新连接。
//! - 设备字节只经 `LinkEntry::drive` → `tick_client` → `LinkDriver::tick` 写出。

use std::collections::BTreeMap;
use std::io;
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TryRecvError};
use std::time::Duration;

use protocol_core::{validate_frame_for_ack, FrameParser, MonitorSequenceContext};

use crate::links::driver::{CommandDriveOutcome, LinkDriver, TickStep, Transport};
use crate::links::host::ControlLinkView;
use crate::links::model::{
    link_error_code, CommandReceipt, LinkConfig, LinkError, LinkPhase, LinkSnapshot,
    LinkTransport, SubmitRequest, SERIAL_BAUD_RATES,
};
use crate::links::read_task::{QueueWater, ReleaseHandle, WakeSignal};
use crate::links::runtime::{CloseOutcome, LinkRuntime, OpenError};
use crate::links::supervisor::{CancelError, CancelOutcome, CommandSupervisor, SubmitError};
use crate::links::tcp::tick_client;
use crate::RxEvent;

/// 单进程可登记的链路上限默认值。设计选择，契约没有给数值。
///
/// docx 段 78「支持多终端接入，最大终端数可配置」：实际上限由
/// `FAULT_PLATFORM_MAX_LINKS` 决定（见 `configured_max_links`），这里只是默认值。
pub const MAX_LINKS: usize = 16;

/// 可配置上限的硬上限。再大就没有意义：每条链路一个读任务加一个打开线程。
pub const MAX_LINKS_LIMIT: usize = 256;

/// 上限配置的环境变量名。采集端与 API 侧文档同一口径。
pub const MAX_LINKS_ENV: &str = "FAULT_PLATFORM_MAX_LINKS";

/// 读 `FAULT_PLATFORM_MAX_LINKS`，返回生效值。非法或越界时回退默认并在 stderr 说明。
///
/// 无效值不静默取默认：现场把上限配错（写成 `16 条`、`0`、`-1`）时，
/// 启动日志里要能看见「我忽略了你写的值」。
pub fn configured_max_links() -> (usize, Option<String>) {
    match std::env::var(MAX_LINKS_ENV) {
        Ok(value) => parse_max_links(Some(value.as_str())),
        Err(_) => (MAX_LINKS, None),
    }
}

/// `configured_max_links` 的纯函数部分，便于单测（不碰进程环境）。
fn parse_max_links(raw: Option<&str>) -> (usize, Option<String>) {
    let Some(raw) = raw else {
        return (MAX_LINKS, None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return (MAX_LINKS, None);
    }
    match trimmed.parse::<usize>() {
        Ok(value) if (1..=MAX_LINKS_LIMIT).contains(&value) => (value, None),
        Ok(value) => (
            MAX_LINKS,
            Some(format!(
                "{MAX_LINKS_ENV}={value} 超出允许范围 1..={MAX_LINKS_LIMIT}，按默认 {MAX_LINKS} 生效"
            )),
        ),
        Err(_) => (
            MAX_LINKS,
            Some(format!(
                "{MAX_LINKS_ENV}={trimmed:?} 不是整数，按默认 {MAX_LINKS} 生效"
            )),
        ),
    }
}

/// 阻塞打开传输。在打开任务线程上调用。
pub trait Opener<T>: Clone + Send + 'static {
    fn open(&self, config: &LinkConfig) -> io::Result<T>;

    /// 创建时的准入。默认接受；生产打开器用它拒绝运行模式无法隔离读取的传输。
    fn admit(&self, _config: &LinkConfig) -> Result<(), LinkError> {
        Ok(())
    }
}

/// 运行模式管理的传输。默认实现表示没有读任务等额外资源。
pub trait ManagedTransport: Transport + Send + 'static {
    /// 打开被所有者接受后调用，启动专用读任务。
    fn start_reader(&mut self, _wake: &WakeSignal) -> io::Result<()> {
        Ok(())
    }

    /// 读任务与读句柄的真实释放观察。
    fn release_handle(&self) -> ReleaseHandle {
        ReleaseHandle::released()
    }

    fn queue_water(&self) -> QueueWater {
        QueueWater::default()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenOutcome {
    Accepted,
    AlreadyOpen,
}

impl OpenOutcome {
    pub fn as_str(&self) -> &'static str {
        match self {
            OpenOutcome::Accepted => "accepted",
            OpenOutcome::AlreadyOpen => "already_open",
        }
    }
}

/// 所有者在一轮里观察到的打开结果，供日志输出。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkNote {
    Opened { link_id: String, generation: u64 },
    OpenFailed { link_id: String, generation: u64, error: String },
    /// 过期的打开结果。成功打开的传输已在所有者线程上丢弃。
    StaleOpen { link_id: String, generation: u64, succeeded: bool },
}

struct OpenResult<T> {
    link_id: String,
    generation: u64,
    result: io::Result<T>,
}

/// 一条链路的运行状态。单链路宿主与多链路管理共用这份逻辑。
pub(crate) struct LinkEntry<T: Transport> {
    pub(crate) runtime: LinkRuntime,
    driver: Option<LinkDriver<T>>,
    link_id: String,
    endpoint: String,
    device_id: String,
    /// 只用于判断上行帧能否提供设备证据，不由此再写 ACK。
    evidence_sequence: MonitorSequenceContext,
    last_close: Option<CloseOutcome>,
    /// 尚未返回的打开任务代次。
    open_task: Option<u64>,
    /// 当前传输的读任务释放观察。
    current_release: Option<ReleaseHandle>,
    /// 传输已经丢弃、读任务还没退出的释放观察。
    retiring: Vec<ReleaseHandle>,
    /// 最近一次驱动拍看到的分帧计数（docx 段 42：帧头/校验码过滤要可统计）。
    frame_stats_open: protocol_core::FrameStats,
    /// 已经关闭的连接上累计的分帧计数；跨重连累加，不清零。
    frame_stats_closed: protocol_core::FrameStats,
}

impl<T: Transport> LinkEntry<T> {
    /// 传输层已由 ingest 打开并持有读写的 driver（非尝试探测）。
    pub(crate) fn holds_open_transport(&self) -> bool {
        self.driver.is_some()
    }

    /// 只建立运行时，不请求打开。
    pub(crate) fn new(config: LinkConfig, now_ms: i64) -> Self {
        Self {
            link_id: config.link_id.clone(),
            endpoint: config.endpoint.clone(),
            device_id: config.device_id.clone(),
            runtime: LinkRuntime::new(config, now_ms),
            driver: None,
            evidence_sequence: MonitorSequenceContext::new(),
            last_close: None,
            open_task: None,
            current_release: None,
            retiring: Vec::new(),
            frame_stats_open: protocol_core::FrameStats::default(),
            frame_stats_closed: protocol_core::FrameStats::default(),
        }
    }

    /// 本链路累计的分帧计数。断开不清零：沟通日志要能回答「这条链路这一生收了多少帧、
    /// 多少帧校验不过」，而不是只看当前连接。
    pub(crate) fn frame_stats(&self) -> protocol_core::FrameStats {
        add_frame_stats(self.frame_stats_closed, self.frame_stats_open)
    }

    /// 传输要丢弃时把当前连接的计数并入累计值，避免重连后归零。
    fn settle_frame_stats(&mut self) {
        self.frame_stats_closed = add_frame_stats(self.frame_stats_closed, self.frame_stats_open);
        self.frame_stats_open = protocol_core::FrameStats::default();
    }

    pub(crate) fn transport_mut(&mut self) -> Option<&mut T> {
        self.driver.as_mut().map(|driver| driver.transport_mut())
    }

    fn transport(&self) -> Option<&T> {
        self.driver.as_ref().map(|driver| driver.transport())
    }

    /// 上一个连接的读任务退出前不再打开新连接。
    pub(crate) fn needs_transport(&self, now_ms: i64) -> bool {
        self.driver.is_none()
            && self.open_task.is_none()
            && self.retiring.is_empty()
            && self.runtime.open_due(now_ms)
    }

    /// 传输被丢弃后把当前释放观察移入待退出列表；先经释放探针零等待收割退役资源
    /// （S-A1：退役写槽随探针存活、由所有者回合清空），再清掉已经退出的。
    fn collect_releases(&mut self) {
        if self.driver.is_none() {
            if let Some(release) = self.current_release.take() {
                self.retiring.push(release);
            }
        }
        if let Some(release) = &self.current_release {
            release.harvest_all();
        }
        for release in &self.retiring {
            release.harvest_all();
        }
        self.retiring.retain(|release| !release.is_released());
    }

    /// 关闭中、没有在途打开、读任务都已退出时，才记下两项关闭观察。
    fn settle_close(&mut self, supervisor: &mut CommandSupervisor, now_ms: i64) {
        if self.runtime.snapshot().phase == LinkPhase::Closing
            && self.open_task.is_none()
            && self.retiring.is_empty()
        {
            self.observe_closed(supervisor, now_ms);
        }
    }

    pub(crate) fn begin_open(&mut self, now_ms: i64) -> Option<u64> {
        self.runtime.begin_open(now_ms)
    }

    /// 代次仍有效才装上传输。过期成功会丢掉传输，并且不把释放时间写到当前连接上。
    pub(crate) fn attach_open(
        &mut self,
        supervisor: &mut CommandSupervisor,
        generation: u64,
        transport: T,
        now_ms: i64,
    ) -> bool {
        if self.runtime.complete_open(generation, Ok(()), now_ms) {
            self.driver = Some(LinkDriver::new(self.endpoint.clone(), transport));
            supervisor.clear_protocol_evidence(&self.link_id);
            self.evidence_sequence = MonitorSequenceContext::new();
            supervisor.set_link_phase(&self.link_id, LinkPhase::TransportOpen);
            true
        } else {
            drop(transport);
            if let Some(release) = self.runtime.take_open_release() {
                let _ = self.runtime.release_open(release, now_ms);
            }
            false
        }
    }

    pub(crate) fn fail_open(
        &mut self,
        supervisor: &mut CommandSupervisor,
        generation: u64,
        message: String,
        now_ms: i64,
    ) -> bool {
        let accepted =
            self.runtime
                .complete_open(generation, Err(OpenError::Other(message)), now_ms);
        if accepted {
            supervisor.set_link_phase(&self.link_id, LinkPhase::Fault);
        }
        accepted
    }

    pub(crate) fn control_view(&self, supervisor: &CommandSupervisor) -> ControlLinkView {
        let observation = supervisor.protocol_observation(&self.link_id);
        ControlLinkView {
            snapshot: self.runtime.snapshot(),
            generation: self.runtime.generation(),
            observed_device_raw_hex: observation.map(|(raw, _)| raw_hex(&raw)),
            evidence_generation: observation.map(|(_, generation)| generation),
            close_outcome: self.last_close,
        }
    }

    /// 一次驱动拍：转交尚未写出的命令、读、写、把结果交回监督器。
    pub(crate) fn drive(
        &mut self,
        supervisor: &mut CommandSupervisor,
        now_ms: i64,
    ) -> io::Result<Vec<RxEvent>> {
        self.hand_commands(supervisor, now_ms);
        let mut driver = self.driver.take();
        let result = if let Some(driver) = driver.as_mut() {
            tick_client(driver, &mut self.runtime, now_ms)
        } else {
            Ok(Vec::new())
        };
        let steps = driver
            .as_mut()
            .map(|item| item.take_tick_steps())
            .unwrap_or_default();
        if let Some(item) = driver.as_ref() {
            self.frame_stats_open = item.session().frame_stats();
        }
        let failed = self.runtime.snapshot().phase == LinkPhase::Fault;
        if failed {
            self.frame_stats_closed = add_frame_stats(self.frame_stats_closed, self.frame_stats_open);
            self.frame_stats_open = protocol_core::FrameStats::default();
        }
        self.driver = if failed { None } else { driver };
        self.settle_supervisor(supervisor, now_ms, &steps);
        if failed {
            supervisor.set_link_phase(&self.link_id, LinkPhase::Fault);
            supervisor.clear_protocol_evidence(&self.link_id);
            self.evidence_sequence = MonitorSequenceContext::new();
        }
        result
    }

    /// 关闭并当场记录两项观察。只给同步打开的单链路宿主用：那里不会有在途打开任务。
    pub(crate) fn shutdown(&mut self, supervisor: &mut CommandSupervisor, now_ms: i64) -> CloseOutcome {
        let outcome = self.runtime.close(now_ms);
        self.settle_frame_stats();
        self.driver = None;
        self.runtime.on_transport_closed(now_ms);
        self.runtime.on_resources_released(now_ms);
        supervisor.set_link_phase(&self.link_id, LinkPhase::Disconnected);
        supervisor.clear_protocol_evidence(&self.link_id);
        self.evidence_sequence = MonitorSequenceContext::new();
        self.last_close = Some(outcome);
        outcome
    }

    /// 接受关闭，返回接受瞬间的快照。两项关闭观察由管理器在打开任务与读任务都回收后记下。
    fn begin_close(
        &mut self,
        supervisor: &mut CommandSupervisor,
        now_ms: i64,
    ) -> (LinkSnapshot, CloseOutcome) {
        let outcome = self.runtime.close(now_ms);
        let snapshot = self.runtime.snapshot();
        if outcome == CloseOutcome::Accepted {
            self.settle_frame_stats();
            self.driver = None;
            supervisor.set_link_phase(&self.link_id, LinkPhase::Closing);
            supervisor.clear_protocol_evidence(&self.link_id);
            self.evidence_sequence = MonitorSequenceContext::new();
        }
        if outcome != CloseOutcome::AlreadyClosing {
            self.last_close = Some(outcome);
        }
        (snapshot, outcome)
    }

    fn observe_closed(&mut self, supervisor: &mut CommandSupervisor, now_ms: i64) {
        self.runtime.on_transport_closed(now_ms);
        self.runtime.on_resources_released(now_ms);
        if self.runtime.snapshot().phase == LinkPhase::Disconnected {
            supervisor.set_link_phase(&self.link_id, LinkPhase::Disconnected);
        }
    }

    /// 先推进已经发送命令的到期，再按驱动里的真实顺序交错登记写出结果和应答。
    fn settle_supervisor(
        &mut self,
        supervisor: &mut CommandSupervisor,
        now_ms: i64,
        steps: &[TickStep],
    ) {
        supervisor.tick(now_ms);
        for step in steps {
            match step {
                TickStep::Outcome(outcome) => {
                    supervisor.apply_driver_command_outcomes(std::slice::from_ref(outcome), now_ms);
                }
                TickStep::Frame(frame) => {
                    supervisor.on_rx_frame(&self.link_id, frame, now_ms);
                    self.note_device_evidence(supervisor, frame, now_ms);
                }
            }
        }
    }

    /// 格式、校验和与现有上行业务校验都通过，且原始标识等于配置设备时，绑定当前连接证据。
    /// 不调用 ACK 写出。错误设备或无效帧不覆盖已有证据。
    fn note_device_evidence(
        &mut self,
        supervisor: &mut CommandSupervisor,
        frame: &protocol_core::ParsedFrame,
        now_ms: i64,
    ) {
        if self.runtime.snapshot().phase != LinkPhase::TransportOpen {
            return;
        }
        let mut parser = FrameParser::new();
        let Ok(mut frames) = parser.feed(&frame.raw) else {
            return;
        };
        if frames.len() != 1 {
            return;
        }
        let Some(reparsed) = frames.pop() else {
            return;
        };
        if reparsed != *frame {
            return;
        }
        let validation =
            validate_frame_for_ack(reparsed, Some(&mut self.evidence_sequence), now_ms);
        if !validation.valid {
            return;
        }
        let Ok(expected) = protocol_core::normalize_device_id(&self.device_id) else {
            return;
        };
        if validation.frame.device_raw != expected {
            return;
        }
        supervisor.set_protocol_evidence(&self.link_id, validation.frame.device_raw);
    }

    fn hand_commands(&mut self, supervisor: &mut CommandSupervisor, now_ms: i64) {
        if self.driver.is_none() {
            return;
        }
        let mut frames = Vec::new();
        while let Some(item) = supervisor.take_queued_command(&self.link_id) {
            frames.push(item);
        }
        let Some(driver) = self.driver.as_mut() else {
            return;
        };
        let mut discarded = Vec::new();
        for (command_id, frame) in frames {
            if driver.tx_mut().push_command(&command_id, frame).is_err() {
                discarded.push(command_id);
            }
        }
        if discarded.is_empty() {
            return;
        }
        let outcomes: Vec<_> = discarded
            .into_iter()
            .map(|command_id| CommandDriveOutcome::Discarded {
                command_id,
                at_ms: now_ms,
                reason: "driver_rejected_command".into(),
            })
            .collect();
        supervisor.apply_driver_command_outcomes(&outcomes, now_ms);
    }

    fn quiescent(&self) -> bool {
        if self.open_task.is_some() || !self.retiring.is_empty() {
            return false;
        }
        match self.runtime.snapshot().phase {
            LinkPhase::Disconnected => true,
            LinkPhase::Configured => !self.runtime.started(),
            _ => false,
        }
    }
}

/// 两段分帧计数相加：跨重连累计时不能只保留最后一次连接的数。
pub(crate) fn add_frame_stats(
    left: protocol_core::FrameStats,
    right: protocol_core::FrameStats,
) -> protocol_core::FrameStats {
    protocol_core::FrameStats {
        bytes_in: left.bytes_in + right.bytes_in,
        frames_ok: left.frames_ok + right.frames_ok,
        checksum_failures: left.checksum_failures + right.checksum_failures,
        resyncs: left.resyncs + right.resyncs,
        desync_bytes: left.desync_bytes + right.desync_bytes,
        overflows: left.overflows + right.overflows,
    }
}

pub(crate) fn raw_hex(raw: &[u8; 17]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(34);
    for byte in raw {
        out.push(DIGITS[(byte >> 4) as usize] as char);
        out.push(DIGITS[(byte & 0x0F) as usize] as char);
    }
    out
}

/// 同一 transport 下的规范化端点。串口去掉 `\\.\` 前缀，Windows 下不区分大小写；TCP 为小写主机加端口。不做 DNS 解析。
pub fn endpoint_key(config: &LinkConfig) -> Result<String, LinkError> {
    match config.transport {
        LinkTransport::Serial => {
            let trimmed = config.endpoint.trim();
            let name = trimmed.strip_prefix(r"\\.\").unwrap_or(trimmed);
            if name.is_empty() {
                return Err(LinkError::new(link_error_code::INVALID_CONFIG, "串口端点不能为空"));
            }
            let name = if cfg!(windows) {
                name.to_ascii_uppercase()
            } else {
                name.to_string()
            };
            Ok(format!("serial|{name}"))
        }
        LinkTransport::Tcp => {
            let Some((host, port)) = config.endpoint.trim().rsplit_once(':') else {
                return Err(LinkError::new(
                    link_error_code::INVALID_CONFIG,
                    "TCP 端点必须是 host:port",
                ));
            };
            let port: u16 = port.parse().map_err(|_| {
                LinkError::new(link_error_code::INVALID_CONFIG, "TCP 端口必须是 1–65535")
            })?;
            if port == 0 || host.is_empty() {
                return Err(LinkError::new(
                    link_error_code::INVALID_CONFIG,
                    "TCP 端点必须是 host:port，端口 1–65535",
                ));
            }
            Ok(format!("tcp|{}:{port}", host.to_ascii_lowercase()))
        }
    }
}

fn validate_config(config: &LinkConfig) -> Result<String, LinkError> {
    let key = endpoint_key(config)?;
    if config.transport == LinkTransport::Serial && !SERIAL_BAUD_RATES.contains(&config.baud_rate) {
        return Err(LinkError::new(
            link_error_code::INVALID_CONFIG,
            format!("baud_rate {} 不在允许的取值里", config.baud_rate),
        ));
    }
    if config.device_id.is_empty() || protocol_core::normalize_device_id(&config.device_id).is_err() {
        return Err(LinkError::new(
            link_error_code::INVALID_CONFIG,
            "device_id 不能为空，且必须能编码成 17 字节设备标识",
        ));
    }
    Ok(key)
}

pub struct LinkManager<T: ManagedTransport, O: Opener<T>> {
    opener: O,
    supervisor: CommandSupervisor,
    entries: BTreeMap<String, LinkEntry<T>>,
    endpoints: BTreeMap<String, String>,
    max_links: usize,
    results_tx: SyncSender<OpenResult<T>>,
    results_rx: Receiver<OpenResult<T>>,
    notes: Vec<LinkNote>,
    wake: WakeSignal,
    water: QueueWater,
}

impl<T: ManagedTransport, O: Opener<T>> LinkManager<T, O> {
    pub fn new(opener: O) -> Self {
        Self::with_max_links(opener, MAX_LINKS)
    }

    /// 用指定上限构造。上限取 `1..=MAX_LINKS_LIMIT`，越界按边界收敛。
    ///
    /// 收敛而不是报错：调用方（`main`）已经用 `configured_max_links` 把非法配置
    /// 挡在默认值上，这里再夹一次是为了让 `with_max_links` 自己也不会造出
    /// 「容量 0 → `sync_channel(0)` 永不返回」这类坏状态。
    pub fn with_max_links(opener: O, max_links: usize) -> Self {
        let max_links = max_links.clamp(1, MAX_LINKS_LIMIT);
        let (results_tx, results_rx) = sync_channel(max_links);
        let mut supervisor = CommandSupervisor::new();
        supervisor.set_device_scoped_admission(true);
        Self {
            opener,
            supervisor,
            entries: BTreeMap::new(),
            endpoints: BTreeMap::new(),
            max_links,
            results_tx,
            results_rx,
            notes: Vec::new(),
            wake: WakeSignal::default(),
            water: QueueWater::default(),
        }
    }

    /// 本进程可同时登记的链路数上限（docx 段 78 的可配置项）。
    pub fn max_links(&self) -> usize {
        self.max_links
    }

    pub fn supervisor(&self) -> &CommandSupervisor {
        &self.supervisor
    }

    /// 等到读任务入队、读任务退出或打开任务返回，最多 `timeout`。不忙等。
    pub fn wait_for_input(&self, timeout: Duration) -> bool {
        self.wake.wait(timeout)
    }

    /// 读任务唤醒信号。控制输入等外部来源也可借它唤醒所有者。
    pub fn wake_signal(&self) -> WakeSignal {
        self.wake.clone()
    }

    /// 所有链路读队列至今的最高水位。
    pub fn queue_high_water(&self) -> QueueWater {
        self.water
    }

    /// 本管理器各链路上尚未退出的读任务数（当前加待退出）。
    pub fn read_tasks(&self) -> usize {
        self.entries
            .values()
            .map(|entry| {
                usize::from(entry.current_release.as_ref().is_some_and(|r| !r.is_released()))
                    + entry.retiring.len()
            })
            .sum()
    }

    /// 只校验和登记，不做 I/O。`link_id` 为空时由服务端生成 UUID。
    pub fn create(&mut self, mut config: LinkConfig, now_ms: i64) -> Result<LinkSnapshot, LinkError> {
        let key = validate_config(&config)?;
        self.opener.admit(&config)?;
        if !config.link_id.is_empty() && self.entries.contains_key(&config.link_id) {
            return Err(LinkError::new(
                link_error_code::CONFIG_CONFLICT,
                "link_id 已存在",
            ));
        }
        if self.endpoints.contains_key(&key) {
            return Err(LinkError::new(
                link_error_code::DUPLICATE_ENDPOINT,
                "同一传输和端点已经有配置",
            ));
        }
        // docx 段 78：上限可配，文案报生效值，让现场看得见自己配的数。
        if self.entries.len() >= self.max_links {
            return Err(LinkError::new(
                link_error_code::LINK_CAPACITY_EXHAUSTED,
                format!("链路数已达上限 {}", self.max_links),
            ));
        }
        if config.link_id.is_empty() {
            config.link_id = uuid::Uuid::new_v4().to_string();
        }
        let link_id = config.link_id.clone();
        self.supervisor
            .upsert_link(config.clone(), LinkPhase::Configured);
        let entry = LinkEntry::new(config, now_ms);
        let snapshot = entry.runtime.snapshot();
        self.entries.insert(link_id.clone(), entry);
        self.endpoints.insert(key, link_id);
        Ok(snapshot)
    }

    /// 受理打开。返回只表示已受理或已在进行，不表示传输已经打开。
    pub fn open(&mut self, link_id: &str, now_ms: i64) -> Result<(LinkSnapshot, OpenOutcome), LinkError> {
        let entry = self.entries.get_mut(link_id).ok_or_else(not_found)?;
        let phase = entry.runtime.snapshot().phase;
        let outcome = match phase {
            LinkPhase::Closing => {
                return Err(LinkError::new(
                    link_error_code::LINK_CLOSING,
                    "关闭尚未完成，观察到 disconnected 后才能重新打开",
                ))
            }
            LinkPhase::Configured if !entry.runtime.started() => {
                entry.runtime.start(now_ms);
                OpenOutcome::Accepted
            }
            LinkPhase::Disconnected => {
                if entry.open_task.is_some() || !entry.retiring.is_empty() {
                    return Err(LinkError::new(
                        link_error_code::LINK_CLOSING,
                        "上一轮打开任务尚未回收",
                    ));
                }
                entry
                    .runtime
                    .reopen(now_ms)
                    .map_err(|_| LinkError::new(link_error_code::LINK_CLOSING, "链路不能重新打开"))?;
                entry.last_close = None;
                self.supervisor
                    .set_link_phase(link_id, LinkPhase::Configured);
                OpenOutcome::Accepted
            }
            _ => OpenOutcome::AlreadyOpen,
        };
        Ok((entry.runtime.snapshot(), outcome))
    }

    /// 接受关闭，返回接受瞬间的快照。
    pub fn close(&mut self, link_id: &str, now_ms: i64) -> Result<(LinkSnapshot, CloseOutcome), LinkError> {
        let entry = self.entries.get_mut(link_id).ok_or_else(not_found)?;
        let accepted = entry.begin_close(&mut self.supervisor, now_ms);
        entry.collect_releases();
        entry.settle_close(&mut self.supervisor, now_ms);
        Ok(accepted)
    }

    pub fn submit(
        &mut self,
        request: SubmitRequest,
        now_ms: i64,
    ) -> Result<(CommandReceipt, bool), SubmitError> {
        if !self.entries.contains_key(&request.link_id) {
            return Err(SubmitError::LinkNotFound);
        }
        self.supervisor.submit(
            &request.principal,
            &request.link_id,
            &request.idempotency_key,
            request.command,
            now_ms,
        )
    }

    pub fn cancel(
        &mut self,
        command_id: &str,
        now_ms: i64,
    ) -> Result<(CommandReceipt, CancelOutcome), CancelError> {
        self.supervisor.cancel(command_id, now_ms)
    }

    pub fn receipt(&self, command_id: &str) -> Option<CommandReceipt> {
        self.supervisor.receipt(command_id)
    }

    pub fn config(&self, link_id: &str) -> Option<&LinkConfig> {
        self.entries.get(link_id).map(|entry| entry.runtime.config())
    }

    pub fn link(&self, link_id: &str) -> Option<ControlLinkView> {
        self.entries
            .get(link_id)
            .map(|entry| entry.control_view(&self.supervisor))
    }

    pub fn links(&self) -> Vec<ControlLinkView> {
        self.entries
            .values()
            .map(|entry| entry.control_view(&self.supervisor))
            .collect()
    }

    /// 逐链路分帧计数（docx 段 42）：帧头丢失、校验码不符都要能被报表统计到。
    pub fn frame_stats(&self) -> Vec<(String, protocol_core::FrameStats)> {
        self.entries
            .iter()
            .map(|(link_id, entry)| (link_id.clone(), entry.frame_stats()))
            .collect()
    }

    /// ingest 已实际打开传输（持有 driver）的串口端点原名，供 ListLinkPorts 补全未枚举项。
    pub fn held_serial_endpoints(&self) -> Vec<String> {
        use crate::links::model::LinkTransport;
        self.entries
            .values()
            .filter(|entry| entry.holds_open_transport())
            .filter(|entry| entry.runtime.config().transport == LinkTransport::Serial)
            .map(|entry| entry.runtime.config().endpoint.clone())
            .collect()
    }

    /// ingest 已实际打开传输（持有 driver）的串口端点归一化名，供 ListLinkPorts 只读查询。
    pub fn occupied_serial_ports(&self) -> std::collections::HashSet<String> {
        use crate::links::model::LinkTransport;
        use crate::links::ports::normalize_port_name;
        let mut set = std::collections::HashSet::new();
        for entry in self.entries.values() {
            let config = entry.runtime.config();
            if config.transport != LinkTransport::Serial {
                continue;
            }
            if !entry.holds_open_transport() {
                continue;
            }
            set.insert(normalize_port_name(&config.endpoint));
        }
        set
    }

    pub fn runtime(&self, link_id: &str) -> Option<&LinkRuntime> {
        self.entries.get(link_id).map(|entry| &entry.runtime)
    }

    /// 打开任务仍未返回的链路数。
    pub fn open_tasks(&self) -> usize {
        self.entries
            .values()
            .filter(|entry| entry.open_task.is_some())
            .count()
    }

    /// 全部链路都处于未启动的 configured 或 disconnected，且没有在途打开任务。
    pub fn quiescent(&self) -> bool {
        self.entries.values().all(LinkEntry::quiescent)
    }

    pub fn take_notes(&mut self) -> Vec<LinkNote> {
        std::mem::take(&mut self.notes)
    }

    /// 一轮：排空打开结果 → 回收已退出读任务 → 派打开任务 → 按 `link_id` 顺序逐链路驱动。
    /// 驱动只非阻塞地取读队列，每链路仍受驱动每拍读预算约束。
    pub fn turn(&mut self, now_ms: i64) -> Vec<(String, io::Result<Vec<RxEvent>>)> {
        self.drain_open_results(now_ms);
        self.settle_all(now_ms);
        self.spawn_open_tasks(now_ms);
        let mut out = Vec::with_capacity(self.entries.len());
        for (link_id, entry) in self.entries.iter_mut() {
            out.push((link_id.clone(), entry.drive(&mut self.supervisor, now_ms)));
            if let Some(transport) = entry.transport() {
                let water = transport.queue_water();
                self.water.bytes = self.water.bytes.max(water.bytes);
                self.water.chunks = self.water.chunks.max(water.chunks);
            }
        }
        self.settle_all(now_ms);
        out
    }

    fn settle_all(&mut self, now_ms: i64) {
        for entry in self.entries.values_mut() {
            entry.collect_releases();
            entry.settle_close(&mut self.supervisor, now_ms);
        }
    }

    fn drain_open_results(&mut self, now_ms: i64) {
        loop {
            let done = match self.results_rx.try_recv() {
                Ok(done) => done,
                Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => return,
            };
            let Some(entry) = self.entries.get_mut(&done.link_id) else {
                continue;
            };
            if entry.open_task == Some(done.generation) {
                entry.open_task = None;
            }
            let mut succeeded = done.result.is_ok();
            let current = entry.runtime.opening_generation() == Some(done.generation)
                && entry.runtime.snapshot().phase == LinkPhase::Opening;
            let accepted = match done.result {
                Ok(mut transport) if current => match transport.start_reader(&self.wake) {
                    Ok(()) => {
                        let release = transport.release_handle();
                        let accepted =
                            entry.attach_open(&mut self.supervisor, done.generation, transport, now_ms);
                        if accepted {
                            entry.current_release = Some(release);
                        } else {
                            entry.retiring.push(release);
                        }
                        accepted
                    }
                    Err(error) => {
                        drop(transport);
                        succeeded = false;
                        let message = format!("读任务启动失败: {error}");
                        let accepted =
                            entry.fail_open(&mut self.supervisor, done.generation, message.clone(), now_ms);
                        self.notes.push(LinkNote::OpenFailed {
                            link_id: done.link_id.clone(),
                            generation: done.generation,
                            error: message,
                        });
                        accepted
                    }
                },
                // 过期的成功打开没有启动读任务，丢弃即释放。
                Ok(transport) => {
                    entry.attach_open(&mut self.supervisor, done.generation, transport, now_ms)
                }
                Err(error) => {
                    let message = error.to_string();
                    let accepted =
                        entry.fail_open(&mut self.supervisor, done.generation, message.clone(), now_ms);
                    if accepted {
                        self.notes.push(LinkNote::OpenFailed {
                            link_id: done.link_id.clone(),
                            generation: done.generation,
                            error: message,
                        });
                    }
                    accepted
                }
            };
            if accepted && succeeded {
                self.notes.push(LinkNote::Opened {
                    link_id: done.link_id.clone(),
                    generation: done.generation,
                });
            }
            if !accepted {
                self.notes.push(LinkNote::StaleOpen {
                    link_id: done.link_id.clone(),
                    generation: done.generation,
                    succeeded,
                });
            }
            entry.collect_releases();
            entry.settle_close(&mut self.supervisor, now_ms);
        }
    }

    fn spawn_open_tasks(&mut self, now_ms: i64) {
        for (link_id, entry) in self.entries.iter_mut() {
            if !entry.needs_transport(now_ms) {
                continue;
            }
            let Some(generation) = entry.begin_open(now_ms) else {
                continue;
            };
            let config = entry.runtime.config().clone();
            let opener = self.opener.clone();
            let reply = self.results_tx.clone();
            let wake = self.wake.clone();
            let task_link = link_id.clone();
            let spawned = std::thread::Builder::new()
                .name("ingest-open".into())
                .spawn(move || {
                    let result = opener.open(&config);
                    let _ = reply.send(OpenResult {
                        link_id: task_link,
                        generation,
                        result,
                    });
                    wake.notify();
                });
            match spawned {
                Ok(_) => entry.open_task = Some(generation),
                Err(error) => {
                    let message = format!("打开任务启动失败: {error}");
                    entry.fail_open(&mut self.supervisor, generation, message.clone(), now_ms);
                    self.notes.push(LinkNote::OpenFailed {
                        link_id: link_id.clone(),
                        generation,
                        error: message,
                    });
                }
            }
        }
    }
}

fn not_found() -> LinkError {
    LinkError::new(link_error_code::LINK_NOT_FOUND, "链路不存在")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::links::model::LinkConfig;

    struct FakeTransport;

    impl Transport for FakeTransport {
        fn read_available(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
            Ok(0)
        }

        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl ManagedTransport for FakeTransport {}

    #[derive(Clone)]
    struct FakeOpener;

    impl Opener<FakeTransport> for FakeOpener {
        fn open(&self, _config: &LinkConfig) -> io::Result<FakeTransport> {
            Ok(FakeTransport)
        }
    }

    fn manager_with(max_links: usize) -> LinkManager<FakeTransport, FakeOpener> {
        LinkManager::with_max_links(FakeOpener, max_links)
    }

    fn serial(endpoint: &str) -> LinkConfig {
        LinkConfig::serial("", endpoint, "DEV-LINK-1")
    }

    #[test]
    fn capacity_rejection_uses_configured_limit_not_default() {
        let mut manager = manager_with(2);
        assert_eq!(manager.max_links(), 2);
        assert!(manager.create(serial("COM91"), 0).is_ok());
        assert!(manager.create(serial("COM92"), 0).is_ok());
        let error = manager.create(serial("COM93"), 0).expect_err("第三条必须被拒");
        assert_eq!(error.code, link_error_code::LINK_CAPACITY_EXHAUSTED);
        // 文案报生效值：现场把上限配成 2 时，报错里必须写 2 而不是默认的 16。
        assert!(error.message.contains('2'), "实际文案：{}", error.message);
    }

    #[test]
    fn default_capacity_allows_sixteen_links() {
        let manager = manager_with(MAX_LINKS);
        assert_eq!(manager.max_links(), MAX_LINKS);
        let manager = LinkManager::<FakeTransport, FakeOpener>::new(FakeOpener);
        assert_eq!(manager.max_links(), MAX_LINKS, "new 必须沿用默认上限");
    }

    #[test]
    fn capacity_is_clamped_into_supported_range() {
        // 0 会让 sync_channel(0) 退化成不缓冲，必须夹到 1；超上限夹到硬上限。
        assert_eq!(manager_with(0).max_links(), 1);
        assert_eq!(
            manager_with(MAX_LINKS_LIMIT + 100).max_links(),
            MAX_LINKS_LIMIT
        );
    }

    #[test]
    fn max_links_env_parsing_keeps_defaults_and_explains_bad_values() {
        assert_eq!(parse_max_links(None), (MAX_LINKS, None));
        assert_eq!(parse_max_links(Some("   ")), (MAX_LINKS, None));
        assert_eq!(parse_max_links(Some(" 24 ")), (24, None));
        assert_eq!(parse_max_links(Some("1")), (1, None));
        assert_eq!(parse_max_links(Some("256")), (MAX_LINKS_LIMIT, None));

        let (value, warning) = parse_max_links(Some("0"));
        assert_eq!(value, MAX_LINKS);
        assert!(warning.expect("0 必须给出说明").contains("超出允许范围"));

        let (value, warning) = parse_max_links(Some("999"));
        assert_eq!(value, MAX_LINKS);
        assert!(warning.expect("超上限必须给出说明").contains("256"));

        let (value, warning) = parse_max_links(Some("16 条"));
        assert_eq!(value, MAX_LINKS);
        assert!(warning.expect("非整数必须给出说明").contains("不是整数"));
    }
}
