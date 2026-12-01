//! 命令监督：提交裁决、幂等、发送、确认、超时与取消（OpenAPI submitLinkCommand :560-700、
//! getCommand :1000-1015、cancelCommand :925-960）。
//!
//! 裁决顺序（x-idempotency-rules.check_order）：idempotency_replay → link_available →
//! busy → device_binding。幂等范围是 主体 + 链路。

use std::collections::BTreeMap;
use std::io::{self, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use protocol_core::{FrameParser, ParsedFrame};

use crate::links::command_gate::{self, LinkWatch};
use crate::links::driver::CommandDriveOutcome;
use crate::links::frames::{
    build_complete_param_set_frame, build_manual_frame, build_param_read_frame, build_reset_frame,
    validate_debug_frame, FrameBuildError,
};
use crate::links::model::{
    CommandConfirmation, CommandReceipt, CommandStatus, DeviceCommand, LinkConfig, LinkPhase,
};
use crate::links::pending::{
    PendingEntry, PendingKind, PendingMatch, PendingOutcome, PendingRegistry,
};
use crate::links::tx::{TxPushError, TxQueue, TxWritten};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubmitError {
    IdempotencyConflict,
    LinkBusy,
    LinkUnavailable(&'static str),
    DeviceMismatch,
    Invalid(String),
    QueueFull,
    LinkNotFound,
}

impl SubmitError {
    pub fn http_status(&self) -> u16 {
        match self {
            SubmitError::IdempotencyConflict | SubmitError::LinkBusy => 409,
            SubmitError::LinkUnavailable(_) | SubmitError::QueueFull => 503,
            SubmitError::DeviceMismatch | SubmitError::Invalid(_) => 422,
            SubmitError::LinkNotFound => 404,
        }
    }

    pub fn code(&self) -> &'static str {
        match self {
            SubmitError::IdempotencyConflict => "idempotency_conflict",
            SubmitError::LinkBusy => "link_busy",
            SubmitError::LinkUnavailable(_) => "link_unavailable",
            SubmitError::DeviceMismatch => "device_mismatch",
            SubmitError::Invalid(_) => "invalid_command",
            SubmitError::QueueFull => "command_queue_full",
            SubmitError::LinkNotFound => "link_not_found",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelOutcome {
    Accepted,
    AlreadyCancelled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CancelError {
    NotFound,
    /// succeeded、failed、timed_out 返回 409。
    Finished(CommandStatus),
}

#[derive(Debug, Clone)]
struct LinkSlot {
    config: LinkConfig,
    phase: LinkPhase,
    protocol_device_raw: Option<[u8; 17]>,
    tx: TxQueue,
    /// 同 ID upsert 递增：代际不同即准入上下文失效（round-1 finding 3）。
    generation: u64,
    /// 转交后的命令与这条观察共享相位、证据和代次。
    watch: Arc<Mutex<LinkWatch>>,
}

/// 准入时刻固定的可信上下文：pending 登记与发送前重验都用它，
/// 不重新读取可变 LinkSlot 证据（round-1 finding 2：A→B 重绑错配）。
#[derive(Debug, Clone, PartialEq, Eq)]
struct AcceptedContext {
    device_raw: [u8; 17],
    config_device_id: String,
    generation: u64,
}

/// 幂等索引记录：键 =（主体, 链路, key），值指向首次接受的命令。
/// 请求体按 `DeviceCommand` 的 `Eq` 整体比较；失败准入不占键。
#[derive(Debug)]
pub struct CommandSupervisor {
    links: BTreeMap<String, LinkSlot>,
    receipts: BTreeMap<String, CommandReceipt>,
    /// command_id → 命令本体（幂等比较与 pending 登记用）。
    commands: BTreeMap<String, DeviceCommand>,
    /// command_id → 准入时固定的可信上下文。
    contexts: BTreeMap<String, AcceptedContext>,
    idempotency: BTreeMap<(String, String, String), String>,
    pending: PendingRegistry,
    next_id: u64,
    /// 进程内唯一，避免并行测试的 `cmd-000001` 共用同一条发送许可。
    instance: u64,
    frames_written: usize,
    /// 最近一次已知时间（submit/pump 的 now_ms）：事件驱动的失效收口用它，
    /// 不伪造时钟；测试断言 finished_at 可见。
    last_now_ms: i64,
    /// 打开后，同一 17 字节设备的无序号命令在全部链路上合计最多一条 Queued/Sent。
    device_scoped_admission: bool,
}

/// 声明的 protocol_device_id_hex 必须是 34 个 ASCII 十六进制字符并解出 17 字节；
/// 空白、非 HEX 或错误长度显式 Invalid，不静默回退为 ASCII 编码。
fn parse_declared_hex(text: &str) -> Result<[u8; 17], SubmitError> {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() != 34 || chars.iter().any(|c| !c.is_ascii_hexdigit()) {
        return Err(SubmitError::Invalid(
            "protocol_device_id_hex 必须是 34 个 ASCII 十六进制字符".into(),
        ));
    }
    let mut raw = [0u8; 17];
    for (i, byte) in raw.iter_mut().enumerate() {
        let pair: String = chars[i * 2..i * 2 + 2].iter().collect();
        *byte = u8::from_str_radix(&pair, 16).map_err(|_| {
            SubmitError::Invalid("protocol_device_id_hex 必须是 34 个 ASCII 十六进制字符".into())
        })?;
    }
    Ok(raw)
}

fn frame_hex_to_bytes(text: &str) -> Result<Vec<u8>, SubmitError> {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() % 2 != 0 || chars.iter().any(|c| !c.is_ascii_hexdigit()) {
        return Err(SubmitError::Invalid(
            "debug frame_hex 必须是偶数个 ASCII 十六进制字符".into(),
        ));
    }
    let mut out = Vec::with_capacity(chars.len() / 2);
    for i in 0..chars.len() / 2 {
        let pair: String = chars[i * 2..i * 2 + 2].iter().collect();
        out.push(u8::from_str_radix(&pair, 16).map_err(|_| {
            SubmitError::Invalid("debug frame_hex 必须是偶数个 ASCII 十六进制字符".into())
        })?);
    }
    Ok(out)
}

fn raw_to_hex_upper(raw: &[u8; 17]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(34);
    for byte in raw {
        out.push(DIGITS[(byte >> 4) as usize] as char);
        out.push(DIGITS[(byte & 0x0F) as usize] as char);
    }
    out
}

fn build_error_to_submit(error: FrameBuildError) -> SubmitError {
    match error {
        FrameBuildError::UnsupportedManualChannel(packet) => SubmitError::Invalid(format!(
            "manual 报文类型只允许 0x09/0x0A/0x0B，实际 0x{packet:02X}"
        )),
        FrameBuildError::IncompleteParamSet => {
            SubmitError::Invalid("param_set 必须包含完整十项参数（0x0001..=0x000A）".into())
        }
        other => SubmitError::Invalid(format!("命令字节构造被拒绝: {other:?}")),
    }
}

fn next_owner_instance() -> u64 {
    static INSTANCES: AtomicU64 = AtomicU64::new(1);
    INSTANCES.fetch_add(1, Ordering::Relaxed)
}

/// 与 `format!("c{:x}-{:06}", instance, seq)` 同一语义。
/// `06` 只是十进制序号的最小宽度，第 1000000 条是七位，不能当成最大长度。
/// 实例号必须整段相等，避免 `c1-` 误配 `c10-`。
fn owns_command_id(instance: u64, command_id: &str) -> bool {
    let Some(rest) = command_id.strip_prefix('c') else {
        return false;
    };
    let Some((owner, seq)) = rest.split_once('-') else {
        return false;
    };
    if owner != format!("{instance:x}") {
        return false;
    }
    if seq.len() < 6 || !seq.bytes().all(|byte| byte.is_ascii_digit()) {
        return false;
    }
    let Ok(value) = seq.parse::<u64>() else {
        return false;
    };
    command_id == format!("c{:x}-{:06}", instance, value)
}

impl Default for CommandSupervisor {
    fn default() -> Self {
        Self::new()
    }
}

impl Clone for CommandSupervisor {
    /// 状态快照，另有所有者实例。
    /// 复制来的排队帧不再交给这个快照发送：不能 `take`，也不能 `pump`。
    /// 快照之后新提交的命令使用本实例的 ID，不覆盖原体许可。
    fn clone(&self) -> Self {
        let mut cloned = Self::blank(next_owner_instance());
        cloned.receipts = self.receipts.clone();
        cloned.commands = self.commands.clone();
        cloned.contexts = self.contexts.clone();
        cloned.idempotency = self.idempotency.clone();
        cloned.pending = self.pending.clone();
        cloned.next_id = self.next_id;
        cloned.frames_written = self.frames_written;
        cloned.last_now_ms = self.last_now_ms;
        cloned.device_scoped_admission = self.device_scoped_admission;
        for (link_id, slot) in &self.links {
            let watch = slot
                .watch
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .clone();
            let mut tx = slot.tx.clone();
            let _unsendable = tx.discard_unsent();
            cloned.links.insert(
                link_id.clone(),
                LinkSlot {
                    config: slot.config.clone(),
                    phase: slot.phase,
                    protocol_device_raw: slot.protocol_device_raw,
                    tx,
                    generation: slot.generation,
                    watch: Arc::new(Mutex::new(watch)),
                },
            );
        }
        cloned
    }
}

impl Drop for CommandSupervisor {
    fn drop(&mut self) {
        command_gate::cancel_owner(self.instance);
    }
}

impl CommandSupervisor {
    pub fn new() -> Self {
        Self::blank(next_owner_instance())
    }

    fn blank(instance: u64) -> Self {
        Self {
            links: BTreeMap::new(),
            receipts: BTreeMap::new(),
            commands: BTreeMap::new(),
            contexts: BTreeMap::new(),
            idempotency: BTreeMap::new(),
            pending: PendingRegistry::new(),
            next_id: 0,
            instance,
            frames_written: 0,
            last_now_ms: 0,
            device_scoped_admission: false,
        }
    }

    /// 运行时多链路管理打开设备级准入。单链路宿主只有一条链路，不需要。
    pub fn set_device_scoped_admission(&mut self, enabled: bool) {
        self.device_scoped_admission = enabled;
    }

    fn device_busy_elsewhere(&self, link_id: &str, device_raw: &[u8; 17]) -> bool {
        self.receipts.values().any(|receipt| {
            receipt.link_id != link_id
                && matches!(receipt.status, CommandStatus::Queued | CommandStatus::Sent)
                && self
                    .contexts
                    .get(&receipt.command_id)
                    .is_some_and(|context| &context.device_raw == device_raw)
        })
    }

    pub fn upsert_link(&mut self, config: LinkConfig, phase: LinkPhase) {
        let link_id = config.link_id.clone();
        if let Some(previous) = self.links.get(&link_id) {
            let mut watch = previous
                .watch
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            watch.phase_open = false;
            watch.generation = watch.generation.wrapping_add(1);
        }
        let next_generation = self
            .links
            .get(&link_id)
            .map(|slot| slot.generation + 1)
            .unwrap_or(0);
        // 同 ID upsert：未发送命令立即收口（不无声丢队列、不永久占忙）；
        // 幂等回放记录保留（同 key 同体返回原 Failed 回执）。
        self.invalidate_queued(&link_id, "link_reconfigured", self.last_now_ms);
        let config_device_id = config.device_id.clone();
        self.links.insert(
            link_id,
            LinkSlot {
                config,
                phase,
                protocol_device_raw: None,
                tx: TxQueue::new(),
                generation: next_generation,
                watch: Arc::new(Mutex::new(LinkWatch {
                    phase_open: phase == LinkPhase::TransportOpen,
                    generation: next_generation,
                    device_raw: None,
                    config_device_id,
                })),
            },
        );
    }

    fn sync_watch(slot: &LinkSlot) {
        let mut watch = slot
            .watch
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        watch.phase_open = slot.phase == LinkPhase::TransportOpen;
        watch.generation = slot.generation;
        watch.device_raw = slot.protocol_device_raw;
        watch.config_device_id = slot.config.device_id.clone();
    }

    pub fn set_link_phase(&mut self, link_id: &str, phase: LinkPhase) {
        // 实际离开 TransportOpen 时递增上下文纪元：已 Sent 的准入上下文永久失效，
        // 恢复原值也不能重新赋予旧 Sent 确认资格（R03B-03 round-2 finding）。
        // 重复设置相同 TransportOpen 不递增，不误伤未中断的有效 Sent。
        if let Some(slot) = self.links.get_mut(link_id) {
            let left_open =
                slot.phase == LinkPhase::TransportOpen && phase != LinkPhase::TransportOpen;
            slot.phase = phase;
            if left_open {
                slot.generation += 1;
            }
            Self::sync_watch(slot);
        }
        // 已知非 open：未发送命令立即失效收口；即使恢复到原值也不复活。
        if phase != LinkPhase::TransportOpen {
            self.invalidate_queued(link_id, "link_left_transport_open", self.last_now_ms);
        }
    }

    /// 记录协议确认证据里的 17 字节设备标识。改绑（值变化）时递增上下文纪元并立
    /// 即收口该链路未发送命令，防止旧帧以新身份发出或新证据错配 pending；
    /// 相同证据重复设置不递增（不误伤未中断的有效 Sent）。
    pub fn set_protocol_evidence(&mut self, link_id: &str, device_raw: [u8; 17]) {
        let changed = match self.links.get_mut(link_id) {
            Some(slot) => {
                let changed = slot.protocol_device_raw != Some(device_raw);
                if changed {
                    slot.generation += 1;
                }
                slot.protocol_device_raw = Some(device_raw);
                Self::sync_watch(slot);
                changed
            }
            None => false,
        };
        if changed {
            self.invalidate_queued(link_id, "protocol_evidence_rebound", self.last_now_ms);
        }
    }

    /// 失效收口：删除该链路尚未发送的命令帧并判 Failed（reason/finished_at 可见，
    /// sent_at/confirmation 保持 None，不登记 pending、不自动重发）。
    /// 同链路活动命令至多一条（busy 规则），Queued 唯一。
    fn invalidate_queued(&mut self, link_id: &str, reason: &str, now_ms: i64) {
        let queued = self
            .receipts
            .values()
            .find(|receipt| receipt.link_id == link_id && receipt.status == CommandStatus::Queued)
            .map(|receipt| receipt.command_id.clone());
        if let Some(id) = queued {
            if let Some(slot) = self.links.get_mut(link_id) {
                slot.tx.remove_command(&id);
            }
            self.mark_failed(&id, now_ms, reason.to_string());
        }
    }

    /// 提交命令；成功返回 (回执, 是否幂等重放)。
    /// 裁决顺序按 x-idempotency-rules.check_order（authentication/schema/permission
    /// 由 API 外层负责）：链路存在 → 幂等重放/冲突 → link_available → busy →
    /// device_binding → 构造命令字节 → `TxQueue::push_command`。
    /// 只有入队成功才发布 Queued 回执并登记幂等索引；任何拒绝不占键、不产生
    /// queued 回执、不入队。提交时刻 sent_at/finished_at/confirmation 必须为 None，
    /// pending 尚未登记（Sent 之后才登记，见 `pump_tx`）。
    pub fn submit(
        &mut self,
        principal: &str,
        link_id: &str,
        idempotency_key: &str,
        command: DeviceCommand,
        now_ms: i64,
    ) -> Result<(CommandReceipt, bool), SubmitError> {
        self.last_now_ms = now_ms;
        let slot = self.links.get(link_id).ok_or(SubmitError::LinkNotFound)?;
        // 幂等重放先于忙判断（replay_precedes_busy）。
        let idem_key = (
            principal.to_string(),
            link_id.to_string(),
            idempotency_key.to_string(),
        );
        if let Some(first_id) = self.idempotency.get(&idem_key) {
            let first_id = first_id.clone();
            let existing = &self.commands[&first_id];
            if existing == &command {
                return Ok((self.receipts[&first_id].clone(), true));
            }
            return Err(SubmitError::IdempotencyConflict);
        }
        if slot.phase != LinkPhase::TransportOpen {
            return Err(SubmitError::LinkUnavailable("link_not_transport_open"));
        }
        let bound = slot
            .protocol_device_raw
            .ok_or(SubmitError::LinkUnavailable("no_protocol_evidence"))?;
        if self.receipts.values().any(|receipt| {
            receipt.link_id == link_id
                && matches!(receipt.status, CommandStatus::Queued | CommandStatus::Sent)
        }) {
            return Err(SubmitError::LinkBusy);
        }
        // 设备无序号：同一原始标识在别的链路上已有活动命令时，本链路不能并行接受。
        if self.device_scoped_admission && self.device_busy_elsewhere(link_id, &bound) {
            return Err(SubmitError::LinkBusy);
        }
        // device_binding：业务 ID 与链路配置一致；声明 hex 必须解出 17 字节
        // 且等于协议确认证据里的可信标识。
        if command.device_id() != slot.config.device_id {
            return Err(SubmitError::DeviceMismatch);
        }
        let declared = parse_declared_hex(command.protocol_device_id_hex())?;
        if declared != bound {
            return Err(SubmitError::DeviceMismatch);
        }
        // 用可信证据（非请求声明、非业务 ID）构造命令字节。
        let bound_hex = raw_to_hex_upper(&bound);
        let frame = match &command {
            DeviceCommand::ParamRead { .. } => {
                build_param_read_frame(&bound_hex).map_err(build_error_to_submit)?
            }
            DeviceCommand::Reset { .. } => {
                build_reset_frame(&bound_hex).map_err(build_error_to_submit)?
            }
            DeviceCommand::Manual { packet_type, .. } => {
                build_manual_frame(&bound_hex, *packet_type).map_err(build_error_to_submit)?
            }
            DeviceCommand::ParamSet { values, .. } => {
                build_complete_param_set_frame(&bound_hex, values).map_err(build_error_to_submit)?
            }
            DeviceCommand::DebugFrame { frame_hex, .. } => {
                let bytes = frame_hex_to_bytes(frame_hex)?;
                validate_debug_frame(&bytes, &bound).map_err(build_error_to_submit)?;
                bytes
            }
        };
        self.next_id += 1;
        let command_id = format!("c{:x}-{:06}", self.instance, self.next_id);
        let slot = self.links.get_mut(link_id).expect("链路已确认存在");
        if let Err(error) = slot.tx.push_command(&command_id, frame) {
            // 入队失败：回滚本次准入（无回执、无幂等键、无 pending）。
            self.next_id -= 1;
            return Err(match error {
                TxPushError::CommandQueueFull | TxPushError::AckQueueFull => SubmitError::QueueFull,
                TxPushError::LinkFaulted => SubmitError::LinkUnavailable("tx_faulted"),
            });
        }
        let receipt = CommandReceipt {
            command_id: command_id.clone(),
            link_id: link_id.to_string(),
            device_id: command.device_id().to_string(),
            kind: command.kind(),
            status: CommandStatus::Queued,
            reason: None,
            created_at_ms: now_ms,
            sent_at_ms: None,
            finished_at_ms: None,
            confirmation: None,
        };
        self.receipts
            .insert(receipt.command_id.clone(), receipt.clone());
        self.commands.insert(command_id.clone(), command);
        self.contexts.insert(
            command_id.clone(),
            AcceptedContext {
                device_raw: bound,
                config_device_id: slot.config.device_id.clone(),
                generation: slot.generation,
            },
        );
        self.idempotency.insert(idem_key, command_id);
        Ok((receipt, false))
    }

    /// 把该链路排队的帧写到 `writer`，返回写出的完整帧数（ACK 与命令都计入）。
    /// 只有 `TxWritten::Command`（整帧 write_all 且 flush 成功）才把 Queued 改 Sent、
    /// 设 sent_at_ms=now_ms，并在此刻（且仅此刻）为 Manual/ParamRead/Reset 登记
    /// pending（registered_at_ms 与 sent_at_ms 一致，device_raw 取已核验证据）；
    /// ParamSet/DebugFrame 本票不登记可消费 pending。
    /// 写/flush 错误：TxQueue 保留可见故障态、不登记 Sent/pending、不自动重试；
    /// 本次未完成的命令回执改 Failed（reason/finished_at，confirmation 仍 None）。
    /// 已完成的其它帧不回滚。重复 pump 不重复登记、不重发。
    /// 把尚未写出的队首命令交给唯一写者（`LinkDriver`）。回执保持 Queued，本方法不写字节。
    pub fn take_queued_command(&mut self, link_id: &str) -> Option<(String, Vec<u8>)> {
        let watch = self.links.get(link_id)?.watch.clone();
        let (command_id, frame) = self.links.get_mut(link_id)?.tx.pop_command_front()?;
        if !owns_command_id(self.instance, &command_id) {
            return None;
        }
        if let Some(context) = self.contexts.get(&command_id) {
            let target_endpoint = self
                .links
                .get(link_id)
                .map(|slot| slot.config.endpoint.clone())
                .unwrap_or_default();
            command_gate::register_handoff(
                self.instance,
                command_id.clone(),
                target_endpoint,
                watch,
                context.generation,
                context.device_raw,
                context.config_device_id.clone(),
            );
        }
        Some((command_id, frame))
    }

    /// 消费驱动的命令写出结果。只改回执和 pending，不再调用 writer。
    /// `Flushed` 才 `Sent` 并登记 pending；写失败和未尝试作废都是 `Failed`，不登记 pending。
    pub fn apply_driver_command_outcomes(&mut self, outcomes: &[CommandDriveOutcome], now_ms: i64) {
        for outcome in outcomes {
            match outcome {
                CommandDriveOutcome::Flushed { command_id, at_ms } => {
                    if let Some(receipt) = self.receipts.get_mut(command_id) {
                        if receipt.status == CommandStatus::Cancelled
                            && receipt.sent_at_ms.is_none()
                        {
                            receipt.sent_at_ms = Some(*at_ms);
                            continue;
                        }
                    }
                    let Some(link_id) = self
                        .receipts
                        .get(command_id)
                        .map(|receipt| receipt.link_id.clone())
                    else {
                        continue;
                    };
                    self.mark_sent(command_id, &link_id, *at_ms);
                }
                CommandDriveOutcome::WriteFailed {
                    command_id,
                    at_ms,
                    reason,
                }
                | CommandDriveOutcome::Discarded {
                    command_id,
                    at_ms,
                    reason,
                } => {
                    self.mark_failed(command_id, *at_ms, reason.clone());
                }
            }
        }
        // 消费时刻只推进超时，不改写已经发生的发送时刻。
        self.tick(now_ms);
    }

    pub fn pump_tx<W: Write>(
        &mut self,
        link_id: &str,
        writer: &mut W,
        now_ms: i64,
    ) -> io::Result<usize> {
        let mut written = 0usize;
        self.last_now_ms = now_ms;
        loop {
            // 发送前重验（round-1 finding 1/2）：链路必须仍是 TransportOpen，
            // 且准入时固定的可信上下文（证据 raw / 业务配置 / 代际）与当前链路
            // 一致；任何失效或漂移：删除未发送帧、判 Failed、不调用 writer、
            // 不登记 Sent/pending，恢复后也不自动重发旧危险命令。
            let drift: Option<&'static str> = {
                let Some(slot) = self.links.get(link_id) else {
                    return Ok(written);
                };
                if slot.phase != LinkPhase::TransportOpen {
                    Some("link_not_transport_open_at_send")
                } else {
                    let queued = self.receipts.values().find(|receipt| {
                        receipt.link_id == link_id && receipt.status == CommandStatus::Queued
                    });
                    match queued.and_then(|receipt| self.contexts.get(&receipt.command_id)) {
                        None => None,
                        Some(ctx) if ctx.generation != slot.generation => {
                            Some("link_reconfigured_at_send")
                        }
                        Some(ctx) if slot.protocol_device_raw != Some(ctx.device_raw) => {
                            Some("protocol_evidence_drifted_at_send")
                        }
                        Some(ctx) if ctx.config_device_id != slot.config.device_id => {
                            Some("link_config_drifted_at_send")
                        }
                        Some(_) => None,
                    }
                }
            };
            if let Some(reason) = drift {
                self.invalidate_queued(link_id, reason, now_ms);
                return Ok(written);
            }
            // 预检本次 write_next 的目标（ACK 优先，与 tx.rs 出队顺序一致）；
            // 同链路活动命令至多一条（busy 规则），Queued 唯一可定位。
            // 故障态 write_next 必报错：若仍有 Queued 命令，一并判 Failed。
            let queued_id = || {
                self.receipts
                    .values()
                    .find(|receipt| {
                        receipt.link_id == link_id && receipt.status == CommandStatus::Queued
                    })
                    .map(|receipt| receipt.command_id.clone())
            };
            let target: Option<Option<String>> = {
                let Some(slot) = self.links.get_mut(link_id) else {
                    return Ok(written);
                };
                if slot.tx.is_faulted() {
                    Some(queued_id())
                } else if slot.tx.ack_len() > 0 {
                    Some(None)
                } else if slot.tx.command_len() > 0 {
                    Some(queued_id())
                } else {
                    None
                }
            };
            let Some(command_target) = target else {
                return Ok(written);
            };
            let slot = self.links.get_mut(link_id).expect("链路已确认存在");
            match slot.tx.write_next(writer) {
                Ok(Some(TxWritten::Ack)) => {
                    written += 1;
                    self.frames_written += 1;
                }
                Ok(Some(TxWritten::Command(id))) => {
                    written += 1;
                    self.mark_sent(&id, link_id, now_ms);
                }
                Ok(None) => return Ok(written),
                Err(error) => {
                    if let Some(id) = command_target {
                        self.mark_failed(&id, now_ms, error.to_string());
                    }
                    return Err(error);
                }
            }
        }
    }

    fn mark_sent(&mut self, command_id: &str, link_id: &str, now_ms: i64) {
        let queued = matches!(
            self.receipts.get(command_id).map(|receipt| receipt.status),
            Some(CommandStatus::Queued)
        );
        if !queued {
            return;
        }
        self.frames_written += 1;
        if let Some(receipt) = self.receipts.get_mut(command_id) {
            receipt.status = CommandStatus::Sent;
            receipt.sent_at_ms = Some(now_ms);
        }
        let Some(command) = self.commands.get(command_id) else {
            return;
        };
        let kind = match command {
            DeviceCommand::Manual { packet_type, .. } => Some(PendingKind::Manual(*packet_type)),
            DeviceCommand::ParamRead { .. } => Some(PendingKind::ParamRead),
            DeviceCommand::Reset { .. } => Some(PendingKind::Reset),
            // ParamSet/DebugFrame 本票不登记可消费 pending。
            _ => None,
        };
        if let Some(kind) = kind {
            // pending 身份取准入时固定的可信上下文（实际入队帧所用 raw），
            // 不重读可变 LinkSlot 证据（round-1 finding 2）。
            let device_raw = self
                .contexts
                .get(command_id)
                .expect("入队成功时已登记可信上下文")
                .device_raw;
            self.pending.register(PendingEntry {
                command_id: command_id.to_string(),
                link_id: link_id.to_string(),
                device_raw,
                kind,
                registered_at_ms: now_ms,
            });
        }
    }

    fn mark_failed(&mut self, command_id: &str, now_ms: i64, reason: String) {
        let Some(receipt) = self.receipts.get_mut(command_id) else {
            return;
        };
        if receipt.status != CommandStatus::Queued {
            return;
        }
        receipt.status = CommandStatus::Failed;
        receipt.reason = Some(reason);
        receipt.finished_at_ms = Some(now_ms);
    }

    /// 设备上行帧：严格 RX 校验后才消费 pending 并映射确认回执（T03-R03B-03）。
    /// 顺序：信封重验（FrameParser 重解析 raw，恰一帧且逐字段一致，拒绝篡改/
    /// 截断/多余字节/多帧）→ 先按 now_ms 推进 Manual 到期（即使外层未调 tick，
    /// 10000ms 必须 TimedOut 不得成功）→ 候选上下文确认（同链路 TransportOpen、
    /// 代际与证据未漂移、now_ms 不早于 sent_at，Queued/终态不复活）→
    /// ParamRead 的 0x04/0x05 必须先通过 `decode_parameter_ack` 严格十项门禁
    /// （失败保持 pending 与 Sent，正确应答随后仍可完成；Manual 短帧不误交参数解码）→
    /// 唯一 Consumed 且回执仍 Sent 才映射 Succeeded/Failed。
    /// D12 限制：无线上 command_id，同代相同形态旧 ACK 无法完全排除被新命令匹配，
    /// 不宣称 exactly-once；不自动重发。
    pub fn on_rx_frame(&mut self, link_id: &str, frame: &ParsedFrame, now_ms: i64) {
        self.last_now_ms = now_ms;
        // 1. 信封重验：不盲信手工拼装的公开字段。
        let mut parser = FrameParser::new();
        let reparsed = match parser.feed(&frame.raw) {
            Ok(mut frames) if frames.len() == 1 => match frames.pop() {
                Some(frame) => frame,
                None => return,
            },
            _ => return,
        };
        if reparsed != *frame {
            return;
        }
        // 2. 到期先行：无效 RX 只引起时间本身驱动的到期。
        self.tick(now_ms);
        // 3. 候选上下文确认。
        let Some(slot) = self.links.get(link_id) else {
            return;
        };
        if slot.phase != LinkPhase::TransportOpen {
            return;
        }
        let active_sent = self
            .receipts
            .values()
            .find(|receipt| receipt.link_id == link_id && receipt.status == CommandStatus::Sent)
            .map(|receipt| (receipt.command_id.clone(), receipt.sent_at_ms));
        if let Some((sent_id, sent_at)) = &active_sent {
            let Some(ctx) = self.contexts.get(sent_id) else {
                return;
            };
            if ctx.generation != slot.generation || slot.protocol_device_raw != Some(ctx.device_raw)
            {
                return;
            }
            if now_ms < sent_at.unwrap_or(i64::MIN) {
                return;
            }
        }
        // 4. 按候选命令族业务校验：ParamRead 严格解码先于消费。
        let reject_param_ack = frame.frame_type == protocol_core::FRAME_CONTROL_ACK
            && frame.packet_type == 0x05
            && active_sent.as_ref().is_some_and(|(sent_id, _)| {
                matches!(
                    self.commands.get(sent_id),
                    Some(DeviceCommand::ParamRead { .. })
                ) && protocol_core::decode_parameter_ack(frame).is_err()
            });
        if reject_param_ack {
            return;
        }
        // 5. 消费映射：唯一 Consumed 且回执仍 Sent。
        match self.pending.on_control_frame(link_id, frame, now_ms) {
            PendingMatch::Consumed {
                command_id,
                outcome,
            } => {
                let Some(receipt) = self.receipts.get_mut(&command_id) else {
                    return;
                };
                if receipt.status != CommandStatus::Sent {
                    return;
                }
                match outcome {
                    PendingOutcome::Succeeded => {
                        receipt.status = CommandStatus::Succeeded;
                        receipt.finished_at_ms = Some(now_ms);
                        receipt.confirmation = Some(CommandConfirmation {
                            command_id: command_id.clone(),
                            link_id: link_id.to_string(),
                            device_id: receipt.device_id.clone(),
                            observed_at_ms: now_ms,
                        });
                    }
                    PendingOutcome::Failed(reason) => {
                        receipt.status = CommandStatus::Failed;
                        receipt.reason = Some(reason);
                        receipt.finished_at_ms = Some(now_ms);
                    }
                }
            }
            PendingMatch::NotMatched | PendingMatch::Ambiguous => {}
        }
    }

    /// 推进假时钟：调用现有 `PendingRegistry::expire`（仅 Manual 有 10 s 期限），
    /// 把对应**仍为 Sent** 的手动命令回执转 `TimedOut`：finished_at=expired_at_ms、
    /// reason 为主机等待确认超时、confirmation 保持 None、sent_at 保持。
    /// Queued 无 pending 不受到期影响；非 Manual 不引入新期限；时钟倒退不提前释放
    /// （expire 以 now_ms 与 registered_at 比较）；重复 tick 终态不变。
    /// 超时不代表设备停止执行，也不授权安全重发。
    pub fn tick(&mut self, now_ms: i64) {
        self.last_now_ms = now_ms;
        let expired = self.pending.expire(now_ms);
        for item in expired {
            if let Some(receipt) = self.receipts.get_mut(&item.command_id) {
                if receipt.status == CommandStatus::Sent {
                    receipt.status = CommandStatus::TimedOut;
                    receipt.finished_at_ms = Some(item.expired_at_ms);
                    receipt.reason =
                        Some("主机等待手动触发确认超时（10 s；不表示设备停止执行）".into());
                }
            }
        }
    }

    /// 逻辑取消：NotFound / AlreadyCancelled（回执完全不变）/ Finished(终态拒绝)；
    /// Queued/Sent 在单次 &mut self 裁决内移除未发送队列帧与 pending，转 Cancelled、
    /// finished_at=now_ms、reason 可见、confirmation=None；Queued 的 sent_at 保持
    /// None，Sent 保留原 sent_at 与已发字节。不发送设备停止/撤回/补偿帧，
    /// 不声称设备停止执行。
    pub fn cancel(
        &mut self,
        command_id: &str,
        now_ms: i64,
    ) -> Result<(CommandReceipt, CancelOutcome), CancelError> {
        self.last_now_ms = now_ms;
        let receipt = self
            .receipts
            .get(command_id)
            .cloned()
            .ok_or(CancelError::NotFound)?;
        match receipt.status {
            CommandStatus::Cancelled => Ok((receipt, CancelOutcome::AlreadyCancelled)),
            status @ (CommandStatus::Succeeded
            | CommandStatus::Failed
            | CommandStatus::TimedOut) => Err(CancelError::Finished(status)),
            CommandStatus::Queued | CommandStatus::Sent => {
                command_gate::mark_cancelled(self.instance, command_id);
                if let Some(slot) = self.links.get_mut(&receipt.link_id) {
                    slot.tx.remove_command(command_id);
                }
                self.pending.remove(command_id);
                let mut updated = receipt;
                updated.status = CommandStatus::Cancelled;
                updated.finished_at_ms = Some(now_ms);
                updated.reason =
                    Some("主机逻辑取消（设备侧执行状态未知，未发送停止/撤回/补偿帧）".into());
                updated.confirmation = None;
                self.receipts
                    .insert(command_id.to_string(), updated.clone());
                Ok((updated, CancelOutcome::Accepted))
            }
        }
    }

    pub fn receipt(&self, command_id: &str) -> Option<CommandReceipt> {
        self.receipts.get(command_id).cloned()
    }

    /// 当前连接的设备证据失效。已发送命令的代次不再匹配，新连接必须重新看到有效帧。
    pub fn clear_protocol_evidence(&mut self, link_id: &str) {
        let changed = match self.links.get_mut(link_id) {
            Some(slot) if slot.protocol_device_raw.is_some() => {
                slot.protocol_device_raw = None;
                slot.generation += 1;
                Self::sync_watch(slot);
                true
            }
            _ => false,
        };
        if changed {
            self.invalidate_queued(link_id, "protocol_evidence_cleared", self.last_now_ms);
        }
    }

    /// 当前链路上一次由真实有效帧绑定的 17 字节标识，以及当前监督器代次。
    pub fn protocol_observation(&self, link_id: &str) -> Option<([u8; 17], u64)> {
        let slot = self.links.get(link_id)?;
        Some((slot.protocol_device_raw?, slot.generation))
    }

    pub fn frames_written(&self) -> usize {
        self.frames_written
    }

    pub fn pending(&self) -> &PendingRegistry {
        &self.pending
    }
}

#[cfg(test)]
mod id_ownership_tests {
    use super::*;

    const DEVICE: &str = "WFL25-20260705001";

    fn device_raw() -> [u8; 17] {
        let bytes = DEVICE.as_bytes();
        let mut raw = [0u8; 17];
        raw.copy_from_slice(bytes);
        raw
    }

    fn device_hex() -> String {
        device_raw()
            .iter()
            .map(|byte| format!("{byte:02X}"))
            .collect()
    }

    fn manual() -> DeviceCommand {
        DeviceCommand::Manual {
            device_id: DEVICE.into(),
            protocol_device_id_hex: device_hex(),
            packet_type: 0x09,
        }
    }

    fn opened() -> CommandSupervisor {
        let mut owner = CommandSupervisor::new();
        owner.upsert_link(
            LinkConfig::serial("link", "COM7", DEVICE),
            LinkPhase::TransportOpen,
        );
        owner.set_protocol_evidence("link", device_raw());
        owner
    }

    #[test]
    fn 序号最小宽度不是最大长度() {
        assert!(owns_command_id(1, "c1-999999"));
        assert!(owns_command_id(1, "c1-1000000"));
        assert_eq!(format!("c{:x}-{:06}", 1u64, 1_000_000u64), "c1-1000000");
        assert!(owns_command_id(
            1,
            &format!("c{:x}-{:06}", 1u64, 999_999u64)
        ));
        assert!(owns_command_id(
            1,
            &format!("c{:x}-{:06}", 1u64, 1_000_000u64)
        ));
        assert!(!owns_command_id(1, "c2-999999"), "错误实例");
        assert!(!owns_command_id(1, "c10-000001"), "c10 不是 c1 的延伸");
        assert!(!owns_command_id(0x10, "c1-000001"), "c1 不是 c10");
        assert!(owns_command_id(0x10, "c10-000001"));
        assert!(owns_command_id(0x10, "c10-1000000"));
        assert!(!owns_command_id(1, "c1-00000a"), "序号是十进制");
        assert!(!owns_command_id(1, "c1-12345"), "不足六位");
        assert!(
            !owns_command_id(1, "c1-0999999"),
            "超宽时的前导零不是生成格式"
        );
        assert!(!owns_command_id(1, "c1000001"), "缺少分隔");
        assert!(!owns_command_id(1, "c1_000001"), "错误分隔");
    }

    #[test]
    fn 合法的六位和七位序号取出后不会被丢弃() {
        let mut owner = opened();
        owner.next_id = 999_998;
        let (receipt, _) = owner
            .submit("user:alice", "link", "k-six", manual(), 0)
            .unwrap();
        let six = format!("c{:x}-{:06}", owner.instance, 999_999u64);
        assert_eq!(receipt.command_id, six);
        let (taken, frame) = owner.take_queued_command("link").unwrap();
        assert_eq!(taken, six);
        assert!(!frame.is_empty());
        assert_eq!(owner.receipt(&six).unwrap().status, CommandStatus::Queued);

        let mut wider = opened();
        wider.next_id = 999_999;
        let (receipt, _) = wider
            .submit("user:alice", "link", "k-seven", manual(), 1)
            .unwrap();
        let seven = format!("c{:x}-{:06}", wider.instance, 1_000_000u64);
        assert_eq!(receipt.command_id, seven);
        assert!(seven.ends_with("-1000000"));
        let (taken, frame) = wider.take_queued_command("link").unwrap();
        assert_eq!(taken, seven, "七位序号不能在弹出后被归属校验丢掉");
        assert!(!frame.is_empty());
        assert_eq!(wider.links["link"].tx.command_len(), 0);
        assert_eq!(wider.receipt(&seven).unwrap().status, CommandStatus::Queued);
    }

    #[test]
    fn 非法序号被拒绝时后面的合法命令仍可取出() {
        let mut owner = opened();
        owner
            .links
            .get_mut("link")
            .unwrap()
            .tx
            .push_command("c10-000001", vec![0x01])
            .unwrap();
        owner.next_id = 999_999;
        let (receipt, _) = owner
            .submit("user:alice", "link", "k-after", manual(), 2)
            .unwrap();
        assert!(
            owner.take_queued_command("link").is_none(),
            "错误实例的帧不能转交"
        );
        let (taken, frame) = owner.take_queued_command("link").unwrap();
        assert_eq!(taken, receipt.command_id);
        assert!(taken.ends_with("-1000000"));
        assert!(!frame.is_empty(), "排在非法帧后面的合法命令必须仍能取出");
        assert_eq!(owner.links["link"].tx.command_len(), 0);
    }
}
