//! 单链路生命周期状态机（打开、断线重连、关闭裁决）。
//!
//! - `transport_open` 只表示传输打开；`device_online` / `protocol_confirmed` 需独立证据。
//! - `close` 与打开在同一裁决点决定先后：关闭先接受则迟到的成功回调被拒绝，
//!   排队的重连不再执行。重复 `close` 不改 `close_accepted_at`。
//! - 每次 `tick` 最多打开一次。时间回退不补尝试，大跨度也不回放中间历史。
//! - 同步 `tick` 与 `begin_open` / `complete_open` 共用同一次代次和阶段转换。

use crate::links::backoff::ReconnectBackoff;
use crate::links::model::{LinkConfig, LinkPhase, LinkSnapshot, ReconnectState};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenError {
    Busy(String),
    Denied(String),
    NotFound(String),
    Other(String),
}

impl OpenError {
    pub fn message(&self) -> &str {
        match self {
            OpenError::Busy(message)
            | OpenError::Denied(message)
            | OpenError::NotFound(message)
            | OpenError::Other(message) => message,
        }
    }
}

/// 打开传输。测试用假实现按脚本返回结果。
pub trait TransportOpener {
    fn open(&mut self, config: &LinkConfig) -> Result<(), OpenError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseOutcome {
    Accepted,
    AlreadyClosing,
    AlreadyDisconnected,
}

/// 重新打开只允许从 `Disconnected` 开始，即两项关闭观察都已记下。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReopenError {
    NotDisconnected(LinkPhase),
}

#[derive(Debug, Clone)]
pub struct LinkRuntime {
    config: LinkConfig,
    phase: LinkPhase,
    configured_at_ms: i64,
    phase_changed_at_ms: Option<i64>,
    started: bool,
    /// 关闭接受后为 false，取消后续自动重连。
    reconnect_allowed: bool,
    next_attempt_at_ms: Option<i64>,
    last_now_ms: Option<i64>,
    generation: u64,
    /// 当前尚未完成的异步打开代次。
    opening: Option<u64>,
    attempts: Vec<i64>,
    backoff: ReconnectBackoff,
    reconnect: Option<ReconnectState>,
    close_accepted_at_ms: Option<i64>,
    last_error: Option<String>,
    last_error_at_ms: Option<i64>,
    device_online: Option<bool>,
    device_online_evidence: Option<String>,
    protocol_confirmed: Option<bool>,
    protocol_evidence: Option<String>,
    transport_closed_at_ms: Option<i64>,
    resources_released_at_ms: Option<i64>,
    /// 本次关闭代次。关闭观察必须对上它。
    close_generation: Option<u64>,
    /// 关闭时尚未完成的打开代次。只有这个代次的释放能记入本次关闭。
    close_inflight: Option<u64>,
    transport_closed_generation: Option<u64>,
    resources_released_generation: Option<u64>,
    /// 迟到成功打开交给调用方关闭的代次。
    owed_releases: Vec<u64>,
    acknowledged_releases: Vec<u64>,
    /// 同一次传输丢失已经收口，重复观察不再推进代次或退避。
    loss_latched: bool,
}

/// 调用方实际持有的打开结果。运行时不代为关闭，必须交回 `release_open`。
#[derive(Debug, PartialEq, Eq)]
pub struct OpenRelease {
    generation: u64,
}

impl OpenRelease {
    pub fn generation(&self) -> u64 {
        self.generation
    }
}

impl LinkRuntime {
    pub fn new(config: LinkConfig, now_ms: i64) -> Self {
        let reconnect_allowed = config.auto_reconnect;
        Self {
            config,
            phase: LinkPhase::Configured,
            configured_at_ms: now_ms,
            phase_changed_at_ms: None,
            started: false,
            reconnect_allowed,
            next_attempt_at_ms: None,
            last_now_ms: None,
            generation: 0,
            opening: None,
            attempts: Vec::new(),
            backoff: ReconnectBackoff::new(),
            reconnect: None,
            close_accepted_at_ms: None,
            last_error: None,
            last_error_at_ms: None,
            device_online: None,
            device_online_evidence: None,
            protocol_confirmed: None,
            protocol_evidence: None,
            transport_closed_at_ms: None,
            resources_released_at_ms: None,
            close_generation: None,
            close_inflight: None,
            transport_closed_generation: None,
            resources_released_generation: None,
            owed_releases: Vec::new(),
            acknowledged_releases: Vec::new(),
            loss_latched: false,
        }
    }

    /// 请求第一次打开。重复调用、打开进行中、以及关闭之后都不重置退避，也不撤销关闭。
    pub fn start(&mut self, now_ms: i64) {
        if self.is_closed() || self.started {
            return;
        }
        self.started = true;
        self.next_attempt_at_ms = Some(now_ms);
        self.reconnect = Some(ReconnectState::Scheduled);
    }

    /// 推进到 `now_ms`。到期时最多同步打开一次。
    pub fn tick<O: TransportOpener>(&mut self, opener: &mut O, now_ms: i64) -> bool {
        if self.is_closed() {
            return false;
        }
        if self.last_now_ms.is_some_and(|last| now_ms < last) {
            return false;
        }
        self.last_now_ms = Some(now_ms);
        let Some(due) = self.next_attempt_at_ms else {
            return false;
        };
        if now_ms < due {
            return false;
        }
        let Some(generation) = self.begin_open(now_ms) else {
            return false;
        };
        let result = opener.open(&self.config);
        self.complete_open(generation, result, now_ms);
        true
    }

    /// 开始一次异步打开。关闭后返回 `None`。新的代次使上一次回调过期。
    pub fn begin_open(&mut self, now_ms: i64) -> Option<u64> {
        if !self.started || self.is_closed() {
            return None;
        }
        self.generation = self.generation.wrapping_add(1);
        if self.generation == 0 {
            self.generation = 1;
        }
        self.opening = Some(self.generation);
        self.next_attempt_at_ms = None;
        self.attempts.push(now_ms);
        self.set_phase(LinkPhase::Opening, now_ms);
        self.clear_link_evidence();
        Some(self.generation)
    }

    /// 异步打开完成。代次不符或关闭已接受时拒绝。
    /// 拒绝的成功结果不会记成已释放；调用方用 `take_open_release` 拿走清理责任。
    pub fn complete_open(
        &mut self,
        generation: u64,
        result: Result<(), OpenError>,
        now_ms: i64,
    ) -> bool {
        let current = self.opening == Some(generation) && !self.is_closed();
        if !current {
            if result.is_ok() {
                self.owed_releases.push(generation);
            }
            if self.opening == Some(generation) {
                self.opening = None;
            }
            return false;
        }
        self.opening = None;
        match result {
            Ok(()) => {
                self.set_phase(LinkPhase::TransportOpen, now_ms);
                self.backoff.reset();
                self.next_attempt_at_ms = None;
                self.reconnect = Some(ReconnectState::Idle);
                self.last_error = None;
                self.last_error_at_ms = None;
                self.loss_latched = false;
                true
            }
            Err(error) => {
                self.enter_fault(error.message(), now_ms);
                self.schedule_retry(now_ms);
                true
            }
        }
    }

    /// 传输读写失败或对端断开。清除上一连接的在线与协议证据。
    /// 同一次丢失重复调用不再推进代次，也不再推迟退避。
    pub fn on_transport_lost(&mut self, reason: &str, now_ms: i64) {
        self.observe_loss(reason, now_ms);
    }

    /// 驱动已经用结构化状态表明链路不可用。不解析错误字符串。
    pub fn observe_driver_loss(&mut self, now_ms: i64) {
        self.observe_loss("driver_link_fault", now_ms);
    }

    /// 取出一个迟到成功打开的清理责任。没有对应的释放观察之前，不写释放时间。
    pub fn take_open_release(&mut self) -> Option<OpenRelease> {
        self.owed_releases
            .pop()
            .map(|generation| OpenRelease { generation })
    }

    pub fn acknowledged_releases(&self) -> &[u64] {
        &self.acknowledged_releases
    }

    /// 调用方已经关闭这个打开结果。只有它属于本次关闭的在途代次时，才记入关闭观察。
    pub fn release_open(&mut self, release: OpenRelease, now_ms: i64) -> bool {
        self.acknowledged_releases.push(release.generation);
        if self.close_inflight == Some(release.generation) {
            if let Some(close_generation) = self.close_generation {
                self.record_resources_released(close_generation, now_ms);
            }
        }
        true
    }

    /// 接受关闭。取消待重连，不填写尚未观察到的传输关闭或资源释放时间。
    pub fn close(&mut self, now_ms: i64) -> CloseOutcome {
        if self.phase == LinkPhase::Closing {
            return CloseOutcome::AlreadyClosing;
        }
        if self.phase == LinkPhase::Disconnected {
            // 已断开但仍开着自动重连时，这次关闭也把它关掉。关闭时间不改。
            self.reconnect_allowed = false;
            self.next_attempt_at_ms = None;
            self.reconnect = None;
            return CloseOutcome::AlreadyDisconnected;
        }
        self.reconnect_allowed = false;
        self.next_attempt_at_ms = None;
        self.reconnect = None;
        self.close_inflight = self.opening;
        self.opening = None;
        self.generation = self.generation.wrapping_add(1);
        if self.generation == 0 {
            self.generation = 1;
        }
        self.close_generation = Some(self.generation);
        self.clear_link_evidence();
        self.close_accepted_at_ms = Some(now_ms);
        self.set_phase(LinkPhase::Closing, now_ms);
        CloseOutcome::Accepted
    }

    /// 观察到当前关闭代次的传输已经关闭。旧代次忽略。不代替资源释放。
    pub fn on_transport_closed(&mut self, now_ms: i64) {
        self.observe_transport_closed(self.generation, now_ms);
    }

    /// 指定代次的传输关闭。对不上本次关闭代次时不记时间。
    pub fn observe_transport_closed(&mut self, generation: u64, now_ms: i64) {
        self.record_transport_closed(generation, now_ms);
    }

    /// 观察到当前关闭代次的资源已经释放。重复观察不改首次时间。
    pub fn on_resources_released(&mut self, now_ms: i64) {
        self.observe_resources_released(self.generation, now_ms);
    }

    /// 指定代次的资源释放。对不上本次关闭代次时不记时间，也不污染当前连接。
    pub fn observe_resources_released(&mut self, generation: u64, now_ms: i64) {
        self.record_resources_released(generation, now_ms);
    }

    /// 仅在传输已打开且证据非空时记录协议确认。
    pub fn record_protocol_evidence(&mut self, evidence: &str, _now_ms: i64) {
        if self.phase != LinkPhase::TransportOpen || evidence.is_empty() {
            return;
        }
        self.protocol_evidence = Some(evidence.to_string());
        self.protocol_confirmed = Some(true);
    }

    /// 仅在传输已打开且证据非空时记录设备在线。打开端口本身不调用这里。
    pub fn record_device_online(&mut self, evidence: &str, _now_ms: i64) {
        if self.phase != LinkPhase::TransportOpen || evidence.is_empty() {
            return;
        }
        self.device_online = Some(true);
        self.device_online_evidence = Some(evidence.to_string());
    }

    /// 从 `Disconnected` 开始新一轮。自动重连恢复为配置值，退避复位，代次加一，
    /// 三个关闭时间清空；`configured_at_ms` 和尝试记录保留。首次打开立即排定。
    pub fn reopen(&mut self, now_ms: i64) -> Result<(), ReopenError> {
        if self.phase != LinkPhase::Disconnected {
            return Err(ReopenError::NotDisconnected(self.phase));
        }
        self.generation = self.generation.wrapping_add(1);
        if self.generation == 0 {
            self.generation = 1;
        }
        self.reconnect_allowed = self.config.auto_reconnect;
        self.backoff.reset();
        self.loss_latched = false;
        self.opening = None;
        self.close_accepted_at_ms = None;
        self.transport_closed_at_ms = None;
        self.resources_released_at_ms = None;
        self.close_generation = None;
        self.close_inflight = None;
        self.transport_closed_generation = None;
        self.resources_released_generation = None;
        self.clear_link_evidence();
        self.set_phase(LinkPhase::Configured, now_ms);
        self.started = true;
        self.next_attempt_at_ms = Some(now_ms);
        self.reconnect = Some(ReconnectState::Scheduled);
        Ok(())
    }

    /// 是否已经请求过首次打开。
    pub fn started(&self) -> bool {
        self.started
    }

    /// 是否有尚未完成的打开代次。
    pub fn opening_generation(&self) -> Option<u64> {
        self.opening
    }

    pub fn attempts(&self) -> &[i64] {
        &self.attempts
    }

    /// 下一次打开的计划时刻。没有安排时为 `None`。不改时钟。
    pub fn next_attempt_at_ms(&self) -> Option<i64> {
        self.next_attempt_at_ms
    }

    /// 是否到了下一次打开时刻。不改时钟，也不发起打开。
    pub fn open_due(&self, now_ms: i64) -> bool {
        if self.is_closed() || !self.started {
            return false;
        }
        if self.last_now_ms.is_some_and(|last| now_ms < last) {
            return false;
        }
        self.next_attempt_at_ms.is_some_and(|due| now_ms >= due)
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn config(&self) -> &LinkConfig {
        &self.config
    }

    pub fn snapshot(&self) -> LinkSnapshot {
        LinkSnapshot {
            link_id: self.config.link_id.clone(),
            phase: self.phase,
            auto_reconnect: self.reconnect_allowed,
            device_online: self.device_online,
            device_online_evidence: self.device_online_evidence.clone(),
            protocol_confirmed: self.protocol_confirmed,
            protocol_evidence: self.protocol_evidence.clone(),
            reconnect: self.reconnect,
            last_error: self.last_error.clone(),
            configured_at_ms: self.configured_at_ms,
            phase_changed_at_ms: self.phase_changed_at_ms,
            last_error_at_ms: self.last_error_at_ms,
            close_accepted_at_ms: self.close_accepted_at_ms,
            transport_closed_at_ms: self.transport_closed_at_ms,
            resources_released_at_ms: self.resources_released_at_ms,
        }
    }

    fn is_closed(&self) -> bool {
        self.phase == LinkPhase::Closing || self.phase == LinkPhase::Disconnected
    }

    fn set_phase(&mut self, phase: LinkPhase, now_ms: i64) {
        self.phase = phase;
        self.phase_changed_at_ms = Some(now_ms);
    }

    fn enter_fault(&mut self, reason: &str, now_ms: i64) {
        self.set_phase(LinkPhase::Fault, now_ms);
        self.last_error = Some(reason.to_string());
        self.last_error_at_ms = Some(now_ms);
    }

    fn schedule_retry(&mut self, now_ms: i64) {
        if !self.reconnect_allowed || self.is_closed() {
            self.next_attempt_at_ms = None;
            self.reconnect = None;
            return;
        }
        let delay = i64::try_from(self.backoff.next_delay_ms()).unwrap_or(i64::MAX);
        self.next_attempt_at_ms = Some(now_ms.saturating_add(delay));
        self.reconnect = Some(ReconnectState::BackingOff);
    }

    fn clear_link_evidence(&mut self) {
        self.device_online = None;
        self.device_online_evidence = None;
        self.protocol_confirmed = None;
        self.protocol_evidence = None;
    }

    fn observe_loss(&mut self, reason: &str, now_ms: i64) {
        if self.loss_latched || self.is_closed() {
            return;
        }
        self.loss_latched = true;
        let was_open = self.phase == LinkPhase::TransportOpen;
        self.opening = None;
        self.generation = self.generation.wrapping_add(1);
        self.clear_link_evidence();
        self.enter_fault(reason, now_ms);
        if was_open {
            self.schedule_retry(now_ms);
        }
    }

    fn record_transport_closed(&mut self, generation: u64, now_ms: i64) {
        if self.close_generation != Some(generation) {
            return;
        }
        if self.transport_closed_at_ms.is_none() {
            self.transport_closed_at_ms = Some(now_ms);
            self.transport_closed_generation = Some(generation);
        }
        self.finish_close(now_ms);
    }

    fn record_resources_released(&mut self, generation: u64, now_ms: i64) {
        if self.close_generation != Some(generation) {
            return;
        }
        if self.resources_released_at_ms.is_none() {
            self.resources_released_at_ms = Some(now_ms);
            self.resources_released_generation = Some(generation);
        }
        self.finish_close(now_ms);
    }

    fn finish_close(&mut self, now_ms: i64) {
        if self.phase != LinkPhase::Closing {
            return;
        }
        let Some(close_generation) = self.close_generation else {
            return;
        };
        if self.transport_closed_generation != Some(close_generation)
            || self.resources_released_generation != Some(close_generation)
        {
            return;
        }
        self.set_phase(LinkPhase::Disconnected, now_ms);
    }
}
