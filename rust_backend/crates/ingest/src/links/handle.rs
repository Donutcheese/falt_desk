//! 生产 `LinkSupervisor` 实现。句柄只发请求，不读写链路状态；
//! 持有 `LinkManager` 的所有者线程每轮用 [`ServiceInbox::serve`] 处理请求并回复。

use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TryRecvError, TrySendError};

use tokio::sync::oneshot;

use crate::links::control_stdio::submit_error;
use crate::links::manager::{LinkManager, ManagedTransport, Opener};
use crate::links::model::{link_error_code, CommandReceipt, LinkConfig, LinkError, LinkSnapshot, SubmitRequest};
use crate::links::service::{LinkId, LinkSupervisor};

/// 句柄请求队列上限。满时立即返回 `control_queue_full`，不阻塞调用方。
pub const SERVICE_QUEUE_CAP: usize = 64;

type Reply<T> = oneshot::Sender<Result<T, LinkError>>;

pub enum ServiceRequest {
    Open { config: LinkConfig, reply: Reply<LinkSnapshot> },
    Close { link_id: LinkId, reply: Reply<LinkSnapshot> },
    Submit { request: SubmitRequest, reply: Reply<CommandReceipt> },
}

#[derive(Clone)]
pub struct SupervisorHandle {
    tx: SyncSender<ServiceRequest>,
}

pub struct ServiceInbox {
    rx: Receiver<ServiceRequest>,
}

pub fn service_channel() -> (SupervisorHandle, ServiceInbox) {
    let (tx, rx) = sync_channel(SERVICE_QUEUE_CAP);
    (SupervisorHandle { tx }, ServiceInbox { rx })
}

fn stopped() -> LinkError {
    LinkError::new(link_error_code::SUPERVISOR_STOPPED, "链路所有者已停止")
}

impl SupervisorHandle {
    async fn call<T>(&self, build: impl FnOnce(Reply<T>) -> ServiceRequest) -> Result<T, LinkError> {
        let (reply, wait) = oneshot::channel();
        match self.tx.try_send(build(reply)) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                return Err(LinkError::new(
                    link_error_code::CONTROL_QUEUE_FULL,
                    "链路控制请求队列已满",
                ))
            }
            Err(TrySendError::Disconnected(_)) => return Err(stopped()),
        }
        wait.await.unwrap_or_else(|_| Err(stopped()))
    }
}

impl LinkSupervisor for SupervisorHandle {
    async fn open(&self, config: LinkConfig) -> Result<LinkSnapshot, LinkError> {
        self.call(|reply| ServiceRequest::Open { config, reply }).await
    }

    async fn close(&self, link_id: LinkId) -> Result<LinkSnapshot, LinkError> {
        self.call(|reply| ServiceRequest::Close { link_id, reply }).await
    }

    async fn submit(&self, command: SubmitRequest) -> Result<CommandReceipt, LinkError> {
        self.call(|reply| ServiceRequest::Submit { request: command, reply })
            .await
    }
}

impl ServiceInbox {
    /// 在所有者线程上处理最多 `max` 条请求，返回处理条数。调用方已经放弃等待时，回复被丢弃。
    pub fn serve<T: ManagedTransport, O: Opener<T>>(
        &self,
        manager: &mut LinkManager<T, O>,
        now_ms: i64,
        max: usize,
    ) -> usize {
        let mut served = 0;
        while served < max {
            let request = match self.rx.try_recv() {
                Ok(request) => request,
                Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => break,
            };
            served += 1;
            match request {
                ServiceRequest::Open { config, reply } => {
                    let _ = reply.send(open_by_config(manager, config, now_ms));
                }
                ServiceRequest::Close { link_id, reply } => {
                    let _ = reply.send(manager.close(&link_id, now_ms).map(|(snapshot, _)| snapshot));
                }
                ServiceRequest::Submit { request, reply } => {
                    let result = manager
                        .submit(request, now_ms)
                        .map(|(receipt, _)| receipt)
                        .map_err(|error| {
                            let (code, message) = submit_error(&error);
                            LinkError::new(code, message)
                        });
                    let _ = reply.send(result);
                }
            }
        }
        served
    }
}

/// 冻结 `open(config)` 的映射：不存在则登记后打开；存在且配置相同直接打开；配置不同拒绝，不覆盖原配置。
pub fn open_by_config<T: ManagedTransport, O: Opener<T>>(
    manager: &mut LinkManager<T, O>,
    config: LinkConfig,
    now_ms: i64,
) -> Result<LinkSnapshot, LinkError> {
    let link_id = match manager.config(&config.link_id) {
        Some(existing) if !config.link_id.is_empty() => {
            if *existing != config {
                return Err(LinkError::new(
                    link_error_code::CONFIG_CONFLICT,
                    "同一 link_id 的配置不同，不覆盖原配置",
                ));
            }
            config.link_id
        }
        _ => manager.create(config, now_ms)?.link_id,
    };
    manager.open(&link_id, now_ms).map(|(snapshot, _)| snapshot)
}
