//! T03-R01 TX 队列绿批：ACK 优先、双 FIFO、容量 128/200、整帧写出、可观察错误与高水位。
//! 票：T03-R01（Codex 复审响应 next_plan）。本文件不涉时间用例，无需假时钟；
//! 不调用 ingest::pump，不把队列事件当真实设备 sent/ACK。

#[path = "support/mod.rs"]
mod support;

use std::collections::VecDeque;
use std::io::{self, Write};

use ingest::links::tx::{
    TxPushError, TxQueue, TxStatsHandle, TxWritten, ACK_QUEUE_CAP, COMMAND_QUEUE_CAP,
};
use support::ChunkWriter;

/// 脚本写入器：每次 `write` 按序取一个结果，脚本耗尽后接受全部剩余字节。
/// 记录每次调用的序号与实际接收字节；可携带统计句柄在回调内断言成功计数未提前递增。
struct ScriptedWriter {
    script: VecDeque<io::Result<usize>>,
    flush_script: VecDeque<io::Result<()>>,
    calls: Vec<(usize, Vec<u8>)>,
    stats: Option<TxStatsHandle>,
}

impl ScriptedWriter {
    fn new(script: Vec<io::Result<usize>>) -> Self {
        Self {
            script: script.into(),
            flush_script: VecDeque::new(),
            calls: Vec::new(),
            stats: None,
        }
    }

    fn with_flush_script(mut self, results: Vec<io::Result<()>>) -> Self {
        self.flush_script = results.into();
        self
    }

    fn with_stats(mut self, stats: TxStatsHandle) -> Self {
        self.stats = Some(stats);
        self
    }

    fn call_count(&self) -> usize {
        self.calls.len()
    }

    fn bytes(&self) -> Vec<u8> {
        self.calls.iter().flat_map(|(_, b)| b.clone()).collect()
    }
}

impl Write for ScriptedWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let seq = self.calls.len();
        if let Some(handle) = &self.stats {
            assert_eq!(
                handle.writes_ok(),
                0,
                "write 回调内整帧成功计数不得提前递增（seq={seq}）"
            );
        }
        let scripted = self.script.pop_front().unwrap_or(Ok(buf.len()));
        match scripted {
            Ok(n) => {
                let n = n.min(buf.len());
                self.calls.push((seq, buf[..n].to_vec()));
                Ok(n)
            }
            Err(error) => {
                self.calls.push((seq, Vec::new()));
                Err(error)
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        if let Some(handle) = &self.stats {
            assert_eq!(
                handle.writes_ok(),
                0,
                "flush 回调内整帧成功计数不得提前递增"
            );
        }
        self.flush_script.pop_front().unwrap_or(Ok(()))
    }
}

#[test]
fn empty_queue_returns_none_without_writing() {
    let mut tx = TxQueue::new();
    let mut writer = ScriptedWriter::new(vec![]);
    assert_eq!(tx.write_next(&mut writer).unwrap(), None);
    assert_eq!(writer.call_count(), 0, "空队列不得调用 writer");
    println!("[tx-queue] empty_queue ok");
}

#[test]
fn ack_priority_and_two_fifos_order() {
    let mut tx = TxQueue::new();
    tx.push_command("cmd-a", vec![0xC0; 4]).unwrap();
    tx.push_command("cmd-b", vec![0xC1; 4]).unwrap();
    tx.push_ack(vec![0xA0; 3]).unwrap();
    tx.push_ack(vec![0xA1; 3]).unwrap();
    let mut writer = ScriptedWriter::new(vec![]);
    assert_eq!(tx.write_next(&mut writer).unwrap(), Some(TxWritten::Ack));
    assert_eq!(tx.write_next(&mut writer).unwrap(), Some(TxWritten::Ack));
    assert_eq!(
        tx.write_next(&mut writer).unwrap(),
        Some(TxWritten::Command("cmd-a".into()))
    );
    assert_eq!(
        tx.write_next(&mut writer).unwrap(),
        Some(TxWritten::Command("cmd-b".into()))
    );
    let mut expected = vec![0xA0; 3];
    expected.extend_from_slice(&[0xA1; 3]);
    expected.extend_from_slice(&[0xC0; 4]);
    expected.extend_from_slice(&[0xC1; 4]);
    assert_eq!(writer.bytes(), expected, "ACK 优先且两类各自 FIFO");
    println!("[tx-queue] ack_priority ok");
}

#[test]
fn short_write_concat_whole_frames_no_interleaving() {
    let mut tx = TxQueue::new();
    tx.push_ack(vec![0xA0; 7]).unwrap();
    tx.push_command("cmd-1", vec![0xC0; 6]).unwrap();
    let mut writer = ChunkWriter::new(3);
    assert_eq!(tx.write_next(&mut writer).unwrap(), Some(TxWritten::Ack));
    assert_eq!(
        tx.write_next(&mut writer).unwrap(),
        Some(TxWritten::Command("cmd-1".into()))
    );
    let mut expected = vec![0xA0; 7];
    expected.extend_from_slice(&[0xC0; 6]);
    assert_eq!(writer.bytes, expected, "短写循环补齐，整帧先后不交错");
    assert!(writer.calls >= expected.len().div_ceil(3));
    println!("[tx-queue] short_write_concat ok");
}

#[test]
fn command_cap_200_rejects_201st() {
    assert_eq!(COMMAND_QUEUE_CAP, 200);
    let mut tx = TxQueue::new();
    for i in 0..COMMAND_QUEUE_CAP {
        tx.push_command(&format!("cmd-{i}"), vec![0; 25]).unwrap();
    }
    assert_eq!(
        tx.push_command("cmd-200", vec![0; 25]),
        Err(TxPushError::CommandQueueFull)
    );
    assert_eq!(tx.command_len(), 200);
    assert_eq!(tx.stats().pushes_rejected(), 1);
    println!("[tx-queue] command_cap ok");
}

#[test]
fn ack_cap_128_rejects_129th() {
    assert_eq!(ACK_QUEUE_CAP, 128);
    let mut tx = TxQueue::new();
    for _ in 0..ACK_QUEUE_CAP {
        tx.push_ack(vec![0; 26]).unwrap();
    }
    assert_eq!(tx.push_ack(vec![0; 26]), Err(TxPushError::AckQueueFull));
    assert_eq!(tx.ack_len(), 128);
    assert_eq!(tx.stats().pushes_rejected(), 1);
    println!("[tx-queue] ack_cap ok");
}

#[test]
fn capacity_freed_after_write_success_and_reject_keeps_order() {
    let mut tx = TxQueue::with_caps(2, 2);
    tx.push_command("a", vec![1]).unwrap();
    tx.push_command("b", vec![2]).unwrap();
    assert_eq!(
        tx.push_command("c", vec![3]),
        Err(TxPushError::CommandQueueFull),
        "满时拒绝"
    );
    let mut writer = ScriptedWriter::new(vec![]);
    assert_eq!(
        tx.write_next(&mut writer).unwrap(),
        Some(TxWritten::Command("a".into())),
        "写成功后释放容量"
    );
    tx.push_command("c", vec![3]).unwrap();
    assert_eq!(
        tx.write_next(&mut writer).unwrap(),
        Some(TxWritten::Command("b".into())),
        "被拒推送不得插队，次序仍为 b 先于 c"
    );
    assert_eq!(
        tx.write_next(&mut writer).unwrap(),
        Some(TxWritten::Command("c".into()))
    );
    println!("[tx-queue] capacity_free ok");
}

#[test]
fn zero_caps_reject_immediately_and_write_none() {
    let mut tx = TxQueue::with_caps(0, 0);
    assert_eq!(tx.push_ack(vec![0; 4]), Err(TxPushError::AckQueueFull));
    assert_eq!(
        tx.push_command("a", vec![0; 4]),
        Err(TxPushError::CommandQueueFull)
    );
    let mut writer = ScriptedWriter::new(vec![]);
    assert_eq!(tx.write_next(&mut writer).unwrap(), None);
    assert_eq!(writer.call_count(), 0);
    assert_eq!(tx.stats().pushes_rejected(), 2);
    println!("[tx-queue] zero_caps ok");
}

#[test]
fn remove_command_only_matching_unsent() {
    let mut tx = TxQueue::new();
    tx.push_ack(vec![0xA0; 3]).unwrap();
    tx.push_command("a", vec![1]).unwrap();
    tx.push_command("b", vec![2]).unwrap();
    assert!(tx.remove_command("a"));
    assert!(!tx.remove_command("a"), "重复撤下返回 false");
    assert!(!tx.remove_command("missing"));
    assert_eq!(tx.command_len(), 1, "只移匹配项");
    assert_eq!(tx.ack_len(), 1, "ACK 不受影响");
    let mut writer = ScriptedWriter::new(vec![]);
    assert_eq!(tx.write_next(&mut writer).unwrap(), Some(TxWritten::Ack));
    assert_eq!(
        tx.write_next(&mut writer).unwrap(),
        Some(TxWritten::Command("b".into()))
    );
    println!("[tx-queue] remove_command ok");
}

#[test]
fn interrupted_write_retried_until_complete() {
    let frame = vec![0x5A; 5];
    let mut tx = TxQueue::new();
    tx.push_ack(frame.clone()).unwrap();
    let mut writer = ScriptedWriter::new(vec![
        Err(io::Error::new(io::ErrorKind::Interrupted, "interrupted")),
        Ok(2),
    ]);
    assert_eq!(tx.write_next(&mut writer).unwrap(), Some(TxWritten::Ack));
    assert_eq!(writer.bytes(), frame, "Interrupted 重试且短写补齐");
    assert_eq!(tx.stats().writes_ok(), 1);
    assert_eq!(tx.stats().writes_failed(), 0);
    assert!(!tx.is_faulted());
    println!("[tx-queue] interrupted_retry ok");
}

#[test]
fn write_zero_errors_and_faults() {
    let mut tx = TxQueue::new();
    tx.push_ack(vec![0xA0; 4]).unwrap();
    let mut writer = ScriptedWriter::new(vec![Ok(0)]);
    let error = tx.write_next(&mut writer).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::WriteZero);
    assert!(tx.is_faulted(), "WriteZero 进入可见故障态");
    assert!(tx.last_error().is_some());
    assert_eq!(tx.stats().writes_failed(), 1);
    assert_eq!(tx.stats().writes_ok(), 0);
    assert_eq!(tx.push_ack(vec![0xA1; 4]), Err(TxPushError::LinkFaulted));
    let calls = writer.call_count();
    assert!(tx.write_next(&mut writer).is_err(), "故障态不得报成功");
    assert_eq!(writer.call_count(), calls, "故障态不得再调用 writer");
    println!("[tx-queue] write_zero ok");
}

#[test]
fn immediate_err_faults_without_success() {
    let mut tx = TxQueue::new();
    tx.push_ack(vec![0xA0; 4]).unwrap();
    let mut writer = ScriptedWriter::new(vec![Err(io::Error::new(
        io::ErrorKind::BrokenPipe,
        "fake write failure",
    ))]);
    let error = tx.write_next(&mut writer).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
    assert!(tx.is_faulted());
    assert_eq!(tx.stats().writes_failed(), 1);
    assert_eq!(tx.stats().writes_ok(), 0);
    assert_eq!(
        tx.push_command("late", vec![0; 4]),
        Err(TxPushError::LinkFaulted),
        "故障后不能追加帧"
    );
    let calls = writer.call_count();
    assert!(tx.write_next(&mut writer).is_err());
    assert_eq!(writer.call_count(), calls, "不自动重发部分帧");
    println!("[tx-queue] immediate_err ok");
}

#[test]
fn partial_then_err_no_success_no_append_no_rewrite() {
    let mut tx = TxQueue::new();
    tx.push_command("fail", vec![0xF0; 10]).unwrap();
    tx.push_command("keep", vec![0xF1; 4]).unwrap();
    let mut writer = ScriptedWriter::new(vec![
        Ok(4),
        Err(io::Error::new(
            io::ErrorKind::BrokenPipe,
            "partial then err",
        )),
    ]);
    assert!(tx.write_next(&mut writer).is_err());
    assert_eq!(writer.bytes().len(), 4, "只写出部分字节");
    assert!(tx.is_faulted());
    assert_eq!(tx.stats().writes_ok(), 0, "部分写不得报成功");
    assert_eq!(tx.command_len(), 1, "未失败的后续帧保持完整不丢");
    assert_eq!(
        tx.push_ack(vec![0xA0; 3]),
        Err(TxPushError::LinkFaulted),
        "故障后不能追加帧"
    );
    let calls = writer.call_count();
    assert!(tx.write_next(&mut writer).is_err());
    assert_eq!(writer.call_count(), calls, "不再调用 writer、不重发部分帧");
    assert_eq!(writer.bytes().len(), 4, "故障后不得拼接新字节");
    println!("[tx-queue] partial_err ok");
}

#[test]
fn high_water_enter_recover_reenter_and_stats() {
    // 每队列独立阈值 = cap - cap/5（4 - 0 = 4），任一队列越阈即预警。
    let mut tx = TxQueue::with_caps(4, 4);
    for _ in 0..3 {
        tx.push_ack(vec![0xA0; 2]).unwrap();
    }
    assert!(!tx.is_at_high_water(), "ACK 3/4 未到高水位");
    tx.push_ack(vec![0xA0; 2]).unwrap();
    assert!(tx.is_at_high_water(), "ACK 4/4 单独越阈即预警");
    assert_eq!(tx.high_water_entered(), 1);

    let mut writer = ScriptedWriter::new(vec![]);
    assert_eq!(tx.write_next(&mut writer).unwrap(), Some(TxWritten::Ack));
    assert!(!tx.is_at_high_water(), "写出后 ACK 3/4 恢复");

    tx.push_ack(vec![0xA0; 2]).unwrap();
    assert!(tx.is_at_high_water(), "再进入高水位");
    assert_eq!(tx.high_water_entered(), 2);

    let stats = tx.stats();
    assert_eq!(stats.pushes_accepted(), 5);
    assert_eq!(stats.pushes_rejected(), 0);
    assert_eq!(stats.writes_ok(), 1);
    assert_eq!(stats.writes_failed(), 0);
    println!("[tx-queue] high_water ok");
}

#[test]
fn high_water_ack_only_default_boundary() {
    // 默认 ACK 阈值 128 - 128/5 = 103：102 不预警、103 预警，命令队列为空不得掩盖。
    let mut tx = TxQueue::new();
    for _ in 0..102 {
        tx.push_ack(vec![0xA0; 2]).unwrap();
    }
    assert!(!tx.is_at_high_water(), "ACK 102 未到高水位");
    tx.push_ack(vec![0xA0; 2]).unwrap();
    assert!(tx.is_at_high_water(), "ACK 103 单独装满过程即预警");
    println!("[tx-queue] high_water_ack_boundary ok");
}

#[test]
fn high_water_command_only_boundary() {
    // 默认命令阈值 200 - 200/5 = 160：159 不预警、160 预警。
    let mut tx = TxQueue::new();
    for i in 0..159 {
        tx.push_command(&format!("cmd-{i}"), vec![0; 4]).unwrap();
    }
    assert!(!tx.is_at_high_water(), "命令 159 未到高水位");
    tx.push_command("cmd-159", vec![0; 4]).unwrap();
    assert!(tx.is_at_high_water(), "命令 160 预警");
    println!("[tx-queue] high_water_command_boundary ok");
}

#[test]
fn high_water_recover_on_cancel_and_reenter() {
    // 取消排队命令必须重算水位：恢复后可再次进入并产生新计数。
    let mut tx = TxQueue::with_caps(4, 4);
    for i in 0..4 {
        tx.push_command(&format!("c{i}"), vec![0; 2]).unwrap();
    }
    assert!(tx.is_at_high_water(), "命令 4/4 预警");
    assert_eq!(tx.high_water_entered(), 1);
    assert!(tx.remove_command("c0"));
    assert!(tx.remove_command("c1"));
    assert!(!tx.is_at_high_water(), "取消两条后 2/4 恢复");
    tx.push_command("c4", vec![0; 2]).unwrap();
    tx.push_command("c5", vec![0; 2]).unwrap();
    assert!(tx.is_at_high_water(), "再进入");
    assert_eq!(tx.high_water_entered(), 2);
    println!("[tx-queue] high_water_cancel ok");
}

#[test]
fn huge_caps_no_overflow_and_cap_zero_only_rejects() {
    // usize::MAX 容量不得在阈值计算中溢出；cap 0 只拒绝、无假越阈。
    let mut tx = TxQueue::with_caps(usize::MAX, usize::MAX);
    tx.push_ack(vec![0xA0; 2]).unwrap();
    assert!(!tx.is_at_high_water(), "超大容量 1 项不得预警");
    let zero = TxQueue::with_caps(0, 0);
    assert!(!zero.is_at_high_water(), "cap 0 无假越阈");
    println!("[tx-queue] overflow_caps ok");
}

#[test]
fn flush_failure_reports_no_success_and_stops_writer() {
    // flush 失败：不报成功、入故障态、后续不再调用 writer；flush 只是 writer 层提交，不等于设备确认。
    let mut tx = TxQueue::new();
    tx.push_ack(vec![0xA0; 4]).unwrap();
    let handle = tx.stats();
    let mut writer = ScriptedWriter::new(vec![Ok(4)])
        .with_flush_script(vec![Err(io::Error::new(
            io::ErrorKind::BrokenPipe,
            "flush failure",
        ))])
        .with_stats(handle.clone());
    let error = tx.write_next(&mut writer).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
    assert!(tx.is_faulted());
    assert_eq!(handle.writes_ok(), 0, "flush 失败不得计整帧成功");
    assert_eq!(handle.writes_failed(), 1);
    let calls = writer.call_count();
    assert!(tx.write_next(&mut writer).is_err());
    assert_eq!(writer.call_count(), calls, "故障态不再调用 writer");
    println!("[tx-queue] flush_failure ok");
}

#[test]
fn ack_128_all_written_in_order() {
    // ACK 128 条正常逐条完整写出，次序与字节不变。
    let mut tx = TxQueue::new();
    let mut expected = Vec::new();
    for i in 0..128u8 {
        let frame = vec![i; 3];
        expected.extend_from_slice(&frame);
        tx.push_ack(frame).unwrap();
    }
    let mut writer = ScriptedWriter::new(vec![]);
    for _ in 0..128 {
        assert_eq!(tx.write_next(&mut writer).unwrap(), Some(TxWritten::Ack));
    }
    assert_eq!(tx.write_next(&mut writer).unwrap(), None);
    assert_eq!(writer.bytes(), expected, "128 条 ACK 逐条整帧按序写出");
    assert_eq!(tx.stats().writes_ok(), 128);
    assert_eq!(tx.ack_len(), 0);
    println!("[tx-queue] ack128_writeout ok");
}

#[test]
fn success_count_not_incremented_inside_write_callback() {
    let mut tx = TxQueue::new();
    tx.push_ack(vec![0xA0; 6]).unwrap();
    let handle = tx.stats();
    let mut writer = ScriptedWriter::new(vec![Ok(2), Ok(2)]).with_stats(handle.clone());
    assert_eq!(tx.write_next(&mut writer).unwrap(), Some(TxWritten::Ack));
    assert_eq!(handle.writes_ok(), 1, "返回 TxWritten 后才记整帧完成");
    assert_eq!(writer.call_count(), 3, "6 字节按 2 字节短写三次补齐");
    println!("[tx-queue] callback_count ok");
}

#[test]
fn tx_queue_and_handle_are_send_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<TxQueue>();
    assert_send_sync::<TxStatsHandle>();
}

#[test]
fn snapshot_and_classified_counters() {
    let mut tx = TxQueue::with_caps(4, 4);
    for _ in 0..4 {
        tx.push_ack(vec![0xA0; 2]).unwrap();
    }
    assert_eq!(tx.push_ack(vec![0xA0; 2]), Err(TxPushError::AckQueueFull));
    let snap = tx.snapshot();
    assert_eq!(snap.ack_cap, 4);
    assert_eq!(snap.ack_threshold, 4);
    assert_eq!(snap.ack_len, 4);
    assert!(snap.ack_high_water);
    assert_eq!(snap.ack_high_water_entered, 1);
    assert_eq!(snap.command_threshold, 4);
    assert!(!snap.command_high_water);
    assert!(snap.at_high_water);
    assert!(snap.faulted.is_none());
    let stats = tx.stats();
    assert_eq!(stats.ack_full_rejects(), 1);
    assert_eq!(stats.command_full_rejects(), 0);
    assert_eq!(stats.faulted_rejects(), 0);

    let mut faulted = TxQueue::new();
    faulted.push_ack(vec![0xA0; 3]).unwrap();
    let mut broken = ScriptedWriter::new(vec![Err(io::Error::new(io::ErrorKind::BrokenPipe, "x"))]);
    assert!(faulted.write_next(&mut broken).is_err());
    assert_eq!(
        faulted.push_ack(vec![0xA0; 3]),
        Err(TxPushError::LinkFaulted)
    );
    let fault_stats = faulted.stats();
    assert_eq!(fault_stats.faulted_rejects(), 1);
    assert_eq!(fault_stats.writes_failed(), 1);
    assert_eq!(fault_stats.ack_writes_ok(), 0);
    assert!(faulted.snapshot().faulted.is_some());

    let mut mixed = TxQueue::new();
    mixed.push_ack(vec![1; 2]).unwrap();
    mixed.push_command("c", vec![2; 2]).unwrap();
    let mut writer = ScriptedWriter::new(vec![]);
    assert_eq!(mixed.write_next(&mut writer).unwrap(), Some(TxWritten::Ack));
    assert_eq!(
        mixed.write_next(&mut writer).unwrap(),
        Some(TxWritten::Command("c".into()))
    );
    let mixed_stats = mixed.stats();
    assert_eq!(mixed_stats.ack_writes_ok(), 1);
    assert_eq!(mixed_stats.command_writes_ok(), 1);
    assert_eq!(mixed_stats.writes_ok(), 2);
    println!("[tx-queue] snapshot_classified ok");
}

fn water_consistency_after_failure(
    scenario: Vec<io::Result<usize>>,
    flush_fail: bool,
    use_ack: bool,
) {
    // cap 1 → 阈值 1：入队即预警；失败弹出后 len=0 必须恢复，且故障标志独立保留。
    let mut tx = if use_ack {
        TxQueue::with_caps(1, 0)
    } else {
        TxQueue::with_caps(0, 1)
    };
    if use_ack {
        tx.push_ack(vec![0xA0; 4]).unwrap();
    } else {
        tx.push_command("c", vec![0xC0; 4]).unwrap();
    }
    assert!(tx.is_at_high_water(), "cap 1 阈值 1 入队即预警");
    let mut writer = ScriptedWriter::new(scenario);
    if flush_fail {
        writer = writer.with_flush_script(vec![Err(io::Error::new(
            io::ErrorKind::BrokenPipe,
            "flush failure",
        ))]);
    }
    assert!(tx.write_next(&mut writer).is_err());
    assert!(tx.is_faulted());
    let snap = tx.snapshot();
    if use_ack {
        assert_eq!(snap.ack_len, 0);
        assert_eq!(snap.ack_threshold, 1);
        assert!(
            !snap.ack_high_water,
            "失败弹出后 len 低于阈值必须恢复（ACK）"
        );
    } else {
        assert_eq!(snap.command_len, 0);
        assert_eq!(snap.command_threshold, 1);
        assert!(
            !snap.command_high_water,
            "失败弹出后 len 低于阈值必须恢复（命令）"
        );
    }
    assert_eq!(tx.stats().writes_failed(), 1);
    assert!(tx.write_next(&mut writer).is_err());
    assert_eq!(
        tx.stats().writes_failed(),
        1,
        "反复调用故障队列不得累加写失败次数"
    );
}

#[test]
fn water_recomputed_after_ack_write_or_flush_failure() {
    water_consistency_after_failure(
        vec![Err(io::Error::new(io::ErrorKind::BrokenPipe, "immediate"))],
        false,
        true,
    );
    water_consistency_after_failure(
        vec![
            Ok(2),
            Err(io::Error::new(io::ErrorKind::BrokenPipe, "partial")),
        ],
        false,
        true,
    );
    water_consistency_after_failure(vec![Ok(4)], true, true);
    println!("[tx-queue] water_ack_failure ok");
}

#[test]
fn water_recomputed_after_command_write_or_flush_failure() {
    water_consistency_after_failure(
        vec![Err(io::Error::new(io::ErrorKind::BrokenPipe, "immediate"))],
        false,
        false,
    );
    water_consistency_after_failure(
        vec![
            Ok(2),
            Err(io::Error::new(io::ErrorKind::BrokenPipe, "partial")),
        ],
        false,
        false,
    );
    water_consistency_after_failure(vec![Ok(4)], true, false);
    println!("[tx-queue] water_command_failure ok");
}

#[test]
fn water_stays_high_when_remaining_above_threshold_after_failure() {
    // cap 6 阈值 5：入 6 预警；失败弹出后剩 5 仍 >= 5，保持预警，不得无条件全清。
    let mut tx = TxQueue::with_caps(6, 6);
    for _ in 0..6 {
        tx.push_ack(vec![0xA0; 2]).unwrap();
    }
    assert!(tx.is_at_high_water());
    let mut writer = ScriptedWriter::new(vec![Err(io::Error::new(io::ErrorKind::BrokenPipe, "x"))]);
    assert!(tx.write_next(&mut writer).is_err());
    let snap = tx.snapshot();
    assert_eq!(snap.ack_len, 5);
    assert!(snap.ack_high_water, "剩余长度仍不低于阈值时保持预警");
    assert!(snap.at_high_water);
    assert!(tx.is_faulted());
    println!("[tx-queue] water_stays_high ok");
}
