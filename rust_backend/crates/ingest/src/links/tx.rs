//! 单链路发送队列。ACK 优先于排队命令；两类独立 FIFO，容量 ACK 128 / 命令 200
//!（CONTRACTS.md:166 与 CTO 裁决；与 Flutter 1000 的差异为已批准差异）。
//! 任何一项只有整帧写完（`write_all` 语义）并 flush 成功才算发出，两帧字节不交错；
//! flush 成功只表示 writer 层提交，不等于设备确认。
//! 写错误进入可见故障态：不报成功、不接受新帧、不再调用 writer、不自动重发部分帧。
//! 高水位按各队列独立阈值 `cap - cap/5`（默认 ACK 103 / 命令 160）进入/恢复/再进入，
//! 所有长度变化路径（push/write/remove）重算；分类计数饱和递增，观测结构线程安全。

use std::collections::VecDeque;
use std::io::{self, Write};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;

/// ACK 队列上限：CONTRACTS.md:166 与 CTO 裁决 5（Flutter 为 1000，已登记为批准差异）。
pub const ACK_QUEUE_CAP: usize = 128;
/// `push_ack` 使用的标识：没有待提交帧与之对应，写出后不得当成受跟踪 ACK。
pub const UNTRACKED_ACK_TOKEN: u64 = 0;
/// 普通命令命令队列上限：CONTRACTS.md:166。
pub const COMMAND_QUEUE_CAP: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TxPushError {
    AckQueueFull,
    CommandQueueFull,
    /// 写故障后队列停止接收新帧；故障态由链路生命周期重建队列解除。
    LinkFaulted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TxWritten {
    Ack,
    Command(String),
}

/// 单队列高水位阈值 = `cap - cap/5`（默认 ACK 103 / 命令 160）；cap 0 不启用。
pub fn threshold_for(cap: usize) -> usize {
    if cap == 0 {
        0
    } else {
        cap - cap / 5
    }
}

/// 饱和递增：u64::MAX 处停留，不回绕、不 panic。
fn sat_inc(counter: &AtomicU64) {
    let _ = counter.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
        Some(value.saturating_add(1))
    });
}

#[derive(Debug, Default)]
struct TxCounters {
    pushes_accepted: AtomicU64,
    pushes_rejected: AtomicU64,
    ack_full_rejects: AtomicU64,
    command_full_rejects: AtomicU64,
    faulted_rejects: AtomicU64,
    writes_ok: AtomicU64,
    ack_writes_ok: AtomicU64,
    command_writes_ok: AtomicU64,
    writes_failed: AtomicU64,
}

/// 可观察计数器句柄：与队列共享同一组原子计数（`Arc`），线程安全；
/// 便于测试在 write/flush 回调内读取当前值。
#[derive(Clone, Debug, Default)]
pub struct TxStatsHandle {
    inner: Arc<TxCounters>,
}

impl TxStatsHandle {
    pub fn pushes_accepted(&self) -> u64 {
        self.inner.pushes_accepted.load(Ordering::Relaxed)
    }
    pub fn pushes_rejected(&self) -> u64 {
        self.inner.pushes_rejected.load(Ordering::Relaxed)
    }
    pub fn writes_ok(&self) -> u64 {
        self.inner.writes_ok.load(Ordering::Relaxed)
    }
    pub fn writes_failed(&self) -> u64 {
        self.inner.writes_failed.load(Ordering::Relaxed)
    }
    pub fn ack_full_rejects(&self) -> u64 {
        self.inner.ack_full_rejects.load(Ordering::Relaxed)
    }
    pub fn command_full_rejects(&self) -> u64 {
        self.inner.command_full_rejects.load(Ordering::Relaxed)
    }
    pub fn faulted_rejects(&self) -> u64 {
        self.inner.faulted_rejects.load(Ordering::Relaxed)
    }
    pub fn ack_writes_ok(&self) -> u64 {
        self.inner.ack_writes_ok.load(Ordering::Relaxed)
    }
    pub fn command_writes_ok(&self) -> u64 {
        self.inner.command_writes_ok.load(Ordering::Relaxed)
    }
}

/// 只读快照：两队列各自的长度/容量/阈值/高水位/进入次数，合计高水位与故障原因。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TxQueueSnapshot {
    pub ack_len: usize,
    pub ack_cap: usize,
    pub ack_threshold: usize,
    pub ack_high_water: bool,
    pub ack_high_water_entered: u64,
    pub command_len: usize,
    pub command_cap: usize,
    pub command_threshold: usize,
    pub command_high_water: bool,
    pub command_high_water_entered: u64,
    pub at_high_water: bool,
    pub faulted: Option<String>,
}

/// 驱动入队的 ACK。`token == 0` 表示调用方不跟踪提交身份（`push_ack`）。
#[derive(Clone, Debug)]
struct QueuedAck {
    bytes: Vec<u8>,
    token: u64,
}

/// `Clone` 复制队列内容但共享可观察计数（同一链路的观测视图）；
/// clone 不得作为生产第二写者。
#[derive(Clone, Debug)]
pub struct TxQueue {
    ack_cap: usize,
    command_cap: usize,
    acks: VecDeque<QueuedAck>,
    commands: VecDeque<(String, Vec<u8>)>,
    stats: TxStatsHandle,
    faulted: Option<String>,
    /// 最近一次从 ACK 队列弹出的关联标识。写成功或写失败都保留，供驱动提交或回滚。
    /// `Some(UNTRACKED_ACK_TOKEN)` 表示无跟踪，不是待提交队列的键。
    popped_ack_token: Option<u64>,
    /// 最近一次弹出的普通命令。写失败时 `TxWritten` 不会返回，驱动靠它登记失败。
    popped_command_id: Option<String>,
    /// 驱动绑定的义务计数：已接受但结果尚未取走的命令数，含待发送和待消费。
    obligation: Option<(Arc<AtomicUsize>, usize)>,
    ack_high_water: bool,
    ack_entered: u64,
    command_high_water: bool,
    command_entered: u64,
}

impl Default for TxQueue {
    fn default() -> Self {
        Self::new()
    }
}

impl TxQueue {
    pub fn new() -> Self {
        Self::with_caps(ACK_QUEUE_CAP, COMMAND_QUEUE_CAP)
    }

    pub fn with_caps(ack_cap: usize, command_cap: usize) -> Self {
        Self {
            ack_cap,
            command_cap,
            acks: VecDeque::new(),
            commands: VecDeque::new(),
            stats: TxStatsHandle::default(),
            faulted: None,
            popped_ack_token: None,
            popped_command_id: None,
            obligation: None,
            ack_high_water: false,
            ack_entered: 0,
            command_high_water: false,
            command_entered: 0,
        }
    }

    pub fn caps(&self) -> (usize, usize) {
        (self.ack_cap, self.command_cap)
    }

    pub fn stats(&self) -> TxStatsHandle {
        self.stats.clone()
    }

    pub fn snapshot(&self) -> TxQueueSnapshot {
        TxQueueSnapshot {
            ack_len: self.acks.len(),
            ack_cap: self.ack_cap,
            ack_threshold: threshold_for(self.ack_cap),
            ack_high_water: self.ack_high_water,
            ack_high_water_entered: self.ack_entered,
            command_len: self.commands.len(),
            command_cap: self.command_cap,
            command_threshold: threshold_for(self.command_cap),
            command_high_water: self.command_high_water,
            command_high_water_entered: self.command_entered,
            at_high_water: self.is_at_high_water(),
            faulted: self.faulted.clone(),
        }
    }

    pub fn is_faulted(&self) -> bool {
        self.faulted.is_some()
    }

    pub fn last_error(&self) -> Option<&str> {
        self.faulted.as_deref()
    }

    /// 合计高水位 = 任一队列越阈。
    pub fn is_at_high_water(&self) -> bool {
        self.ack_high_water || self.command_high_water
    }

    /// 两队列进入次数之和（饱和）。
    pub fn high_water_entered(&self) -> u64 {
        self.ack_entered.saturating_add(self.command_entered)
    }

    pub fn push_ack(&mut self, frame: Vec<u8>) -> Result<(), TxPushError> {
        self.push_ack_with_token(frame, UNTRACKED_ACK_TOKEN)
    }

    /// 与 `push_ack` 相同的容量和故障语义。`token == UNTRACKED_ACK_TOKEN` 不关联待提交帧。
    pub fn push_ack_with_token(&mut self, frame: Vec<u8>, token: u64) -> Result<(), TxPushError> {
        if self.faulted.is_some() {
            sat_inc(&self.stats.inner.faulted_rejects);
            sat_inc(&self.stats.inner.pushes_rejected);
            return Err(TxPushError::LinkFaulted);
        }
        if self.acks.len() >= self.ack_cap {
            sat_inc(&self.stats.inner.ack_full_rejects);
            sat_inc(&self.stats.inner.pushes_rejected);
            return Err(TxPushError::AckQueueFull);
        }
        self.acks.push_back(QueuedAck {
            bytes: frame,
            token,
        });
        sat_inc(&self.stats.inner.pushes_accepted);
        self.refresh_ack_water();
        Ok(())
    }

    pub(crate) fn popped_ack_token(&self) -> Option<u64> {
        self.popped_ack_token
    }

    pub(crate) fn popped_command_id(&self) -> Option<&str> {
        self.popped_command_id.as_deref()
    }

    /// 取出尚未写出的队首命令，不调用 writer，回执仍保持 Queued。
    pub(crate) fn pop_command_front(&mut self) -> Option<(String, Vec<u8>)> {
        if self.faulted.is_some() {
            return None;
        }
        let item = self.commands.pop_front()?;
        self.refresh_command_water();
        Some(item)
    }

    /// 丢掉尚未写出的帧。故障标志保留，避免恢复后盲重发。
    /// 返回被丢掉的命令 ID（已弹出并写失败的那条不在其中）。
    pub(crate) fn discard_unsent(&mut self) -> Vec<String> {
        let ids = self.commands.drain(..).map(|(id, _)| id).collect();
        self.acks.clear();
        self.popped_ack_token = None;
        self.popped_command_id = None;
        self.refresh_ack_water();
        self.refresh_command_water();
        ids
    }

    /// 断线代次切换：未发送帧作废，故障标志一并清除，由新连接重新建立队列。
    pub(crate) fn clear_for_reconnect(&mut self) -> Vec<String> {
        let ids = self.discard_unsent();
        self.faulted = None;
        ids
    }

    pub(crate) fn bind_obligation(&mut self, counter: Arc<AtomicUsize>, cap: usize) {
        self.obligation = Some((counter, cap));
    }

    fn reserve_obligation(&self) -> bool {
        let Some((counter, cap)) = &self.obligation else {
            return true;
        };
        let mut current = counter.load(Ordering::Relaxed);
        loop {
            if current >= *cap {
                return false;
            }
            match counter.compare_exchange_weak(
                current,
                current + 1,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => return true,
                Err(observed) => current = observed,
            }
        }
    }

    pub(crate) fn release_obligation(&self, count: usize) {
        let Some((counter, _)) = &self.obligation else {
            return;
        };
        if count == 0 {
            return;
        }
        counter.fetch_sub(count, Ordering::AcqRel);
    }

    pub fn push_command(&mut self, command_id: &str, frame: Vec<u8>) -> Result<(), TxPushError> {
        if self.faulted.is_some() {
            sat_inc(&self.stats.inner.faulted_rejects);
            sat_inc(&self.stats.inner.pushes_rejected);
            return Err(TxPushError::LinkFaulted);
        }
        if self.commands.len() >= self.command_cap || !self.reserve_obligation() {
            sat_inc(&self.stats.inner.command_full_rejects);
            sat_inc(&self.stats.inner.pushes_rejected);
            return Err(TxPushError::CommandQueueFull);
        }
        self.commands.push_back((command_id.to_string(), frame));
        sat_inc(&self.stats.inner.pushes_accepted);
        self.refresh_command_water();
        Ok(())
    }

    /// 撤下尚未写出的命令（取消先于发送时用）；只移匹配项，不动 ACK 与其它命令；
    /// 长度变化后重算命令队列水位。
    pub fn remove_command(&mut self, command_id: &str) -> bool {
        let before = self.commands.len();
        self.commands.retain(|(id, _)| id != command_id);
        let removed = before != self.commands.len();
        if removed {
            self.refresh_command_water();
        }
        removed
    }

    pub fn ack_len(&self) -> usize {
        self.acks.len()
    }

    pub fn command_len(&self) -> usize {
        self.commands.len()
    }

    pub(crate) fn peek_command_id(&self) -> Option<&str> {
        self.commands.front().map(|(id, _)| id.as_str())
    }

    /// 写出下一项：ACK 优先；整帧 `write_all` + flush 成功后才返回 `TxWritten`。
    /// 写或 flush 错误进入故障态并原样返回错误；故障态不再调用 writer。
    pub fn write_next<W: Write>(&mut self, writer: &mut W) -> io::Result<Option<TxWritten>> {
        self.popped_ack_token = None;
        self.popped_command_id = None;
        if let Some(reason) = self.faulted.clone() {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                format!("tx queue faulted: {reason}"),
            ));
        }
        let popped_ack = self.acks.pop_front();
        let (frame, written) = match popped_ack {
            Some(item) => {
                self.popped_ack_token = Some(item.token);
                (item.bytes, TxWritten::Ack)
            }
            None => match self.commands.pop_front() {
                Some((id, frame)) => {
                    self.popped_command_id = Some(id.clone());
                    (frame, TxWritten::Command(id))
                }
                None => return Ok(None),
            },
        };
        let from_ack = matches!(written, TxWritten::Ack);
        match write_frame(writer, &frame) {
            Ok(()) => {
                sat_inc(&self.stats.inner.writes_ok);
                if from_ack {
                    sat_inc(&self.stats.inner.ack_writes_ok);
                } else {
                    sat_inc(&self.stats.inner.command_writes_ok);
                }
                self.refresh_popped_water(from_ack);
                Ok(Some(written))
            }
            Err(error) => {
                sat_inc(&self.stats.inner.writes_failed);
                // 帧已从队列移出：无论写成功或失败都重算该队列水位，
                // 使可观察状态与实际长度一致；故障标志独立于水位状态保留。
                self.refresh_popped_water(from_ack);
                self.faulted = Some(error.to_string());
                Err(error)
            }
        }
    }

    fn refresh_popped_water(&mut self, from_ack: bool) {
        if from_ack {
            self.refresh_ack_water();
        } else {
            self.refresh_command_water();
        }
    }

    fn refresh_ack_water(&mut self) {
        if self.ack_cap == 0 {
            self.ack_high_water = false;
            return;
        }
        let threshold = threshold_for(self.ack_cap);
        let len = self.acks.len();
        if !self.ack_high_water && len >= threshold {
            self.ack_high_water = true;
            self.ack_entered = self.ack_entered.saturating_add(1);
            println!("[tx-high-water] enter queue=ack len={len} threshold={threshold}");
        } else if self.ack_high_water && len < threshold {
            self.ack_high_water = false;
            println!("[tx-high-water] recover queue=ack len={len} threshold={threshold}");
        }
    }

    fn refresh_command_water(&mut self) {
        if self.command_cap == 0 {
            self.command_high_water = false;
            return;
        }
        let threshold = threshold_for(self.command_cap);
        let len = self.commands.len();
        if !self.command_high_water && len >= threshold {
            self.command_high_water = true;
            self.command_entered = self.command_entered.saturating_add(1);
            println!("[tx-high-water] enter queue=command len={len} threshold={threshold}");
        } else if self.command_high_water && len < threshold {
            self.command_high_water = false;
            println!("[tx-high-water] recover queue=command len={len} threshold={threshold}");
        }
    }
}

/// `write_all` 语义：短写循环补齐；`Interrupted` 重试；0 字节报 `WriteZero`；成功后 flush。
fn write_frame<W: Write>(writer: &mut W, frame: &[u8]) -> io::Result<()> {
    let mut written = 0;
    while written < frame.len() {
        match writer.write(&frame[written..]) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "writer 接受 0 字节，无法推进整帧",
                ))
            }
            Ok(n) => written += n,
            Err(ref error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
    writer.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn threshold_values_and_no_overflow() {
        assert_eq!(threshold_for(0), 0);
        assert_eq!(threshold_for(1), 1);
        assert_eq!(threshold_for(4), 4);
        assert_eq!(threshold_for(128), 103);
        assert_eq!(threshold_for(200), 160);
        assert_eq!(threshold_for(usize::MAX), usize::MAX - usize::MAX / 5);
    }

    #[test]
    fn counters_saturate_at_u64_max() {
        let counter = AtomicU64::new(u64::MAX);
        sat_inc(&counter);
        sat_inc(&counter);
        assert_eq!(counter.load(Ordering::Relaxed), u64::MAX, "饱和不回绕");
        let counter = AtomicU64::new(5);
        sat_inc(&counter);
        assert_eq!(counter.load(Ordering::Relaxed), 6);
    }
}
