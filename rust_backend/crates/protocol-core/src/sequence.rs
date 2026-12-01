use std::collections::VecDeque;

use crate::frame::ParsedFrame;
use crate::monitor::MonitorEvent;

const DEFAULT_MAX: usize = 32;
const ACTIVE_TIMEOUT_MS: i64 = 5 * 60 * 1000;
const COMPLETED_RETENTION_MS: i64 = 30 * 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MonitorSequenceAcceptance {
    Accepted,
    DeclarationConflict,
    CapacityExceeded,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SequenceDeclaration {
    pub total_points: u16,
    pub total_segments: u8,
    pub sample_rate: u32,
    pub sample_rate_unit: &'static str,
    pub ratio: f64,
    pub gps_valid: bool,
}

#[derive(Debug, Clone)]
struct Record {
    declaration: SequenceDeclaration,
    touched_ms: i64,
}

#[derive(Debug, Clone)]
pub struct MonitorSequenceContext {
    maximum_sequences: usize,
    maximum_completed: usize,
    active_timeout_ms: i64,
    completed_retention_ms: i64,
    active: VecDeque<(String, Record)>,
    completed: VecDeque<(String, Record)>,
}

impl Default for MonitorSequenceContext {
    fn default() -> Self {
        Self::new()
    }
}

impl MonitorSequenceContext {
    pub fn new() -> Self {
        Self {
            maximum_sequences: DEFAULT_MAX,
            maximum_completed: DEFAULT_MAX,
            active_timeout_ms: ACTIVE_TIMEOUT_MS,
            completed_retention_ms: COMPLETED_RETENTION_MS,
            active: VecDeque::new(),
            completed: VecDeque::new(),
        }
    }

    pub fn sequence_count(&self) -> usize {
        self.active.len()
    }

    pub fn completed_sequence_count(&self) -> usize {
        self.completed.len()
    }

    pub fn clear(&mut self) {
        self.active.clear();
        self.completed.clear();
    }

    pub fn prune(&mut self, now_ms: i64) {
        let active_cutoff = now_ms - self.active_timeout_ms;
        let completed_cutoff = now_ms - self.completed_retention_ms;
        self.active
            .retain(|(_, record)| record.touched_ms > active_cutoff);
        self.completed
            .retain(|(_, record)| record.touched_ms > completed_cutoff);
    }

    pub fn accept(
        &mut self,
        frame: &ParsedFrame,
        monitor: &MonitorEvent,
        now_ms: i64,
    ) -> MonitorSequenceAcceptance {
        self.prune(now_ms);
        let key = sequence_key(frame, monitor);
        let declaration = SequenceDeclaration {
            total_points: monitor.total_points,
            total_segments: monitor.total_segments,
            sample_rate: monitor.sample_rate,
            sample_rate_unit: monitor.sample_rate_unit,
            ratio: monitor.ratio,
            gps_valid: monitor.gps_valid,
        };
        if let Some(index) = self.completed.iter().position(|(item, _)| item == &key) {
            let completed = self.completed[index].1.declaration.clone();
            if completed != declaration {
                return MonitorSequenceAcceptance::DeclarationConflict;
            }
            if monitor.segment_no == monitor.total_segments {
                self.remember_completed(key, declaration, now_ms);
            }
            return MonitorSequenceAcceptance::Accepted;
        }
        if let Some(index) = self.active.iter().position(|(item, _)| item == &key) {
            if self.active[index].1.declaration != declaration {
                return MonitorSequenceAcceptance::DeclarationConflict;
            }
        } else if monitor.segment_no != monitor.total_segments
            && self.active.len() >= self.maximum_sequences
        {
            return MonitorSequenceAcceptance::CapacityExceeded;
        }

        if monitor.segment_no == monitor.total_segments {
            self.active.retain(|(item, _)| item != &key);
            self.remember_completed(key, declaration, now_ms);
        } else if let Some(index) = self.active.iter().position(|(item, _)| item == &key) {
            self.active[index].1.touched_ms = now_ms;
            self.active[index].1.declaration = declaration;
        } else {
            self.active.push_back((
                key,
                Record {
                    declaration,
                    touched_ms: now_ms,
                },
            ));
        }
        MonitorSequenceAcceptance::Accepted
    }

    fn remember_completed(&mut self, key: String, declaration: SequenceDeclaration, now_ms: i64) {
        self.completed.retain(|(item, _)| item != &key);
        if self.completed.len() >= self.maximum_completed {
            self.completed.pop_front();
        }
        self.completed.push_back((
            key,
            Record {
                declaration,
                touched_ms: now_ms,
            },
        ));
    }
}

fn sequence_key(frame: &ParsedFrame, monitor: &MonitorEvent) -> String {
    format!(
        "{}\u{0}{}\u{0}{}\u{0}{}",
        frame.device_id, frame.frame_type, frame.packet_type, monitor.clock_text
    )
}
