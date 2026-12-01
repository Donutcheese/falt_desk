//! TCP 客户端传输。生产链路由调用方连接设备侧监听端口。
//! 字节仍交给既有 `LinkDriver`，不另建分帧或 ACK。
//!
//! 主机名解析和后续地址尝试共用同一份总超时。解析不能被操作系统取消，
//! 因此全进程只保留一条解析线程；超时后的结果按代次丢弃，不打开套接字。

use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use crate::links::driver::{LinkDriver, Transport};
use crate::links::runtime::LinkRuntime;

const READ_TIMEOUT: Duration = Duration::from_millis(5);
const WRITE_TIMEOUT: Duration = Duration::from_millis(200);

pub struct TcpTransport {
    stream: TcpStream,
}

impl TcpTransport {
    pub fn peer_addr(&self) -> io::Result<SocketAddr> {
        self.stream.peer_addr()
    }

    /// 运行模式用：复制一个只用于读取的句柄。复制句柄与原句柄共享同一套接字，
    /// 设置的读超时也作用于原句柄；运行模式下原句柄只写不读，写超时不变。
    pub fn split_reader(&self) -> io::Result<TcpReader> {
        let stream = self.stream.try_clone()?;
        stream.set_read_timeout(Some(READER_TIMEOUT))?;
        Ok(TcpReader { stream })
    }
}

/// 运行模式读任务的读超时。只决定读任务多久检查一次停止通知，不影响 ACK 时延。
const READER_TIMEOUT: Duration = Duration::from_millis(20);

/// 读任务持有的专用读句柄。不写。
pub struct TcpReader {
    stream: TcpStream,
}

impl crate::links::read_task::RawReader for TcpReader {
    fn read_raw(&mut self, buf: &mut [u8]) -> crate::links::read_task::RawRead {
        use crate::links::read_task::RawRead;
        match self.stream.read(buf) {
            Ok(0) => RawRead::Eof,
            Ok(n) => RawRead::Data(n),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted
                ) =>
            {
                RawRead::Idle
            }
            Err(error) => RawRead::Failed(error),
        }
    }
}

/// 连接 `host:port`。解析和全部地址尝试共用 `timeout`，不会逐个地址重置预算。
pub fn connect(endpoint: &str, timeout: Duration) -> io::Result<TcpTransport> {
    let started = Instant::now();
    let addresses = resolve_within(endpoint, timeout, started)?;
    connect_addrs_since(started, addresses, timeout).map(|stream| TcpTransport { stream })
}

pub(crate) fn connect_addrs_since(
    started: Instant,
    addresses: impl IntoIterator<Item = SocketAddr>,
    total: Duration,
) -> io::Result<TcpStream> {
    let mut last_error = None;
    let mut attempted = false;
    for address in addresses {
        if started.elapsed() >= total {
            break;
        }
        attempted = true;
        let remaining = total.saturating_sub(started.elapsed());
        match TcpStream::connect_timeout(&address, remaining) {
            Ok(stream) => {
                stream.set_nodelay(true)?;
                stream.set_read_timeout(Some(READ_TIMEOUT))?;
                stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
                return Ok(stream);
            }
            Err(error) => last_error = Some(error),
        }
    }
    Err(last_error.unwrap_or_else(|| {
        io::Error::new(
            io::ErrorKind::TimedOut,
            if attempted {
                "连接超时"
            } else {
                "没有可连接的地址或总超时已用尽"
            },
        )
    }))
}

struct ResolveJob {
    generation: u64,
    endpoint: String,
    reply: SyncSender<ResolveDone>,
}

struct ResolveDone {
    generation: u64,
    result: io::Result<Vec<SocketAddr>>,
}

fn resolve_within(
    endpoint: &str,
    total: Duration,
    started: Instant,
) -> io::Result<Vec<SocketAddr>> {
    if let Ok(address) = endpoint.parse::<SocketAddr>() {
        return Ok(vec![address]);
    }
    if started.elapsed() >= total {
        return Err(io::Error::new(io::ErrorKind::TimedOut, "连接总超时已用尽"));
    }
    let generation = next_resolve_generation();
    let (tx, rx) = sync_channel(1);
    match resolver().try_send(ResolveJob {
        generation,
        endpoint: endpoint.to_string(),
        reply: tx,
    }) {
        Ok(()) => {}
        Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "解析线程正忙，本次不另开线程",
            ));
        }
    }
    let remaining = total.saturating_sub(started.elapsed());
    match rx.recv_timeout(remaining) {
        Ok(done) if done.generation == generation => done.result,
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "过期解析结果已丢弃",
        )),
        Err(RecvTimeoutError::Timeout) => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "主机名解析超出连接总超时",
        )),
        Err(RecvTimeoutError::Disconnected) => Err(io::Error::other("解析线程已退出")),
    }
}

fn next_resolve_generation() -> u64 {
    static GENERATION: AtomicU64 = AtomicU64::new(1);
    GENERATION.fetch_add(1, Ordering::Relaxed)
}

fn resolver() -> &'static SyncSender<ResolveJob> {
    static SENDER: OnceLock<SyncSender<ResolveJob>> = OnceLock::new();
    SENDER.get_or_init(|| {
        let (tx, rx): (SyncSender<ResolveJob>, Receiver<ResolveJob>) = sync_channel(1);
        std::thread::Builder::new()
            .name("ingest-resolve".into())
            .spawn(move || {
                while let Ok(job) = rx.recv() {
                    let result = job
                        .endpoint
                        .to_socket_addrs()
                        .map(|iter| iter.collect::<Vec<_>>());
                    let _ = job.reply.send(ResolveDone {
                        generation: job.generation,
                        result,
                    });
                }
            })
            .expect("解析线程启动失败");
        tx
    })
}

/// 迟到的解析代次不能被当成当前连接的地址。
pub fn resolve_generation_current(expected: u64, actual: u64) -> bool {
    expected == actual
}

/// 暂无数据不是链路故障。其余读错误，以及发送队列已经停止，都要通知生命周期。
pub fn is_link_failure(error: &io::Error) -> bool {
    !matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted
    )
}

/// 驱动读一拍。写失败留在 `Ok` 里的已成功帧不会被丢掉。
/// 只消费本拍的 `read_failure`。同一次故障只通知运行时一次，避免重复推进代次或推迟退避。
pub fn tick_client<T: Transport>(
    driver: &mut LinkDriver<T>,
    runtime: &mut LinkRuntime,
    now_ms: i64,
) -> io::Result<Vec<crate::RxEvent>> {
    let result = driver.tick(now_ms);
    let read_failed = driver
        .read_failure()
        .is_some_and(|kind| is_link_failure(&io::Error::new(kind, "read")))
        || matches!(&result, Err(error) if is_link_failure(error));
    if driver.tx().is_faulted() || read_failed {
        runtime.observe_driver_loss(now_ms);
    }
    result
}

impl Transport for TcpTransport {
    fn read_available(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        match self.stream.read(buf) {
            Ok(0) => Err(io::Error::new(io::ErrorKind::UnexpectedEof, "tcp eof")),
            Ok(n) => Ok(n),
            Err(error)
                if error.kind() == io::ErrorKind::WouldBlock
                    || error.kind() == io::ErrorKind::TimedOut
                    || error.kind() == io::ErrorKind::Interrupted =>
            {
                Err(error)
            }
            Err(error) => Err(error),
        }
    }

    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.stream.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

#[cfg(test)]
mod budget_tests {
    use super::*;

    #[test]
    fn 已用尽的总预算不会再连接后续地址() {
        let started = Instant::now() - Duration::from_secs(2);
        let address = "127.0.0.1:9".parse().unwrap();
        let error = connect_addrs_since(started, [address, address], Duration::from_millis(200))
            .expect_err("预算已尽");
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn 过期解析代次不能当作当前连接() {
        assert!(!resolve_generation_current(2, 1));
        assert!(resolve_generation_current(4, 4));
    }
}
