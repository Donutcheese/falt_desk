//! 有界读循环与 ACK 发送队列（T03-R04A-03）。
//!
//! LinkDriver 负责从 ByteSource 有界读取字节，调用 IngestSession::on_bytes 处理，
//! 并将 ACK 帧排队到 ACK 发送队列。队列满 128 时拒绝新 ACK（CONTRACTS.md:166）。

use std::collections::VecDeque;
use std::io::{self, Write};

use crate::links::model::LinkConfig;
use crate::{ByteSource, IngestSession, RxEvent};

/// ACK 队列上限：CONTRACTS.md:166 与 CTO 裁决 5（Flutter 为 1000，已登记为批准差异）。
pub const ACK_QUEUE_CAP: usize = 128;

/// ACK 发送队列：FIFO，满 128 拒绝新 ACK。
pub struct AckQueue {
    queue: VecDeque<Vec<u8>>,
    cap: usize,
    rejected: u64,
}

impl AckQueue {
    pub fn new() -> Self {
        Self {
            queue: VecDeque::new(),
            cap: ACK_QUEUE_CAP,
            rejected: 0,
        }
    }

    /// 尝试入队 ACK 帧。满队列时拒绝并计数，返回 false。
    pub fn push(&mut self, frame: Vec<u8>) -> bool {
        if self.queue.len() >= self.cap {
            self.rejected += 1;
            return false;
        }
        self.queue.push_back(frame);
        true
    }

    /// 写出下一帧到 writer。返回是否写出。
    pub fn write_next<W: Write>(&mut self, writer: &mut W) -> io::Result<bool> {
        if let Some(frame) = self.queue.pop_front() {
            writer.write_all(&frame)?;
            writer.flush()?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    pub fn len(&self) -> usize {
        self.queue.len()
    }

    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    pub fn rejected_count(&self) -> u64 {
        self.rejected
    }
}

impl Default for AckQueue {
    fn default() -> Self {
        Self::new()
    }
}

/// 链路驱动：有界读循环 + ACK 队列。
pub struct LinkDriver {
    session: IngestSession,
    ack_queue: AckQueue,
}

impl LinkDriver {
    pub fn new(config: &LinkConfig) -> Self {
        Self {
            session: IngestSession::new(&config.link_id),
            ack_queue: AckQueue::new(),
        }
    }

    /// 有界读循环：从 source 读取字节，处理 ACK 写故障事件，将 ACK 排队。
    /// 返回处理的事件列表。
    pub fn read_loop<S: ByteSource, W: Write>(
        &mut self,
        source: &mut S,
        writer: &mut W,
        now_ms: i64,
    ) -> io::Result<Vec<RxEvent>> {
        let mut all_events = Vec::new();
        let mut buf = [0u8; 4096];

        loop {
            let n = source.read(&mut buf)?;
            if n == 0 {
                if source.exhausted() {
                    break;
                }
                continue;
            }

            let events = self.session.on_bytes(&buf[..n], now_ms, writer)?;

            // 处理 ACK 事件：将 ACK 帧排队
            for event in &events {
                if let Some(ack) = &event.ack {
                    if event.ack_written {
                        // ACK 已成功写出，无需排队
                    } else {
                        // ACK 写失败，尝试排队重试
                        if !self.ack_queue.push(ack.clone()) {
                            // 队列满，记录但继续处理
                            eprintln!(
                                "ACK queue full ({}), rejected {} total",
                                self.ack_queue.len(),
                                self.ack_queue.rejected_count()
                            );
                        }
                    }
                }
            }

            all_events.extend(events);
        }

        // 写出排队的 ACK
        while self.ack_queue.write_next(writer)? {
            // 继续写出直到队列为空
        }

        Ok(all_events)
    }

    pub fn session(&self) -> &IngestSession {
        &self.session
    }

    pub fn session_mut(&mut self) -> &mut IngestSession {
        &mut self.session
    }

    pub fn ack_queue(&self) -> &AckQueue {
        &self.ack_queue
    }

    pub fn ack_queue_mut(&mut self) -> &mut AckQueue {
        &mut self.ack_queue
    }
}
