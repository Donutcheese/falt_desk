//! docx 段 42：帧头与校验码过滤要可统计。
//!
//! 固定口径：`bytes_in` 计入分帧器字节、`frames_ok` 只计校验码通过的帧、
//! `checksum_failures` 计校验不符次数、`resyncs`/`desync_bytes` 计重新对齐，
//! `error_rate` 在没有收到任何帧时为 `None`（不把「没数据」当成 0%）。

use protocol_core::{
    build_frame, calc_checksum, FrameParser, FrameStats, CONTROL_RESET, FRAME_CONTROL,
};

/// 构造一帧合法控制帧（只有帧头 + 装置 ID + 类型 + 空载荷 + 校验和）。
fn valid_control_frame(device_id: &str) -> Vec<u8> {
    build_frame(device_id, FRAME_CONTROL, CONTROL_RESET, &[]).expect("构造合法控制帧")
}

#[test]
fn good_frame_counts_as_ok_with_zero_error_rate() {
    let frame = valid_control_frame("dev-1");
    let mut parser = FrameParser::new();
    let frames = parser.feed(&frame).expect("未超缓冲上限");
    assert_eq!(frames.len(), 1);
    let stats = parser.stats();
    assert_eq!(stats.bytes_in, frame.len() as u64);
    assert_eq!(stats.frames_ok, 1);
    assert_eq!(stats.checksum_failures, 0);
    assert_eq!(stats.discarded_frames(), 0);
    assert_eq!(stats.error_rate(), Some(0.0));
}

#[test]
fn corrupted_checksum_is_counted_and_resynced() {
    let mut frame = valid_control_frame("dev-1");
    let last = frame.len() - 1;
    frame[last] ^= 0xFF;
    let mut parser = FrameParser::new();
    let frames = parser.feed(&frame).expect("未超缓冲上限");
    assert!(frames.is_empty(), "校验不符的帧不得被当作有效帧返回");
    let stats = parser.stats();
    assert!(stats.checksum_failures >= 1, "校验失败要计数：{stats:?}");
    assert!(stats.resyncs >= 1, "校验失败后要按单字节重同步：{stats:?}");
    assert!(stats.desync_bytes >= 1, "被丢弃的字节要计数：{stats:?}");
    assert_eq!(stats.frames_ok, 0);
    assert_eq!(stats.error_rate(), Some(1.0));
}

#[test]
fn garbage_prefix_is_counted_as_desync_before_valid_frame() {
    let frame = valid_control_frame("dev-1");
    let mut chunk = vec![0x00, 0x11, 0x22];
    chunk.extend_from_slice(&frame);
    let mut parser = FrameParser::new();
    let frames = parser.feed(&chunk).expect("未超缓冲上限");
    assert_eq!(frames.len(), 1, "对齐后应解析出 1 帧");
    let stats = parser.stats();
    assert_eq!(stats.frames_ok, 1);
    assert!(stats.resyncs >= 1, "帧头对齐要计数：{stats:?}");
    assert!(stats.desync_bytes >= 3, "被丢弃的前导字节要计数：{stats:?}");
    // 前导字节不算「错误帧」，错误率只按成帧成功/校验失败判
    assert_eq!(stats.checksum_failures, 0);
    assert_eq!(stats.error_rate(), Some(0.0));
}

#[test]
fn empty_chunk_keeps_stats_and_error_rate_is_none_without_frames() {
    let mut parser = FrameParser::new();
    let frames = parser.feed(&[]).expect("空块不出错");
    assert!(frames.is_empty());
    assert_eq!(parser.stats(), FrameStats::default());
    assert_eq!(
        parser.stats().error_rate(),
        None,
        "没有数据时错误率必须是 None，不能显示成 0%"
    );
}

#[test]
fn checksum_failure_rate_uses_only_judged_frames() {
    // 3 帧正常 + 1 帧校验坏：错误率 = 1 / 4
    let good = valid_control_frame("dev-1");
    let mut bad = valid_control_frame("dev-1");
    let last = bad.len() - 1;
    bad[last] ^= 0xFF;
    let mut parser = FrameParser::new();
    for _ in 0..3 {
        parser.feed(&good).expect("未超缓冲上限");
    }
    parser.feed(&bad).expect("未超缓冲上限");
    let stats = parser.stats();
    assert_eq!(stats.frames_ok, 3);
    assert!(stats.checksum_failures >= 1);
    let rate = stats.error_rate().expect("有帧时错误率必须给出");
    assert!(rate > 0.2 && rate < 0.3, "错误率应按判定帧计算，实际 {rate}");
    // 校验和本身仍由共享工具计算，确认测试用的坏帧确实改了校验字段
    assert_ne!(calc_checksum(&bad[..bad.len() - 2]), 0);
}
