//! 转交后的发送许可。键是命令 ID；所有者实例、目标端点和准入上下文都写在记录里。
//! `new` / `Default` / `Clone` 各自分配所有者实例，避免两条监督器共用 `c0-000001`。
//! 许可在结果入缓冲时 `release`；所有者丢弃时只把尚未回收的许可标成取消，不放行写出。

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

#[derive(Debug, Clone)]
pub(crate) struct LinkWatch {
    pub phase_open: bool,
    pub generation: u64,
    pub device_raw: Option<[u8; 17]>,
    pub config_device_id: String,
}

struct Handoff {
    owner: u64,
    /// 配置里的目标端点。只有同名驱动可以首次写。
    target_endpoint: String,
    watch: std::sync::Arc<Mutex<LinkWatch>>,
    admitted_generation: u64,
    admitted_device: [u8; 17],
    admitted_config: String,
    cancelled: bool,
}

fn table() -> &'static Mutex<HashMap<String, Handoff>> {
    static TABLE: OnceLock<Mutex<HashMap<String, Handoff>>> = OnceLock::new();
    TABLE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn lock_map() -> std::sync::MutexGuard<'static, HashMap<String, Handoff>> {
    table().lock().unwrap_or_else(|poison| poison.into_inner())
}

pub(crate) fn register_handoff(
    owner: u64,
    command_id: String,
    target_endpoint: String,
    watch: std::sync::Arc<Mutex<LinkWatch>>,
    admitted_generation: u64,
    admitted_device: [u8; 17],
    admitted_config: String,
) {
    lock_map().insert(
        command_id,
        Handoff {
            owner,
            target_endpoint,
            watch,
            admitted_generation,
            admitted_device,
            admitted_config,
            cancelled: false,
        },
    );
}

/// 只取消本所有者登记的许可。克隆体的实例不同，不能撤销原体尚未写出的命令。
pub(crate) fn mark_cancelled(owner: u64, command_id: &str) {
    if let Some(entry) = lock_map().get_mut(command_id) {
        if entry.owner == owner {
            entry.cancelled = true;
        }
    }
}

/// 所有者结束时，把它还没回收的许可标成取消。记录留到驱动产出结果后再删除。
pub(crate) fn cancel_owner(owner: u64) {
    for entry in lock_map().values_mut() {
        if entry.owner == owner {
            entry.cancelled = true;
        }
    }
}

/// 已登记的命令不会走“无许可即放行”。驱动端点必须等于转交时的目标端点。
pub(crate) fn send_block_reason(command_id: &str, driver_endpoint: &str) -> Option<&'static str> {
    let map = lock_map();
    let entry = map.get(command_id)?;
    if entry.target_endpoint != driver_endpoint {
        return Some("command_target_mismatch");
    }
    if entry.cancelled {
        return Some("command_cancelled_before_send");
    }
    let watch = entry
        .watch
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    if !watch.phase_open {
        return Some("link_not_transport_open_at_send");
    }
    if watch.generation != entry.admitted_generation {
        return Some("link_reconfigured_at_send");
    }
    if watch.device_raw != Some(entry.admitted_device) {
        return Some("protocol_evidence_drifted_at_send");
    }
    if watch.config_device_id != entry.admitted_config {
        return Some("link_config_drifted_at_send");
    }
    None
}

pub(crate) fn release_handoff(command_id: &str) {
    lock_map().remove(command_id);
}
