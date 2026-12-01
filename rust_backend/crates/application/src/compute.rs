//! 计算批次容错（docx 817 段 228）：参数缺失、数据残缺时暂停对应批次计算，
//! 记录异常日志，不影响其他线路数据计算。
//!
//! 这里只做纯判定，不碰存储与网络：输入是「线路 + 组包 + 线路参数」，
//! 输出是「可计算 / 暂停 + 缺口原因」，便于单测覆盖全部缺口组合。

/// 线路可进入计算。
pub const READY: &str = "ready";
/// 线路被暂停并隔离。
pub const PAUSED: &str = "paused";

/// 没有可用于计算的组包（窗口内没有波形）。
pub const REASON_NO_PACKET: &str = "no_packet";
/// 波形条数不足双端计算所需（少于 2 条）。
pub const REASON_INSUFFICIENT_WAVES: &str = "insufficient_waves";
/// 线路参数整体缺失（线路长度与波速都没有）。
pub const REASON_MISSING_PARAMS: &str = "missing_line_params";
/// 缺少线路长度。
pub const REASON_MISSING_LENGTH: &str = "missing_line_length";
/// 缺少波速。
pub const REASON_MISSING_SPEED: &str = "missing_wave_speed";

/// 一条线路的输入：来自组包 + 支路参数表。
#[derive(Debug, Clone)]
pub struct LineInput<'a> {
    pub line_id: &'a str,
    pub line_name: Option<&'a str>,
    pub packet_id: Option<&'a str>,
    pub wave_count: i64,
    pub length_km: Option<f64>,
    pub wave_speed_km_per_ms: Option<f64>,
}

/// 一条线路的判定结果，直接映射到 `compute_batch_items` 一行。
#[derive(Debug, Clone, PartialEq)]
pub struct LineDecision {
    pub line_id: String,
    pub line_name: Option<String>,
    pub packet_id: Option<String>,
    pub wave_count: i64,
    pub status: &'static str,
    pub reason: Option<&'static str>,
    pub message: String,
}

fn paused(input: &LineInput<'_>, reason: &'static str) -> LineDecision {
    let message = match reason {
        REASON_NO_PACKET => "时间窗内没有可用组包，暂停本线路计算。".to_string(),
        REASON_INSUFFICIENT_WAVES => format!(
            "组包只有 {} 条波形，双端计算至少需要 2 条，暂停本线路计算。",
            input.wave_count
        ),
        REASON_MISSING_PARAMS => "线路长度与波速均未配置，暂停本线路计算。".to_string(),
        REASON_MISSING_LENGTH => "缺少线路长度参数，暂停本线路计算。".to_string(),
        REASON_MISSING_SPEED => "缺少波速参数，暂停本线路计算。".to_string(),
        _ => "参数缺失，暂停本线路计算。".to_string(),
    };
    LineDecision {
        line_id: input.line_id.to_string(),
        line_name: input.line_name.map(str::to_string),
        packet_id: input.packet_id.map(str::to_string),
        wave_count: input.wave_count,
        status: PAUSED,
        reason: Some(reason),
        message,
    }
}

fn valid_positive(value: Option<f64>) -> Option<f64> {
    value.filter(|item| item.is_finite() && *item > 0.0)
}

/// 按「有无组包 → 波形是否够 → 参数是否齐」的顺序判定，顺序固定便于复现。
pub fn decide(input: &LineInput<'_>) -> LineDecision {
    let Some(packet_id) = input.packet_id else {
        return paused(input, REASON_NO_PACKET);
    };
    if input.wave_count < 2 {
        return paused(input, REASON_INSUFFICIENT_WAVES);
    }
    let length = valid_positive(input.length_km);
    let speed = valid_positive(input.wave_speed_km_per_ms);
    match (length, speed) {
        (None, None) => paused(input, REASON_MISSING_PARAMS),
        (None, Some(_)) => paused(input, REASON_MISSING_LENGTH),
        (Some(_), None) => paused(input, REASON_MISSING_SPEED),
        (Some(length_km), Some(wave_speed_km_per_ms)) => LineDecision {
            line_id: input.line_id.to_string(),
            line_name: input.line_name.map(str::to_string),
            packet_id: Some(packet_id.to_string()),
            wave_count: input.wave_count,
            status: READY,
            reason: None,
            message: format!(
                "第 {} 台组包可计算：线路 {} km，波速 {} km/ms。",
                input.wave_count, length_km, wave_speed_km_per_ms
            ),
        },
    }
}

/// 批次汇总：可计算条数、暂停条数、被隔离的线路 ID。
pub fn summarize(decisions: &[LineDecision]) -> (i64, i64, Vec<String>) {
    let ready = decisions.iter().filter(|item| item.status == READY).count() as i64;
    let paused = decisions.iter().filter(|item| item.status == PAUSED).count() as i64;
    let isolated = decisions
        .iter()
        .filter(|item| item.status == PAUSED)
        .map(|item| item.line_id.clone())
        .collect();
    (ready, paused, isolated)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input<'a>(
        line_id: &'a str,
        packet_id: Option<&'a str>,
        wave_count: i64,
        length_km: Option<f64>,
        speed: Option<f64>,
    ) -> LineInput<'a> {
        LineInput {
            line_id,
            line_name: None,
            packet_id,
            wave_count,
            length_km,
            wave_speed_km_per_ms: speed,
        }
    }

    #[test]
    fn ready_when_packet_and_params_are_complete() {
        let decision = decide(&input("line-a", Some("p-1"), 3, Some(100.0), Some(0.298)));
        assert_eq!(decision.status, READY);
        assert_eq!(decision.reason, None);
        assert!(decision.message.contains("可计算"));
    }

    #[test]
    fn missing_packet_pauses_line() {
        let decision = decide(&input("line-a", None, 0, Some(100.0), Some(0.298)));
        assert_eq!(decision.status, PAUSED);
        assert_eq!(decision.reason, Some(REASON_NO_PACKET));
    }

    #[test]
    fn single_wave_is_not_enough_for_double_end() {
        let decision = decide(&input("line-a", Some("p-1"), 1, Some(100.0), Some(0.298)));
        assert_eq!(decision.status, PAUSED);
        assert_eq!(decision.reason, Some(REASON_INSUFFICIENT_WAVES));
        assert!(decision.message.contains("只有 1 条波形"));
    }

    #[test]
    fn missing_both_params_reports_combined_gap() {
        let decision = decide(&input("line-b", Some("p-2"), 2, None, None));
        assert_eq!(decision.reason, Some(REASON_MISSING_PARAMS));
    }

    #[test]
    fn missing_length_and_speed_are_reported_separately() {
        let no_length = decide(&input("line-b", Some("p-2"), 2, None, Some(0.298)));
        assert_eq!(no_length.reason, Some(REASON_MISSING_LENGTH));
        let no_speed = decide(&input("line-b", Some("p-2"), 2, Some(120.0), None));
        assert_eq!(no_speed.reason, Some(REASON_MISSING_SPEED));
    }

    #[test]
    fn non_positive_params_count_as_missing() {
        let decision = decide(&input("line-c", Some("p-3"), 2, Some(0.0), Some(-1.0)));
        assert_eq!(decision.reason, Some(REASON_MISSING_PARAMS));
    }

    #[test]
    fn summarize_keeps_other_lines_running() {
        let healthy = decide(&input("line-a", Some("p-1"), 3, Some(100.0), Some(0.298)));
        let broken = decide(&input("line-b", Some("p-2"), 1, Some(80.0), Some(0.298)));
        let (ready, paused, isolated) = summarize(&[healthy, broken]);
        assert_eq!(ready, 1);
        assert_eq!(paused, 1);
        assert_eq!(isolated, vec!["line-b".to_string()]);
    }
}
