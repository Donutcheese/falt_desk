//! 运行模式的每链路读任务。读任务只把底层读句柄上的原始字节搬进有界 FIFO；
//! 解析、序列、组包、ACK 与命令写出仍由所有者线程上的 `LinkDriver::tick` 完成。
//!
//! - 队列按字节核算：最多 [`MAX_QUEUED_CHUNKS`] 块、每块最多 [`READ_CHUNK_BYTES`] 字节，载荷合计不超过 [`MAX_QUEUED_BYTES`]。
//! - 满队列只让读任务停下等待，不丢字节、不覆盖块；关闭时等待可被打断。
//! - 字节、EOF 与真实错误按读到的先后顺序交付；队列空返回 `WouldBlock`，不伪造 EOF。
//! - 消费端被丢弃只发出停止通知；读线程真正退出、读句柄关闭后，[`ReleaseHandle::is_released`] 才为真。

use std::collections::VecDeque;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use crate::links::driver::Transport;

pub const READ_CHUNK_BYTES: usize = 4096;
pub const MAX_QUEUED_CHUNKS: usize = 16;
pub const MAX_QUEUED_BYTES: usize = MAX_QUEUED_CHUNKS * READ_CHUNK_BYTES;
/// 队列之外的临时载荷上界，是预算描述，不是运行时分配限制：Windows 串口读半边自有的
/// I/O 缓冲 4096、读线程读缓冲 4096、队列满时停在入队等待的一块 4096、消费端未交付的
/// 余块 4096，合计 16KiB；与队列 64KiB 合计 80KiB。不含容器、线程栈、套接字/驱动缓冲
/// 与解析缓冲。串口写方向拥有的拷贝另列，不计入这份。
pub const MAX_TRANSIENT_BYTES: usize = 4 * READ_CHUNK_BYTES;
const _: () = assert!(MAX_TRANSIENT_BYTES <= 16 * 1024 && MAX_QUEUED_BYTES + MAX_TRANSIENT_BYTES <= 80 * 1024);

static LIVE_READ_TASKS: AtomicUsize = AtomicUsize::new(0);

/// 进程内尚未退出的读任务数，包含已收到停止通知但还没返回的线程。
pub fn live_read_tasks() -> usize {
    LIVE_READ_TASKS.load(Ordering::Acquire)
}

/// 一次底层读取的结果。`Idle` 是读超时或暂无数据，不是断线。
pub enum RawRead {
    Data(usize),
    Idle,
    Eof,
    Failed(io::Error),
}

/// 专用读句柄。只在读线程上调用；必须有界返回（读超时），读线程才能观察到停止通知。
pub trait RawReader: Send + 'static {
    fn read_raw(&mut self, buf: &mut [u8]) -> RawRead;
}

/// 所有者等待输入的唤醒信号。读任务入队或打开任务返回时通知。
#[derive(Clone, Default)]
pub struct WakeSignal {
    inner: Arc<(Mutex<bool>, Condvar)>,
}

impl WakeSignal {
    pub fn notify(&self) {
        let (flag, cv) = &*self.inner;
        *flag.lock().unwrap_or_else(|err| err.into_inner()) = true;
        cv.notify_all();
    }

    /// 等到有通知或超时；返回是否收到通知。收到后清除标志。
    pub fn wait(&self, timeout: Duration) -> bool {
        let (flag, cv) = &*self.inner;
        let guard = flag.lock().unwrap_or_else(|err| err.into_inner());
        let (mut guard, _) = cv
            .wait_timeout_while(guard, timeout, |set| !*set)
            .unwrap_or_else(|err| err.into_inner());
        let woke = *guard;
        *guard = false;
        woke
    }
}

enum Message {
    Bytes(Vec<u8>),
    Eof,
    Failed(io::ErrorKind, String),
}

struct QueueState {
    messages: VecDeque<Message>,
    bytes: usize,
    high_water_bytes: usize,
    high_water_chunks: usize,
}

struct Shared {
    queue: Mutex<QueueState>,
    space: Condvar,
    stop: AtomicBool,
    released: AtomicBool,
}

/// 释放观察探针。串口适配器用它把「读任务退出」与「写侧 IRP 终结且句柄已关」合取。
///
/// `harvest` 是「资源探针」的窄扩展（S-A1 修复）：退役写槽的生命周期独立于 driver，
/// 由所有者每轮经释放观察零等待收割；默认无操作。不得借此放宽 `is_released` 条件。
pub trait ReleaseProbe: Send + Sync {
    fn is_released(&self) -> bool;

    /// 所有者每轮的零等待收割钩子；只在 `LinkManager` 的回合（所有者线程）调用。
    fn harvest(&self) {}
}

struct QueueProbe(Arc<Shared>);

impl ReleaseProbe for QueueProbe {
    fn is_released(&self) -> bool {
        self.0.released.load(Ordering::Acquire)
    }
}

/// 释放观察 = 全部组成探针的合取。串口适配器必须等读线程退出与延迟写槽收割完才为真。
#[derive(Clone)]
pub struct ReleaseHandle {
    parts: Vec<Arc<dyn ReleaseProbe>>,
}

impl ReleaseHandle {
    /// 没有额外读任务的传输。空合取恒为已释放。
    pub fn released() -> Self {
        Self { parts: Vec::new() }
    }

    /// 由自定义探针构造（串口写半边的释放观察走这里）。
    pub fn from_probe(probe: Arc<dyn ReleaseProbe>) -> Self {
        Self { parts: vec![probe] }
    }

    /// 多个释放观察的合取；只有全部为真才为真。不得用它放宽任何一条。
    pub fn all_of(handles: impl IntoIterator<Item = ReleaseHandle>) -> Self {
        Self {
            parts: handles
                .into_iter()
                .flat_map(|handle| handle.parts)
                .collect(),
        }
    }

    pub fn is_released(&self) -> bool {
        self.parts.iter().all(|probe| probe.is_released())
    }

    /// 所有者回合对全部组成探针做零等待收割（退役写槽等）；不改变释放判定本身。
    pub fn harvest_all(&self) {
        for probe in &self.parts {
            probe.harvest();
        }
    }
}

/// 队列高水位，用于测量。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct QueueWater {
    pub bytes: usize,
    pub chunks: usize,
}

/// 消费端。所有者线程上非阻塞地取字节；丢弃时通知读任务停止。
pub struct ReadQueue {
    shared: Arc<Shared>,
    partial: Vec<u8>,
    offset: usize,
    terminal: Option<(io::ErrorKind, String)>,
}

impl ReadQueue {
    /// 非阻塞读取。队列空返回 `WouldBlock`；EOF 与错误在之前的字节全部交付后才返回，之后重复返回同一结果。
    pub fn read_available(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.offset < self.partial.len() {
            return Ok(self.copy_partial(buf));
        }
        if let Some((kind, message)) = &self.terminal {
            return Err(io::Error::new(*kind, message.clone()));
        }
        let next = {
            let mut queue = self.shared.queue.lock().unwrap_or_else(|err| err.into_inner());
            let next = queue.messages.pop_front();
            if let Some(Message::Bytes(bytes)) = &next {
                queue.bytes -= bytes.len();
            }
            next
        };
        self.shared.space.notify_all();
        match next {
            None => Err(io::Error::new(io::ErrorKind::WouldBlock, "read queue empty")),
            Some(Message::Bytes(bytes)) => {
                self.partial = bytes;
                self.offset = 0;
                Ok(self.copy_partial(buf))
            }
            Some(Message::Eof) => {
                self.terminal = Some((io::ErrorKind::UnexpectedEof, "tcp eof".into()));
                Err(io::Error::new(io::ErrorKind::UnexpectedEof, "tcp eof"))
            }
            Some(Message::Failed(kind, message)) => {
                self.terminal = Some((kind, message.clone()));
                Err(io::Error::new(kind, message))
            }
        }
    }

    fn copy_partial(&mut self, buf: &mut [u8]) -> usize {
        let rest = &self.partial[self.offset..];
        let n = rest.len().min(buf.len());
        buf[..n].copy_from_slice(&rest[..n]);
        self.offset += n;
        if self.offset >= self.partial.len() {
            self.partial = Vec::new();
            self.offset = 0;
        }
        n
    }

    pub fn high_water(&self) -> QueueWater {
        let queue = self.shared.queue.lock().unwrap_or_else(|err| err.into_inner());
        QueueWater {
            bytes: queue.high_water_bytes,
            chunks: queue.high_water_chunks,
        }
    }

    pub fn release_handle(&self) -> ReleaseHandle {
        ReleaseHandle::from_probe(Arc::new(QueueProbe(Arc::clone(&self.shared))))
    }
}

impl Drop for ReadQueue {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        self.shared.space.notify_all();
    }
}

/// 启动读任务。线程启动失败时读句柄随错误一起关闭。
pub fn spawn_reader<R: RawReader>(reader: R, wake: WakeSignal) -> io::Result<ReadQueue> {
    let shared = Arc::new(Shared {
        queue: Mutex::new(QueueState {
            messages: VecDeque::new(),
            bytes: 0,
            high_water_bytes: 0,
            high_water_chunks: 0,
        }),
        space: Condvar::new(),
        stop: AtomicBool::new(false),
        released: AtomicBool::new(false),
    });
    let task = Arc::clone(&shared);
    LIVE_READ_TASKS.fetch_add(1, Ordering::AcqRel);
    let spawned = thread::Builder::new()
        .name("ingest-read".into())
        .spawn(move || {
            // 退出终结器放在 read_loop 之外：正常返回与 panic 展开都会把释放观察翻真，
            // 且顺序保证在 `reader`（read_loop 的局部值）Drop 之后——串口读半边正是靠
            // `reader::Drop` 先取消并确认 IRP 终结再关句柄。
            struct Exiter {
                task: Arc<Shared>,
                wake: WakeSignal,
            }
            impl Drop for Exiter {
                fn drop(&mut self) {
                    self.task.released.store(true, Ordering::Release);
                    LIVE_READ_TASKS.fetch_sub(1, Ordering::AcqRel);
                    self.wake.notify();
                }
            }
            let _exiter = Exiter {
                task: Arc::clone(&task),
                wake: wake.clone(),
            };
            read_loop(reader, &task, &wake);
        });
    if let Err(error) = spawned {
        LIVE_READ_TASKS.fetch_sub(1, Ordering::AcqRel);
        return Err(error);
    }
    Ok(ReadQueue {
        shared,
        partial: Vec::new(),
        offset: 0,
        terminal: None,
    })
}

fn read_loop<R: RawReader>(mut reader: R, shared: &Shared, wake: &WakeSignal) {
    let mut buf = vec![0u8; READ_CHUNK_BYTES];
    loop {
        if shared.stop.load(Ordering::Acquire) {
            break;
        }
        let message = match reader.read_raw(&mut buf) {
            RawRead::Idle => continue,
            RawRead::Data(0) => continue,
            RawRead::Data(n) => Message::Bytes(buf[..n.min(READ_CHUNK_BYTES)].to_vec()),
            RawRead::Eof => Message::Eof,
            RawRead::Failed(error) => Message::Failed(error.kind(), error.to_string()),
        };
        let terminal = !matches!(message, Message::Bytes(_));
        if !push(shared, message) {
            break;
        }
        wake.notify();
        if terminal {
            break;
        }
    }
    drop(reader);
}

/// 等到队列有空位再放入。停止通知会打断等待并返回 false。
fn push(shared: &Shared, message: Message) -> bool {
    let size = match &message {
        Message::Bytes(bytes) => bytes.len(),
        _ => 0,
    };
    let mut queue = shared.queue.lock().unwrap_or_else(|err| err.into_inner());
    loop {
        if shared.stop.load(Ordering::Acquire) {
            return false;
        }
        let fits = queue.messages.len() < MAX_QUEUED_CHUNKS && queue.bytes + size <= MAX_QUEUED_BYTES;
        if fits {
            break;
        }
        queue = shared
            .space
            .wait_timeout(queue, Duration::from_millis(50))
            .unwrap_or_else(|err| err.into_inner())
            .0;
    }
    queue.bytes += size;
    queue.messages.push_back(message);
    queue.high_water_bytes = queue.high_water_bytes.max(queue.bytes);
    queue.high_water_chunks = queue.high_water_chunks.max(queue.messages.len());
    true
}

/// 运行模式的传输：读走读任务队列，写委托唯一写句柄。读任务在所有者接受这次打开后才启动。
pub struct QueuedTransport<W: Transport + Send + 'static> {
    writer: W,
    pending: Option<Box<dyn RawReader>>,
    queue: Option<ReadQueue>,
}

impl<W: Transport + Send + 'static> QueuedTransport<W> {
    pub fn new(writer: W, reader: impl RawReader) -> Self {
        Self {
            writer,
            pending: Some(Box::new(reader)),
            queue: None,
        }
    }

    pub fn start(&mut self, wake: &WakeSignal) -> io::Result<()> {
        if let Some(reader) = self.pending.take() {
            self.queue = Some(spawn_reader(BoxedReader(reader), wake.clone())?);
        }
        Ok(())
    }

    pub fn release_handle(&self) -> ReleaseHandle {
        self.queue
            .as_ref()
            .map(ReadQueue::release_handle)
            .unwrap_or_else(ReleaseHandle::released)
    }

    pub fn high_water(&self) -> QueueWater {
        self.queue
            .as_ref()
            .map(ReadQueue::high_water)
            .unwrap_or_default()
    }

    pub fn writer(&self) -> &W {
        &self.writer
    }

    pub fn writer_mut(&mut self) -> &mut W {
        &mut self.writer
    }
}

struct BoxedReader(Box<dyn RawReader>);

impl RawReader for BoxedReader {
    fn read_raw(&mut self, buf: &mut [u8]) -> RawRead {
        self.0.read_raw(buf)
    }
}

impl<W: Transport + Send + 'static> crate::links::manager::ManagedTransport for QueuedTransport<W> {
    fn start_reader(&mut self, wake: &WakeSignal) -> io::Result<()> {
        self.start(wake)
    }

    fn release_handle(&self) -> ReleaseHandle {
        QueuedTransport::release_handle(self)
    }

    fn queue_water(&self) -> QueueWater {
        self.high_water()
    }
}

impl<W: Transport + Send + 'static> Transport for QueuedTransport<W> {
    fn read_available(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self.queue.as_mut() {
            Some(queue) => queue.read_available(buf),
            None => Err(io::Error::new(io::ErrorKind::WouldBlock, "reader not started")),
        }
    }

    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.writer.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.writer.flush()
    }
}
