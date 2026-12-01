//! T03-SERIAL-A 无 COM 门禁（规格 9.1）：运行模式串口状态机的 P1–P9、载荷预算与通信错误。
//!
//! 证据分层，互不冒充：
//! - 原生命名管道（`FILE_FLAG_OVERLAPPED`）：证明在途 I/O、取消与内存回收（P1/P2/P7/P8/P9）。
//!   管道实例由 py312 受控子进程创建（本工具链 `std` 无 `named_pipe`；`CreateNamedPipeW`
//!   需要超出 serialport 已锁集合的 `Win32_System_Pipes` feature——缺 feature 已按计划
//!   先报告、不自行扩大依赖；见 `support/t03_pipe_server.py` 与 `support/pipe_harness.rs`）。
//!   命名管道不证明 COM 独占打开、DCB 或 `COMMTIMEOUTS` 短尾完成——只有票 B VSPD 实测覆盖。
//! - 确定性假系统调用层（`serial_runtime::testing`）：覆盖难以稳定复现的延迟取消与完成
//!   竞争（P3/P4/P5/P6、通信错误、释放顺序）。假层不是 COM 证据。
//!
//! 本票不打开实际 COM 端口。

#![cfg(windows)]

#[path = "support/pipe_harness.rs"]
mod pipe_harness;

use std::io::ErrorKind;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use pipe_harness::PipeHarness;

use ingest::links::driver::Transport;
use ingest::links::manager::ManagedTransport;
use ingest::links::read_task::{
    spawn_reader, RawRead, RawReader, WakeSignal, MAX_QUEUED_BYTES, MAX_QUEUED_CHUNKS,
    MAX_TRANSIENT_BYTES, READ_CHUNK_BYTES,
};
use ingest::links::serial_runtime::{
    open_pipe_halves, open_pipe_transport, testing, SerialRuntimeReader,
    READ_INTERVAL_TIMEOUT_MS, READ_OWN_BYTES, WRITE_PAYLOAD_MAX,
};
use ingest::links::transport::RuntimeTransport;

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(8);
    while !done() {
        assert!(Instant::now() < deadline, "等待超时：{what}");
        thread::sleep(Duration::from_millis(2));
    }
}

fn describe(result: &RawRead) -> &'static str {
    match result {
        RawRead::Data(_) => "Data",
        RawRead::Idle => "Idle",
        RawRead::Eof => "Eof",
        RawRead::Failed(_) => "Failed",
    }
}

fn drain_queue(transport: &mut RuntimeTransport, want: usize) -> Vec<u8> {
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut out = Vec::new();
    let mut buf = vec![0u8; 4096];
    while out.len() < want {
        match transport.read_available(&mut buf) {
            Ok(n) => out.extend_from_slice(&buf[..n]),
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                assert!(Instant::now() < deadline, "读取超时，已得 {}", out.len());
                thread::sleep(Duration::from_millis(1));
            }
            Err(error) => panic!("意外读错误 {error}"),
        }
    }
    out
}

fn is_idle(result: &RawRead) -> bool {
    matches!(result, RawRead::Idle)
}

fn open_serial_transport(harness: &PipeHarness) -> RuntimeTransport {
    // 工装容错（不属于生产打开路径）：客户端上一次断开与服务端重挂监听之间存在
    // 毫秒级窗口，撞上 ERROR_ALL_PIPE_INSTANCES(231) 时短暂重试。
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        match open_pipe_transport(harness.name()) {
            Ok(transport) => return RuntimeTransport::Serial(transport),
            Err(error)
                if error.raw_os_error() == Some(231) && Instant::now() < deadline =>
            {
                thread::sleep(Duration::from_millis(50));
            }
            Err(error) => panic!("打开管道载体失败 {error}"),
        }
    }
}

// ---------- P1：读在途时另一端能写完一帧 ACK 大小 ----------

#[test]
fn p1_读在途时写出正常完成且数据仍只交付一次() {
    let harness = PipeHarness::start("p1", 8192, 8192);
    let mut transport = open_serial_transport(&harness);
    transport.start_reader(&WakeSignal::default()).unwrap();
    // 读任务此刻把一笔 4096 的读挂在管道上（空闲等待数据，同一 OVERLAPPED 在途）。
    thread::sleep(Duration::from_millis(60));
    let ack = vec![0xA5u8; 120]; // 模拟一帧 ACK 量级的写出
    let started = Instant::now();
    let written = transport.write(&ack).unwrap();
    let elapsed = started.elapsed();
    assert_eq!(written, ack.len());
    assert!(elapsed < Duration::from_millis(150), "读在途时写出被拖慢 {elapsed:?}");
    harness.wait_from_client_contains(&ack, "服务端收到 ACK 字节");
    // 读稍后仍能取到数据且只交付一次。
    let payload: Vec<u8> = (0..137u8).cycle().take(137).collect();
    harness.send_to_client(&payload);
    let got = drain_queue(&mut transport, payload.len());
    assert_eq!(got, payload);
    let mut spare = [0u8; 16];
    assert_eq!(
        transport.read_available(&mut spare).unwrap_err().kind(),
        ErrorKind::WouldBlock,
        "已交付的数据不得重复出现"
    );
}

#[test]
fn p1_假层读在途时写出完成且数据只交付一次() {
    let config = testing::FakeConfig {
        write_immediate: Some(120),
        ..testing::FakeConfig::default()
    };
    let core = testing::FakeCore::new(config);
    let mut transport = testing::fake_queued(&core);
    transport.start(&WakeSignal::default()).unwrap();
    thread::sleep(Duration::from_millis(60));
    assert!(
        core.log().iter().any(|line| line.as_str() == "read_submitted"),
        "读请求应已提交"
    );
    let started = Instant::now();
    assert_eq!(transport.write(&[0xA5u8; 120]).unwrap(), 120);
    assert!(started.elapsed() < Duration::from_millis(50), "读在途不得拖慢写出");
    let payload: Vec<u8> = (0..137u8).cycle().take(137).collect();
    core.push_read(&payload);
    let mut got = Vec::new();
    let mut buf = vec![0u8; 4096];
    let deadline = Instant::now() + Duration::from_secs(4);
    while got.len() < payload.len() {
        match transport.read_available(&mut buf) {
            Ok(n) => got.extend_from_slice(&buf[..n]),
            Err(error) if error.kind() == ErrorKind::WouldBlock => thread::sleep(Duration::from_millis(1)),
            Err(error) => panic!("意外错误 {error}"),
        }
        assert!(Instant::now() < deadline, "在途读完成后数据必须仍完整交付");
    }
    assert_eq!(got, payload, "在途读之后的数据不得丢失或重复");
}

// ---------- P2：WaitForSingleObject 超时后请求仍为 Submitted（未第二次 ReadFile） ----------

#[test]
fn p2_超时后同一请求稍后完成_管道() {
    let harness = PipeHarness::start("p2", 4096, 4096);
    let (mut reader, _writer) = open_pipe_halves(harness.name()).unwrap();
    let mut buf = vec![0u8; 4096];
    let started = Instant::now();
    assert!(is_idle(&reader.read_raw(&mut buf)));
    assert!(started.elapsed() >= Duration::from_millis(15), "Idle 必须等过观察期");
    harness.send_to_client(b"tail!");
    match reader.read_raw(&mut buf) {
        RawRead::Data(n) => {
            assert_eq!(n, 5);
            assert_eq!(&buf[..5], b"tail!");
        }
        other => panic!("原请求必须完成，得到 {}", describe(&other)),
    }
    assert!(is_idle(&reader.read_raw(&mut buf)), "交付后不得凭空重复");
}

#[test]
fn p2_超时后同一请求稍后完成_假层只提交一笔() {
    let core = testing::FakeCore::new(testing::FakeConfig::default());
    let (mut reader, _writer) = testing::fake_pair(&core);
    let mut buf = vec![0u8; 4096];
    assert!(is_idle(&reader.read_raw(&mut buf)));
    core.push_read(b"abc");
    match reader.read_raw(&mut buf) {
        RawRead::Data(3) => assert_eq!(&buf[..3], b"abc"),
        other => panic!("同一笔读必须完成 {}", describe(&other)),
    }
    let log = core.log();
    assert_eq!(
        log.iter().filter(|line| line.as_str() == "read_submitted").count(),
        1,
        "两笔 ReadFile 提交：{log:?}"
    );
    assert_eq!(
        log.iter().filter(|line| line.starts_with("read_completed")).count(),
        1,
        "完成只发生一次：{log:?}"
    );
}

// ---------- P3：写期限到、取消后完成滞后 ----------

#[test]
fn p3_写超时进延迟槽_内核仍只引用拥有缓冲_收割后才释放() {
    let config = testing::FakeConfig {
        write_cancel: testing::CancelEffect::Stuck,
        ..testing::FakeConfig::default()
    };
    let core = testing::FakeCore::new(config);
    let (_reader, mut writer) = testing::fake_pair(&core);
    let release = writer.release_handle();
    {
        let caller = vec![0x5Au8; 50]; // write 返回时该切片随作用域释放
        let started = Instant::now();
        let error = writer.write(&caller).unwrap_err();
        let elapsed = started.elapsed();
        assert_eq!(error.kind(), ErrorKind::TimedOut);
        assert!(elapsed >= Duration::from_millis(240), "200ms+50ms 观察应全部走完 {elapsed:?}");
    }
    assert_eq!(
        core.inflight(),
        (false, true),
        "写 IRP 未终结时假内核仍应引用拥有拷贝"
    );
    assert!(!writer.deferred_slot_empty(), "延迟槽应持有未终结请求");
    assert!(!release.is_released(), "IRP 确认前不得报告已释放");
    // 第二次写被拒绝（单写者、禁止流水线）。
    assert!(writer.write(&[0u8; 1]).is_err());
    // 收割：先放行终结，再由所有者零等待收割；收割在确认终结的同一步里关闭方向资源。
    core.allow_write_complete(50);
    writer.reap_deferred_write();
    assert!(writer.deferred_slot_empty());
    wait_until("收割即终结+关句柄", || release.is_released());
    drop(writer);
    let log = core.log();
    let position = |needle: &str| {
        log.iter()
            .position(|line| line.starts_with(needle))
            .unwrap_or_else(|| panic!("缺少 {needle}：{log:?}"))
    };
    let submitted = position("write_submitted");
    let canceled = position("write_cancel_issued");
    let terminated = position("write_terminated");
    let closed = position("write_close_io");
    assert!(submitted < canceled && canceled < terminated && terminated < closed, "顺序必须为提交→取消→终结→关句柄：{log:?}");
    assert!(!log.iter().any(|line| line.contains("close_with_pending_irp")), "禁止在 IRP 未终结时关句柄：{log:?}");
}

// ---------- S-A1：卡住的写不得让普通析构无限等待；退役槽由释放探针零等待收割 ----------

#[test]
fn s_a1_写卡住时析构writer不阻塞_退役槽由释放探针收割() {
    let config = testing::FakeConfig {
        write_cancel: testing::CancelEffect::Stuck,
        ..testing::FakeConfig::default()
    };
    let core = testing::FakeCore::new(config);
    let (_reader, mut writer) = testing::fake_pair(&core);
    let release = writer.release_handle();
    assert!(writer.write(&[0x5Au8; 50]).is_err(), "写应在 200ms+50ms 后带错误返回");
    assert!(!release.is_released(), "IRP 未终结不得为真");
    // 普通析构（模拟正常故障/close 丢弃 driver 所在的线程路径）必须立即返回：
    // 未终结的写请求连同句柄、固定地址 OVERLAPPED、拥有 Vec 转入独立于 writer 生命的退役槽。
    let done = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&done);
    thread::spawn(move || {
        drop(writer);
        flag.store(true, Ordering::SeqCst);
    });
    let deadline = Instant::now() + Duration::from_millis(900);
    while !done.load(Ordering::SeqCst) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert!(
        done.load(Ordering::SeqCst),
        "S-A1：writer 析构被卡住的写拖进无界等待，会卡死唯一所有者"
    );
    assert!(!release.is_released(), "退役槽未收割前释放必须为假");
    assert_eq!(core.inflight(), (false, true), "退役槽必须继续持有被内核引用的拥有缓冲");
    // 工装稍后放行终结；由持有释放探针的一方零等待收割。
    core.allow_write_complete(50);
    release.harvest_all();
    wait_until("退役槽被收割并关闭", || release.is_released());
    let log = core.log();
    assert_eq!(
        log.iter().filter(|line| line.as_str() == "write_terminated").count(),
        1,
        "完成只处理一次：{log:?}"
    );
    assert!(!log.iter().any(|line| line.contains("close_with_pending_irp")), "禁止未终结先关：{log:?}");
}

// ---------- P4：取消与正常完成竞争，结果只处理一次 ----------

#[test]
fn p4_写取消与完成竞争_正常完成按一次处理() {
    let config = testing::FakeConfig {
        write_cancel: testing::CancelEffect::CompletesWithData(40),
        ..testing::FakeConfig::default()
    };
    let core = testing::FakeCore::new(config);
    let (_reader, mut writer) = testing::fake_pair(&core);
    let started = Instant::now();
    let written = writer.write(&[0x11u8; 40]).unwrap();
    assert_eq!(written, 40, "取消竞争后正常完成必须报告写入字节数");
    assert!(started.elapsed() >= Duration::from_millis(190), "先走完 200ms 期限才取消");
    assert!(writer.flush().is_ok(), "该次写已终结，flush 可成功");
    let log = core.log();
    assert_eq!(
        log.iter().filter(|line| line.as_str() == "write_terminated").count(),
        1,
        "完成只能被取走一次：{log:?}"
    );
    assert!(writer.deferred_slot_empty());
}

#[test]
fn p4_读退出时取消与完成竞争_只终结一次并先终结再关句柄() {
    let config = testing::FakeConfig {
        read_cancel: testing::CancelEffect::CompletesWithData(9),
        ..testing::FakeConfig::default()
    };
    let core = testing::FakeCore::new(config);
    let (reader, _writer) = testing::fake_pair(&core);
    let handle = thread::spawn(move || {
        let mut reader = reader; // Drop 期间在途读触发 finalize
        let mut buf = vec![0u8; 4096];
        assert!(is_idle(&reader.read_raw(&mut buf)));
    });
    handle.join().unwrap();
    let log = core.log();
    let find = |needle: &str| log.iter().position(|line| line.starts_with(needle));
    let canceled = find("read_cancel_issued");
    let terminated = find("read_terminated");
    let closed = find("read_close_io");
    assert!(canceled.is_some() && terminated.is_some() && closed.is_some(), "取消→终结→关句柄：{log:?}");
    assert!(canceled < terminated && terminated < closed, "必须先确认终结再释放：{log:?}");
    assert_eq!(
        log.iter().filter(|line| line.as_str() == "read_terminated").count(),
        1,
        "只交付/处理一次：{log:?}"
    );
    assert!(!log.iter().any(|line| line.contains("close_with_pending_irp")), "{log:?}");
}

// ---------- P5：CancelIoEx → ERROR_NOT_FOUND 后仍取结果 ----------

#[test]
fn p5_写取消返回_not_found_后立刻取结果不泄漏() {
    let config = testing::FakeConfig {
        write_cancel: testing::CancelEffect::NotFound,
        ..testing::FakeConfig::default()
    };
    let core = testing::FakeCore::new(config);
    let (_reader, mut writer) = testing::fake_pair(&core);
    let written = writer.write(&[0x7Fu8; 50]).unwrap();
    assert_eq!(written, 50, "NOT_FOUND 表示请求已完成，按完成处理");
    assert!(writer.flush().is_ok());
    let log = core.log();
    assert!(log.iter().any(|line| line.starts_with("write_cancel(not_found)")), "{log:?}");
    assert_eq!(log.iter().filter(|line| line.as_str() == "write_terminated").count(), 1, "{log:?}");
    assert!(writer.deferred_slot_empty(), "NOT_FOUND 不得进延迟槽");
}

#[test]
fn p5_读退出取消返回_not_found_仍取终结再关句柄() {
    let config = testing::FakeConfig {
        read_cancel: testing::CancelEffect::NotFound,
        ..testing::FakeConfig::default()
    };
    let core = testing::FakeCore::new(config);
    let (reader, _writer) = testing::fake_pair(&core);
    let handle = thread::spawn(move || {
        let mut reader = reader;
        let mut buf = vec![0u8; 4096];
        assert!(is_idle(&reader.read_raw(&mut buf)));
    });
    handle.join().unwrap();
    let log = core.log();
    let notfound = log.iter().position(|line| line.starts_with("read_cancel(not_found)"));
    let terminated = log.iter().position(|line| line.starts_with("read_terminated"));
    let closed = log.iter().position(|line| line.starts_with("read_close_io"));
    assert!(notfound < terminated && terminated < closed, "顺序：{log:?}");
    assert!(!log.iter().any(|line| line.contains("close_with_pending_irp")), "{log:?}");
}

// ---------- P6：短写、在途写与 flush 口径 ----------

#[test]
fn p6_短写逐段推进_整帧不重复不丢失() {
    let config = testing::FakeConfig {
        write_immediate: Some(3),
        ..testing::FakeConfig::default()
    };
    let core = testing::FakeCore::new(config);
    let (_reader, mut writer) = testing::fake_pair(&core);
    // 模拟 tx.rs 的 write_all：短写后对剩余切片再提交下一笔，各笔互不重叠。
    let frame = [0x33u8; 7];
    let mut advances = Vec::new();
    let mut written = 0usize;
    while written < frame.len() {
        let n = writer.write(&frame[written..]).unwrap();
        assert!(n > 0, "短写必须推进");
        advances.push(n);
        written += n;
    }
    assert_eq!(advances, vec![3, 3, 1], "短写序列必须逐段推进整帧");
    writer.flush().unwrap();
    let log = core.log();
    assert_eq!(
        log.iter().filter(|line| line.starts_with("write_submitted(")).count(),
        3,
        "每段都是一笔独立提交：{log:?}"
    );
}

#[test]
fn p6_存在未终结写时_flush_不得成功() {
    let config = testing::FakeConfig {
        write_cancel: testing::CancelEffect::Stuck,
        ..testing::FakeConfig::default()
    };
    let core = testing::FakeCore::new(config);
    let (_reader, mut writer) = testing::fake_pair(&core);
    let error = writer.write(&[0x99u8; 32]).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::TimedOut);
    let flush_error = writer.flush().unwrap_err();
    assert_eq!(flush_error.kind(), ErrorKind::TimedOut, "延迟槽未清不得报告 flush 成功（上层因此不能登记 Flushed/ack_written）");
    core.allow_write_complete(32);
    writer.reap_deferred_write();
    writer.flush().unwrap();
}

// ---------- P7：关闭确认读写 IRP 终结后才关句柄；管道名可再打开 ----------

#[test]
fn p7_关闭先确认终结再释放_合取释放后管道名可再打开() {
    let harness = PipeHarness::start("p7", 4096, 4096);
    let mut transport = open_serial_transport(&harness);
    transport.start_reader(&WakeSignal::default()).unwrap();
    let release = transport.release_handle();
    // 读半边确有一笔在途 4096 等待数据时关闭（管道读会真正挂起）。
    thread::sleep(Duration::from_millis(60));
    assert!(!release.is_released(), "适配器丢弃前不得为真");
    drop(transport);
    // 释放观察的合取在读写两侧都收口后才翻真；翻真前不得宣称已释放。
    wait_until("读写两侧全部终结并关句柄", || release.is_released());
    // 服务端自动重连同一管道名：证明本进程句柄真的放手（管道不代表 COM 独占）。
    let mut again = open_serial_transport(&harness);
    again.start_reader(&WakeSignal::default()).unwrap();
    harness.send_to_client(b"reopen");
    assert_eq!(drain_queue(&mut again, 6), b"reopen");
}

// ---------- P8：Idle 后调用者释放 buf，原请求完成仍完整交付且只一次 ----------

#[test]
fn p8_idle_后调用者释放缓冲_完成仍完整交付一次() {
    let harness = PipeHarness::start("p8", 4096, 4096);
    let (mut reader, _writer) = open_pipe_halves(harness.name()).unwrap();
    {
        // 借用一次调用者缓冲后立即释放：读半边不得保留这个指针。
        let mut caller = vec![0u8; 64];
        assert!(is_idle(&reader.read_raw(&mut caller)));
    }
    harness.send_to_client(b"hello");
    // 原请求完成；新的调用者缓冲接收数据。
    let mut fresh = vec![0u8; 64];
    let deadline = Instant::now() + Duration::from_secs(4);
    let n = loop {
        if let RawRead::Data(n) = reader.read_raw(&mut fresh) {
            break n;
        }
        assert!(Instant::now() < deadline, "原请求必须完整交付");
        thread::sleep(Duration::from_millis(2));
    };
    assert_eq!(n, 5);
    assert_eq!(&fresh[..5], b"hello");
    // 只交付一次：下一次读提交新请求而不是重复旧数据。
    harness.send_to_client(b"x");
    let mut again = vec![0u8; 64];
    let mut got = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(4);
    while got != b"x".to_vec() {
        if let RawRead::Data(n) = reader.read_raw(&mut again) {
            got.extend_from_slice(&again[..n]);
        }
        assert!(Instant::now() < deadline, "新数据必须到达，got={got:?}");
        thread::sleep(Duration::from_millis(2));
    }
}

// ---------- P9：panic 展开时 Drop 先确认终结再释放自有缓冲 ----------

#[test]
fn p9_panic_展开时释放顺序为取消_终结_关句柄() {
    let core = testing::FakeCore::new(testing::FakeConfig::default());
    let (reader, _writer) = testing::fake_pair(&core);
    let panicked = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&panicked);
    let handle = thread::spawn(move || {
        let mut reader = reader;
        let _ = catch_unwind(AssertUnwindSafe(|| {
            let mut buf = vec![0u8; 4096];
            assert!(is_idle(&reader.read_raw(&mut buf)));
            panic!("模拟读任务内部 panic");
        }));
        flag.store(true, Ordering::SeqCst);
        // reader 在这里随线程闭包 Drop（正常与展开两条路径同一入口）。
    });
    handle.join().unwrap();
    assert!(panicked.load(Ordering::SeqCst));
    let log = core.log();
    let order = ["read_cancel_issued", "read_terminated", "read_close_io"];
    let mut previous: Option<usize> = None;
    for needle in order {
        let index = log
            .iter()
            .position(|line| line.starts_with(needle))
            .unwrap_or_else(|| panic!("缺少 {needle}：{log:?}"));
        if let Some(prev) = previous {
            assert!(prev < index, "{needle} 必须晚于前一步：{log:?}");
        }
        previous = Some(index);
    }
    assert!(!log.iter().any(|line| line.contains("close_with_pending_irp")), "不得在终结前释放：{log:?}");
}

#[test]
fn p9_真实管道读线程panic后读任务仍释放句柄() {
    let harness = PipeHarness::start("p9real", 4096, 4096);
    let (reader, _writer) = open_pipe_halves(harness.name()).unwrap();
    struct PanicOnce(Option<SerialRuntimeReader>);
    impl RawReader for PanicOnce {
        fn read_raw(&mut self, buf: &mut [u8]) -> RawRead {
            let result = self.0.as_mut().unwrap().read_raw(buf);
            if matches!(result, RawRead::Idle) {
                panic!("在读请求在途时 panic");
            }
            result
        }
    }
    let exited = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&exited);
    let _ = thread::Builder::new()
        .spawn(move || {
            let queue = spawn_reader(PanicOnce(Some(reader)), WakeSignal::default()).unwrap();
            let release = queue.release_handle();
            while !release.is_released() {
                thread::sleep(Duration::from_millis(2));
            }
            flag.store(true, Ordering::SeqCst);
        })
        .unwrap();
    // 展开路径的 Drop 必须取消、确认终结、关句柄，然后读任务退出；不得挂死。
    wait_until("panic 展开后释放观察为真", || exited.load(Ordering::SeqCst));
    // 句柄真的关闭：服务端能重新接受同名管道上的新客户端。
    // 先释放测试侧持有的写半边（它不是 panic 路径的一部分，留着会占住管道实例）。
    drop(_writer);
    let mut again = open_serial_transport(&harness);
    again.start_reader(&WakeSignal::default()).unwrap();
    harness.send_to_client(b"after-panic");
    assert_eq!(drain_queue(&mut again, 11), b"after-panic");
}

// ---------- 预算（规格 8.1） ----------

#[test]
fn 读载荷与队列预算合计不超过_80kib() {
    assert_eq!(READ_OWN_BYTES, 4096);
    assert_eq!(READ_CHUNK_BYTES, 4096);
    assert_eq!(MAX_QUEUED_CHUNKS, 16);
    assert_eq!(MAX_QUEUED_BYTES, 64 * 1024);
    // 四份 4096：自有 I/O + read_loop 缓冲 + 待入队块 + 消费端 partial。
    assert_eq!(MAX_TRANSIENT_BYTES, 16 * 1024);
    assert_eq!(MAX_QUEUED_BYTES + MAX_TRANSIENT_BYTES, 80 * 1024);
    assert_eq!(WRITE_PAYLOAD_MAX, 23 + 65535 + 2);
    assert_eq!(READ_INTERVAL_TIMEOUT_MS, 16);
}

#[test]
fn 单次写超过拷贝预算直接拒绝() {
    let config = testing::FakeConfig {
        write_immediate: Some(WRITE_PAYLOAD_MAX),
        ..testing::FakeConfig::default()
    };
    let core = testing::FakeCore::new(config);
    let (_reader, mut writer) = testing::fake_pair(&core);
    let oversize = vec![0u8; WRITE_PAYLOAD_MAX + 1];
    let error = writer.write(&oversize).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidInput);
    let exact = vec![0u8; WRITE_PAYLOAD_MAX];
    assert_eq!(writer.write(&exact).unwrap(), WRITE_PAYLOAD_MAX);
}

#[test]
fn 满队列只背压_高水位不超_字节按序不丢() {
    let core = testing::FakeCore::new(testing::FakeConfig::default());
    let mut transport = testing::fake_queued(&core);
    transport.start(&WakeSignal::default()).unwrap();
    let mut expected = Vec::new();
    for index in 0..(MAX_QUEUED_CHUNKS + 2) {
        let chunk = vec![(index % 251) as u8 + 1; READ_CHUNK_BYTES];
        expected.extend_from_slice(&chunk);
        core.push_read(&chunk);
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let water = transport.high_water();
        if water.chunks == MAX_QUEUED_CHUNKS {
            break;
        }
        assert!(Instant::now() < deadline, "队列应被填满并停在背压：{water:?}");
        thread::sleep(Duration::from_millis(5));
    }
    let water = transport.high_water();
    assert!(water.bytes <= MAX_QUEUED_BYTES, "{water:?}");
    let mut got = Vec::new();
    let mut buf = vec![0u8; READ_CHUNK_BYTES];
    while got.len() < expected.len() {
        match transport.read_available(&mut buf) {
            Ok(n) => got.extend_from_slice(&buf[..n]),
            Err(error) if error.kind() == ErrorKind::WouldBlock => thread::sleep(Duration::from_millis(1)),
            Err(error) => panic!("意外错误 {error}"),
        }
    }
    assert_eq!(got, expected, "背压不得丢字节或乱序");
}

#[test]
fn 满队列只背压_真实管道高水位不超上限() {
    let harness = PipeHarness::start("fullq", 65534, 512);
    let mut transport = open_serial_transport(&harness);
    transport.start_reader(&WakeSignal::default()).unwrap();
    let mut expected = Vec::new();
    for index in 0..18u8 {
        let chunk = vec![0x77u8 ^ index; READ_CHUNK_BYTES];
        expected.extend_from_slice(&chunk);
    }
    harness.send_to_client(&expected);
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let water = transport.queue_water();
        if water.chunks >= 16 {
            assert!(water.bytes <= MAX_QUEUED_BYTES, "{water:?}");
            break;
        }
        assert!(Instant::now() < deadline, "队列应被填满：{water:?}");
        thread::sleep(Duration::from_millis(5));
    }
    let mut got = Vec::new();
    let mut buf = vec![0u8; READ_CHUNK_BYTES];
    let deadline = Instant::now() + Duration::from_secs(8);
    while got.len() < expected.len() {
        match transport.read_available(&mut buf) {
            Ok(n) => got.extend_from_slice(&buf[..n]),
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                assert!(Instant::now() < deadline, "读取停滞，已得 {}", got.len());
                thread::sleep(Duration::from_millis(1));
            }
            Err(error) => panic!("意外错误 {error}"),
        }
    }
    assert_eq!(got, expected, "管道背压不得丢字节或乱序");
}

// ---------- 通信错误（规格 8.2）：Data 先交付、下一轮 Failed、探针失败不得吞 ----------

#[test]
fn 通信错误_n大于0_先交付数据下一轮失败且不再提交读() {
    let config = testing::FakeConfig {
        com: true,
        comm_bits: 0x2, // CE_OVERRUN
        ..testing::FakeConfig::default()
    };
    let core = testing::FakeCore::new(config);
    let (mut reader, _writer) = testing::fake_pair(&core);
    let mut buf = vec![0u8; 4096];
    assert!(is_idle(&reader.read_raw(&mut buf)));
    core.push_read(b"xyz");
    match reader.read_raw(&mut buf) {
        RawRead::Data(3) => assert_eq!(&buf[..3], b"xyz"),
        other => panic!("错误前的数据必须先交付 {}", describe(&other)),
    }
    match reader.read_raw(&mut buf) {
        RawRead::Failed(error) => {
            assert_eq!(error.kind(), ErrorKind::Other);
            assert!(error.to_string().contains("lpErrors=0x00000002"), "{error}");
        }
        other => panic!("下一轮必须 Failed {}", describe(&other)),
    }
    let log = core.log();
    assert_eq!(log.iter().filter(|line| line.as_str() == "read_submitted").count(), 1, "Failed 后不得再提交读：{log:?}");
}

#[test]
fn 通信错误_n等于0_但有错误位_直接失败() {
    let config = testing::FakeConfig {
        com: true,
        comm_bits: 0x8, // CE_FRAME
        ..testing::FakeConfig::default()
    };
    let core = testing::FakeCore::new(config);
    let (mut reader, _writer) = testing::fake_pair(&core);
    let mut buf = vec![0u8; 4096];
    assert!(is_idle(&reader.read_raw(&mut buf)));
    core.push_read(&[]); // 完成 0 字节
    match reader.read_raw(&mut buf) {
        RawRead::Failed(error) => assert!(error.to_string().contains("lpErrors=0x00000008"), "{error}"),
        other => panic!("n=0 且有错误必须直接 Failed {}", describe(&other)),
    }
}

#[test]
fn 探针自身失败作为真实错误上报不得无声忽略() {
    let config = testing::FakeConfig {
        com: true,
        clear_comm_fails: true,
        ..testing::FakeConfig::default()
    };
    let core = testing::FakeCore::new(config);
    let (mut reader, _writer) = testing::fake_pair(&core);
    let mut buf = vec![0u8; 4096];
    assert!(is_idle(&reader.read_raw(&mut buf)));
    core.push_read(b"z");
    match reader.read_raw(&mut buf) {
        RawRead::Failed(error) => {
            let text = error.to_string();
            assert!(text.contains("ClearCommError"), "{text}");
        }
        other => panic!("探针失败必须上报 {}", describe(&other)),
    }
}

#[test]
fn 非通信载体探针不适用_不误报通信错误() {
    let config = testing::FakeConfig {
        com: false,
        ..testing::FakeConfig::default()
    };
    let core = testing::FakeCore::new(config);
    let (mut reader, _writer) = testing::fake_pair(&core);
    let mut buf = vec![0u8; 4096];
    assert!(is_idle(&reader.read_raw(&mut buf)));
    core.push_read(b"ok!");
    assert!(matches!(reader.read_raw(&mut buf), RawRead::Data(3)));
}

#[test]
fn 管道载体通信探针不适用() {
    // 真实管道句柄 is_com=false：完成路径不得因 ClearCommError 不适而误报失败。
    let harness = PipeHarness::start("pipecomm", 4096, 4096);
    let (mut reader, _writer) = open_pipe_halves(harness.name()).unwrap();
    let mut buf = vec![0u8; 4096];
    assert!(is_idle(&reader.read_raw(&mut buf)));
    harness.send_to_client(b"clean");
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        match reader.read_raw(&mut buf) {
            RawRead::Data(n) => {
                assert_eq!(&buf[..n], b"clean");
                break;
            }
            RawRead::Failed(error) => panic!("管道完成路径不得报通信错误 {error}"),
            _ => {
                assert!(Instant::now() < deadline);
                thread::sleep(Duration::from_millis(2));
            }
        }
    }
}

#[test]
fn 通信错误经队列保持_data_与_failed_先后顺序() {
    let config = testing::FakeConfig {
        com: true,
        comm_bits: 0x4, // CE_RXPARITY
        ..testing::FakeConfig::default()
    };
    let core = testing::FakeCore::new(config);
    let mut transport = testing::fake_queued(&core);
    transport.start(&WakeSignal::default()).unwrap();
    core.push_read(b"before");
    let mut got = Vec::new();
    let mut buf = [0u8; 16];
    let deadline = Instant::now() + Duration::from_secs(4);
    let terminal = loop {
        match transport.read_available(&mut buf) {
            Ok(n) => got.extend_from_slice(&buf[..n]),
            Err(error)
                if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) =>
            {
                assert!(Instant::now() < deadline, "终止消息必须到达，已得 {got:?}");
                thread::sleep(Duration::from_millis(2));
            }
            Err(error) => break error,
        }
    };
    assert_eq!(got, b"before", "错误之前的字节不得丢");
    assert!(terminal.to_string().contains("lpErrors=0x00000004"), "{terminal}");
}

// ---------- 小于 4096 的片段与短尾：无下一包帮助也能交付 ----------

#[test]
fn 小buf分次交付完成块且不越界不静默截断() {
    let core = testing::FakeCore::new(testing::FakeConfig::default());
    let (mut reader, _writer) = testing::fake_pair(&core);
    let mut buf = vec![0u8; 4096];
    assert!(is_idle(&reader.read_raw(&mut buf)));
    let payload: Vec<u8> = (0..9u8).collect();
    core.push_read(&payload);
    let mut out = Vec::new();
    let mut small = [0u8; 4];
    match reader.read_raw(&mut small) {
        RawRead::Data(n) => {
            assert_eq!(n, 4);
            out.extend_from_slice(&small[..n]);
        }
        other => panic!("短尾必须由已完成请求交付 {}", describe(&other)),
    }
    while out.len() < 9 {
        match reader.read_raw(&mut small) {
            RawRead::Data(n) => out.extend_from_slice(&small[..n]),
            other => panic!("剩余交付不得依赖下一包 {}", describe(&other)),
        }
    }
    assert_eq!(out, payload);
    // 空 buf 不丢数据：先让完成落地（提交→入队数据），再用空切片试探，最后用真切片取回。
    let mut buf2 = vec![0u8; 4096];
    assert!(is_idle(&reader.read_raw(&mut buf2)));
    core.push_read(b"kept");
    let mut empty: [u8; 0] = [];
    match reader.read_raw(&mut empty) {
        RawRead::Idle => {}
        other => panic!("空 buf 调用不得消耗完成结果 {}", describe(&other)),
    }
    match reader.read_raw(&mut buf2) {
        RawRead::Data(4) => assert_eq!(&buf2[..4], b"kept"),
        other => panic!("数据不得被空切片试探吞掉 {}", describe(&other)),
    }
}

#[test]
fn 管道短尾片段不靠下一包完成交付() {
    // 真实管道：一次 4096 请求只收到 9 字节也必须在同一笔完成里全部交付（无下一包帮助）。
    let harness = PipeHarness::start("shorttail", 4096, 4096);
    let (mut reader, _writer) = open_pipe_halves(harness.name()).unwrap();
    let mut buf = vec![0u8; 4096];
    assert!(is_idle(&reader.read_raw(&mut buf)));
    let payload: Vec<u8> = (0..9u8).collect();
    harness.send_to_client(&payload);
    let deadline = Instant::now() + Duration::from_secs(4);
    let mut out = Vec::new();
    while out.len() < payload.len() {
        if let RawRead::Data(n) = reader.read_raw(&mut buf) {
            out.extend_from_slice(&buf[..n]);
        }
        assert!(Instant::now() < deadline, "短尾必须无下一包帮助交付，got={out:?}");
        thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(out, payload);
}

// ---------- 所有者线程守卫 ----------

#[test]
fn 写半边跨线程回收被所有者身份检查拒绝() {
    let core = testing::FakeCore::new(testing::FakeConfig {
        write_immediate: Some(1),
        ..testing::FakeConfig::default()
    });
    let (_reader, mut writer) = testing::fake_pair(&core);
    writer.write(b"anchor").unwrap(); // 当前线程成为所有者
    let failed = thread::scope(|scope| {
        let handle = scope.spawn(|| writer.write(b"late").is_ok());
        match handle.join() {
            // panic = 所有者检查生效；未 panic 时也必须拒绝写出。
            Err(_) => true,
            Ok(accepted_by_other_thread) => !accepted_by_other_thread,
        }
    });
    assert!(failed, "非所有者线程触碰写半边必须 panic 或被拒绝");
}
