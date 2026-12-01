//! 重连退避。来源：ceju `serial_link.py` 的 1/2/4/5/5 秒。

/// 连续失败时依次等待的毫秒数，之后封顶在最后一项。
pub const RECONNECT_DELAYS_MS: [u64; 4] = [1_000, 2_000, 4_000, 5_000];

#[derive(Debug, Clone, Default)]
pub struct ReconnectBackoff {
    failures: usize,
}

impl ReconnectBackoff {
    pub fn new() -> Self {
        Self::default()
    }

    /// 返回本次失败后到下一次尝试的等待时间，并记下这一次失败。
    pub fn next_delay_ms(&mut self) -> u64 {
        let index = self.failures.min(RECONNECT_DELAYS_MS.len() - 1);
        self.failures = self.failures.saturating_add(1);
        RECONNECT_DELAYS_MS[index]
    }

    /// 成功打开后清零，下一次失败重新从 1 秒开始。
    pub fn reset(&mut self) {
        self.failures = 0;
    }

    pub fn failures(&self) -> usize {
        self.failures
    }
}
