//! 运行模式的生产传输与打开器。
//!
//! TCP：连接后复制一个专用读句柄交给读任务，原句柄只作唯一写者。
//! 串口：运行模式经 `serial_runtime` 打开（Windows 原生重叠读写；Linux 复用 serialport
//! 克隆 + 实例级超时），读半边自有固定缓冲、写半边由所有者唯一持有并收割延迟槽。
//! 注意：串口路径的无 COM 软件门禁（T03-SERIAL-A）通过后准入才放开；COM/VSPD 实测
//! （票 B）与真实硬件之前，不得宣称串口运行模式或混合传输已验收。
//! 单链路 `--serial` 仍走同步 `serialport`（`serial_io.rs`），不受本模块影响。

use std::io;
use std::time::Duration;

use crate::links::driver::Transport;
use crate::links::manager::{ManagedTransport, Opener};
use crate::links::model::{LinkConfig, LinkError, LinkTransport};
use crate::links::read_task::{QueuedTransport, QueueWater, ReleaseHandle, WakeSignal};
use crate::links::serial_runtime::{self, SerialRuntimeWriter};
use crate::links::tcp::{self, TcpTransport};

/// 运行模式传输：TCP 与串口都走「读任务队列 + 所有者唯一写者」的同构形状。
pub enum RuntimeTransport {
    Tcp(QueuedTransport<TcpTransport>),
    Serial(QueuedTransport<SerialRuntimeWriter>),
}

impl Transport for RuntimeTransport {
    fn read_available(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            RuntimeTransport::Tcp(q) => q.read_available(buf),
            RuntimeTransport::Serial(q) => q.read_available(buf),
        }
    }

    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            RuntimeTransport::Tcp(q) => q.write(buf),
            RuntimeTransport::Serial(q) => q.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            RuntimeTransport::Tcp(q) => q.flush(),
            RuntimeTransport::Serial(q) => q.flush(),
        }
    }
}

impl ManagedTransport for RuntimeTransport {
    fn start_reader(&mut self, wake: &WakeSignal) -> io::Result<()> {
        match self {
            RuntimeTransport::Tcp(q) => q.start(wake),
            RuntimeTransport::Serial(q) => q.start(wake),
        }
    }

    /// 串口释放 = 读任务退出 **且** 写侧 IRP 终结、句柄关闭（合取，不得放宽任一条）。
    /// TCP 释放沿用读任务探针（写半边是普通套接字句柄，无延迟槽）。
    fn release_handle(&self) -> ReleaseHandle {
        match self {
            RuntimeTransport::Tcp(q) => q.release_handle(),
            RuntimeTransport::Serial(q) => {
                ReleaseHandle::all_of([q.release_handle(), q.writer().release_handle()])
            }
        }
    }

    fn queue_water(&self) -> QueueWater {
        match self {
            RuntimeTransport::Tcp(q) => q.high_water(),
            RuntimeTransport::Serial(q) => q.high_water(),
        }
    }
}

/// 生产打开：TCP 客户端共用一份连接总超时；串口走 `serial_runtime` 运行模式适配器。
#[derive(Debug, Clone)]
pub struct ProductionOpener {
    pub connect_timeout: Duration,
}

impl Opener<RuntimeTransport> for ProductionOpener {
    fn admit(&self, _config: &LinkConfig) -> Result<(), LinkError> {
        // T03-SERIAL-A 无 COM 门禁通过后，串口配置可以登记；COM/VSPD 实测前不代表混合验收。
        Ok(())
    }

    fn open(&self, config: &LinkConfig) -> io::Result<RuntimeTransport> {
        match config.transport {
            LinkTransport::Serial => {
                let queued = serial_runtime::open(&config.endpoint, config.baud_rate)?;
                Ok(RuntimeTransport::Serial(queued))
            }
            LinkTransport::Tcp => {
                let writer = tcp::connect(&config.endpoint, self.connect_timeout)?;
                let reader = writer.split_reader()?;
                Ok(RuntimeTransport::Tcp(QueuedTransport::new(writer, reader)))
            }
        }
    }
}
