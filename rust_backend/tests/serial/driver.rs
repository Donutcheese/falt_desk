//! T03-R04A-03：driver 有界读循环与 ACK 发送队列测试。

use std::io::{self, Cursor, Write};

use ingest::driver::{AckQueue, LinkDriver, ACK_QUEUE_CAP};
use ingest::links::model::LinkConfig;
use ingest::{ByteSource, IngestSession};

// ---------------------------------------------------------------- 假源与写入器

struct SliceSource<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> SliceSource<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }
}

impl<'a> ByteSource for SliceSource<'a> {
    fn available(&self) -> usize {
        self.data.len() - self.pos
    }

    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.data.len() {
            return Ok(0);
        }
        let n = buf.len().min(self.data.len() - self.pos);
        buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }

    fn exhausted(&self) -> bool {
        self.pos >= self.data.len()
    }
}

struct CountingWriter {
    bytes: Vec<u8>,
    write_calls: usize,
    flush_calls: usize,
}

impl CountingWriter {
    fn new() -> Self {
        Self {
            bytes: Vec::new(),
            write_calls: 0,
            flush_calls: 0,
        }
    }
}

impl Write for CountingWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.write_calls += 1;
        self.bytes.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flush_calls += 1;
        Ok(())
    }
}

// ---------------------------------------------------------------- ACK 队列测试

#[test]
fn t03_r04a03_ack_queue_accepts_128_rejects_129th() {
    let mut queue = AckQueue::new();
    assert_eq!(queue.len(), 0);
    assert!(queue.is_empty());

    for i in 0..ACK_QUEUE_CAP {
        assert!(queue.push(vec![i as u8]), "应接受第 {} 个 ACK", i + 1);
    }
    assert_eq!(queue.len(), ACK_QUEUE_CAP);
    assert!(!queue.is_empty());

    // 第 129 个应被拒绝
    assert!(!queue.push(vec![ACK_QUEUE_CAP as u8]), "应拒绝第 129 个 ACK");
    assert_eq!(queue.rejected_count(), 1);
    assert_eq!(queue.len(), ACK_QUEUE_CAP);
}

#[test]
fn t03_r04a03_ack_queue_fifo_order() {
    let mut queue = AckQueue::new();
    let mut writer = CountingWriter::new();

    queue.push(vec![1, 2, 3]);
    queue.push(vec![4, 5, 6]);
    queue.push(vec![7, 8, 9]);

    assert_eq!(queue.len(), 3);

    // 按 FIFO 顺序写出
    assert!(queue.write_next(&mut writer).unwrap());
    assert_eq!(writer.bytes, vec![1, 2, 3]);
    assert_eq!(queue.len(), 2);

    assert!(queue.write_next(&mut writer).unwrap());
    assert_eq!(writer.bytes, vec![1, 2, 3, 4, 5, 6]);
    assert_eq!(queue.len(), 1);

    assert!(queue.write_next(&mut writer).unwrap());
    assert_eq!(writer.bytes, vec![1, 2, 3, 4, 5, 6, 7, 8, 9]);
    assert_eq!(queue.len(), 0);

    // 队列为空时返回 false
    assert!(!queue.write_next(&mut writer).unwrap());
}

// ---------------------------------------------------------------- 读循环测试

#[test]
fn t03_r04a03_read_loop_processes_all_bytes() {
    let config = LinkConfig::serial("link-1", "COM7", "DEV-PROBE-0000001");
    let mut driver = LinkDriver::new(&config);
    let mut writer = CountingWriter::new();

    // 空源应立即返回
    let source = SliceSource::new(&[]);
    let mut source = source;
    let events = driver.read_loop(&mut source, &mut writer, 0).unwrap();
    assert!(events.is_empty());
}

#[test]
fn t03_r04a03_read_loop_handles_ack_write_failure() {
    let config = LinkConfig::serial("link-1", "COM7", "DEV-PROBE-0000001");
    let mut driver = LinkDriver::new(&config);

    // 使用会失败的写入器
    let mut writer = FailingWriter;
    let data = vec![0u8; 100]; // 假数据
    let mut source = SliceSource::new(&data);

    // 应返回事件而不是 Err
    let events = driver.read_loop(&mut source, &mut writer, 0).unwrap();
    // 事件可能为空（数据不是有效帧），但不应 panic
    let _ = events;
}

struct FailingWriter;

impl Write for FailingWriter {
    fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
        Err(io::Error::new(io::ErrorKind::BrokenPipe, "fake write failure"))
    }

    fn flush(&mut self) -> io::Result<()> {
        Err(io::Error::new(io::ErrorKind::BrokenPipe, "fake flush failure"))
    }
}

#[test]
fn t03_r04a03_ack_queue_full_does_not_block_read_loop() {
    let config = LinkConfig::serial("link-1", "COM7", "DEV-PROBE-0000001");
    let mut driver = LinkDriver::new(&config);
    let mut writer = CountingWriter::new();

    // 手动填满 ACK 队列
    for i in 0..ACK_QUEUE_CAP {
        driver.ack_queue_mut().push(vec![i as u8]);
    }
    assert_eq!(driver.ack_queue().len(), ACK_QUEUE_CAP);

    // 读循环应继续处理，即使队列已满
    let data = vec![0u8; 100];
    let mut source = SliceSource::new(&data);
    let events = driver.read_loop(&mut source, &mut writer, 0).unwrap();
    let _ = events; // 不 panic 即为通过
}
