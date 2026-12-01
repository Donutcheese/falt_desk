//! 对外序列化用 Unix 毫秒墙钟；超时与相对间隔用进程内单调毫秒（见 `ProcessClock`）。

use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// 读取当前 UTC Unix 毫秒；墙钟不可用时返回 `None`（不伪造 0）。
pub fn try_unix_now_ms() -> Option<i64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|duration| duration.as_millis() as i64)
}

/// 进程启动锚点：内部逻辑用单调毫秒，对外 `*_ms`/RFC3339 用 `wall_anchor + 单调毫秒`。
pub struct ProcessClock {
    epoch: Instant,
    wall_anchor_ms: Option<i64>,
}

impl ProcessClock {
    pub fn new() -> Self {
        Self {
            epoch: Instant::now(),
            wall_anchor_ms: try_unix_now_ms(),
        }
    }

    /// 自本时钟创建以来经过的毫秒（单调，供 supervisor/runtime 超时与退避）。
    pub fn monotonic_ms(&self) -> i64 {
        self.epoch.elapsed().as_millis() as i64
    }

    /// 启动时采样的 Unix 毫秒；墙钟失败时为 `None`。
    pub fn wall_anchor_ms(&self) -> Option<i64> {
        self.wall_anchor_ms
    }

    /// 将内部单调毫秒映射为对外 Unix 毫秒。
    pub fn wall_ms(&self, monotonic_ms: i64) -> Option<i64> {
        self.wall_anchor_ms
            .map(|anchor| anchor.saturating_add(monotonic_ms))
    }
}
