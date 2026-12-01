//! 按设备的 pending 登记表。设备报文不回传 command_id，确认按
//! device_id（17 字节原始标识）+ link_id + 当时的 pending 状态对齐（OpenAPI :1005-1013）。
//!
//! 暂定成功判据（CTO 裁决，provisional）：
//! - manual(0x09/0x0A/0x0B)：同设备的 0x04/0x55，或 0x04/0x05 且载荷长度为 10 或 600
//!   （Flutter `manualRangingShortPayloadBytes`/`manualRangingPayloadBytes`）。
//! - param_read：同设备 0x04/0x05；非零状态恰 1 字节为失败；状态 0x00 按通用信封
//!   （大端 count + count×6 项，长度严格 3+6k，63 字节是 k=10 实例）为成功。
//! - reset：同设备 0x04/0x01，载荷首字节 0x00 成功；0xFF 失败
//!   （ceju `device.py:158-166` / `protocol.py:315-326`）。
//! - 其他设备的应答不消费 pending，记一条 warning。
//! - manual pending 10 秒后经 `expire` 释放（`manual_timeout.py` 的 10.0 s）；登记表只产
//!   `ExpiredPending` 事件，不写回执状态（timed_out 与否由 supervisor/T05 裁定）。
//! - 每个未被消费的控制应答帧恰记一条可归因 warning（link/packet/载荷长度/原因）。
//!
//! 链路忙规则（OpenAPI :635，同链路已有 queued/sent 即 409）在 supervisor 层执行；
//! 登记表本身允许同设备多条 pending，用于防御性路径。

use protocol_core::ParsedFrame;

pub const MANUAL_PENDING_TIMEOUT_MS: i64 = 10_000;
pub const MANUAL_SHORT_PAYLOAD_BYTES: usize = 10;
pub const MANUAL_PAYLOAD_BYTES: usize = 600;
pub const PARAM_READ_ACK_PAYLOAD_BYTES: usize = 63;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingKind {
    Manual(u8),
    ParamRead,
    ParamSet,
    Reset,
    DebugFrame,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingEntry {
    pub command_id: String,
    pub link_id: String,
    pub device_raw: [u8; 17],
    pub kind: PendingKind,
    pub registered_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PendingOutcome {
    Succeeded,
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PendingMatch {
    Consumed {
        command_id: String,
        outcome: PendingOutcome,
    },
    NotMatched,
    /// 同设备有多条 pending 且无法按载荷区分；不消费任何一条。
    Ambiguous,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpiredPending {
    pub command_id: String,
    pub kind: PendingKind,
    pub expired_at_ms: i64,
}

#[derive(Debug, Clone, Default)]
pub struct PendingRegistry {
    entries: Vec<PendingEntry>,
    warnings: Vec<String>,
}

impl PendingRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, entry: PendingEntry) {
        self.entries.push(entry);
    }

    /// 处理一帧设备上行控制应答（帧须先经 protocol-core 解析，本层不写第二套 parser）。
    /// 先按「已获准类型/通道/状态 + 完整合法形态」筛候选（同链路 + 同设备 + 未过期），
    /// 再 0/1/多 裁决：唯一消费且结局与形态语义一致，多候选 `Ambiguous` 不消费。
    /// 任何未消费帧恰记一条可归因 warning；成功不因无关 entry 产生告警。
    pub fn on_control_frame(
        &mut self,
        link_id: &str,
        frame: &ParsedFrame,
        now_ms: i64,
    ) -> PendingMatch {
        if frame.frame_type != protocol_core::FRAME_CONTROL_ACK {
            self.warn_unconsumed(link_id, frame, "frame_type 非控制应答");
            return PendingMatch::NotMatched;
        }
        let mut candidates: Vec<usize> = Vec::new();
        let mut late = 0usize;
        let mut endpoint_mismatch = false;
        let mut disallowed_kind = false;
        let mut invalid_payload = false;
        for (idx, entry) in self.entries.iter().enumerate() {
            if !family_packet_ok(&entry.kind, frame) {
                continue;
            }
            let device_ok = entry.device_raw == frame.device_raw;
            let link_ok = entry.link_id == link_id;
            if !kind_allowed(&entry.kind) {
                if device_ok && link_ok {
                    disallowed_kind = true;
                }
                continue;
            }
            if !candidate_shape(&entry.kind, frame) {
                if device_ok && link_ok {
                    invalid_payload = true;
                }
                continue;
            }
            match (device_ok, link_ok) {
                (true, true) => {
                    if is_expired(entry, now_ms) {
                        late += 1;
                    } else {
                        candidates.push(idx);
                    }
                }
                (false, true) | (true, false) | (false, false) => endpoint_mismatch = true,
            }
        }
        match candidates.len() {
            1 => {
                let entry = self.entries.remove(candidates[0]);
                let outcome = outcome_for(&entry.kind, frame);
                PendingMatch::Consumed {
                    command_id: entry.command_id,
                    outcome,
                }
            }
            n if n > 1 => {
                self.warn_unconsumed(link_id, frame, &format!("真歧义：{n} 条候选同形态匹配"));
                PendingMatch::Ambiguous
            }
            _ => {
                let reason = if late > 0 {
                    "晚到的已过期候选，只记录不消费"
                } else if endpoint_mismatch {
                    "设备/链路不符，只记录不消费"
                } else if disallowed_kind {
                    "未获准手动通道或不消费应答的 kind"
                } else if invalid_payload {
                    "类型/状态/载荷信封非法"
                } else {
                    "无匹配 pending 或报文类型不符"
                };
                self.warn_unconsumed(link_id, frame, reason);
                PendingMatch::NotMatched
            }
        }
    }

    fn warn_unconsumed(&mut self, link_id: &str, frame: &ParsedFrame, reason: &str) {
        self.warnings.push(format!(
            "未消费控制应答：link={link_id} packet=0x{:02x} payload_len={} reason={reason}",
            frame.packet_type,
            frame.payload.len()
        ));
    }

    /// 释放到期的 manual pending（10 s，`manual_timeout.py` 口径）；非 manual 不自动超时
    /// （C29 暂定）。重复调用不重复上报；年龄用 saturating 计算，倒退时钟不释放。
    pub fn expire(&mut self, now_ms: i64) -> Vec<ExpiredPending> {
        let mut expired = Vec::new();
        let mut kept = Vec::with_capacity(self.entries.len());
        for entry in self.entries.drain(..) {
            if is_expired(&entry, now_ms) {
                expired.push(ExpiredPending {
                    command_id: entry.command_id,
                    kind: entry.kind,
                    expired_at_ms: now_ms,
                });
            } else {
                kept.push(entry);
            }
        }
        self.entries = kept;
        expired
    }

    pub fn remove(&mut self, command_id: &str) -> bool {
        let before = self.entries.len();
        self.entries.retain(|entry| entry.command_id != command_id);
        before != self.entries.len()
    }

    pub fn is_pending(&self, command_id: &str) -> bool {
        self.entries
            .iter()
            .any(|entry| entry.command_id == command_id)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }
}

/// 报文类型族：该 kind 的应答可能使用的 packet_type（不含载荷判定）。
fn family_packet_ok(kind: &PendingKind, frame: &ParsedFrame) -> bool {
    match kind {
        PendingKind::Manual(_) => frame.packet_type == 0x55 || frame.packet_type == 0x05,
        PendingKind::ParamRead => frame.packet_type == 0x05,
        PendingKind::Reset => frame.packet_type == 0x01,
        PendingKind::ParamSet | PendingKind::DebugFrame => false,
    }
}

/// 已获准类型/通道：manual 仅 0x09/0x0A/0x0B（CTO 裁决，0x35 等 T09 前裁定）；
/// ParamSet/DebugFrame 不消费任何应答。
fn kind_allowed(kind: &PendingKind) -> bool {
    match kind {
        PendingKind::Manual(channel) => (0x09..=0x0B).contains(channel),
        PendingKind::ParamRead | PendingKind::Reset => true,
        PendingKind::ParamSet | PendingKind::DebugFrame => false,
    }
}

/// 完整合法形态（候选筛选与结局语义一致）：
/// manual 载荷 10 或 600；param_read 非零状态恰 1 字节，或状态 0x00 且长度严格
/// 3+6×大端 count；reset 恰 1 字节且状态 0x00/0xFF。非法信封/未知状态不是候选。
fn candidate_shape(kind: &PendingKind, frame: &ParsedFrame) -> bool {
    let len = frame.payload.len();
    match kind {
        PendingKind::Manual(_) => len == MANUAL_SHORT_PAYLOAD_BYTES || len == MANUAL_PAYLOAD_BYTES,
        PendingKind::ParamRead => {
            let Some(&status) = frame.payload.first() else {
                return false;
            };
            if status != 0x00 {
                return len == 1;
            }
            if len < 3 {
                return false;
            }
            let count = u16::from_be_bytes([frame.payload[1], frame.payload[2]]);
            len == 3 + usize::from(count) * 6
        }
        PendingKind::Reset => len == 1 && matches!(frame.payload[0], 0x00 | 0xFF),
        PendingKind::ParamSet | PendingKind::DebugFrame => false,
    }
}

/// 暂定成功判据（CTO 裁决，provisional）：候选形态已保证合法，manual 即成功；
/// param_read 1 字节非零状态为失败、信封合法为成功；reset 0x00 成功、0xFF 失败。
fn outcome_for(kind: &PendingKind, frame: &ParsedFrame) -> PendingOutcome {
    match kind {
        PendingKind::Manual(_) => PendingOutcome::Succeeded,
        PendingKind::ParamRead => {
            if frame.payload.len() == 1 {
                PendingOutcome::Failed(format!("param status 0x{:02x}", frame.payload[0]))
            } else {
                PendingOutcome::Succeeded
            }
        }
        PendingKind::Reset => {
            if frame.payload[0] == 0x00 {
                PendingOutcome::Succeeded
            } else {
                PendingOutcome::Failed(format!("reset status 0x{:02x}", frame.payload[0]))
            }
        }
        PendingKind::ParamSet | PendingKind::DebugFrame => {
            PendingOutcome::Failed("kind 不消费应答".into())
        }
    }
}

fn is_expired(entry: &PendingEntry, now_ms: i64) -> bool {
    matches!(entry.kind, PendingKind::Manual(_))
        && now_ms.saturating_sub(entry.registered_at_ms) >= MANUAL_PENDING_TIMEOUT_MS
}
