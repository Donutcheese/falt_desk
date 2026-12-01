use std::collections::BTreeMap;

use crate::monitor::{MonitorEvent, WaveEncoding};

/// CONTRACTS.md §8（:164）：重组 256 任务、单波形 128MiB、全局重组 256MiB。
/// 未完成会话上限 256 与 Flutter `WaveformSessionStore.maxIncompleteSessions=16` 不同，
/// 属于 CONTRACTS 明确冻结的已批准偏差（QA A14）；单会话 128MiB 同理（Flutter 64MiB）。
pub const DEFAULT_MAX_INCOMPLETE_SESSIONS: usize = 256;
pub const DEFAULT_MAX_SESSION_BYTES: usize = 128 * 1024 * 1024;
/// 全局重组内存上限（QA A15）。计算口径对齐 Flutter `_canRetain` / `_canCompleteSession` /
/// `_canReplaceSnapshots`：未完成字节 + 新包字节 + 最近完整波形字节。
pub const DEFAULT_MAX_TOTAL_BYTES: usize = 256 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssemblyError {
    pub message: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssemblyStatus {
    Accepted,
    Duplicate,
    Completed,
    Rejected,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssemblyEvent {
    pub status: AssemblyStatus,
    pub reason: Option<&'static str>,
    pub restarted: bool,
    pub received_segments: usize,
    pub total_segments: u8,
    pub samples: Vec<i32>,
    pub encoding: WaveEncoding,
    pub publish: PublishDecision,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PublishDecision {
    Immediate,
    Throttled,
    None,
}

#[derive(Debug, Clone)]
struct Packet {
    send_number: String,
    samples: Vec<i32>,
    bytes: Vec<u8>,
}

#[derive(Debug)]
struct Session {
    total_segments: u8,
    /// 首个插入分包声明的总点数；部分发布按它裁剪（Flutter `contiguousValues`，WS:405-415）。
    declared_points: u16,
    packets: BTreeMap<u8, Packet>,
    byte_length: usize,
    /// 端口断开后置位，下一个被接受的分包（含重复包）清除（Flutter WS:291、325、377-384）。
    waiting_for_resume: bool,
    touched_ms: i64,
}

pub struct WaveformSessionStore {
    max_incomplete: usize,
    max_session_bytes: usize,
    max_total_bytes: usize,
    sessions: BTreeMap<(String, String, u8, String), Session>,
    incomplete_bytes: usize,
    last_complete_bytes: usize,
    pub last_complete_samples: Vec<i32>,
}

impl Default for WaveformSessionStore {
    fn default() -> Self {
        Self::new()
    }
}

impl WaveformSessionStore {
    pub fn new() -> Self {
        Self::with_limits(
            DEFAULT_MAX_INCOMPLETE_SESSIONS,
            DEFAULT_MAX_SESSION_BYTES,
            DEFAULT_MAX_TOTAL_BYTES,
        )
    }

    /// 测试与配置入口：显式给出未完成会话数、单会话字节、全局字节上限。
    pub fn with_limits(
        max_incomplete: usize,
        max_session_bytes: usize,
        max_total_bytes: usize,
    ) -> Self {
        assert!(max_incomplete > 0 && max_session_bytes > 0 && max_total_bytes > 0);
        Self {
            max_incomplete,
            max_session_bytes,
            max_total_bytes,
            sessions: BTreeMap::new(),
            incomplete_bytes: 0,
            last_complete_bytes: 0,
            last_complete_samples: Vec::new(),
        }
    }

    pub fn incomplete_session_count(&self) -> usize {
        self.sessions.len()
    }

    /// 等待续传的未完成会话数（Flutter `waitingForResumeCount`，WS:210-211）。
    pub fn waiting_for_resume_count(&self) -> usize {
        self.sessions
            .values()
            .filter(|session| session.waiting_for_resume)
            .count()
    }

    /// 指定复合会话键是否在等待续传（Flutter `isWaitingForResume`，WS:218-219）。
    pub fn is_waiting_for_resume(
        &self,
        port_id: &str,
        device_id: &str,
        packet_type: u8,
        clock_text: &str,
    ) -> bool {
        self.sessions
            .get(&(
                port_id.to_string(),
                device_id.to_string(),
                packet_type,
                clock_text.to_string(),
            ))
            .map(|session| session.waiting_for_resume)
            .unwrap_or(false)
    }

    /// 未完成会话字节 + 最近完整波形字节（与 Flutter 预算口径一致，不含最近分包快照）。
    pub fn retained_byte_count(&self) -> usize {
        self.incomplete_bytes + self.last_complete_bytes
    }

    pub fn accept(
        &mut self,
        port_id: &str,
        event: &MonitorEvent,
        now_ms: i64,
        last_publish_ms: &mut Option<i64>,
    ) -> AssemblyEvent {
        if event.segment_no == 0
            || event.total_segments == 0
            || event.segment_no > event.total_segments
            || event.waveform_bytes.len() % 2 == 1
        {
            return rejected("波形分包号或字节长度无效");
        }
        // 一分钟没有后续分包的会话释放槽位和内存；活跃会话仍受原容量契约保护。
        self.sessions.retain(|_, session| now_ms.saturating_sub(session.touched_ms) <= 60_000);
        self.incomplete_bytes = self.sessions.values().map(|session| session.byte_length).sum();
        let incoming = event.waveform_bytes.len();
        let key = (
            port_id.to_string(),
            event.device_id.clone(),
            event.packet_type,
            event.clock_text.clone(),
        );
        if incoming > self.max_session_bytes {
            if let Some(old) = self.sessions.remove(&key) {
                self.incomplete_bytes -= old.byte_length;
            }
            return rejected("单个波形会话超过内存上限");
        }
        let mut restarted = false;
        if event.segment_no == 1 {
            if let Some(session) = self.sessions.get(&key) {
                let previous = session.packets.get(&1);
                let new_generation = previous
                    .map(|packet| packet.send_number != event.send_number_text)
                    .unwrap_or(true);
                if new_generation {
                    if let Some(old) = self.sessions.remove(&key) {
                        self.incomplete_bytes -= old.byte_length;
                    }
                    restarted = true;
                    // A02：Flutter `result.restarted` 时移除节流戳
                    // （waveform_assembler.dart:110-112）。
                    *last_publish_ms = None;
                }
            }
        }
        if event.total_segments == 1 && !self.sessions.contains_key(&key) {
            // Flutter `_canReplaceSnapshots(packetBytes, completeBytes)`。
            if self.incomplete_bytes + incoming + incoming > self.max_total_bytes {
                return rejected("波形缓存内存上限已达到");
            }
            self.last_complete_samples = event.samples.clone();
            self.last_complete_bytes = incoming;
            *last_publish_ms = None;
            return AssemblyEvent {
                status: AssemblyStatus::Completed,
                reason: None,
                restarted,
                received_segments: 1,
                total_segments: 1,
                samples: event.samples.clone(),
                encoding: event.encoding,
                publish: PublishDecision::Immediate,
            };
        }
        if !self.sessions.contains_key(&key) {
            if self.sessions.len() >= self.max_incomplete {
                return rejected("未完成波形会话已达到上限");
            }
            // Flutter `_canRetain`：新会话首包。
            if self.incomplete_bytes + incoming + self.last_complete_bytes > self.max_total_bytes {
                return rejected("波形缓存内存上限已达到");
            }
        }
        let incomplete_bytes = self.incomplete_bytes;
        let last_complete_bytes = self.last_complete_bytes;
        let max_total = self.max_total_bytes;
        let max_session = self.max_session_bytes;
        let outcome = {
            let session = self.sessions.entry(key.clone()).or_insert_with(|| Session {
                total_segments: event.total_segments,
                declared_points: event.total_points,
                packets: BTreeMap::new(),
                byte_length: 0,
                waiting_for_resume: false,
                touched_ms: now_ms,
            });
            session.touched_ms = now_ms;
            if session.total_segments != event.total_segments {
                Err("同一会话的总包数不一致")
            } else if let Some(previous) = session.packets.get(&event.segment_no) {
                if previous.bytes == event.waveform_bytes {
                    session.waiting_for_resume = false;
                    Ok((
                        false,
                        true,
                        partial_values(session),
                        session.packets.len(),
                        session.total_segments,
                        0usize,
                    ))
                } else {
                    Err("同一会话分包数据冲突")
                }
            } else if session.byte_length + incoming > max_session {
                Err("单个波形会话超过内存上限")
            } else {
                let completes_now =
                    session.packets.len() + 1 == usize::from(session.total_segments);
                let fits = if completes_now {
                    // Flutter `_canCompleteSession`。
                    let complete_bytes = session.byte_length + incoming;
                    incomplete_bytes - session.byte_length + incoming + complete_bytes <= max_total
                } else {
                    // Flutter `_canRetain`。
                    incomplete_bytes + incoming + last_complete_bytes <= max_total
                };
                if !fits {
                    Err("波形缓存内存上限已达到")
                } else {
                    session.byte_length += incoming;
                    session.packets.insert(
                        event.segment_no,
                        Packet {
                            send_number: event.send_number_text.clone(),
                            samples: event.samples.clone(),
                            bytes: event.waveform_bytes.clone(),
                        },
                    );
                    session.waiting_for_resume = false;
                    let complete = (1..=session.total_segments)
                        .all(|index| session.packets.contains_key(&index));
                    // 完成：按完成包声明裁剪（下方 take）；部分：按首包声明裁剪（P-TRIM）。
                    let samples = if complete {
                        contiguous(session)
                    } else {
                        partial_values(session)
                    };
                    let received = session.packets.len();
                    let total = session.total_segments;
                    Ok((complete, false, samples, received, total, incoming))
                }
            }
        };
        let (complete, duplicate, samples, received, total, added) = match outcome {
            Ok(value) => value,
            Err(reason) => {
                // 新建后立即失败的空会话不得残留（Flutter 只在通过预算后才建会话）。
                if self
                    .sessions
                    .get(&key)
                    .map(|session| session.packets.is_empty() || reason == "同一会话的总包数不一致")
                    .unwrap_or(false)
                {
                    if let Some(old) = self.sessions.remove(&key) {
                        self.incomplete_bytes -= old.byte_length;
                    }
                }
                return rejected(reason);
            }
        };
        self.incomplete_bytes += added;
        if duplicate {
            // A03：Flutter 重复包仍是 accepted，照常走连续前缀与节流发布
            // （waveform_assembler.dart:114-135），不得直接返回 None。
            let publish = partial_publish(last_publish_ms, now_ms, &samples, event);
            return AssemblyEvent {
                status: AssemblyStatus::Duplicate,
                reason: None,
                restarted,
                received_segments: received,
                total_segments: total,
                samples,
                encoding: event.encoding,
                publish,
            };
        }
        if complete {
            let trimmed = if event.total_points > 0 {
                samples
                    .into_iter()
                    .take(usize::from(event.total_points))
                    .collect()
            } else {
                samples
            };
            self.last_complete_samples = trimmed.clone();
            if let Some(done) = self.sessions.remove(&key) {
                self.incomplete_bytes -= done.byte_length;
                self.last_complete_bytes = done.byte_length;
            }
            *last_publish_ms = None;
            AssemblyEvent {
                status: AssemblyStatus::Completed,
                reason: None,
                restarted,
                received_segments: received,
                total_segments: total,
                samples: trimmed,
                encoding: event.encoding,
                publish: PublishDecision::Immediate,
            }
        } else {
            let publish = partial_publish(last_publish_ms, now_ms, &samples, event);
            AssemblyEvent {
                status: AssemblyStatus::Accepted,
                reason: None,
                restarted,
                received_segments: received,
                total_segments: total,
                samples,
                encoding: event.encoding,
                publish,
            }
        }
    }

    /// 端口断开：保留该端口全部未完成会话等待续传（CONTRACTS:76），并置
    /// `waiting_for_resume`，对齐 Flutter `markPortDisconnected`（WS:377-384）。
    /// ACK 上下文由调用方单独清空。
    pub fn mark_port_disconnected(&mut self, port_id: &str) {
        for (key, session) in self.sessions.iter_mut() {
            if key.0 == port_id {
                session.waiting_for_resume = true;
            }
        }
    }
}

/// 未完成会话的发布判定，逐行对齐 Flutter `WaveformAssembler.add`
/// （waveform_assembler.dart:114-135）：
/// - A05：连续前缀为 0 点或本包波形为空时不发布，也不触碰节流戳、不计节流；
/// - 首次发布或距上次发布 >= 1000ms 时立即发布并刷新节流戳；
/// - 否则计为节流（Throttled），节流戳不变。
fn partial_publish(
    last_publish_ms: &mut Option<i64>,
    now_ms: i64,
    contiguous_samples: &[i32],
    event: &MonitorEvent,
) -> PublishDecision {
    if contiguous_samples.is_empty() || event.samples.is_empty() {
        return PublishDecision::None;
    }
    match *last_publish_ms {
        Some(previous) if now_ms - previous < 1000 => PublishDecision::Throttled,
        _ => {
            *last_publish_ms = Some(now_ms);
            PublishDecision::Immediate
        }
    }
}

/// 部分发布的样点：连续前缀裁剪到首个插入分包声明的总点数（声明为 0 时不裁剪），
/// 对齐 Flutter `contiguousValues` → `_joinDecodedSegments`（WS:405-415、476-494）。
fn partial_values(session: &Session) -> Vec<i32> {
    let mut samples = contiguous(session);
    if session.declared_points > 0 {
        samples.truncate(usize::from(session.declared_points));
    }
    samples
}

fn contiguous(session: &Session) -> Vec<i32> {
    let mut out = Vec::new();
    for index in 1..=session.total_segments {
        match session.packets.get(&index) {
            Some(packet) => out.extend_from_slice(&packet.samples),
            None => break,
        }
    }
    out
}

fn rejected(reason: &'static str) -> AssemblyEvent {
    AssemblyEvent {
        status: AssemblyStatus::Rejected,
        reason: Some(reason),
        restarted: false,
        received_segments: 0,
        total_segments: 0,
        samples: Vec::new(),
        encoding: WaveEncoding::I16BeSingle,
        publish: PublishDecision::None,
    }
}

pub struct WaveformAssembler {
    store: WaveformSessionStore,
    last_publish: BTreeMap<String, i64>,
}

impl Default for WaveformAssembler {
    fn default() -> Self {
        Self::new()
    }
}

impl WaveformAssembler {
    pub fn new() -> Self {
        Self::with_store(WaveformSessionStore::new())
    }

    pub fn with_store(store: WaveformSessionStore) -> Self {
        Self {
            store,
            last_publish: BTreeMap::new(),
        }
    }

    pub fn store(&self) -> &WaveformSessionStore {
        &self.store
    }

    pub fn mark_port_disconnected(&mut self, port_id: &str) {
        self.store.mark_port_disconnected(port_id);
    }

    pub fn accept(&mut self, port_id: &str, event: &MonitorEvent, now_ms: i64) -> AssemblyEvent {
        let key = format!(
            "{port_id}\u{0}{}\u{0}{}\u{0}{}",
            event.device_id, event.packet_type, event.clock_text
        );
        let mut stamp = self.last_publish.get(&key).copied();
        let result = self.store.accept(port_id, event, now_ms, &mut stamp);
        match stamp {
            Some(value) if result.status != AssemblyStatus::Completed => {
                self.last_publish.insert(key, value);
            }
            _ => {
                self.last_publish.remove(&key);
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a14_a15_default_limits_follow_contracts() {
        // CONTRACTS.md:164：重组 256 任务、单波形 128MiB、全局重组 256MiB。
        assert_eq!(DEFAULT_MAX_INCOMPLETE_SESSIONS, 256);
        assert_eq!(DEFAULT_MAX_SESSION_BYTES, 128 * 1024 * 1024);
        assert_eq!(DEFAULT_MAX_TOTAL_BYTES, 256 * 1024 * 1024);
        let store = WaveformSessionStore::new();
        assert_eq!(store.max_incomplete, DEFAULT_MAX_INCOMPLETE_SESSIONS);
        assert_eq!(store.max_session_bytes, DEFAULT_MAX_SESSION_BYTES);
        assert_eq!(store.max_total_bytes, DEFAULT_MAX_TOTAL_BYTES);
        assert_eq!(store.retained_byte_count(), 0);
    }
}

#[cfg(test)]
mod timeout_tests {
    use super::*;

    fn event(clock: &str, segment: u8, total: u8, samples: Vec<i32>) -> MonitorEvent {
        let waveform_bytes = samples
            .iter()
            .flat_map(|sample| i16::try_from(*sample).unwrap_or(0).to_be_bytes())
            .collect::<Vec<_>>();
        MonitorEvent {
            device_id: "D1".into(),
            packet_type: 0x01,
            segment_byte_len: waveform_bytes.len() as u16,
            samples,
            encoding: WaveEncoding::I16BeSingle,
            total_points: 0,
            segment_no: segment,
            total_segments: total,
            sample_rate: 1,
            sample_rate_unit: "MHz",
            sample_rate_hz: 1_000_000.0,
            ratio: 1.0,
            ratio_u32: 1,
            gps_valid: true,
            clock_text: clock.into(),
            send_number_text: "sn-1".into(),
            send_number_raw: [0; 6],
            waveform_bytes,
            channel_count: 1,
        }
    }

    fn accept(store: &mut WaveformSessionStore, item: &MonitorEvent, now_ms: i64) -> AssemblyEvent {
        let mut stamp = None;
        store.accept("COM", item, now_ms, &mut stamp)
    }

    #[test]
    fn 空闲超过一分钟的未完成会话不再占位() {
        let mut store = WaveformSessionStore::with_limits(4, 1024, 4096);
        assert_eq!(
            accept(&mut store, &event("clock-a", 1, 2, vec![1, 2]), 0).status,
            AssemblyStatus::Accepted
        );
        let expired = accept(
            &mut store,
            &event("clock-a", 2, 2, vec![3, 4]),
            60_000 + 1,
        );
        assert_ne!(expired.status, AssemblyStatus::Completed);
        assert_eq!(
            accept(
                &mut store,
                &event("clock-a", 1, 2, vec![1, 2]),
                60_000 + 1
            )
            .status,
            AssemblyStatus::Accepted
        );
        let done = accept(
            &mut store,
            &event("clock-a", 2, 2, vec![3, 4]),
            60_000 + 2,
        );
        assert_eq!(done.status, AssemblyStatus::Completed);
        assert_eq!(done.samples, vec![1, 2, 3, 4]);
    }

    #[test]
    fn 时限内的后续分包仍能拼成完整行波() {
        let mut store = WaveformSessionStore::with_limits(4, 1024, 4096);
        accept(&mut store, &event("clock-a", 1, 2, vec![1]), 0);
        let head = event("clock-a", 1, 2, vec![1]);
        assert_eq!(
            accept(&mut store, &head, 60_000).status,
            AssemblyStatus::Duplicate
        );
        let done = accept(
            &mut store,
            &event("clock-a", 2, 2, vec![2]),
            60_000 * 2,
        );
        assert_eq!(done.status, AssemblyStatus::Completed);
        assert_eq!(done.samples, vec![1, 2]);
    }

    #[test]
    fn 总包数冲突或超限后释放会话槽() {
        let mut store = WaveformSessionStore::with_limits(1, 4, 4096);
        assert_eq!(
            accept(&mut store, &event("clock-a", 1, 2, vec![1]), 0).status,
            AssemblyStatus::Accepted
        );
        let conflict = accept(&mut store, &event("clock-a", 1, 3, vec![1]), 1);
        assert_eq!(conflict.status, AssemblyStatus::Rejected);
        assert_eq!(conflict.reason, Some("同一会话的总包数不一致"));
        let single = accept(&mut store, &event("clock-a", 1, 1, vec![9]), 2);
        assert_eq!(single.status, AssemblyStatus::Completed);
        assert_eq!(single.samples, vec![9]);

        let mut limited = WaveformSessionStore::with_limits(1, 2, 4096);
        assert_eq!(
            accept(&mut limited, &event("clock-b", 1, 2, vec![1]), 0).status,
            AssemblyStatus::Accepted
        );
        let oversized = accept(&mut limited, &event("clock-b", 2, 2, vec![2, 3]), 1);
        assert_eq!(oversized.status, AssemblyStatus::Rejected);
        assert_eq!(oversized.reason, Some("单个波形会话超过内存上限"));
        let replacement = accept(&mut limited, &event("clock-c", 1, 2, vec![4]), 2);
        assert_eq!(replacement.status, AssemblyStatus::Accepted);
    }
}
