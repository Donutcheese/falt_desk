//! docx 段 47：把已入库波形封装成 COMTRADE（IEEE C37.111-1999）标准文件对。
//!
//! 只做**导出**，不改库、不写文件：`.cfg` 描述通道与采样率，`.dat` 每行是
//! 「序号,微秒时刻,通道 1 样点[,通道 2 样点…]」。样点是未标定的原始值，所以
//! `a=1、b=0、单位 RAW`。
//!
//! 存储布局：波形表把多通道波形按**点交错**存成一串（`a0 b0 c0 a1 b1 c1 …`，
//! `sample_count` 是每通道点数），与 `.all` 解码后的 `interleaved()` 约定一致。
//! 因此多通道可以如实导出成 COMTRADE 的多通道文件：按 `channel_count` 拆列，
//! `.cfg` 里每个通道一行模拟量声明、`.dat` 每行多个样点值。只有样点串长度与
//! 「通道数 × 每通道点数」对不上时才拒绝——那是数据本身不完整，不猜。

use chrono::{DateTime, NaiveDateTime, Utc};
use domain::WaveMetadata;

/// 导出格式口径，随响应下发，避免前端或第三方自己猜。
pub const COMTRADE_CALIBER: &str = "COMTRADE（IEEE C37.111-1999）ASCII 格式：.cfg 声明通道、采样率与时间基准，.dat 每行「序号,相对起点微秒数,通道 1 样点[,通道 2 样点…]」；多通道波形按入库时的点交错顺序拆列，通道名 ch1…chN，每通道点数等于样点串长度除以通道数，样点是未标定原始值（a=1、b=0、单位 RAW），时间优先取采集端 clock_text，缺失时退回入库时刻 received_at。导出不改动库内数据。";

/// 一次导出的两份文件与元信息。
#[derive(Debug, Clone)]
pub struct ComtradeFiles {
    pub file_base: String,
    pub cfg: String,
    pub dat: String,
    pub station: String,
    /// 首个通道 id（单通道即 `ch1`，多通道为 `ch1`）；完整清单见 `channel_ids`。
    pub channel_id: String,
    /// 各通道 id，按 `.dat` 列顺序排列。
    pub channel_ids: Vec<String>,
    pub start_at: String,
    pub sample_rate_hz: f64,
    /// 每通道点数（不是样点串总长度）。
    pub sample_count: usize,
    pub cfg_digest: String,
    pub dat_digest: String,
}

impl ComtradeFiles {
    /// 通道数，等于 `.cfg` 里模拟量通道声明的行数。
    pub fn channel_count(&self) -> usize {
        self.channel_ids.len()
    }
}

/// 导出失败原因：都对应「当前这份波形给不出可信的标准文件」。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ComtradeError {
    /// 通道数为 0：波形元数据不完整，无法拆列。
    InvalidChannels(u8),
    /// 样点串长度与「通道数 × 每通道点数」对不上：数据本身不完整。
    LayoutMismatch { expected: usize, actual: usize },
    MissingSampleRate,
    EmptySamples,
    BadClock(String),
}

impl ComtradeError {
    pub fn code(&self) -> &'static str {
        match self {
            ComtradeError::InvalidChannels(_) => "unsupported_channels",
            ComtradeError::LayoutMismatch { .. } => "sample_layout_mismatch",
            ComtradeError::MissingSampleRate => "missing_sample_rate",
            ComtradeError::EmptySamples => "empty_samples",
            ComtradeError::BadClock(_) => "bad_clock",
        }
    }

    pub fn message(&self) -> String {
        match self {
            ComtradeError::InvalidChannels(channels) => format!(
                "该波形的通道数是 {channels}，无法拆成分通道的 COMTRADE 文件"
            ),
            ComtradeError::LayoutMismatch { expected, actual } => format!(
                "该波形的样点串长度是 {actual}，与「通道数 × 每通道点数」算出的 {expected} 不一致，数据不完整，不导出"
            ),
            ComtradeError::MissingSampleRate => {
                "该波形没有采样率，无法生成 COMTRADE 的采样率与时刻列".to_string()
            }
            ComtradeError::EmptySamples => "该波形没有样点，无法生成 COMTRADE 数据文件".to_string(),
            ComtradeError::BadClock(text) => format!(
                "该波形的时钟「{text}」既不是 RFC3339 也不是「年-月-日 时:分:秒」，无法作为 COMTRADE 时间基准"
            ),
        }
    }
}

/// 把一份波形封装成 COMTRADE 文件对；多通道按点交错拆列。
pub fn build(
    wave: &WaveMetadata,
    samples: &[i32],
    line_name: Option<&str>,
) -> Result<ComtradeFiles, ComtradeError> {
    if wave.channel_count == 0 {
        return Err(ComtradeError::InvalidChannels(0));
    }
    let channels = wave.channel_count as usize;
    let rate = wave
        .sample_rate_hz
        .filter(|value| *value > 0.0)
        .ok_or(ComtradeError::MissingSampleRate)?;
    if samples.is_empty() || wave.sample_count == 0 {
        return Err(ComtradeError::EmptySamples);
    }

    // 样点串是「点交错」存的：a0 b0 c0 a1 b1 c1 …，长度必须是通道数的整数倍，
    // 且等于「通道数 × 每通道点数」。对不上说明入库时就截断了，不猜着补。
    let points = wave.sample_count as usize;
    let expected = points * channels;
    if samples.len() != expected {
        return Err(ComtradeError::LayoutMismatch {
            expected,
            actual: samples.len(),
        });
    }

    let start = resolve_start(wave)?;
    let station = sanitize(line_name.unwrap_or(&wave.device_id), 32);
    let device = sanitize(&wave.device_id, 32);
    let station = if station.is_empty() {
        device.clone()
    } else {
        station
    };
    // 文件身份使用设备上报标识和装置时标，毫秒固定三位。
    let naming_time = wave.clock_text.as_deref()
        .and_then(|text| DateTime::parse_from_rfc3339(text.trim()).ok())
        .map(|time| time.naive_local())
        .unwrap_or_else(|| start.naive_utc());
    let file_base = format!("{}_{}", device, naming_time.format("%Y%m%d%H%M%S%3f"));

    // 通道名固定 `ch1…chN`：波形身份在文件名里，通道名保持短且稳定（COMTRADE 要求 ≤ 16 字符）。
    let channel_ids: Vec<String> = (1..=channels).map(|index| format!("ch{index}")).collect();
    // 第 ch 列取 samples[i * channels + ch]，也就是解码器 interleaved() 的逆操作。
    let columns: Vec<Vec<i32>> = (0..channels)
        .map(|ch| samples.iter().skip(ch).step_by(channels).copied().collect())
        .collect();
    let start_text = start.format("%d/%m/%Y,%H:%M:%S%.6f").to_string();

    let mut cfg = String::new();
    cfg.push_str(&format!("{station},{device},1999\n"));
    cfg.push_str(&format!("{channels},{channels}A\n"));
    for (index, column) in columns.iter().enumerate() {
        let min = column.iter().copied().min().unwrap_or(0);
        let max = column.iter().copied().max().unwrap_or(0);
        cfg.push_str(&format!(
            "{},{},,,RAW,1.0,0.0,0,{min}.0,{max}.0,1.0,1.0,P\n",
            index + 1,
            channel_ids[index]
        ));
    }
    cfg.push_str("50\n");
    cfg.push_str("1\n");
    cfg.push_str(&format!("{},{points}\n", format_rate(rate)));
    cfg.push_str(&format!("{start_text}\n{start_text}\n"));
    cfg.push_str("ASCII\n1\n");

    let mut dat = String::with_capacity(points * (16 + 12 * channels));
    for index in 0..points {
        let micros = (index as f64 * 1_000_000.0 / rate).round() as i64;
        dat.push_str(&format!("{},{}", index + 1, micros));
        for column in &columns {
            dat.push_str(&format!(",{}", column[index]));
        }
        dat.push('\n');
    }

    let cfg_digest = persistence::sha256_hex(cfg.as_bytes());
    let dat_digest = persistence::sha256_hex(dat.as_bytes());

    Ok(ComtradeFiles {
        file_base,
        cfg,
        dat,
        station,
        channel_id: channel_ids
            .first()
            .cloned()
            .unwrap_or_else(|| "ch1".to_string()),
        channel_ids,
        start_at: start.to_rfc3339_opts(chrono::SecondsFormat::Micros, true),
        sample_rate_hz: rate,
        sample_count: points,
        cfg_digest,
        dat_digest,
    })
}

/// 时间基准：优先采集端时钟，其次入库时刻；都不合法就报错而不是拿当前时刻糊弄。
fn resolve_start(wave: &WaveMetadata) -> Result<DateTime<Utc>, ComtradeError> {
    let mut candidates: Vec<&str> = Vec::new();
    if let Some(clock) = wave.clock_text.as_deref() {
        if !clock.trim().is_empty() {
            candidates.push(clock);
        }
    }
    candidates.push(&wave.received_at);

    for text in candidates {
        let trimmed = text.trim();
        if let Ok(parsed) = DateTime::parse_from_rfc3339(trimmed) {
            return Ok(parsed.with_timezone(&Utc));
        }
        if let Ok(naive) = NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%dT%H:%M:%S%.f") {
            return Ok(naive.and_utc());
        }
        if let Ok(naive) = NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%d %H:%M:%S%.f") {
            return Ok(naive.and_utc());
        }
    }

    Err(ComtradeError::BadClock(match wave.clock_text.as_deref() {
        Some(clock) => clock.to_string(),
        None => wave.received_at.clone(),
    }))
}

/// COMTRADE 的 `samp` 是实数；整数采样率不显示小数尾巴。
fn format_rate(rate: f64) -> String {
    if (rate - rate.round()).abs() < f64::EPSILON {
        format!("{}", rate.round() as i64)
    } else {
        format!("{rate:.6}")
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_string()
    }
}

/// 站点名、设备名、文件名都要落在 ASCII 可打印范围内；其它字符换成 `_`。
fn sanitize(text: &str, max_len: usize) -> String {
    let mut out = String::with_capacity(text.len().min(max_len));
    for ch in text.chars() {
        if out.len() >= max_len {
            break;
        }
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wave(clock_text: Option<&str>, channel_count: u8, rate: Option<f64>) -> WaveMetadata {
        WaveMetadata {
            wave_id: "wave-0001-abcd".to_string(),
            device_id: "dev-a".to_string(),
            packet_type: 1,
            wave_kind: "traveling_wave_current".to_string(),
            profile: "flutter_ceju_current_v1".to_string(),
            encoding: "int16".to_string(),
            channel_count,
            sample_count: 3,
            sample_rate_hz: rate,
            sample_rate_source: "payload".to_string(),
            ratio_u32: None,
            gps_valid: true,
            clock_text: clock_text.map(str::to_string),
            integrity: "complete".to_string(),
            pack_status: None,
            raw_digest: "0".repeat(64),
            received_at: "2026-10-19T10:00:00+00:00".to_string(),
        }
    }

    #[test]
    fn file_name_uses_reported_device_clock_with_milliseconds() {
        let mut input = wave(Some("2026-11-03T14:20:35.123+08:00"), 1, Some(1000.0));
        input.device_id = "WSL-1234567890123".into();
        let files = build(&input, &[1,2,3], Some("任意线路名")).unwrap();
        assert_eq!(files.file_base, "WSL-1234567890123_20261103142035123");
        input.clock_text = None;
        assert_eq!(build(&input, &[1,2,3], None).unwrap().file_base, "WSL-1234567890123_20261019100000000");
    }

    #[test]
    fn builds_cfg_and_dat_for_single_channel_wave() {
        let files = build(
            &wave(Some("2026-10-19T09:59:59.500+00:00"), 1, Some(1_000_000.0)),
            &[12000, -300, 45],
            Some("甲线 220kV"),
        )
        .expect("应能导出");

        assert_eq!(files.sample_count, 3);
        let lines: Vec<&str> = files.cfg.lines().collect();
        assert_eq!(lines[0].split(',').next(), Some("___220kV"));
        assert_eq!(lines[1], "1,1A");
        assert!(lines[2].starts_with("1,ch1,,,RAW,1.0,0.0,0,-300.0,12000.0,"));
        assert_eq!(lines[3], "50");
        assert_eq!(lines[4], "1");
        assert_eq!(lines[5], "1000000,3");
        assert_eq!(lines[6], "19/10/2026,09:59:59.500000");
        assert_eq!(lines[7], "19/10/2026,09:59:59.500000");
        assert_eq!(lines[8], "ASCII");
        assert_eq!(lines[9], "1");

        let dat: Vec<&str> = files.dat.lines().collect();
        assert_eq!(dat.len(), 3);
        assert_eq!(dat[0], "1,0,12000");
        assert_eq!(dat[1], "2,1,-300");
        assert_eq!(dat[2], "3,2,45");
        assert_eq!(files.cfg_digest.len(), 64);
        assert_eq!(files.dat_digest.len(), 64);
    }

    #[test]
    fn falls_back_to_received_at_when_clock_missing() {
        let files = build(&wave(None, 1, Some(2_000_000.0)), &[1, 2, 3], None).expect("应能导出");
        assert!(files.cfg.contains("19/10/2026,10:00:00.000000"));
        // 2 MHz 时相邻样点相差 0.5 微秒，取整后仍严格递增
        assert_eq!(files.dat.lines().nth(1), Some("2,1,2"));
        assert_eq!(files.station, "dev-a");
    }

    #[test]
    fn splits_interleaved_three_phase_samples_into_channels() {
        // 入库串是 a0 b0 c0 a1 b1 c1 a2 b2 c2（decoded.interleaved() 的顺序）。
        let files = build(
            &wave(Some("2026-10-19T09:59:59.500+00:00"), 3, Some(1_000_000.0)),
            &[10, 20, 30, 11, 21, 31, 12, 22, 32],
            Some("甲线 220kV"),
        )
        .expect("多通道应能导出");

        assert_eq!(files.channel_count(), 3);
        assert_eq!(files.channel_ids, vec!["ch1", "ch2", "ch3"]);
        assert_eq!(files.channel_id, "ch1");
        assert_eq!(files.sample_count, 3, "sample_count 是每通道点数");

        let lines: Vec<&str> = files.cfg.lines().collect();
        assert_eq!(lines[1], "3,3A");
        assert!(lines[2].starts_with("1,ch1,,,RAW,1.0,0.0,0,10.0,12.0,"), "{}", lines[2]);
        assert!(lines[3].starts_with("2,ch2,,,RAW,1.0,0.0,0,20.0,22.0,"), "{}", lines[3]);
        assert!(lines[4].starts_with("3,ch3,,,RAW,1.0,0.0,0,30.0,32.0,"), "{}", lines[4]);
        assert_eq!(lines[5], "50");
        assert_eq!(lines[6], "1");
        assert_eq!(lines[7], "1000000,3");
        assert_eq!(lines[10], "ASCII");
        assert_eq!(lines[11], "1");

        let dat: Vec<&str> = files.dat.lines().collect();
        assert_eq!(dat.len(), 3);
        assert_eq!(dat[0], "1,0,10,20,30");
        assert_eq!(dat[1], "2,1,11,21,31");
        assert_eq!(dat[2], "3,2,12,22,32");
    }

    #[test]
    fn rejects_waves_that_cannot_be_standard_files() {
        assert_eq!(
            build(&wave(None, 0, Some(1e6)), &[1], None).unwrap_err().code(),
            "unsupported_channels",
            "通道数为 0 属于元数据不完整"
        );
        assert_eq!(
            build(&wave(None, 2, Some(1e6)), &[1, 2, 3], None)
                .unwrap_err()
                .code(),
            "sample_layout_mismatch",
            "3 个样点配 2 通道、每通道 3 点，串长度对不上"
        );
        assert!(
            build(&wave(None, 2, Some(1e6)), &[1, 2, 3], None)
                .unwrap_err()
                .message()
                .contains("数据不完整"),
            "拒绝理由要能讲清是数据长度问题"
        );
        assert_eq!(
            build(&wave(None, 1, None), &[1], None).unwrap_err().code(),
            "missing_sample_rate"
        );
        assert_eq!(
            build(&wave(None, 1, Some(1e6)), &[], None).unwrap_err().code(),
            "empty_samples"
        );
        let mut broken = wave(Some("昨天下午"), 1, Some(1e6));
        broken.received_at = "not-a-time".to_string();
        // 样点串长度先过关（每通道 3 点），才轮到时间基准不合法
        assert_eq!(build(&broken, &[1, 2, 3], None).unwrap_err().code(), "bad_clock");
    }
}
