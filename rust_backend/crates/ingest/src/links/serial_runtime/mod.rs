//! 运行模式串口统一打开入口与平台导出。
//!
//! - Windows：原生重叠读写（`windows.rs`）。读半边自有固定 4096；写半边由所有者唯一
//!   持有并回收；两侧 IRP 终结后各自的句柄才关闭，`ReleaseHandle` 是两侧探针的合取。
//! - POSIX（Linux）：复用 serialport 4.10.1 的 `TTYPort` 原生克隆与实例级超时
//!   （`posix.rs`），读克隆 20ms、写原件 200ms；运行模式 `flush` 不调用 `tcdrain`。
//! - 两平台都进入现有 `QueuedTransport`，设备字节仍只由所有者线程上的 `LinkDriver` 写出。
//!
//! 本票（T03-SERIAL-A）不打开真实 COM；Linux 串口路径在本 Windows 工作机上只保证编译形状，
//! 真机证据缺口在报告中单列，不得当作已通过。

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::{
    com_path, open, open_pipe_halves, open_pipe_transport, SerialRuntimeReader,
    SerialRuntimeWriter, READ_INTERVAL_TIMEOUT_MS, READ_OBSERVE_TIMEOUT, READ_OWN_BYTES,
    WRITE_CANCEL_OBSERVE, WRITE_DEADLINE, WRITE_PAYLOAD_MAX,
};
#[cfg(windows)]
pub use windows::testing;

#[cfg(unix)]
mod posix;
#[cfg(unix)]
pub use posix::{
    open, SerialRuntimeReader, SerialRuntimeWriter, READ_OBSERVE_TIMEOUT, WRITE_DEADLINE,
    WRITE_PAYLOAD_MAX,
};
