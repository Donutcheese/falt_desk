//! Linux/POSIX 运行模式串口薄包装（设计 4.7 节）。
//!
//! 复用 serialport 4.10.1 的 `TTYPort::try_clone` + **实例级**超时：其 `set_timeout` 只赋值
//! 本实例的 `timeout` 字段（不改 VTIME），`read`/`write` 分别按各实例超时 `poll`。因此
//! 读克隆设 20ms、写原件设 200ms 即可分离读写，不自管 termios/`poll`，不引入新的 Unix 依赖。
//!
//! 运行模式 `flush` **不转发** `TTYPort::flush`（其实现为可阻塞 `tcdrain`）：最近一次
//! `write` 已返回即视为成功（POSIX `write` 返回表示进入内核缓冲）。`--serial` 单链路与
//! 端口枚举仍用 serialport 原样路径，不受本模块影响。
//!
//! 本工作机是 Windows：本文件只保证编译形状；Linux 编译与 pty 证据在报告中单列为未验证，
//! 不得写成 Linux 通过。

use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crate::links::driver::Transport;
use crate::links::read_task::{
    QueuedTransport, RawRead, RawReader, ReleaseHandle, ReleaseProbe, READ_CHUNK_BYTES,
};

/// `Idle` 观察时长：读克隆按实例超时 20ms，读任务借此观察停止通知。
pub const READ_OBSERVE_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(20);
/// 写原件按实例超时 200ms（对应 Windows 侧的事件期限，不是整帧总等待）。
pub const WRITE_DEADLINE: std::time::Duration = std::time::Duration::from_millis(200);
/// 写拷贝预算与 Windows 侧同口径（`FIXED_HEADER_LEN + 65535 + 2`）。
pub const WRITE_PAYLOAD_MAX: usize = 65_560;
const _: () = assert!(WRITE_PAYLOAD_MAX == 23 + 65535 + 2);
const _: () = assert!(READ_CHUNK_BYTES == 4096);

/// 读半边释放探针：读任务 Drop 关闭自己的 dup fd 后才真。
pub(crate) struct ReaderRelease {
    released: AtomicBool,
}

impl ReleaseProbe for ReaderRelease {
    fn is_released(&self) -> bool {
        self.released.load(Ordering::Acquire)
    }
}

/// 运行模式串口读半边：`TTYPort` 克隆，实例级 20ms 超时。
pub struct SerialRuntimeReader {
    port: Box<dyn serialport::SerialPort>,
    release: Arc<ReaderRelease>,
}

impl RawReader for SerialRuntimeReader {
    fn read_raw(&mut self, buf: &mut [u8]) -> RawRead {
        if buf.is_empty() {
            return RawRead::Idle;
        }
        match self.port.read(buf) {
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

impl Drop for SerialRuntimeReader {
    fn drop(&mut self) {
        // 停止后读任务 Drop 关闭自己的 dup fd；POSIX 无在途读请求需要终结。
        self.release.released.store(true, Ordering::Release);
    }
}

/// 写半边释放探针：所有者的写句柄随 Drop 关闭（tty 上读写 dup 可并发，无延迟槽）。
pub(crate) struct WriterRelease {
    released: AtomicBool,
}

impl ReleaseProbe for WriterRelease {
    fn is_released(&self) -> bool {
        self.released.load(Ordering::Acquire)
    }
}

/// 运行模式串口写半边：所有者唯一持有；`write` 超时即失败，不存在 Windows 式延迟槽。
pub struct SerialRuntimeWriter {
    port: Box<dyn serialport::SerialPort>,
    release: Arc<WriterRelease>,
    last_write_ok: bool,
}

impl SerialRuntimeWriter {
    /// 写侧释放探针（与读任务探针合取构成串口释放条件）。
    pub fn release_handle(&self) -> ReleaseHandle {
        ReleaseHandle::from_probe(Arc::clone(&self.release) as Arc<dyn ReleaseProbe>)
    }

    /// Linux 无延迟写槽：本方法保持与 Windows 侧同形状的所有者每轮收割入口，空操作。
    pub fn reap_deferred_write(&mut self) {}

    pub fn deferred_slot_empty(&self) -> bool {
        true
    }
}

impl Transport for SerialRuntimeWriter {
    fn read_available(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "串口运行模式写半边不读字节；读取走读任务队列",
        ))
    }

    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.len() > WRITE_PAYLOAD_MAX {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("单次写 {} 字节超过写拷贝预算 {WRITE_PAYLOAD_MAX}", buf.len()),
            ));
        }
        let result = self.port.write(buf);
        self.last_write_ok = result.is_ok();
        result
    }

    /// 运行模式 flush：不调 `tcdrain`。无未完成用户态写、且最近一次 `write` 成功即 Ok。
    fn flush(&mut self) -> io::Result<()> {
        if self.last_write_ok {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "最近一次写未成功返回，不得报告 flush 成功",
            ))
        }
    }
}

impl Drop for SerialRuntimeWriter {
    fn drop(&mut self) {
        self.release.released.store(true, Ordering::Release);
    }
}

/// 运行模式串口打开入口：打开原件（写、200ms）并克隆一份（读、20ms）。
pub fn open(name: &str, baud: u32) -> io::Result<QueuedTransport<SerialRuntimeWriter>> {
    let mut writer_port = serialport::new(name, baud)
        .data_bits(serialport::DataBits::Eight)
        .parity(serialport::Parity::None)
        .stop_bits(serialport::StopBits::One)
        .flow_control(serialport::FlowControl::None)
        .timeout(WRITE_DEADLINE)
        .open()
        .map_err(|error| io::Error::other(error.to_string()))?;
    let mut reader_port = writer_port
        .try_clone()
        .map_err(|error| io::Error::other(error.to_string()))?;
    // 实例级超时：只影响本克隆，不改动写原件的 200ms（设计 4.7 节，serialport 4.10.1 行为依据）。
    reader_port
        .set_timeout(READ_OBSERVE_TIMEOUT)
        .map_err(|error| io::Error::other(error.to_string()))?;
    let reader_release = Arc::new(ReaderRelease {
        released: AtomicBool::new(false),
    });
    let writer_release = Arc::new(WriterRelease {
        released: AtomicBool::new(false),
    });
    let writer = SerialRuntimeWriter {
        port: writer_port,
        release: writer_release,
        last_write_ok: true,
    };
    let reader = SerialRuntimeReader {
        port: reader_port,
        release: reader_release,
    };
    Ok(QueuedTransport::new(writer, reader))
}
