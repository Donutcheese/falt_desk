//! 生产链路宿主。串口和 TCP 客户端共用这一条循环：
//! 打开传输 → `LinkDriver::tick` → 事件交给 `store_completed_waveform` →
//! 命令结果交回 `CommandSupervisor`。不调用 `pump_tx`。
//!
//! 单链路逻辑在 [`crate::links::manager::LinkEntry`]，多链路管理与这里共用。
//! 本宿主由调用方同步打开传输，因此关闭时不会有在途打开任务。

use std::io;
use std::path::Path;

use crate::links::driver::Transport;
use crate::links::manager::LinkEntry;
use crate::links::model::{CommandReceipt, DeviceCommand, LinkConfig, LinkPhase, LinkSnapshot};
use crate::links::runtime::{CloseOutcome, LinkRuntime};
use crate::links::supervisor::{CancelError, CancelOutcome, CommandSupervisor, SubmitError};
use crate::{save_raw, RxEvent};

pub struct LinkHost<T: Transport> {
    entry: LinkEntry<T>,
    supervisor: CommandSupervisor,
    link_id: String,
}

/// 控制查询看到的链路事实。设备在线与协议确认保持运行时原值，不因证据绑定改成 true。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControlLinkView {
    pub snapshot: LinkSnapshot,
    pub generation: u64,
    pub observed_device_raw_hex: Option<String>,
    pub evidence_generation: Option<u64>,
    pub close_outcome: Option<CloseOutcome>,
}

impl<T: Transport> LinkHost<T> {
    pub fn new(config: LinkConfig, now_ms: i64) -> Self {
        let link_id = config.link_id.clone();
        let mut entry = LinkEntry::new(config.clone(), now_ms);
        entry.runtime.start(now_ms);
        let mut supervisor = CommandSupervisor::new();
        supervisor.upsert_link(config, LinkPhase::Configured);
        Self {
            entry,
            supervisor,
            link_id,
        }
    }

    pub fn runtime(&self) -> &LinkRuntime {
        &self.entry.runtime
    }

    pub fn supervisor(&self) -> &CommandSupervisor {
        &self.supervisor
    }

    pub fn transport_mut(&mut self) -> Option<&mut T> {
        self.entry.transport_mut()
    }

    pub fn needs_transport(&self, now_ms: i64) -> bool {
        self.entry.needs_transport(now_ms)
    }

    pub fn begin_open(&mut self, now_ms: i64) -> Option<u64> {
        self.entry.begin_open(now_ms)
    }

    pub fn bind_device(&mut self, raw: [u8; 17]) {
        self.supervisor.set_protocol_evidence(&self.link_id, raw);
    }

    /// 代次仍有效才装上传输。过期成功会丢掉套接字，并且不把释放时间写到当前连接上。
    pub fn attach_open(&mut self, generation: u64, transport: T, now_ms: i64) -> bool {
        self.entry
            .attach_open(&mut self.supervisor, generation, transport, now_ms)
    }

    pub fn fail_open(&mut self, generation: u64, message: String, now_ms: i64) -> bool {
        self.entry
            .fail_open(&mut self.supervisor, generation, message, now_ms)
    }

    pub fn submit(
        &mut self,
        principal: &str,
        idempotency_key: &str,
        command: DeviceCommand,
        now_ms: i64,
    ) -> Result<(CommandReceipt, bool), SubmitError> {
        self.supervisor
            .submit(principal, &self.link_id, idempotency_key, command, now_ms)
    }

    pub fn cancel(
        &mut self,
        command_id: &str,
        now_ms: i64,
    ) -> Result<(CommandReceipt, CancelOutcome), CancelError> {
        self.supervisor.cancel(command_id, now_ms)
    }

    pub fn receipt(&self, command_id: &str) -> Option<CommandReceipt> {
        self.supervisor.receipt(command_id)
    }

    pub fn control_view(&self) -> ControlLinkView {
        self.entry.control_view(&self.supervisor)
    }

    /// 一次驱动拍：转交尚未写出的命令、读、写、把结果交回监督器。
    pub fn drive(&mut self, now_ms: i64) -> io::Result<Vec<RxEvent>> {
        self.entry.drive(&mut self.supervisor, now_ms)
    }

    /// 关闭并释放当前传输。两项观察齐备后运行时进入 `Disconnected`。
    pub fn shutdown(&mut self, now_ms: i64) -> CloseOutcome {
        self.entry.shutdown(&mut self.supervisor, now_ms)
    }
}

/// 完成波形的落盘结果。未配置目录与保存失败不是同一种结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WaveformStore {
    /// 这一拍没有要求落盘，或事件尚未完成。
    NotConfigured,
    Stored(String),
    Failed(String),
}

/// 完成的波形进入既有 `save_raw`。未配置目录不伪造文件；保存失败必须显式返回。
/// 协议 ACK 已由驱动写出，这里的失败不改变设备侧行为。
pub fn store_completed_waveform(event: &RxEvent, raw_dir: Option<&Path>) -> WaveformStore {
    if !event.completed {
        return WaveformStore::NotConfigured;
    }
    let Some(dir) = raw_dir else {
        return WaveformStore::NotConfigured;
    };
    match save_raw(dir, &event.samples) {
        Ok((digest, _)) => WaveformStore::Stored(digest),
        Err(error) => WaveformStore::Failed(format!("{dir}: {error}", dir = dir.display())),
    }
}
