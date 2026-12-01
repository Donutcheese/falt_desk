//! T03 链路与命令生命周期。
//!
//! 设计：时间全部由调用方以 `now_ms` 传入（sans-IO），测试用假时钟逐步推进，
//! 不依赖墙钟、不 `sleep`。真实串口/TCP 读写由 `Transport` 适配。

pub mod backoff;
pub mod cli;
pub mod control_config;
pub mod control_secret;
pub mod control_stdio;
pub mod control_tcp;
pub mod openapi;
pub(crate) mod command_gate;
pub mod driver;
pub mod frames;
pub mod handle;
pub mod host;
pub mod manager;
pub mod model;
pub mod pending;
pub mod ports;
pub mod read_task;
pub mod runtime;
pub mod serial_runtime;
pub mod serial_io;
pub mod service;
pub mod supervisor;
pub mod tcp;
pub mod transport;
pub mod tx;
pub mod wall_clock;
