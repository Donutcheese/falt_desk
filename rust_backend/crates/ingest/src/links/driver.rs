//! 单链路驱动：传输读 → 分帧 → 验证 → ACK 入既有发送队列 → 整帧写出 → 提交序列与组包。
//! 由调用方按假时钟调用 `tick(now_ms)`；真实运行时由异步任务周期调用。
//! 看门狗只用 `now_ms`，不 sleep，也不把周期检查当成命令超时或设备在线。

use std::collections::VecDeque;
use std::io::{self, Write};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Instant;

use protocol_core::{
    decide_ack, BusinessValidation, MonitorEvent, MonitorSequenceContext, ParsedFrame,
};

use crate::links::command_gate;
use crate::links::tx::{
    TxPushError, TxQueue, TxWritten, ACK_QUEUE_CAP, COMMAND_QUEUE_CAP, UNTRACKED_ACK_TOKEN,
};
use crate::{IngestSession, RxEvent};

/// 看门狗周期：即使没有新字节也会检查一次链路（半帧不会因此被 ACK）。
pub const WATCHDOG_INTERVAL_MS: i64 = 1_000;
/// 每拍最多调用 `read_available` 的次数。`Interrupted` 也消耗额度。
pub const MAX_READS_PER_TICK: usize = 16;
/// 每拍最多交给分帧器的字节数。传给 `read_available` 的缓冲不会超过剩余额度。
pub const MAX_READ_BYTES_PER_TICK: usize = 64 * 1024;
/// 每拍最多启动的发送尝试（ACK 优先，含普通命令）。无新读数据时仍会推进到这个上限。
pub const MAX_TX_ATTEMPTS_PER_TICK: usize = 16;
/// 待提交记录上限：ACK 队列 128，再留等量位置给无 ACK 帧的顺序提交。
const PENDING_CAP: usize = ACK_QUEUE_CAP * 2;
const CARRY_CAP: usize = ACK_QUEUE_CAP * 2;
/// 未消费的命令结果上限。不提高它来掩盖丢失；满了就停止普通命令出队。
const COMMAND_OUTCOME_CAP: usize = COMMAND_QUEUE_CAP * 2;

struct ParkedCommand {
    command_id: String,
    reason: String,
    at_ms: i64,
}

/// 驱动作为唯一写者时，普通命令的写出结果。由 `CommandSupervisor::apply_driver_command_outcomes` 消费，不再写一次。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandDriveOutcome {
    /// 整帧 write_all 且 flush 成功。此后才可以登记 Sent/pending。
    Flushed { command_id: String, at_ms: i64 },
    /// 该命令已经开始写，但 write 或 flush 失败。不登记 Sent/pending。
    WriteFailed {
        command_id: String,
        at_ms: i64,
        reason: String,
    },
    /// 还没开始写就被丢掉（取消、链路失效、故障后的后续命令，或断线/恢复清队列）。
    Discarded {
        command_id: String,
        at_ms: i64,
        reason: String,
    },
}

/// 一拍里解析帧和命令写出结果的真实先后。宿主必须按这个顺序回放，不能先把整拍命令登记成 Sent 再处理更早读到的应答。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TickStep {
    Frame(ParsedFrame),
    Outcome(CommandDriveOutcome),
}

/// 字节传输抽象。`read_available` 返回 0 只表示此刻没有字节，不是断线。
pub trait Transport {
    fn read_available(&mut self, buf: &mut [u8]) -> io::Result<usize>;
    fn write(&mut self, buf: &[u8]) -> io::Result<usize>;
    fn flush(&mut self) -> io::Result<()>;
}

/// 已决定、尚未提交的帧。容量不超过 [`PENDING_CAP`]。
struct PendingCommit {
    /// `None` 表示该帧没有 ACK 字节，到达队首时只提交序列。
    token: Option<u64>,
    generation: u64,
    sequence_after: MonitorSequenceContext,
    monitor: Option<MonitorEvent>,
    event: RxEvent,
    /// ACK 延迟起点：入队时的单调微秒。见 `LinkDriver::set_latency_clock_us`。
    staged_us: u64,
}

pub struct LinkDriver<T: Transport> {
    /// 本驱动服务的端点。只有目标端点相同的转交命令才能首次写。
    endpoint: String,
    session: IngestSession,
    transport: T,
    tx: TxQueue,
    watchdog_runs: u64,
    /// 上一次看门狗检查对应的 `now_ms`。初值 0，与测试假时钟原点一致。
    watchdog_anchor_ms: i64,
    generation: u64,
    next_token: u64,
    pending: VecDeque<PendingCommit>,
    carry_events: Vec<RxEvent>,
    read_buf: Vec<u8>,
    last_io_error: Option<String>,
    /// 只代表本拍读取故障。下一拍开始或恢复连接时清掉，不再充当新连接的当前故障。
    /// 文字诊断仍留在 `last_io_error`。
    read_failure: Option<io::ErrorKind>,
    /// 本拍 `parse_chunk` 实际交出的帧，供宿主原样送入命令监督器。
    rx_frames: Vec<ParsedFrame>,
    /// 尚未消费的命令结果，以及本拍尚未取走的解析帧。帧在下一拍开始时丢掉；结果保留到某一入口取走。
    tick_steps: Vec<TickStep>,
    /// 未注入延迟时钟时的墙钟原点。
    latency_origin: Instant,
    /// 注入后优先于墙钟，测试用假时钟给出精确微秒。
    latency_clock_us: Option<u64>,
    command_outcomes: Vec<CommandDriveOutcome>,
    /// 字节已经丢弃、结果槽还没空出来的命令。不会再写到设备上。
    parked_commands: VecDeque<ParkedCommand>,
    last_command_ms: i64,
    /// 本驱动一生共用的义务计数。恢复重建队列时重新绑上，不能清零，也不能漏绑。
    obligation: Arc<AtomicUsize>,
}

impl<T: Transport> LinkDriver<T> {
    pub fn new(port_id: impl Into<String>, transport: T) -> Self {
        let endpoint = port_id.into();
        let obligation = Arc::new(AtomicUsize::new(0));
        let mut tx = TxQueue::new();
        tx.bind_obligation(Arc::clone(&obligation), COMMAND_OUTCOME_CAP);
        Self {
            session: IngestSession::new(endpoint.clone()),
            endpoint,
            transport,
            tx,
            watchdog_runs: 0,
            watchdog_anchor_ms: 0,
            generation: 1,
            next_token: 1,
            pending: VecDeque::new(),
            carry_events: Vec::new(),
            read_buf: vec![0u8; MAX_READ_BYTES_PER_TICK],
            last_io_error: None,
            read_failure: None,
            rx_frames: Vec::new(),
            tick_steps: Vec::new(),
            latency_origin: Instant::now(),
            latency_clock_us: None,
            command_outcomes: Vec::new(),
            parked_commands: VecDeque::new(),
            last_command_ms: 0,
            obligation,
        }
    }

    /// 推进到 `now_ms`。
    ///
    /// 数据顺序：解析 → 验证（粘包后续帧看到前序已准入状态）→ 容量准入 →
    /// 整帧 `write_all` + `flush` → 才提交序列和组包。
    /// 入队不是写出，flush 成功也不是设备确认。
    ///
    /// # Errors
    ///
    /// 本拍还没有任何可观察事件时，读失败或分帧缓存超限返回 `Err`。
    /// 已成功处理的帧保留在 `Ok` 里，不因后续错误被丢掉。
    /// ACK 延迟的微秒时钟。注入后，`ack_latency_us` = 成功 flush 时的时钟减去该帧入队时的时钟。
    /// 未注入时用驱动创建后的墙钟 `Instant`，跨 tick 排队时间会计入。不要在生产路径里 sleep。
    pub fn set_latency_clock_us(&mut self, now_us: u64) {
        self.latency_clock_us = Some(now_us);
    }

    /// 取走尚未消费的命令写出结果，并释放对应义务。顺序入口里的同一条记录同时删除。
    pub fn take_command_outcomes(&mut self) -> Vec<CommandDriveOutcome> {
        self.flush_parked();
        let ready = std::mem::take(&mut self.command_outcomes);
        self.drop_consumed_steps(&ready);
        self.tx.release_obligation(ready.len());
        ready
    }

    /// 仍被未消费结果和未写出命令占用的义务数。上限是 400，消费前不会因为换拍清零。
    pub fn outstanding_obligations(&self) -> usize {
        self.obligation.load(Ordering::Acquire)
    }

    pub fn tick(&mut self, now_ms: i64) -> io::Result<Vec<RxEvent>> {
        self.read_failure = None;
        self.rx_frames.clear();
        self.tick_steps
            .retain(|step| matches!(step, TickStep::Outcome(_)));
        self.last_command_ms = now_ms;
        self.flush_parked();
        self.poll_watchdog(now_ms);
        let mut events = Vec::new();
        if !self.carry_events.is_empty() {
            events.append(&mut self.carry_events);
        }
        if self.tx.is_faulted() {
            self.fail_pending(&mut events, "ack_not_attempted_after_write_failure");
        }
        let mut reads = 0usize;
        let mut got = 0usize;
        let mut attempts = 0usize;
        while reads < MAX_READS_PER_TICK && got < MAX_READ_BYTES_PER_TICK {
            let allow = MAX_READ_BYTES_PER_TICK
                .saturating_sub(got)
                .min(self.read_buf.len());
            if allow == 0 {
                break;
            }
            match self.transport.read_available(&mut self.read_buf[..allow]) {
                Ok(0) => break,
                Ok(n) => {
                    reads += 1;
                    got += n;
                    let chunk = self.read_buf[..n].to_vec();
                    let consumed = if self.tx.is_faulted() {
                        self.consume_blocked(&chunk, now_ms, &mut events)
                    } else {
                        self.consume_chunk(&chunk, now_ms, &mut events, &mut attempts)
                    };
                    if let Err(error) = consumed {
                        self.note_io(error.to_string());
                        if events.is_empty() {
                            return Err(error);
                        }
                        break;
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                    reads += 1;
                }
                Err(error)
                    if error.kind() == io::ErrorKind::WouldBlock
                        || error.kind() == io::ErrorKind::TimedOut =>
                {
                    break;
                }
                Err(error) => {
                    self.note_read_failure(&error);
                    if events.is_empty() {
                        return Err(error);
                    }
                    break;
                }
            }
        }
        if self.tx.is_faulted() {
            self.fail_pending(&mut events, "ack_not_attempted_after_write_failure");
        } else {
            self.drain_tx(now_ms, &mut events, &mut attempts);
        }
        Ok(events)
    }

    /// 断线：代次加一，未写出的提交作废，分帧缓存与序列按会话断口清理。
    pub fn disconnect(&mut self) {
        self.disconnect_at(self.last_command_ms);
    }

    /// 与 `disconnect` 相同，作废时刻用调用方给出的 `now_ms`。
    pub fn disconnect_at(&mut self, now_ms: i64) {
        self.last_command_ms = now_ms;
        self.generation = self.generation.wrapping_add(1);
        let discarded = self.tx.clear_for_reconnect();
        for command_id in discarded {
            let reason = command_gate::send_block_reason(&command_id, &self.endpoint)
                .unwrap_or("link_disconnected");
            self.emit_discarded(command_id, reason, now_ms);
        }
        for event in self.take_pending_events("stale_link_generation") {
            self.push_carry(event);
        }
        self.session.on_disconnect();
        self.read_failure = None;
    }

    /// 明确恢复发送队列。不重发已弹出的失败帧，不清理已提交组包。
    /// 新队列继续使用同一笔义务计数：未取走的结果和本次作废仍占额度。
    pub fn recover_link(&mut self) {
        for event in self.take_pending_events("ack_not_attempted_after_write_failure") {
            self.push_carry(event);
        }
        let discarded = self.tx.discard_unsent();
        for command_id in discarded {
            let reason = command_gate::send_block_reason(&command_id, &self.endpoint)
                .unwrap_or("link_recovered_without_resend");
            self.emit_discarded(command_id, reason, self.last_command_ms);
        }
        let mut tx = TxQueue::new();
        tx.bind_obligation(Arc::clone(&self.obligation), COMMAND_OUTCOME_CAP);
        self.tx = tx;
        self.read_failure = None;
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    pub fn last_io_error(&self) -> Option<&str> {
        self.last_io_error.as_deref()
    }

    /// 本拍读取故障。暂无数据不是故障；上一拍或上一连接的结果不在这里。
    /// 发送队列停止另看 `tx().is_faulted()`。历史文字仍可从 `last_io_error` 查看。
    pub fn read_failure(&self) -> Option<io::ErrorKind> {
        self.read_failure
    }

    /// 取走本拍实际解析出的帧。宿主把它原样送入命令监督器，不再根据事件摘要重造协议。
    pub fn take_parsed_frames(&mut self) -> Vec<ParsedFrame> {
        std::mem::take(&mut self.rx_frames)
    }

    /// 取走尚未消费的命令结果，以及本拍还没取走的解析帧。结果保持写出当时的先后。
    /// 已经由 `take_command_outcomes` 取走的结果不会再次出现，也不会再次释放义务。
    pub fn take_tick_steps(&mut self) -> Vec<TickStep> {
        self.flush_parked();
        let steps = std::mem::take(&mut self.tick_steps);
        let mut kept = Vec::with_capacity(steps.len());
        let mut released = 0usize;
        for step in steps {
            match step {
                TickStep::Outcome(outcome) => {
                    let Some(index) = self
                        .command_outcomes
                        .iter()
                        .position(|item| item == &outcome)
                    else {
                        continue;
                    };
                    self.command_outcomes.remove(index);
                    released += 1;
                    kept.push(TickStep::Outcome(outcome));
                }
                frame => kept.push(frame),
            }
        }
        self.rx_frames.clear();
        self.tx.release_obligation(released);
        kept
    }

    pub fn transport(&self) -> &T {
        &self.transport
    }

    pub fn transport_mut(&mut self) -> &mut T {
        &mut self.transport
    }

    pub fn tx(&self) -> &TxQueue {
        &self.tx
    }

    pub fn tx_mut(&mut self) -> &mut TxQueue {
        &mut self.tx
    }

    pub fn session(&self) -> &IngestSession {
        &self.session
    }

    pub fn buffered_bytes(&self) -> usize {
        self.session.buffered_bytes()
    }

    pub fn watchdog_runs(&self) -> u64 {
        self.watchdog_runs
    }

    fn poll_watchdog(&mut self, now_ms: i64) {
        if now_ms < self.watchdog_anchor_ms {
            return;
        }
        let due = self.watchdog_anchor_ms.saturating_add(WATCHDOG_INTERVAL_MS);
        if now_ms < due {
            return;
        }
        self.watchdog_runs = self.watchdog_runs.saturating_add(1);
        self.watchdog_anchor_ms = now_ms;
    }

    fn consume_chunk(
        &mut self,
        chunk: &[u8],
        now_ms: i64,
        events: &mut Vec<RxEvent>,
        attempts: &mut usize,
    ) -> io::Result<()> {
        let frames = self.session.parse_chunk(chunk)?;
        self.note_frames(&frames);
        let mut deferred = Vec::new();
        self.stage_frames(frames, now_ms, events, &mut deferred);
        self.drain_tx(now_ms, events, attempts);
        events.extend(deferred);
        Ok(())
    }

    fn consume_blocked(
        &mut self,
        chunk: &[u8],
        now_ms: i64,
        events: &mut Vec<RxEvent>,
    ) -> io::Result<()> {
        let frames = self.session.parse_chunk(chunk)?;
        self.note_frames(&frames);
        for frame in frames {
            self.observe_blocked(frame, now_ms, events);
        }
        Ok(())
    }

    fn stage_frames(
        &mut self,
        frames: Vec<ParsedFrame>,
        now_ms: i64,
        events: &mut Vec<RxEvent>,
        deferred: &mut Vec<RxEvent>,
    ) {
        let mut blocked = self.tx.is_faulted();
        for frame in frames {
            if blocked {
                self.observe_blocked(frame, now_ms, deferred);
                continue;
            }
            let mut trial = self.working_sequence();
            let (validation, decision) = decide_ack(frame, Some(&mut trial), now_ms);
            let Some(ack) = decision.bytes else {
                self.stage_without_ack(trial, validation, events, deferred);
                continue;
            };
            if self.pending.len() >= PENDING_CAP {
                deferred.push(rx_event(
                    &validation,
                    Some(ack),
                    Some("pending_commit_full"),
                ));
                continue;
            }
            let token = self.alloc_token();
            let event = rx_event(&validation, Some(ack.clone()), validation.error_code);
            let monitor = validation.monitor;
            let staged_us = self.monotonic_us();
            match self.tx.push_ack_with_token(ack, token) {
                Ok(()) => self.pending.push_back(PendingCommit {
                    token: Some(token),
                    generation: self.generation,
                    sequence_after: trial,
                    monitor,
                    event,
                    staged_us,
                }),
                Err(TxPushError::AckQueueFull) | Err(TxPushError::CommandQueueFull) => {
                    deferred.push(rx_event_from(event, Some("ack_queue_full")));
                }
                Err(TxPushError::LinkFaulted) => {
                    blocked = true;
                    deferred.push(rx_event_from(
                        event,
                        Some("ack_not_attempted_after_write_failure"),
                    ));
                }
            }
        }
    }

    fn stage_without_ack(
        &mut self,
        trial: MonitorSequenceContext,
        validation: BusinessValidation,
        events: &mut Vec<RxEvent>,
        deferred: &mut Vec<RxEvent>,
    ) {
        let event = rx_event(&validation, None, validation.error_code);
        if self.pending.is_empty() {
            self.session.install_sequence(trial);
            events.push(event);
            return;
        }
        if self.pending.len() >= PENDING_CAP {
            deferred.push(rx_event_from(event, Some("pending_commit_full")));
            return;
        }
        let staged_us = self.monotonic_us();
        self.pending.push_back(PendingCommit {
            token: None,
            generation: self.generation,
            sequence_after: trial,
            monitor: None,
            event,
            staged_us,
        });
    }

    fn observe_blocked(&mut self, frame: ParsedFrame, now_ms: i64, out: &mut Vec<RxEvent>) {
        let mut trial = self.session.sequence_snapshot();
        let (validation, decision) = decide_ack(frame, Some(&mut trial), now_ms);
        let error_code = if decision.bytes.is_some() {
            Some("ack_not_attempted_after_write_failure")
        } else {
            validation.error_code
        };
        out.push(rx_event(&validation, decision.bytes, error_code));
    }

    fn drain_tx(&mut self, now_ms: i64, events: &mut Vec<RxEvent>, attempts: &mut usize) {
        loop {
            if self.tx.is_faulted() {
                self.fail_pending(events, "ack_not_attempted_after_write_failure");
                break;
            }
            if self
                .pending
                .front()
                .is_some_and(|item| item.token.is_none())
            {
                let Some(item) = self.pending.pop_front() else {
                    break;
                };
                self.apply_commit(item, now_ms, events, false);
                continue;
            }
            let waiting_ack = self
                .pending
                .front()
                .is_some_and(|item| item.token.is_some());
            if waiting_ack && self.tx.ack_len() == 0 {
                self.note_io("待提交 ACK 与发送队列脱节".to_string());
                break;
            }
            if self.tx.ack_len() == 0 && self.tx.command_len() == 0 {
                break;
            }
            if self.tx.ack_len() == 0 {
                if let Some(command_id) = self.tx.peek_command_id().map(str::to_string) {
                    if let Some(reason) =
                        command_gate::send_block_reason(&command_id, &self.endpoint)
                    {
                        let _ = self.tx.pop_command_front();
                        self.emit_discarded(command_id, reason, now_ms);
                        continue;
                    }
                    if !self.outcome_free() {
                        break;
                    }
                }
            }
            if *attempts >= MAX_TX_ATTEMPTS_PER_TICK {
                break;
            }
            *attempts += 1;
            let write_result = {
                let transport = &mut self.transport;
                let tx = &mut self.tx;
                let mut writer = TransportWriter { inner: transport };
                tx.write_next(&mut writer)
            };
            match write_result {
                Ok(Some(TxWritten::Ack)) => {
                    let token = self.tx.popped_ack_token();
                    self.commit_ack(token, now_ms, events);
                }
                Ok(Some(TxWritten::Command(command_id))) => {
                    command_gate::release_handoff(&command_id);
                    self.push_command_outcome(CommandDriveOutcome::Flushed {
                        command_id,
                        at_ms: now_ms,
                    });
                }
                Ok(None) => break,
                Err(error) => {
                    let reason = error.to_string();
                    self.note_io(reason.clone());
                    let token = self.tx.popped_ack_token();
                    self.fail_ack(token, events);
                    let failed_command = self.tx.popped_command_id().map(str::to_string);
                    if let Some(command_id) = failed_command {
                        command_gate::release_handoff(&command_id);
                        self.push_command_outcome(CommandDriveOutcome::WriteFailed {
                            command_id,
                            at_ms: now_ms,
                            reason,
                        });
                    }
                    let discarded = self.tx.discard_unsent();
                    for command_id in discarded {
                        let reason = command_gate::send_block_reason(&command_id, &self.endpoint)
                            .unwrap_or("command_not_attempted_after_write_failure");
                        self.emit_discarded(command_id, reason, now_ms);
                    }
                    self.fail_pending(events, "ack_not_attempted_after_write_failure");
                    break;
                }
            }
        }
    }

    fn commit_ack(&mut self, token: Option<u64>, now_ms: i64, events: &mut Vec<RxEvent>) {
        let Some(token) = token else {
            return;
        };
        if token == UNTRACKED_ACK_TOKEN {
            return;
        }
        if self.pending.front().and_then(|item| item.token) != Some(token) {
            self.note_io(format!("ACK 标识 {token} 与待提交队列不一致"));
            return;
        }
        let Some(item) = self.pending.pop_front() else {
            return;
        };
        self.apply_commit(item, now_ms, events, true);
    }

    fn apply_commit(
        &mut self,
        item: PendingCommit,
        now_ms: i64,
        events: &mut Vec<RxEvent>,
        wrote_ack: bool,
    ) {
        if item.generation != self.generation {
            let mut event = item.event;
            event.ack_written = false;
            event.completed = false;
            event.samples.clear();
            event.error_code = Some("stale_link_generation");
            events.push(event);
            return;
        }
        self.session.install_sequence(item.sequence_after);
        let mut event = item.event;
        if wrote_ack {
            event.ack_written = true;
            event.ack_latency_us = Some(self.monotonic_us().saturating_sub(item.staged_us));
            if event.error_code.is_none() {
                if let Some(monitor) = item.monitor.as_ref() {
                    let (samples, completed) = self.session.assemble_committed(monitor, now_ms);
                    event.samples = samples;
                    event.completed = completed;
                }
            }
        }
        events.push(event);
    }

    fn fail_ack(&mut self, token: Option<u64>, events: &mut Vec<RxEvent>) {
        let Some(token) = token else {
            return;
        };
        if self.pending.front().and_then(|item| item.token) != Some(token) {
            return;
        }
        let Some(item) = self.pending.pop_front() else {
            return;
        };
        let mut event = item.event;
        event.ack_written = false;
        event.completed = false;
        event.samples.clear();
        event.error_code = Some("ack_write_failed");
        events.push(event);
    }

    fn fail_pending(&mut self, events: &mut Vec<RxEvent>, error_code: &'static str) {
        events.extend(self.take_pending_events(error_code));
    }

    fn take_pending_events(&mut self, error_code: &'static str) -> Vec<RxEvent> {
        let mut events = Vec::new();
        while let Some(item) = self.pending.pop_front() {
            let mut event = item.event;
            event.ack_written = false;
            event.completed = false;
            event.samples.clear();
            event.error_code = Some(error_code);
            events.push(event);
        }
        events
    }

    fn working_sequence(&self) -> MonitorSequenceContext {
        self.pending
            .back()
            .map(|item| item.sequence_after.clone())
            .unwrap_or_else(|| self.session.sequence_snapshot())
    }

    fn alloc_token(&mut self) -> u64 {
        let token = self.next_token;
        self.next_token = self.next_token.wrapping_add(1);
        if self.next_token == 0 {
            self.next_token = 1;
        }
        token
    }

    fn push_carry(&mut self, event: RxEvent) {
        if self.carry_events.len() == CARRY_CAP {
            self.carry_events.remove(0);
        }
        self.carry_events.push(event);
    }

    fn note_io(&mut self, message: String) {
        self.last_io_error = Some(message);
    }

    fn note_read_failure(&mut self, error: &io::Error) {
        self.note_io(error.to_string());
        if self.read_failure.is_none()
            && !matches!(
                error.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted
            )
        {
            self.read_failure = Some(error.kind());
        }
    }

    /// 指标起点：帧进入待提交队列时的单调微秒。注入时钟优先，否则是驱动原点后的墙钟。
    fn monotonic_us(&self) -> u64 {
        if let Some(now_us) = self.latency_clock_us {
            return now_us;
        }
        u64::try_from(self.latency_origin.elapsed().as_micros()).unwrap_or(u64::MAX)
    }

    fn outcome_free(&self) -> bool {
        self.command_outcomes.len() < COMMAND_OUTCOME_CAP
    }

    fn push_command_outcome(&mut self, outcome: CommandDriveOutcome) {
        if !self.outcome_free() {
            self.note_io("命令结果缓冲已满，本次结果未能入缓冲".to_string());
            return;
        }
        self.record_outcome(outcome);
    }

    fn note_frames(&mut self, frames: &[ParsedFrame]) {
        self.rx_frames.extend(frames.iter().cloned());
        self.tick_steps
            .extend(frames.iter().cloned().map(TickStep::Frame));
    }

    fn record_outcome(&mut self, outcome: CommandDriveOutcome) {
        self.tick_steps.push(TickStep::Outcome(outcome.clone()));
        self.command_outcomes.push(outcome);
    }

    /// 从顺序记录中去掉已经由结果入口交付的那些命令。本拍解析帧留在原处。
    fn drop_consumed_steps(&mut self, consumed: &[CommandDriveOutcome]) {
        let mut left = consumed.to_vec();
        self.tick_steps.retain(|step| match step {
            TickStep::Outcome(outcome) => {
                if let Some(index) = left.iter().position(|item| item == outcome) {
                    left.swap_remove(index);
                    false
                } else {
                    true
                }
            }
            TickStep::Frame(_) => true,
        });
    }

    fn emit_discarded(&mut self, command_id: String, reason: &str, at_ms: i64) {
        if self.outcome_free() {
            command_gate::release_handoff(&command_id);
            self.record_outcome(CommandDriveOutcome::Discarded {
                command_id,
                at_ms,
                reason: reason.to_string(),
            });
            return;
        }
        self.parked_commands.push_back(ParkedCommand {
            command_id,
            reason: reason.to_string(),
            at_ms,
        });
    }

    fn flush_parked(&mut self) {
        while self.outcome_free() {
            let Some(item) = self.parked_commands.pop_front() else {
                break;
            };
            command_gate::release_handoff(&item.command_id);
            self.record_outcome(CommandDriveOutcome::Discarded {
                command_id: item.command_id,
                at_ms: item.at_ms,
                reason: item.reason,
            });
        }
    }
}

fn rx_event(
    validation: &BusinessValidation,
    ack: Option<Vec<u8>>,
    error_code: Option<&'static str>,
) -> RxEvent {
    let monitor = validation.monitor.as_ref();
    RxEvent {
        frame_type: validation.frame.frame_type,
        packet_type: validation.frame.packet_type,
        frame_len: validation.frame.raw.len(),
        ack,
        ack_written: false,
        ack_latency_us: None,
        segment_no: monitor.map(|item| item.segment_no),
        total_segments: monitor.map(|item| item.total_segments),
        samples: Vec::new(),
        completed: false,
        error_code,
        device_id: monitor
            .map(|item| item.device_id.clone())
            .filter(|value| !value.is_empty()),
        encoding: monitor.map(|item| crate::encoding_name(item.encoding)),
        sample_rate_hz: monitor.map(|item| item.sample_rate_hz),
        ratio_u32: monitor.map(|item| item.ratio_u32),
        gps_valid: monitor.map(|item| item.gps_valid),
        clock_text: monitor
            .map(|item| item.clock_text.clone())
            .filter(|value| !value.is_empty()),
        working_data: validation.working_data.clone(),
    }
}

fn rx_event_from(mut event: RxEvent, error_code: Option<&'static str>) -> RxEvent {
    event.ack_written = false;
    event.completed = false;
    event.samples.clear();
    event.error_code = error_code;
    event
}

struct TransportWriter<'a, T: Transport> {
    inner: &'a mut T,
}

impl<T: Transport> Write for TransportWriter<'_, T> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.inner.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}
