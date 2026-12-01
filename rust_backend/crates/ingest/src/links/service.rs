//! 生产链路监督接口。方法名、参数位置和返回形式与 `contracts/rust-traits-v1.rs` 的
//! `LinkSupervisor` 相同；类型取 ingest 的实际结构：
//!
//! | 冻结名 | 实际类型 |
//! |---|---|
//! | `LinkConfig` | [`LinkConfig`] |
//! | `LinkSnapshot` | [`LinkSnapshot`] |
//! | `LinkId` | [`LinkId`]（`String`） |
//! | `LinkError` | [`LinkError`] |
//! | `DeviceCommand` | [`SubmitRequest`]：链路、主体、幂等键加命令体 [`crate::links::model::DeviceCommand`] |
//! | `CommandReceipt` | [`CommandReceipt`] |

use std::future::Future;

pub use crate::links::model::{CommandReceipt, LinkConfig, LinkError, LinkSnapshot, SubmitRequest};

pub type LinkId = String;

/// 链路监督；命令相关性由 device_id + link_id + command_id + pending 状态管理。
pub trait LinkSupervisor: Send + Sync + 'static {
    /// `link_id` 为空或不存在时先登记再打开；存在且配置相同则直接打开；配置不同返回 `config_conflict`。
    /// 返回只表示打开已受理或已在进行，不表示传输已经打开。
    fn open(&self, config: LinkConfig) -> impl Future<Output = Result<LinkSnapshot, LinkError>> + Send;
    /// 返回接受关闭瞬间的快照：`closing`，两个关闭观察时间为空。
    fn close(&self, link_id: LinkId) -> impl Future<Output = Result<LinkSnapshot, LinkError>> + Send;
    fn submit(&self, command: SubmitRequest) -> impl Future<Output = Result<CommandReceipt, LinkError>> + Send;
}
