//! 冻结 `LinkSupervisor` 签名门禁。`contracts/rust-traits-v1.rs` 原样 `include!`；
//! 链路相关名字别名到 ingest 的生产类型，其它 trait 用占位类型。
//! 生产实现是 `ingest::links::service::LinkSupervisor for SupervisorHandle`；这里的冻结实现只是
//! 逐方法转发的适配，用来证明两者方法名、参数位置和返回形式一致。

use std::io;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use ingest::links::driver::Transport;
use ingest::links::handle::{service_channel, SupervisorHandle};
use ingest::links::manager::{LinkManager, ManagedTransport, Opener};
use ingest::links::model::{CommandStatus, DeviceCommand as CommandBody, LinkPhase};
use ingest::links::service::LinkSupervisor as ProductionSupervisor;

mod frozen_types {
    pub use ingest::links::model::{
        CommandReceipt, LinkConfig, LinkError, LinkSnapshot, SubmitRequest as DeviceCommand,
    };
    pub type LinkId = String;

    pub struct Frame;
    pub struct ProtocolProfile;
    pub struct MonitorSegment;
    pub struct ProtocolError;
    pub enum AckStatus {}
    pub struct AssemblyEvent;
    pub struct AssemblyError;
    pub struct RegisterWaveRequest;
    pub struct WaveRecord;
    pub struct StoreError;
    pub struct WaveId;
    pub struct WaveMetadata;
    pub struct WaveError;
    pub struct WindowRequest;
    pub struct WindowResult;
}

#[allow(dead_code)]
mod frozen {
    use super::frozen_types::*;
    include!("../../../contracts/rust-traits-v1.rs");
}

/// 冻结签名的转发适配。不含任何链路逻辑。
struct FrozenAdapter(SupervisorHandle);

impl frozen::LinkSupervisor for FrozenAdapter {
    fn open(
        &self,
        config: frozen_types::LinkConfig,
    ) -> impl std::future::Future<Output = Result<frozen_types::LinkSnapshot, frozen_types::LinkError>> + Send {
        ProductionSupervisor::open(&self.0, config)
    }

    fn close(
        &self,
        link_id: frozen_types::LinkId,
    ) -> impl std::future::Future<Output = Result<frozen_types::LinkSnapshot, frozen_types::LinkError>> + Send {
        ProductionSupervisor::close(&self.0, link_id)
    }

    fn submit(
        &self,
        command: frozen_types::DeviceCommand,
    ) -> impl std::future::Future<Output = Result<frozen_types::CommandReceipt, frozen_types::LinkError>> + Send {
        ProductionSupervisor::submit(&self.0, command)
    }
}

fn require_production<S: ProductionSupervisor + Clone>() {}
fn require_frozen<S: frozen::LinkSupervisor>() {}

#[derive(Clone, Default)]
struct Side {
    inbound: Arc<Mutex<Vec<u8>>>,
}

struct Pipe(Side);

impl Transport for Pipe {
    fn read_available(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut inbound = self.0.inbound.lock().unwrap();
        if inbound.is_empty() {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "idle"));
        }
        let n = buf.len().min(inbound.len());
        buf[..n].copy_from_slice(&inbound[..n]);
        inbound.drain(..n);
        Ok(n)
    }

    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl ManagedTransport for Pipe {}

#[derive(Clone, Default)]
struct RecordingOpener {
    sides: Arc<Mutex<Vec<Side>>>,
}

impl Opener<Pipe> for RecordingOpener {
    fn open(&self, _config: &frozen_types::LinkConfig) -> io::Result<Pipe> {
        let side = Side::default();
        self.sides.lock().unwrap().push(side.clone());
        Ok(Pipe(side))
    }
}

const DEVICE: &str = "DEV-PROBE-0000001";

#[test]
fn 生产句柄同时满足生产_trait_与冻结签名() {
    require_production::<SupervisorHandle>();
    require_frozen::<FrozenAdapter>();
}

#[test]
fn 冻结适配与生产_trait_都能完成_open_submit_close() {
    let opener = RecordingOpener::default();
    let (handle, inbox) = service_channel();
    let (stop_tx, stop_rx) = mpsc::channel::<()>();
    let owner_opener = opener.clone();
    let owner = thread::spawn(move || {
        let mut manager: LinkManager<Pipe, RecordingOpener> = LinkManager::new(owner_opener);
        let mut now = 0;
        while stop_rx.try_recv().is_err() {
            inbox.serve(&mut manager, now, 16);
            let _ = manager.turn(now);
            now += 1;
            thread::sleep(Duration::from_millis(1));
        }
    });
    let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
    let frozen_side = FrozenAdapter(handle.clone());

    let config = frozen_types::LinkConfig::tcp("", "127.0.0.1:5901", DEVICE);
    let snapshot = runtime
        .block_on(frozen::LinkSupervisor::open(&frozen_side, config))
        .unwrap();
    assert_eq!(snapshot.phase, LinkPhase::Configured);
    let link_id = snapshot.link_id;

    let deadline = Instant::now() + Duration::from_secs(3);
    while opener.sides.lock().unwrap().is_empty() {
        assert!(Instant::now() < deadline, "打开任务没有执行");
        thread::sleep(Duration::from_millis(5));
    }
    let heartbeat = protocol_core::build_frame(DEVICE, protocol_core::FRAME_WORK_STATUS, protocol_core::WS_HEARTBEAT, &[]).unwrap();
    opener.sides.lock().unwrap()[0].inbound.lock().unwrap().extend_from_slice(&heartbeat);

    let request = frozen_types::DeviceCommand {
        link_id: link_id.clone(),
        principal: "svc".into(),
        idempotency_key: "k".into(),
        command: CommandBody::ParamRead {
            device_id: DEVICE.into(),
            protocol_device_id_hex: hex::encode_upper(protocol_core::normalize_device_id(DEVICE).unwrap()),
        },
    };
    let mut receipt = runtime.block_on(frozen::LinkSupervisor::submit(&frozen_side, request.clone()));
    while matches!(&receipt, Err(error) if error.code == "link_unavailable") && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(5));
        receipt = runtime.block_on(frozen::LinkSupervisor::submit(&frozen_side, request.clone()));
    }
    let receipt = receipt.unwrap();
    assert_eq!(receipt.status, CommandStatus::Queued);

    let replay = runtime
        .block_on(ProductionSupervisor::submit(&handle, request))
        .unwrap();
    assert_eq!(replay.command_id, receipt.command_id, "生产 trait 与冻结适配走同一个所有者");

    let closing = runtime
        .block_on(ProductionSupervisor::close(&handle, link_id))
        .unwrap();
    assert_eq!(closing.phase, LinkPhase::Closing);
    stop_tx.send(()).unwrap();
    owner.join().unwrap();
}
