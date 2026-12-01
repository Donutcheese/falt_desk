//! Windows 运行模式串口原生重叠 I/O 适配器。
//!
//! 设计要点（`docs/superpowers/specs/2026-10-14-t03-runtime-serial-isolation-design.md` 第 4 节，
//! r2 按 `needs_changes` S-A1 收口）：
//! - `CreateFileW(..., FILE_FLAG_OVERLAPPED, share_mode=0)` 一次打开，`DuplicateHandle` 得读句柄；
//!   `CancelIoEx` 的 `hFile` 必须是启动该次重叠操作的句柄，因此读写各持一个句柄。
//! - 读半边自有固定地址 4096；`Idle` 返回不保留调用者切片；完成后拷入**本次** `buf`；
//!   `Drop` 顺序＝取消→确认终结→关句柄/事件→释放自有缓冲（正常与 panic 展开同入口）。
//! - 写半边：拥有拷贝进 `WriteShared`（Arc，独立于 driver 生命周期）。200ms 事件期限、
//!   取消后 50ms 观察；仍未终结的写请求连同句柄、固定地址 `OVERLAPPED`、拥有 `Vec`
//!   进入**退役槽**——普通 writer/transport 析构**绝不**等待，退役槽由释放观察探针持有，
//!   所有者每轮经 `ReleaseProbe::harvest` 零等待收割；只有最后一个 Arc 引用（进程/管理器
//!   最终退出）才执行规格允许的终结等待，并与普通故障路径可区分（两个不同入口）。
//! - 释放探针：`ReleaseHandle` = 读任务探针 ∧ 写侧探针；槽未清空时释放恒为假，
//!   manager 既有关闭/重开规则因此禁止 `disconnected`/重开/追加读任务。
//! - 打开时一次写定 DCB 与 `COMMTIMEOUTS`（`ReadIntervalTimeout=16ms`，两个读总超时与
//!   两个写字段均 0）；运行中不改；`fAbortOnError=FALSE`。
//! - flush＝驱动写完成/接受（IRP 终结且退役槽空），非 UART 排空；运行模式不调
//!   `FlushFileBuffers`/`PurgeComm`；存在未终结写时不得报成功。
//! - 通信错误：取出完成字节数后检查 `ClearCommError` 的 `lpErrors`；Data 先交付、
//!   下一轮 Failed 且不再提交读；`n=0` 有错误直接 Failed；探针自身失败作为真实错误上报。
//! - 状态机对 `Box<dyn IoOps + Send>` 编程：真实层用 Win32 句柄；`testing` 假层用同一
//!   生产类型（`SerialRuntimeWriter`/`ReadMachine`）确定性复现延迟取消与完成竞争，
//!   假层不是 COM 证据。

use std::cell::Cell;
use std::ffi::OsStr;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use windows_sys::Win32::Devices::Communication::{
    ClearCommError, GetCommState, SetCommState, SetCommTimeouts, COMMTIMEOUTS, DCB, NOPARITY,
    ONESTOPBIT,
};
use windows_sys::Win32::Foundation::{
    CloseHandle, DuplicateHandle, GetLastError, HANDLE, INVALID_HANDLE_VALUE, ERROR_IO_PENDING,
    ERROR_NOT_FOUND, GENERIC_READ, GENERIC_WRITE, WAIT_OBJECT_0,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_FLAG_OVERLAPPED, OPEN_EXISTING,
};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

use crate::links::driver::Transport;
use crate::links::read_task::{
    QueuedTransport, RawRead, RawReader, ReleaseHandle, ReleaseProbe, READ_CHUNK_BYTES,
};

/// 读半边自有 I/O 缓冲：`ReadFile` 在途期间内核只引用这块固定地址的内存。
pub const READ_OWN_BYTES: usize = READ_CHUNK_BYTES;
/// 短读策略（R5）：首字节后 16ms 无后续字节即由驱动完成读 IRP；没有首字节时 IRP 保持挂起。
pub const READ_INTERVAL_TIMEOUT_MS: u32 = 16;
/// `Idle` 路径的事件观察时长；超时**不**取消、**不**视为完成。
pub const READ_OBSERVE_TIMEOUT: Duration = Duration::from_millis(20);
/// 单次 `write` 提交后的事件期限；超时后取消并再观察。
pub const WRITE_DEADLINE: Duration = Duration::from_millis(200);
/// 取消后观察终结的预算；仍未终结进退役槽。
pub const WRITE_CANCEL_OBSERVE: Duration = Duration::from_millis(50);
/// 退出路径等待 IRP 终结用（`WaitForSingleObject` 的 INFINITE）。
const INFINITE_WAIT: Duration = Duration::from_millis(u64::MAX / 2);
/// 写方向拥有的拷贝预算（规格 8.1）：组帧上限 `FIXED_HEADER_LEN + 65535 + 2`。
pub const WRITE_PAYLOAD_MAX: usize = 65_560;
const _: () = assert!(READ_INTERVAL_TIMEOUT_MS > 0 && READ_INTERVAL_TIMEOUT_MS < 1000);
const _: () = assert!(WRITE_PAYLOAD_MAX == 23 + 65535 + 2);
const _: () = assert!(READ_OWN_BYTES == 4096);

fn last_error() -> io::Error {
    io::Error::from_raw_os_error(unsafe { GetLastError() } as i32)
}

fn to_wait_ms(timeout: Duration) -> u32 {
    const INFINITE: u32 = 0xFFFF_FFFF;
    if timeout >= INFINITE_WAIT {
        INFINITE
    } else {
        timeout.as_millis().try_into().unwrap_or(INFINITE - 1)
    }
}

fn encode_wide(path: &str) -> Vec<u16> {
    OsStr::new(path).encode_wide().chain(std::iter::once(0)).collect()
}

/// 串口路径规范：`COMx` 补 `\\.\` 前缀；已带前缀的原样使用。
pub fn com_path(name: &str) -> String {
    let trimmed = name.trim();
    let bare = trimmed.strip_prefix(r"\\.\").unwrap_or(trimmed);
    format!(r"\\.\{bare}")
}

// ---------- 系统调用抽象（真实实现 + 确定性假实现，供无 COM 门禁） ----------

pub(crate) enum SubmitRead {
    Completed(usize),
    Pending,
    Failed(io::Error),
}

pub(crate) enum SubmitWrite {
    Completed(usize),
    Pending,
    Failed(io::Error),
}

pub(crate) enum TakeCompleted {
    Ok(usize),
    /// IRP 已终结（含 `ERROR_OPERATION_ABORTED`）。终结后 `OVERLAPPED`/缓冲可释放。
    Err(io::Error),
}

pub(crate) enum CancelOutcome {
    Issued,
    /// 没有可取消的在途请求（已完成或从未挂起）；不是释放结构的许可，须立刻取结果判定。
    NotFound,
    /// 取消调用自身失败（非 `ERROR_NOT_FOUND`）。保守按「已请求取消」等待终结。
    Failed(io::Error),
}

pub(crate) enum CommProbe {
    /// 非通信设备（命名管道/假层），不适用。
    NotSupported,
    /// `lpErrors` 位掩码，0 表示无错误。
    Bits(u32),
    /// `ClearCommError` 自身失败：真实错误，禁止无声忽略。
    Err(io::Error),
}

pub(crate) trait IoOps: Send {
    fn submit_read(&mut self, buf: &mut [u8]) -> SubmitRead;
    fn submit_write(&mut self, data: &[u8]) -> SubmitWrite;
    fn wait_completed(&mut self, timeout: Duration) -> bool;
    fn take_completed(&mut self) -> TakeCompleted;
    fn cancel(&mut self) -> CancelOutcome;
    fn comm_errors(&mut self) -> CommProbe;
    /// 关闭本方向的句柄与事件。只允许在 IRP 确认终结后调用；幂等。
    fn close_io(&mut self);
}

pub(crate) struct ComIoOps {
    handle: HANDLE,
    event: HANDLE,
    ov: Box<OVERLAPPED>,
    is_com: bool,
    closed: bool,
}

impl ComIoOps {
    fn new(handle: HANDLE, event: HANDLE, is_com: bool) -> Self {
        let mut ov = Box::new(unsafe { std::mem::zeroed::<OVERLAPPED>() });
        ov.hEvent = event;
        Self {
            handle,
            event,
            ov,
            is_com,
            closed: false,
        }
    }
}

// 所有权规则：句柄/事件/OVERLAPPED 成对创建、单方向独占使用；读半边整体移动给读任务线程
// 一次、写半边整体留在所有者线程（经 `Mutex<WriteCell>` 串行），之后不跨线程共享。
// union 内的原始指针使自动 `Send` 失效，这里按上述单所有权补上。
unsafe impl Send for ComIoOps {}

impl IoOps for ComIoOps {
    fn submit_read(&mut self, buf: &mut [u8]) -> SubmitRead {
        let mut read = 0u32;
        let requested = u32::try_from(buf.len()).unwrap_or(u32::MAX);
        let ok = unsafe {
            ReadFile(self.handle, buf.as_mut_ptr(), requested, &mut read, &mut *self.ov)
        };
        if ok != 0 {
            return SubmitRead::Completed(read as usize);
        }
        let code = unsafe { GetLastError() };
        if code == ERROR_IO_PENDING {
            return SubmitRead::Pending;
        }
        SubmitRead::Failed(io::Error::from_raw_os_error(code as i32))
    }

    fn submit_write(&mut self, data: &[u8]) -> SubmitWrite {
        let mut written = 0u32;
        let requested = u32::try_from(data.len()).unwrap_or(u32::MAX);
        let ok = unsafe {
            WriteFile(self.handle, data.as_ptr(), requested, &mut written, &mut *self.ov)
        };
        if ok != 0 {
            return SubmitWrite::Completed(written as usize);
        }
        let code = unsafe { GetLastError() };
        if code == ERROR_IO_PENDING {
            return SubmitWrite::Pending;
        }
        SubmitWrite::Failed(io::Error::from_raw_os_error(code as i32))
    }

    fn wait_completed(&mut self, timeout: Duration) -> bool {
        unsafe { WaitForSingleObject(self.event, to_wait_ms(timeout)) == WAIT_OBJECT_0 }
    }

    fn take_completed(&mut self) -> TakeCompleted {
        let mut bytes = 0u32;
        let ok = unsafe { GetOverlappedResult(self.handle, &*self.ov, &mut bytes, 0) };
        if ok != 0 {
            return TakeCompleted::Ok(bytes as usize);
        }
        TakeCompleted::Err(last_error())
    }

    fn cancel(&mut self) -> CancelOutcome {
        if unsafe { CancelIoEx(self.handle, &*self.ov) } != 0 {
            return CancelOutcome::Issued;
        }
        let code = unsafe { GetLastError() };
        if code == ERROR_NOT_FOUND {
            return CancelOutcome::NotFound;
        }
        CancelOutcome::Failed(io::Error::from_raw_os_error(code as i32))
    }

    fn comm_errors(&mut self) -> CommProbe {
        if !self.is_com {
            return CommProbe::NotSupported;
        }
        let mut errors = 0u32;
        let ok = unsafe { ClearCommError(self.handle, &mut errors, std::ptr::null_mut()) };
        if ok != 0 {
            return CommProbe::Bits(errors);
        }
        CommProbe::Err(last_error())
    }

    fn close_io(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        unsafe {
            CloseHandle(self.event);
            CloseHandle(self.handle);
        }
    }
}

impl Drop for ComIoOps {
    fn drop(&mut self) {
        // 正常路径已由状态机在 IRP 终结后 `close_io`；这里只兜底「从未提交过任何请求」
        // 的打开失败路径，不会在有在途 I/O 时提前关句柄。
        self.close_io();
    }
}

// ---------- 读状态机 ----------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ReadPhase {
    Idle,
    Submitted,
    Delivering { len: usize, offset: usize },
    Terminated,
}

/// 读半边状态机；`ops` 为真实 Win32 句柄或测试假层。
pub struct ReadMachine {
    ops: Box<dyn IoOps + Send>,
    own: Box<[u8; READ_OWN_BYTES]>,
    phase: ReadPhase,
    comm_error: Option<u32>,
    terminal: Option<(io::ErrorKind, String)>,
    finalized: bool,
}

/// 运行模式串口读半边类型（生产别名；假层测试构造同一形状）。
pub type SerialRuntimeReader = ReadMachine;

impl ReadMachine {
    pub(crate) fn new(ops: Box<dyn IoOps + Send>) -> Self {
        Self {
            ops,
            own: Box::new([0u8; READ_OWN_BYTES]),
            phase: ReadPhase::Idle,
            comm_error: None,
            terminal: None,
            finalized: false,
        }
    }

    fn fail(&mut self, kind: io::ErrorKind, message: String) -> RawRead {
        self.phase = ReadPhase::Terminated;
        self.terminal = Some((kind, message.clone()));
        RawRead::Failed(io::Error::new(kind, message))
    }

    /// 完成后的统一处理：先检查通信错误，再交付。
    fn after_completed(&mut self, n: usize, caller: &mut [u8]) -> RawRead {
        match self.ops.comm_errors() {
            CommProbe::Err(error) => {
                return self.fail(
                    error.kind(),
                    format!("串口 ClearCommError 探针失败：{error}"),
                )
            }
            CommProbe::Bits(bits) if bits != 0 => self.comm_error = Some(bits),
            CommProbe::Bits(_) | CommProbe::NotSupported => {}
        }
        if n == 0 {
            if let Some(bits) = self.comm_error {
                return self.comm_failed(bits);
            }
            self.phase = ReadPhase::Idle;
            return RawRead::Idle;
        }
        self.phase = ReadPhase::Delivering { len: n, offset: 0 };
        self.deliver(caller)
    }

    fn comm_failed(&mut self, bits: u32) -> RawRead {
        self.fail(
            io::ErrorKind::Other,
            format!("串口通信错误 lpErrors=0x{bits:08X}"),
        )
    }

    /// 把自有缓冲中已完成的剩余拷进**本次**调用的 `buf`；交付完才回 `Idle`。
    fn deliver(&mut self, caller: &mut [u8]) -> RawRead {
        let (len, offset) = match self.phase {
            ReadPhase::Delivering { len, offset } => (len, offset),
            _ => return RawRead::Idle,
        };
        if caller.is_empty() {
            // 空 buf 不丢数据：完成的字节留在自有缓冲，等待下次调用取走。
            return RawRead::Idle;
        }
        let n = (len - offset).min(caller.len());
        caller[..n].copy_from_slice(&self.own[offset..offset + n]);
        let next = offset + n;
        if next >= len {
            self.phase = ReadPhase::Idle;
        } else {
            self.phase = ReadPhase::Delivering { len, offset: next };
        }
        RawRead::Data(n)
    }

    /// 退出钩子：先取消并确认读 IRP 终结，再释放自有资源。panic 展开时 `Drop` 走同一入口，
    /// 且不得二次 panic。
    pub(crate) fn finalize(&mut self) {
        if self.finalized {
            return;
        }
        self.finalized = true;
        if self.phase == ReadPhase::Submitted {
            // CancelIoEx 只发出取消；无论 Issued / Failed / NotFound，都必须等待并取出
            // 终结结果后，才能释放 OVERLAPPED、事件与自有缓冲。读线程退出路径允许此等待。
            let _ = self.ops.cancel();
            while !self.ops.wait_completed(INFINITE_WAIT) {}
            let _ = self.ops.take_completed();
        }
        self.phase = ReadPhase::Terminated;
        self.ops.close_io();
    }
}

impl RawReader for ReadMachine {
    fn read_raw(&mut self, caller: &mut [u8]) -> RawRead {
        if let Some((kind, message)) = &self.terminal {
            return RawRead::Failed(io::Error::new(*kind, message.clone()));
        }
        loop {
            match self.phase {
                ReadPhase::Terminated => {
                    return RawRead::Failed(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "串口读半边已终结",
                    ))
                }
                ReadPhase::Delivering { .. } => {
                    // 剩余交付：空 buf 时数据保留在自有缓冲并返回 Idle，不丢字节。
                    return self.deliver(caller);
                }
                ReadPhase::Idle => {
                    if let Some(bits) = self.comm_error {
                        // 上一轮记有通信错误：不再提交新 ReadFile，直接 Failed（FIFO 由队列保证）。
                        return self.comm_failed(bits);
                    }
                    match self.ops.submit_read(&mut self.own[..]) {
                        SubmitRead::Completed(n) => return self.after_completed(n, caller),
                        SubmitRead::Pending => self.phase = ReadPhase::Submitted,
                        SubmitRead::Failed(error) => {
                            return self.fail(
                                error.kind(),
                                format!("串口 ReadFile 提交失败：{error}"),
                            )
                        }
                    }
                }
                ReadPhase::Submitted => {
                    if !self.ops.wait_completed(READ_OBSERVE_TIMEOUT) {
                        // 超时不是完成：保持 Submitted，不取消、不改自有缓冲、不留调用者 buf。
                        return RawRead::Idle;
                    }
                    return match self.ops.take_completed() {
                        TakeCompleted::Ok(n) => self.after_completed(n, caller),
                        TakeCompleted::Err(error) => {
                            self.fail(error.kind(), format!("串口读完成失败：{error}"))
                        }
                    };
                }
            }
        }
    }
}

impl Drop for ReadMachine {
    fn drop(&mut self) {
        self.finalize();
    }
}

// ---------- 写半边：Arc 拥有的退役槽 + 所有者唯一收割（S-A1 收口） ----------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum WritePhase {
    Idle,
    /// 取消已发出但 IRP 未终结：写请求连同句柄/`OVERLAPPED`/拥有 `Vec` 留在 `WriteCell`，
    /// 生命周期独立于 driver；此期间禁止第二次写与 flush 成功。
    Deferred,
    /// 已终结并关闭方向资源。
    Closed,
}

struct WriteCell {
    ops: Option<Box<dyn IoOps + Send>>,
    /// 拥有的写拷贝：`WriteFile` 只引用这块内存；进退役槽期间地址保持稳定。
    owned: Vec<u8>,
    phase: WritePhase,
    cancel_issued: bool,
}

/// 写侧共享状态：探针与 writer 各持一份引用。退役槽随探针活到被收割，
/// 与 driver/transport 的生命周期无关。
pub(crate) struct WriteShared {
    cell: Mutex<WriteCell>,
    released: AtomicBool,
}

impl ReleaseProbe for WriteShared {
    fn is_released(&self) -> bool {
        self.released.load(Ordering::Acquire)
    }

    /// 所有者回合的零等待收割（经 `ReleaseHandle::harvest_all` 调用）。
    fn harvest(&self) {
        self.harvest_once();
    }
}

fn lock_poison_safe(cell: &Mutex<WriteCell>) -> MutexGuard<'_, WriteCell> {
    // 只有所有者线程触碰写半边；假层 panic 不应把互斥锁毒化后续收割路径。
    cell.lock().unwrap_or_else(|err| err.into_inner())
}

impl WriteShared {
    fn new(ops: Box<dyn IoOps + Send>) -> Self {
        Self {
            cell: Mutex::new(WriteCell {
                ops: Some(ops),
                owned: Vec::with_capacity(READ_OWN_BYTES),
                phase: WritePhase::Idle,
                cancel_issued: false,
            }),
            released: AtomicBool::new(false),
        }
    }

    fn deferred_slot_empty(&self) -> bool {
        lock_poison_safe(&self.cell).phase != WritePhase::Deferred
    }

    /// 零等待收割一个退役槽：事件有信号才取终结结果，然后关方向资源并翻释放探针。
    fn harvest_once(&self) {
        let mut guard = lock_poison_safe(&self.cell);
        let WriteCell {
            ops: slot,
            owned,
            phase,
            cancel_issued,
        } = &mut *guard;
        if *phase != WritePhase::Deferred {
            return;
        }
        let Some(ops) = slot.as_mut() else { return };
        if !ops.wait_completed(Duration::ZERO) {
            return;
        }
        let _ = ops.take_completed();
        ops.close_io();
        *slot = None;
        owned.clear();
        *phase = WritePhase::Idle;
        *cancel_issued = false;
        drop(guard);
        self.released.store(true, Ordering::Release);
    }

    /// writer 析构入口（正常故障/close 丢弃 driver 走这里）：有未终结写时**不等待**，
    /// 把句柄/`OVERLAPPED`/拥有 `Vec` 原样留在本共享结构里，由探针持有、回合收割。
    fn finalize_from_writer_drop(&self) {
        let mut guard = lock_poison_safe(&self.cell);
        let WriteCell {
            ops,
            owned,
            phase,
            cancel_issued: _,
        } = &mut *guard;
        match *phase {
            WritePhase::Idle => {
                if let Some(ops) = ops.as_mut() {
                    ops.close_io();
                }
                *ops = None;
                owned.clear();
                *phase = WritePhase::Closed;
                drop(guard);
                self.released.store(true, Ordering::Release);
            }
            WritePhase::Deferred | WritePhase::Closed => {
                // Deferred：退役槽继续持有资源；Closed：无事可做。
            }
        }
    }
}

impl Drop for WriteShared {
    fn drop(&mut self) {
        // 最后一个引用——只有进程/管理器最终退出清理会走到这里（普通 writer 析构不是）。
        // 这条路径按规格允许等待 IRP 终结后才释放；仍禁止在内核引用期间销毁缓冲。
        let mut guard = lock_poison_safe(&self.cell);
        let WriteCell {
            ops,
            owned,
            phase,
            cancel_issued,
        } = &mut *guard;
        if *phase == WritePhase::Deferred {
            if let Some(ops) = ops.as_mut() {
                if !*cancel_issued {
                    let _ = ops.cancel();
                }
                while !ops.wait_completed(INFINITE_WAIT) {}
                let _ = ops.take_completed();
                ops.close_io();
            }
            *ops = None;
            owned.clear();
            *phase = WritePhase::Closed;
            drop(guard);
            self.released.store(true, Ordering::Release);
        }
    }
}

/// 写半边状态机（生产者与假层共用）。
pub(crate) struct WriteMachine {
    shared: Arc<WriteShared>,
    /// 捕获所有者线程身份：写与收割只允许所有者线程，跨线程回收直接拒绝。
    owner: Cell<Option<ThreadId>>,
}

impl WriteMachine {
    pub(crate) fn new(ops: Box<dyn IoOps + Send>) -> Self {
        Self {
            shared: Arc::new(WriteShared::new(ops)),
            owner: Cell::new(None),
        }
    }

    fn bind_owner(&self) {
        let current = std::thread::current().id();
        match self.owner.get() {
            Some(id) => assert_eq!(
                id, current,
                "串口写半边只允许所有者线程写与收割"
            ),
            None => self.owner.set(Some(current)),
        }
    }

    fn timeout_error() -> io::Error {
        io::Error::new(
            io::ErrorKind::TimedOut,
            "写 IRP 在 200ms 事件期限后取消仍未终结，已进退役槽；本次写不得报告成功",
        )
    }

    pub(crate) fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.bind_owner();
        // 快速相位检查：退役槽占用与已释放都不接受新的写请求。
        if !self.shared.deferred_slot_empty() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "退役写槽未终结，禁止提交第二次写",
            ));
        }
        if data.len() > WRITE_PAYLOAD_MAX {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("单次写 {} 字节超过写拷贝预算 {WRITE_PAYLOAD_MAX}", data.len()),
            ));
        }
        let guard = lock_poison_safe(&self.shared.cell);
        if matches!(guard.phase, WritePhase::Closed) {
            drop(guard);
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "串口写半边已释放"));
        }
        let mut guard = guard;
        // 拆分字段借用：ops 的可变借用与 owned/phase/cancel_issued 的借用互不冲突。
        let WriteCell {
            ops,
            owned,
            phase,
            cancel_issued,
        } = &mut *guard;
        // 提交前拷贝；内核从此刻起只引用 owned。
        owned.clear();
        owned.extend_from_slice(data);
        *cancel_issued = false;
        let submitted_at = Instant::now();
        let Some(ops) = ops.as_mut() else {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "串口写半边已释放"));
        };
        match ops.submit_write(owned) {
            SubmitWrite::Completed(n) => Ok(n),
            SubmitWrite::Failed(error) => Err(error),
            SubmitWrite::Pending => {
                let deadline = submitted_at + WRITE_DEADLINE;
                // 观察期 1：直到 200ms 期限。
                while let Some(remaining) =
                    deadline.checked_duration_since(Instant::now())
                {
                    if ops.wait_completed(remaining) {
                        return match ops.take_completed() {
                            TakeCompleted::Ok(n) => Ok(n),
                            TakeCompleted::Err(error) => Err(error),
                        };
                    }
                }
                // 期限到：取消这一次请求。
                match ops.cancel() {
                    CancelOutcome::NotFound => {
                        // 没有可取消的在途请求：立刻取结果按已完成处理（P5）。
                        return match ops.take_completed() {
                            TakeCompleted::Ok(n) => Ok(n),
                            TakeCompleted::Err(error) => Err(error),
                        };
                    }
                    CancelOutcome::Issued => {
                        *cancel_issued = true;
                    }
                    CancelOutcome::Failed(error) => {
                        *cancel_issued = true;
                        // 取消调用失败：保守继续观察终结，并在退役说明里带上原始错误。
                        if ops.wait_completed(WRITE_CANCEL_OBSERVE) {
                            return match ops.take_completed() {
                                TakeCompleted::Ok(n) => Ok(n),
                                TakeCompleted::Err(taken) => Err(taken),
                            };
                        }
                        *phase = WritePhase::Deferred;
                        return Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            format!(
                                "写 IRP 在 200ms 事件期限与取消观察后仍未终结，已进退役槽；取消调用自身失败：{error}"
                            ),
                        ));
                    }
                }
                // 观察期 2：取消后至多 50ms。
                if ops.wait_completed(WRITE_CANCEL_OBSERVE) {
                    // 取消与完成竞争：正常完成也在这里终结，只处理一次。
                    return match ops.take_completed() {
                        TakeCompleted::Ok(n) => Ok(n),
                        TakeCompleted::Err(error) => Err(error),
                    };
                }
                // 仍未终结：拥有资源进退役槽；不置释放、不报写成功。
                *phase = WritePhase::Deferred;
                Err(Self::timeout_error())
            }
        }
    }

    /// flush = 驱动写完成/接受：无在途写、退役槽为空才 Ok。
    pub(crate) fn flush(&mut self) -> io::Result<()> {
        self.bind_owner();
        let cell = lock_poison_safe(&self.shared.cell);
        match cell.phase {
            WritePhase::Idle => Ok(()),
            WritePhase::Deferred => Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "退役写槽未终结，不得报告 flush 成功",
            )),
            WritePhase::Closed => {
                Err(io::Error::new(io::ErrorKind::BrokenPipe, "串口写半边已释放"))
            }
        }
    }

    /// 所有者显式零等待收割（与探针 `harvest` 同一入口；生产 manager 经释放观察调用）。
    pub(crate) fn reap_deferred_write(&mut self) {
        self.bind_owner();
        self.shared.harvest_once();
    }

    pub(crate) fn deferred_slot_empty(&self) -> bool {
        self.shared.deferred_slot_empty()
    }

    pub(crate) fn release_handle(&self) -> ReleaseHandle {
        ReleaseHandle::from_probe(Arc::clone(&self.shared) as Arc<dyn ReleaseProbe>)
    }
}

impl Drop for WriteMachine {
    fn drop(&mut self) {
        // 普通析构入口：绝不进入无界等待（S-A1）。未终结的写随 Arc 留在退役槽，
        // 由释放探针持有、所有者回合收割。
        self.shared.finalize_from_writer_drop();
    }
}

// ---------- 对外类型 ----------

/// 运行模式串口写半边：所有者唯一持有，实现 [`Transport`] 的写与 flush。
pub struct SerialRuntimeWriter {
    machine: WriteMachine,
}

impl SerialRuntimeWriter {
    /// 写侧释放探针（与读任务探针合取构成串口释放条件）。
    pub fn release_handle(&self) -> ReleaseHandle {
        self.machine.release_handle()
    }

    /// 所有者零等待收割退役写槽（诊断/测试入口；生产路径由 manager 经探针回合收割）。
    pub fn reap_deferred_write(&mut self) {
        self.machine.reap_deferred_write();
    }

    /// 退役槽是否已空（诊断/测试用，不改变释放条件）。
    pub fn deferred_slot_empty(&self) -> bool {
        self.machine.deferred_slot_empty()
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
        self.machine.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.machine.flush()
    }
}

// ---------- 打开 ----------

fn create_overlapped(path: &str) -> io::Result<HANDLE> {
    let wide = encode_wide(path);
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            0, // share_mode = 0：独占
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_OVERLAPPED,
            0,
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        Err(last_error())
    } else {
        Ok(handle)
    }
}

fn create_event() -> io::Result<HANDLE> {
    // 自动重置事件：完成一次交付一次，等待方取结果后事件自动复位。
    let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
    if event == 0 {
        Err(last_error())
    } else {
        Ok(event)
    }
}

fn duplicate_read_handle(raw: HANDLE) -> io::Result<HANDLE> {
    let mut duplicated: HANDLE = 0;
    // 两个进程句柄都取「当前进程」伪句柄 -1。
    let ok = unsafe {
        DuplicateHandle(-1_isize, raw, -1_isize, &mut duplicated, GENERIC_READ, 0, 0)
    };
    if ok != 0 {
        Ok(duplicated)
    } else {
        Err(last_error())
    }
}

/// 打开后一次性配置 DCB 与 COMMTIMEOUTS；运行中不得再改。
fn configure_com(handle: HANDLE, baud: u32) -> io::Result<()> {
    let mut dcb: DCB = unsafe { std::mem::zeroed() };
    dcb.DCBlength = std::mem::size_of::<DCB>() as u32;
    if unsafe { GetCommState(handle, &mut dcb) } == 0 {
        return Err(last_error());
    }
    dcb.BaudRate = baud;
    dcb.ByteSize = 8;
    dcb.Parity = NOPARITY;
    dcb.StopBits = ONESTOPBIT;
    // 位域直接操作（windows-sys 0.52 无访问器；位定义同 winbase.h，serialport 后端同法）：
    // 只保留 fBinary（bit0），其余全清——无奇偶校验开关、无 CTS/DSR/XON-XOFF 流控、
    // DtrControl=RtsControl=Disable、fAbortOnError=FALSE（bit14=0）。
    dcb._bitfield = 1;
    if unsafe { SetCommState(handle, &dcb) } == 0 {
        return Err(last_error());
    }
    let timeouts = COMMTIMEOUTS {
        ReadIntervalTimeout: READ_INTERVAL_TIMEOUT_MS,
        ReadTotalTimeoutMultiplier: 0,
        ReadTotalTimeoutConstant: 0,
        WriteTotalTimeoutMultiplier: 0,
        WriteTotalTimeoutConstant: 0,
    };
    if unsafe { SetCommTimeouts(handle, &timeouts) } == 0 {
        return Err(last_error());
    }
    Ok(())
}

/// 组装读写两侧并包进有界读队列。`is_com=false` 时跳过 DCB/`COMMTIMEOUTS`
/// （命名管道不认这些调用），其余状态机完全相同。失败按创建逆序回收句柄/事件。
fn assemble(
    raw: HANDLE,
    read_handle: HANDLE,
    is_com: bool,
) -> io::Result<QueuedTransport<SerialRuntimeWriter>> {
    let write_event = match create_event() {
        Ok(event) => event,
        Err(error) => {
            unsafe {
                CloseHandle(read_handle);
                CloseHandle(raw);
            }
            return Err(error);
        }
    };
    let read_event = match create_event() {
        Ok(event) => event,
        Err(error) => {
            unsafe {
                CloseHandle(write_event);
                CloseHandle(read_handle);
                CloseHandle(raw);
            }
            return Err(error);
        }
    };
    let writer = SerialRuntimeWriter {
        machine: WriteMachine::new(Box::new(ComIoOps::new(raw, write_event, is_com))),
    };
    let reader = ReadMachine::new(Box::new(ComIoOps::new(read_handle, read_event, is_com)));
    Ok(QueuedTransport::new(writer, reader))
}

fn open_device(path: &str, baud: u32, is_com: bool) -> io::Result<QueuedTransport<SerialRuntimeWriter>> {
    let raw = create_overlapped(path)?;
    let read_handle = match duplicate_read_handle(raw) {
        Ok(handle) => handle,
        Err(error) => {
            // 未开始任何 IRP 的迟到打开资源直接关闭即可。
            unsafe { CloseHandle(raw) };
            return Err(error);
        }
    };
    if is_com {
        if let Err(error) = configure_com(raw, baud) {
            unsafe {
                CloseHandle(read_handle);
                CloseHandle(raw);
            }
            return Err(error);
        }
    }
    // assemble 的失败分支已按逆序回收其余资源，这里不再重复关闭。
    assemble(raw, read_handle, is_com)
}

/// 运行模式串口打开入口。返回的传输：读半边交给读任务，写半边由所有者唯一持有。
///
/// 本票（T03-SERIAL-A）不打开真实 COM；真实行为由票 B 的 VSPD 证据验证。
pub fn open(name: &str, baud: u32) -> io::Result<QueuedTransport<SerialRuntimeWriter>> {
    open_device(&com_path(name), baud, true)
}

/// 无 COM 门禁的原生命名管道载体（测试专用，不是 COM 证据）。
///
/// 背景（随报告呈审）：本工具链 `std` 无 `os::windows::named_pipe` 模块，
/// `CreateNamedPipeW` 只在 windows-sys 的 `Win32_System_Pipes` feature 下导出——超出本票
/// 允许的 feature 集合，按计划「缺 feature 先报告，不自行扩大依赖」不新增该 feature。
/// 客户端打开路径 `CreateFileW(..., FILE_FLAG_OVERLAPPED)` 在允许集合内，与 COM 生产路径
/// 同形（同一 `open_device`、同一 `DuplicateHandle` 读句柄、同一状态机）；管道实例由受控
/// py312 子进程创建（审核 r1 裁定接受）。命名管道只证明在途 I/O、取消与内存回收；
/// 不证明 COM 独占打开、DCB 与 `COMMTIMEOUTS` 短尾完成（票 B VSPD 实测覆盖）。
pub fn open_pipe_transport(pipe_path: &str) -> io::Result<QueuedTransport<SerialRuntimeWriter>> {
    open_device(pipe_path, 0, false)
}

/// 测试用：拆开的读写两半（同一打开路径与同一状态机），便于直接驱动 `read_raw`。
pub fn open_pipe_halves(pipe_path: &str) -> io::Result<(SerialRuntimeReader, SerialRuntimeWriter)> {
    let raw = create_overlapped(pipe_path)?;
    let read_handle = match duplicate_read_handle(raw) {
        Ok(handle) => handle,
        Err(error) => {
            unsafe { CloseHandle(raw) };
            return Err(error);
        }
    };
    let write_event = match create_event() {
        Ok(event) => event,
        Err(error) => {
            unsafe {
                CloseHandle(read_handle);
                CloseHandle(raw);
            }
            return Err(error);
        }
    };
    let reader = match create_event() {
        Ok(read_event) => ReadMachine::new(Box::new(ComIoOps::new(read_handle, read_event, false))),
        Err(error) => {
            unsafe {
                CloseHandle(write_event);
                CloseHandle(read_handle);
                CloseHandle(raw);
            }
            return Err(error);
        }
    };
    let writer = SerialRuntimeWriter {
        machine: WriteMachine::new(Box::new(ComIoOps::new(raw, write_event, false))),
    };
    Ok((reader, writer))
}

// ---------- 确定性假系统调用层（无 COM 门禁，非 COM 证据） ----------

pub mod testing {
    //! 确定性假系统调用层：用**生产同一类型**（`SerialRuntimeWriter`/`ReadMachine`/
    //! `QueuedTransport`）覆盖延迟取消与完成竞争等难以稳定复现的窗口（P3/P4/P5/P6、
    //! 通信错误、释放顺序、S-A1 退役槽），并可直接构造 `RuntimeTransport::Serial`
    //! 让真实 `LinkManager::turn` 走确定路径。假层不是 COM 证据。

    use super::*;

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum CancelEffect {
        /// 取消后 IRP 以 `ERROR_OPERATION_ABORTED` 终结。
        Aborts,
        /// 取消与完成竞争：取消后 IRP 以正常完成 `n` 字节终结。
        CompletesWithData(usize),
        /// `CancelIoEx` 返回 FALSE 且 `GetLastError() == ERROR_NOT_FOUND`。
        NotFound,
        /// 取消已发出但迟迟不终结（触发退役槽），由测试稍后手动放行。
        Stuck,
        /// `CancelIoEx` 自身失败（非 NOT_FOUND），状态机按「已请求取消」等待终结。
        Failed,
    }

    #[derive(Clone, Copy, Debug)]
    pub struct FakeConfig {
        /// 是否支持 `ClearCommError`（false → `NotSupported`，模拟命名管道）。
        pub com: bool,
        /// 每次完成的 `lpErrors` 位掩码。
        pub comm_bits: u32,
        /// `ClearCommError` 自身失败。
        pub clear_comm_fails: bool,
        /// 写提交即同步完成的字节数（None → 挂起等放行）。
        pub write_immediate: Option<usize>,
        pub read_cancel: CancelEffect,
        pub write_cancel: CancelEffect,
    }

    impl Default for FakeConfig {
        fn default() -> Self {
            Self {
                com: true,
                comm_bits: 0,
                clear_comm_fails: false,
                write_immediate: None,
                read_cancel: CancelEffect::Aborts,
                write_cancel: CancelEffect::Aborts,
            }
        }
    }

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    enum Staged {
        Completed(usize),
        Aborted,
    }

    struct PtrBuf(*mut u8);

    // 测试专用假层：指针只在「提交→终结/取消」窗口内使用；机器在 finalize 确认终结
    // 之后才释放自有缓冲，任何一次写入都发生在此之前。
    unsafe impl Send for PtrBuf {}
    unsafe impl Sync for PtrBuf {}

    #[derive(Default)]
    struct Inner {
        read_inflight: bool,
        read_staged: Option<Staged>,
        read_queued: Vec<u8>,
        /// 在途读引用的自有缓冲（模拟内核引用）。
        pending_buf: Option<PtrBuf>,
        /// 假「内核」正在引用的写缓冲长度；终结后清零。测试观察它是否早于终结被释放。
        write_inflight: usize,
        write_staged: Option<Staged>,
        log: Vec<String>,
    }

    /// 假设备：测试线程通过它推送数据、放行完成并观察事件序列。
    pub struct FakeCore {
        config: FakeConfig,
        inner: std::sync::Mutex<Inner>,
        cv: std::sync::Condvar,
    }

    impl FakeCore {
        pub fn new(config: FakeConfig) -> Arc<Self> {
            Arc::new(Self {
                config,
                inner: std::sync::Mutex::new(Inner::default()),
                cv: std::sync::Condvar::new(),
            })
        }

        pub fn log(&self) -> Vec<String> {
            self.inner.lock().unwrap().log.clone()
        }

        /// 模拟对端送来的字节：有在途读则把数据写进它引用的自有缓冲并完成该读，
        /// 否则排队等下次提交。
        pub fn push_read(&self, data: &[u8]) {
            let mut inner = self.inner.lock().unwrap();
            if inner.read_inflight && inner.read_staged.is_none() {
                let n = data.len().min(READ_OWN_BYTES);
                if let Some(PtrBuf(ptr)) = inner.pending_buf {
                    if !ptr.is_null() && n > 0 {
                        unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, n) };
                    }
                }
                inner.read_staged = Some(Staged::Completed(n));
                inner.read_inflight = false;
                inner.pending_buf = None;
                inner.log.push(format!("read_completed({n})"));
            } else {
                inner.read_queued.extend_from_slice(data);
                inner.log.push(format!("read_queued({})", data.len()));
            }
            drop(inner);
            self.cv.notify_all();
        }

        /// 放行挂起写：终结为正常完成 `n` 字节。
        pub fn allow_write_complete(&self, n: usize) {
            let mut inner = self.inner.lock().unwrap();
            inner.write_inflight = 0;
            inner.write_staged = Some(Staged::Completed(n));
            inner.log.push(format!("write_completed({n})"));
            drop(inner);
            self.cv.notify_all();
        }

        /// 当前是否仍有假内核引用（读写任一在途）。
        pub fn inflight(&self) -> (bool, bool) {
            let inner = self.inner.lock().unwrap();
            (inner.read_inflight, inner.write_inflight > 0)
        }

        fn wait_staged(&self, dir_read: bool, timeout: Duration) -> bool {
            let guard = self.inner.lock().unwrap();
            let matches = |inner: &Inner| {
                if dir_read {
                    inner.read_staged.is_some()
                } else {
                    inner.write_staged.is_some()
                }
            };
            let (mut guard, result) = self
                .cv
                .wait_timeout_while(guard, timeout, |inner| !matches(inner))
                .unwrap_or_else(|pair| pair.into_inner());
            let woke = !result.timed_out();
            let dir_name = if dir_read { "read" } else { "write" };
            guard.log.push(format!(
                "{dir_name}_wait({})",
                if woke { "signaled" } else { "timeout" }
            ));
            woke
        }

        fn take(&self, dir_read: bool) -> TakeCompleted {
            let mut inner = self.inner.lock().unwrap();
            let staged = if dir_read {
                inner.read_staged.take()
            } else {
                if inner.write_staged.is_some() {
                    inner.write_inflight = 0;
                }
                inner.write_staged.take()
            };
            match staged {
                Some(Staged::Completed(n)) => TakeCompleted::Ok(n),
                Some(Staged::Aborted) => TakeCompleted::Err(io::Error::from_raw_os_error(995)),
                None => TakeCompleted::Err(io::Error::from_raw_os_error(997)),
            }
        }
    }

    pub(crate) struct FakeOps {
        core: Arc<FakeCore>,
        dir_read: bool,
        closed: bool,
    }

    impl FakeOps {
        fn new(core: Arc<FakeCore>, dir_read: bool) -> Self {
            Self {
                core,
                dir_read,
                closed: false,
            }
        }
    }

    impl IoOps for FakeOps {
        fn submit_read(&mut self, buf: &mut [u8]) -> SubmitRead {
            let mut inner = self.core.inner.lock().unwrap();
            let take = buf.len().min(inner.read_queued.len());
            if take > 0 {
                let bytes: Vec<u8> = inner.read_queued.drain(..take).collect();
                buf[..take].copy_from_slice(&bytes);
                inner.log.push(format!("read_completed({take})"));
                return SubmitRead::Completed(take);
            }
            inner.read_inflight = true;
            inner.pending_buf = Some(PtrBuf(buf.as_mut_ptr()));
            inner.log.push("read_submitted".to_string());
            SubmitRead::Pending
        }

        fn submit_write(&mut self, data: &[u8]) -> SubmitWrite {
            let mut inner = self.core.inner.lock().unwrap();
            inner.log.push(format!("write_submitted({})", data.len()));
            if let Some(n) = self.core.config.write_immediate {
                return SubmitWrite::Completed(n.min(data.len()));
            }
            inner.write_inflight = data.len();
            SubmitWrite::Pending
        }

        fn wait_completed(&mut self, timeout: Duration) -> bool {
            self.core.wait_staged(self.dir_read, timeout)
        }

        fn take_completed(&mut self) -> TakeCompleted {
            let result = self.core.take(self.dir_read);
            let name = if self.dir_read { "read" } else { "write" };
            self.core
                .inner
                .lock()
                .unwrap()
                .log
                .push(format!("{name}_terminated"));
            result
        }

        fn cancel(&mut self) -> CancelOutcome {
            let mut inner = self.core.inner.lock().unwrap();
            let name = if self.dir_read { "read" } else { "write" };
            let effect = if self.dir_read {
                self.core.config.read_cancel
            } else {
                self.core.config.write_cancel
            };
            match effect {
                CancelEffect::NotFound => {
                    // NOT_FOUND 语义：没有可取消的在途请求——要么早已正常完成。
                    inner.log.push(format!("{name}_cancel(not_found)"));
                    if self.dir_read {
                        inner.read_inflight = false;
                        inner.pending_buf = None;
                        inner.read_staged = Some(Staged::Completed(0));
                    } else {
                        let n = inner.write_inflight;
                        inner.write_inflight = 0;
                        inner.write_staged = Some(Staged::Completed(n));
                    }
                    CancelOutcome::NotFound
                }
                CancelEffect::Aborts => {
                    inner.log.push(format!("{name}_cancel_issued"));
                    if self.dir_read {
                        inner.read_inflight = false;
                        inner.pending_buf = None;
                        inner.read_staged = Some(Staged::Aborted);
                    } else {
                        inner.write_inflight = 0;
                        inner.write_staged = Some(Staged::Aborted);
                    }
                    CancelOutcome::Issued
                }
                CancelEffect::CompletesWithData(n) => {
                    inner.log.push(format!("{name}_cancel_issued"));
                    if self.dir_read {
                        inner.read_inflight = false;
                        inner.pending_buf = None;
                        inner.read_staged = Some(Staged::Completed(n));
                    } else {
                        inner.write_inflight = 0;
                        inner.write_staged = Some(Staged::Completed(n));
                    }
                    CancelOutcome::Issued
                }
                CancelEffect::Stuck => {
                    inner.log.push(format!("{name}_cancel_issued"));
                    CancelOutcome::Issued
                }
                CancelEffect::Failed => {
                    inner.log.push(format!("{name}_cancel_failed"));
                    CancelOutcome::Failed(io::Error::from_raw_os_error(87))
                }
            }
        }

        fn comm_errors(&mut self) -> CommProbe {
            if !self.core.config.com {
                return CommProbe::NotSupported;
            }
            if self.core.config.clear_comm_fails {
                return CommProbe::Err(io::Error::from_raw_os_error(1));
            }
            CommProbe::Bits(self.core.config.comm_bits)
        }

        fn close_io(&mut self) {
            if self.closed {
                return;
            }
            self.closed = true;
            let mut inner = self.core.inner.lock().unwrap();
            let still_pending = if self.dir_read {
                inner.read_inflight
            } else {
                inner.write_inflight > 0
            };
            let name = if self.dir_read { "read" } else { "write" };
            if still_pending {
                inner.log.push(format!("{name}_close_with_pending_irp"));
            } else {
                inner.log.push(format!("{name}_close_io"));
            }
        }
    }

    /// 生产同一形状的假读写两半（可直接被 `spawn_reader`/`Transport` 使用）。
    pub fn fake_pair(core: &Arc<FakeCore>) -> (SerialRuntimeReader, SerialRuntimeWriter) {
        let reader = ReadMachine::new(Box::new(FakeOps::new(Arc::clone(core), true)));
        let writer = SerialRuntimeWriter {
            machine: WriteMachine::new(Box::new(FakeOps::new(Arc::clone(core), false))),
        };
        (reader, writer)
    }

    /// 假读写包进真实 `QueuedTransport`（形状与运行模式串口一致）。
    pub fn fake_queued(core: &Arc<FakeCore>) -> QueuedTransport<SerialRuntimeWriter> {
        let (reader, writer) = fake_pair(core);
        QueuedTransport::new(writer, reader)
    }
}
