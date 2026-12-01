//! 手动测距专用多通道录波解码；不落库，不复用单通道入库标定策略。
use algorithms::manual::Recording;
use chrono::{NaiveDate, NaiveDateTime};
const MAX_BYTES: usize = 12 * 1024 * 1024;
const MAX_POINTS: usize = 524288;

pub(super) fn decode(
    file: &super::RecordingFile,
    format: &str,
    interval_override: Option<f64>,
    prefer_header_rate: bool,
    protocol: &str,
) -> Result<(Recording, Vec<String>, i64, [String; 3]), String> {
    if !["gbt35721", "distributedLowPotential"].contains(&protocol) {
        return Err("不支持的通信规约；请选择GB/T 35721或分布式低电位接入通信规约".into());
    }
    if interval_override.is_some_and(|v| !v.is_finite() || v <= 0.0) {
        return Err("采样间隔必须为有限正数".into());
    }
    let text = file.data_hex.trim();
    if text.len() > MAX_BYTES * 2 {
        return Err("单文件不得超过12MB".into());
    }
    if text.len() % 2 != 0 {
        return Err("文件十六进制长度必须为偶数".into());
    }
    let mut bytes = Vec::with_capacity(text.len() / 2);
    for pair in text.as_bytes().chunks_exact(2) {
        let digit = |b: u8| match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        };
        bytes.push(
            (digit(pair[0]).ok_or("文件包含非十六进制字符")? << 4)
                | digit(pair[1]).ok_or("文件包含非十六进制字符")?,
        );
    }
    if bytes.is_empty() {
        return Err("录波文件为空".into());
    }
    match format.trim().to_ascii_uppercase().as_str() {
        "ALL" | "VALL" | ".ALL" | ".VALL" => {
            let w = domain::wave_all::decode_all(&bytes).map_err(|e| e.message())?;
            if w.data_length > MAX_POINTS {
                return Err("有效样点超过524288点".into());
            }
            let h = &w.header;
            let mut warnings = Vec::new();
            let single_slot_zero_padded = w.channels[1][..w.data_length].iter().all(|&x| x == 0)
                && w.channels[2][..w.data_length].iter().all(|&x| x == 0);
            if protocol == "gbt35721" {
                // 对齐仓库权威算法（signal_quality.py / ALG-PRJ-0722 / domain::wave_all）：
                // 站端 .all 头部 gps_frequency 在 [100, 100_000) 区间明确表示 kHz（如 624.97969 kHz）；
                // 仅当数值 < 100（如把 10 MHz 写成 10、1.25 MHz 写成 1.25）时才存在 MHz 单位丢失歧义。
                let ambiguous_mhz = h
                    .gps_frequency
                    .trim()
                    .parse::<f64>()
                    .is_ok_and(|v| v.is_finite() && v > 0.0 && v < 100.0);
                if single_slot_zero_padded || ambiguous_mhz {
                    warnings.push("GB/T上位机旧版ALL导出可能缺失采样频率单位及起点毫秒，且实测单通道写在A槽、其余两槽填零；本页面无法恢复已丢失的信息，建议优先使用COMTRADE文件".into());
                }
                if prefer_header_rate && interval_override.is_none() && ambiguous_mhz {
                    return Err("GB/T旧ALL头部频率小于100，可能丢失MHz单位，无法可靠推断采样间隔；请显式填写采样间隔或改用COMTRADE".into());
                }
            }
            let date = NaiveDate::from_ymd_opt(h.year as i32, h.month as u32, h.day as u32)
                .and_then(|d| d.and_hms_opt(h.hour as u32, h.minute as u32, h.second as u32));
            let micros = h
                .micro_second
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|v| v.is_finite() && *v >= 0.0 && *v < 1e6);
            let (seconds, frac) = match (date, micros) {
                (Some(d), Some(us)) => (d.and_utc().timestamp(), us / 1000.0),
                _ => {
                    warnings.push(
                        "ALL完整日期或微秒字段无效；缺少可信绝对时钟，不能进行双端时钟对齐".into(),
                    );
                    (0, 0.0)
                }
            };
            // 增强版与旧波峰法的Python入口不同，不能共用固定默认采样率。
            let dt = if let Some(dt) = interval_override {
                dt
            } else if prefer_header_rate {
                let header_dt = h
                    .gps_frequency
                    .trim()
                    .parse::<f64>()
                    .ok()
                    .filter(|v| v.is_finite() && *v > 0.0)
                    .map(|v| if v < 100_000.0 { v * 1000.0 } else { v })
                    .map(|hz| 1000.0 / hz)
                    .filter(|dt| dt.is_finite() && *dt > 0.0);
                match header_dt {
                    Some(dt) => dt,
                    None => {
                        warnings.push("ALL增强算法无法从GPS频率确定有效采样率，回退默认采样间隔0.001ms；请核实或显式覆盖".into());
                        0.001
                    }
                }
            } else {
                warnings.push(
                    "ALL按离线旧算法使用默认采样间隔0.001ms；请核实实际采样率或显式覆盖".into(),
                );
                0.001
            };
            let currents = std::array::from_fn(|p| {
                w.channels[p][..w.data_length]
                    .iter()
                    .map(|x| *x as f64)
                    .collect()
            });
            Ok((
                Recording {
                    currents,
                    sample_interval_ms: dt,
                    trigger_ms: frac,
                },
                warnings,
                seconds,
                ["A相".into(), "B相".into(), "C相".into()],
            ))
        }
        "COMTRADE" | "CFG" | "DAT" => comtrade(file, &bytes, interval_override),
        _ => Err("仅支持ALL/VALL或COMTRADE录波格式".into()),
    }
}
fn number(s: &str, label: &str) -> Result<f64, String> {
    s.trim()
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
        .ok_or_else(|| format!("{label}不是有限数字"))
}
fn integer(s: &str, label: &str) -> Result<usize, String> {
    s.trim()
        .parse::<usize>()
        .map_err(|_| format!("{label}不是非负整数"))
}
fn fields(s: &str) -> Vec<&str> {
    s.split(',').map(str::trim).collect()
}
fn stamp(s: &str) -> Result<(i64, f64), String> {
    let s = s.trim();
    let dt = ["%d/%m/%Y,%H:%M:%S%.f", "%Y-%m-%d,%H:%M:%S%.f"]
        .iter()
        .find_map(|fmt| NaiveDateTime::parse_from_str(s, fmt).ok())
        .ok_or("COMTRADE日期时刻格式无效，应为dd/mm/yyyy,hh:mm:ss.ffffff")?;
    Ok((
        dt.and_utc().timestamp(),
        dt.and_utc().timestamp_subsec_nanos() as f64 / 1e6,
    ))
}
struct Channel {
    phase: Option<usize>,
    explicitly_noncurrent: bool,
    single_current: bool,
    a: f64,
    b: f64,
    factor: f64,
}

fn comtrade(
    file: &super::RecordingFile,
    bytes: &[u8],
    interval_override: Option<f64>,
) -> Result<(Recording, Vec<String>, i64, [String; 3]), String> {
    let cfg = file.cfg.as_deref().ok_or("COMTRADE需要配套CFG文本")?;
    if cfg.len() > 1024 * 1024 {
        return Err("CFG文本超过1MB".into());
    }
    let lines: Vec<_> = cfg
        .trim_start_matches('\u{feff}')
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let mut cursor = 0;
    let mut next = || {
        let v = lines
            .get(cursor)
            .copied()
            .ok_or_else(|| "COMTRADE CFG声明不完整".to_string());
        cursor += 1;
        v
    };
    let head = fields(next()?);
    let rev = head.get(2).copied().unwrap_or("1991");
    if !["1991", "1999", "2013"].contains(&rev) {
        return Err(format!("不支持COMTRADE版本{rev}"));
    }
    let count = fields(next()?);
    if count.len() != 3 {
        return Err("CFG通道数声明必须为总数,模拟量A,数字量D".into());
    }
    let total = integer(count[0], "通道总数")?;
    let na = integer(
        count[1]
            .strip_suffix(['A', 'a'])
            .ok_or("模拟量数缺少A后缀")?,
        "模拟量通道数",
    )?;
    let nd = integer(
        count[2]
            .strip_suffix(['D', 'd'])
            .ok_or("数字量数缺少D后缀")?,
        "数字量通道数",
    )?;
    if na.checked_add(nd) != Some(total) || na == 0 || total > 4096 {
        return Err("模拟量/数字量通道数量不自洽或超限".into());
    }
    let mut channels = Vec::with_capacity(na);
    let mut raw_fallback = true;
    for i in 0..na {
        let f = fields(next()?);
        if f.len() < 10 || integer(f[0], "模拟量序号")? != i + 1 {
            return Err("模拟量声明缺字段或序号不连续".into());
        }
        let name = f[1].to_uppercase().replace([' ', '_', '-'], "");
        let unit = f[4].to_uppercase();
        let current_unit = matches!(unit.as_str(), "A" | "KA" | "MA" | "AMP" | "AMPS");
        let voltage = matches!(unit.as_str(), "V" | "KV" | "MV");
        let raw_name =
            name == format!("CH{}", i + 1) || name == "RAW" || name == format!("RAW{}", i + 1);
        raw_fallback &= raw_name && matches!(unit.as_str(), "" | "RAW");
        let label = match name.as_str() {
            "IA" | "A相电流" => Some(0),
            "IB" | "B相电流" => Some(1),
            "IC" | "C相电流" => Some(2),
            _ => None,
        };
        let phase = if voltage {
            None
        } else if current_unit {
            label.or(match f[2].to_uppercase().as_str() {
                "A" => Some(0),
                "B" => Some(1),
                "C" => Some(2),
                _ => None,
            })
        } else if unit.is_empty() || unit == "RAW" || unit == "COUNT" {
            label
        } else {
            None
        };
        let factor = match unit.as_str() {
            "KA" => 1000.0,
            "MA" => 0.001,
            _ => 1.0,
        };
        let a = number(f[5], "模拟量a标定系数")?;
        let b = number(f[6], "模拟量b标定系数")?;
        if a == 0.0 {
            return Err("模拟量a标定系数不可为0".into());
        }
        channels.push(Channel {
            phase,
            explicitly_noncurrent: voltage,
            single_current: current_unit
                || (name == "CH1TW" && unit == "COUNT" && f[2].eq_ignore_ascii_case("N")),
            a,
            b,
            factor,
        });
    }
    let mut warnings = Vec::new();
    let mut phase_labels = ["A相".into(), "B相".into(), "C相".into()];
    let unmarked_single =
        na == 1 && channels[0].phase.is_none() && (channels[0].single_current || raw_fallback);
    if unmarked_single {
        channels[0].phase = Some(0);
        phase_labels[0] = "未标相（单通道）".into();
        warnings.push("文件仅含未标相单通道电流，放入内部通道槽0供测距使用，不代表物理A相；无法还原三相，另外两槽填零".into());
    }
    if raw_fallback && na <= 3 && !unmarked_single {
        for (p, ch) in channels.iter_mut().enumerate() {
            ch.phase = Some(p);
        }
        warnings
            .push("RAW/ch1-3通道缺少物理相别声明；按文件通道顺序映射A/B/C相，请人工核实".into());
    }
    let mut selected = [None; 3];
    for (i, ch) in channels.iter().enumerate() {
        if let Some(p) = ch.phase {
            if selected[p].replace(i).is_some() {
                return Err(format!(
                    "{}相存在多个电流通道，无法自动选择",
                    ["A", "B", "C"][p]
                ));
            }
        }
    }
    if selected.iter().all(Option::is_none) {
        return Err("未发现明确的三相电流通道；不能把电压或不明模拟量当作电流".into());
    }
    if na > 3
        && channels
            .iter()
            .any(|c| c.phase.is_none() && !c.explicitly_noncurrent)
    {
        return Err("超过3个模拟量且含不明相别/物理量通道，无法可靠映射三相电流".into());
    }
    for p in 0..3 {
        if selected[p].is_none() {
            warnings.push(format!("缺少{}相电流通道，该相填零", ["A", "B", "C"][p]));
        }
    }
    for i in 0..nd {
        let f = fields(next()?);
        if f.len() < 2 || integer(f[0], "数字量序号")? != i + 1 {
            return Err("数字量声明缺字段或序号不连续".into());
        }
    }
    let hz = number(next()?, "工频")?;
    if hz <= 0.0 {
        return Err("工频必须为正数".into());
    }
    if integer(next()?, "采样率段数")? != 1 {
        return Err("当前只支持单一固定采样率；多采样率或无采样率声明明确拒绝".into());
    }
    let rate = fields(next()?);
    if rate.len() != 2 {
        return Err("采样率段必须为rate,end_sample".into());
    }
    let fs = number(rate[0], "采样率")?;
    let count = integer(rate[1], "有效样点数")?;
    if fs <= 0.0 || !(1000.0 / fs).is_finite() || count == 0 || count > MAX_POINTS {
        return Err("采样率必须为正数，且有效样点为1..524288".into());
    }
    let start = stamp(next()?)?;
    let _trigger = stamp(next()?)?;
    let kind = next()?.to_ascii_uppercase();
    if !["ASCII", "A", "BINARY", "B", "BINARY32", "FLOAT32"].contains(&kind.as_str()) {
        return Err(format!("不支持DAT编码{kind}"));
    }
    let mult = if rev == "1991" {
        1.0
    } else {
        number(next()?, "时间倍率")?
    };
    if mult <= 0.0 {
        return Err("时间倍率必须为正数".into());
    }
    if rev == "2013" {
        if let Some(line) = lines.get(cursor) {
            let codes = fields(line);
            let code = codes[0].to_uppercase();
            if !matches!(code.as_str(), "UTC" | "+0H" | "+00:00" | "0" | "") {
                return Err("2013 COMTRADE非UTC时间代码暂不支持；请先转换成统一UTC时基".into());
            }
        }
    }
    let mut currents: [Vec<f64>; 3] = std::array::from_fn(|_| Vec::with_capacity(count));
    let mut stamps = Vec::with_capacity(count);
    let mut add = |seq: usize, time: f64, values: &[f64]| -> Result<(), String> {
        if seq != stamps.len() + 1 {
            return Err("DAT样点序号必须从1连续递增".into());
        }
        if !time.is_finite() || time < 0.0 {
            return Err("DAT时间戳必须为有限非负数".into());
        }
        let scaled_time = time * mult;
        if !scaled_time.is_finite() {
            return Err("DAT时间戳乘倍率后溢出".into());
        }
        stamps.push(scaled_time);
        for p in 0..3 {
            let v = match selected[p] {
                Some(i) => (values[i] * channels[i].a + channels[i].b) * channels[i].factor,
                None => 0.0,
            };
            if !v.is_finite() {
                return Err("电流标定结果不是有限数值".into());
            }
            currents[p].push(v);
        }
        Ok(())
    };
    if matches!(kind.as_str(), "ASCII" | "A") {
        let text = std::str::from_utf8(bytes).map_err(|_| "ASCII DAT不是有效UTF-8/ASCII文本")?;
        for (row_index, line) in text.lines().filter(|s| !s.trim().is_empty()).enumerate() {
            if row_index >= count {
                return Err("DAT样点数超过CFG声明".into());
            }
            let f = fields(line);
            if f.len() != 2 + na + nd {
                return Err("ASCII DAT字段数必须等于序号+时间戳+模拟量+数字量".into());
            }
            let seq = integer(f[0], "DAT样点序号")?;
            let time = number(f[1], "DAT时间戳")?;
            let values = f[2..2 + na]
                .iter()
                .map(|s| number(s, "模拟量样点"))
                .collect::<Result<Vec<_>, _>>()?;
            for d in &f[2 + na..] {
                if !["0", "1"].contains(d) {
                    return Err("ASCII数字量必须为0或1".into());
                }
            }
            add(seq, time, &values)?;
        }
    } else {
        let width = if matches!(kind.as_str(), "BINARY" | "B") {
            2
        } else {
            4
        };
        let record_len = 8 + na * width + nd.div_ceil(16) * 2;
        if bytes.len() != count * record_len {
            return Err("二进制DAT长度与CFG样点数/通道数不符（包含数字量word）".into());
        }
        for row in bytes.chunks_exact(record_len) {
            let seq = u32::from_le_bytes(row[0..4].try_into().unwrap()) as usize;
            let time = u32::from_le_bytes(row[4..8].try_into().unwrap()) as f64;
            let mut values = Vec::with_capacity(na);
            for i in 0..na {
                let off = 8 + i * width;
                values.push(if width == 2 {
                    i16::from_le_bytes(row[off..off + 2].try_into().unwrap()) as f64
                } else if kind == "BINARY32" {
                    i32::from_le_bytes(row[off..off + 4].try_into().unwrap()) as f64
                } else {
                    f32::from_le_bytes(row[off..off + 4].try_into().unwrap()) as f64
                });
            }
            if values.iter().any(|v| !v.is_finite()) {
                return Err("DAT包含非有限模拟量样点".into());
            }
            add(seq, time, &values)?;
        }
    }
    if stamps.len() != count {
        return Err(format!("DAT样点数{}与CFG声明{count}不符", stamps.len()));
    }
    let step_us = 1e6 / fs;
    let quant = mult.max(1e-6) * 1.1;
    if !quant.is_finite() {
        return Err("DAT时间倍率过大".into());
    }
    for i in 0..count {
        if i > 0 && stamps[i] < stamps[i - 1] {
            return Err("DAT时间戳出现倒退".into());
        }
        if (stamps[i] - stamps[0] - i as f64 * step_us).abs() > quant + step_us * 1e-6 {
            return Err("DAT时间戳不是CFG采样率所声明的等间隔序列".into());
        }
    }
    let base_frac = start.1 + stamps[0] / 1000.0;
    let extra_secs = (base_frac / 1000.0).floor() as i64;
    let frac = base_frac - extra_secs as f64 * 1000.0;
    if !(0.0..1000.0).contains(&frac) {
        return Err("DAT时间基准超出可表示范围".into());
    }
    let dt = interval_override.unwrap_or(1000.0 / fs);
    if interval_override.is_some() {
        warnings.push("已显式覆盖COMTRADE采样间隔；原DAT时间戳仍按CFG采样率校验".into());
    }
    Ok((
        Recording {
            currents,
            sample_interval_ms: dt,
            trigger_ms: frac,
        },
        warnings,
        start
            .0
            .checked_add(extra_secs)
            .ok_or("DAT时间基准秒数溢出")?,
        phase_labels,
    ))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn real_flutter_export_single_channel_count_keeps_identity_and_rate() {
        // 夹具由外部Flutter测试直接调用E:/gbt35721-/flutter_client/lib/export/
        // comtrade_packager.dart的buildComtrade及verifyComtradeArtifact生成。
        // 保留设备原始count，不能把CFG的primary=2500再乘到原始点上。
        let cfg = include_str!("fixtures/flutter_gbt35721_single_channel.cfg");
        let hex = include_str!("fixtures/flutter_gbt35721_single_channel.dat.hex");
        for protocol in ["gbt35721", "distributedLowPotential"] {
            let f = super::super::RecordingFile {
                name: "WFL25-20260705001.dat".into(),
                cfg: Some(cfg.into()),
                data_hex: hex.into(),
            };
            let (r, w, sec, labels) = decode(&f, "COMTRADE", None, true, protocol).unwrap();
            assert_eq!(r.currents[0], vec![-25.0, 0.0, 32767.0, -32768.0]);
            assert_eq!(r.currents[1], vec![0.0; 4]);
            assert_eq!(r.currents[2], vec![0.0; 4]);
            assert_eq!(r.sample_interval_ms, 0.0001);
            assert_eq!(r.trigger_ms, 96.522);
            assert!(sec > 0);
            assert_eq!(labels[0], "未标相（单通道）");
            assert!(w.iter().any(|s| s.contains("单通道")));
        }
    }
    #[test]
    fn low_potential_standard_current_files_keep_declared_phase_or_unmarked_label() {
        let data = b"1,0,1,2,3\n2,1000,2,3,4\n3,2000,3,4,5\n".to_vec();
        let c = cfg("ASCII", 0).replace(",,A,", ",,count,");
        let (r, _, _, labels) = decode(
            &file(c, data),
            "COMTRADE",
            None,
            true,
            "distributedLowPotential",
        )
        .unwrap();
        assert_eq!(r.currents[0], vec![1.5, 2.0, 2.5]);
        assert_eq!(labels, ["A相", "B相", "C相"]);
        let c="站,设备,1999\n1,1A,0D\n1,I,N,,A,1,0,0,-32768,32767,1,1,P\n50\n1\n1000,3\n01/01/2026,00:00:00.000000\n01/01/2026,00:00:00.000000\nASCII\n1\n";
        let (r, _, _, labels) = decode(
            &file(c.into(), b"1,0,1.5\n2,1000,-2.5\n3,2000,3.5\n".to_vec()),
            "COMTRADE",
            None,
            true,
            "distributedLowPotential",
        )
        .unwrap();
        assert_eq!(r.currents[0], vec![1.5, -2.5, 3.5]);
        assert_eq!(labels[0], "未标相（单通道）");
    }
    #[test]
    fn all_enhanced_prefers_exact_header_rate_legacy_keeps_default() {
        let mut bytes = b"1 2 2026 1 1 0 0 0 0 5000 1 0 0 0 0 0 \r\n".to_vec();
        bytes.extend([0, 128, 1, 128, 2, 128]);
        let f = file(String::new(), bytes);
        let (enhanced, _, _, _) = decode(&f, "ALL", None, true, "gbt35721").unwrap();
        let (legacy, _, _, _) = decode(&f, "ALL", None, false, "gbt35721").unwrap();
        assert_eq!(enhanced.sample_interval_ms, 0.0002);
        assert_eq!(legacy.sample_interval_ms, 0.001);
        let (overridden, _, _, _) = decode(&f, "ALL", Some(0.002), true, "gbt35721").unwrap();
        assert_eq!(overridden.sample_interval_ms, 0.002);
        for (gps, expected) in [
            ("624.98694", 0.0016000334342986433),
            ("625000", 0.0016),
            ("0", 0.001),
            ("NaN", 0.001),
        ] {
            let mut bytes = format!("1 2 2026 1 1 0 0 0 0 {gps} 1 0 0 0 0 0 \r\n").into_bytes();
            bytes.extend([0, 128, 1, 128, 2, 128]);
            let (r, w, _, _) = decode(
                &file(String::new(), bytes),
                "ALL",
                None,
                true,
                "distributedLowPotential",
            )
            .unwrap();
            assert!((r.sample_interval_ms - expected).abs() < 1e-15);
            if gps == "0" || gps == "NaN" {
                assert!(w.iter().any(|s| s.contains("GPS频率")));
            }
        }
    }
    fn file(cfg: String, data: Vec<u8>) -> super::super::RecordingFile {
        super::super::RecordingFile {
            name: "测试.dat".into(),
            data_hex: data.iter().map(|b| format!("{b:02x}")).collect(),
            cfg: Some(cfg),
        }
    }
    #[test]
    fn gbt_old_all_requires_explicit_interval_when_unit_is_ambiguous() {
        let mut bytes = b"1 2 2026 1 1 0 0 0 0 10 1 0 0 0 0 0 \n".to_vec();
        bytes.extend([0, 128, 0, 128, 0, 128]);
        let f = file(String::new(), bytes);
        let error = decode(&f, "ALL", None, true, "gbt35721").unwrap_err();
        assert!(error.contains("MHz"));
        let (r, w, _, _) = decode(&f, "ALL", Some(0.0001), true, "gbt35721").unwrap();
        assert_eq!(r.sample_interval_ms, 0.0001);
        assert!(w.iter().any(|s| s.contains("毫秒")));
        let (r, _, _, labels) = decode(&f, "ALL", None, true, "distributedLowPotential").unwrap();
        assert_eq!(r.sample_interval_ms, 0.1);
        assert_eq!(labels, ["A相", "B相", "C相"]);
        // 站端标准三相 625kHz 录波（如杨马线 624.97969）在两种规约下均应按 kHz 正常解析，不得误判拦截
        let mut ym = b"132 3 2014 4 23 23 17 53 12272.10 624.97969 0 0 1 4.74 5.97 8.60 \n".to_vec();
        ym.extend([1, 128, 2, 128, 3, 128]);
        let ym_file = file(String::new(), ym);
        for proto in ["gbt35721", "distributedLowPotential"] {
            let (rec, warn, _, _) = decode(&ym_file, "ALL", None, true, proto).unwrap();
            assert!((rec.sample_interval_ms - 1.0 / 624.97969).abs() < 1e-12);
            assert!(warn.is_empty());
        }
        assert!(decode(&f, "ALL", None, false, "unknown").is_err());
    }
    fn cfg(kind: &str, digital: usize) -> String {
        format!("站,装置,1999\n{},3A,{}D\n1,IA,A,,A,0.5,1,0,-32768,32767,1,1,P\n2,IB,B,,A,2,-1,0,-32768,32767,1,1,P\n3,IC,C,,A,1,0,0,-32768,32767,1,1,P\n{}50\n1\n1000,3\n31/12/2025,23:59:59.999000\n01/01/2026,00:00:00.001000\n{kind}\n1\n",3+digital,digital,(0..digital).map(|i|format!("{},D{},,,0\n",i+1,i+1)).collect::<String>())
    }
    #[test]
    fn ascii_calibration_keeps_decimals_and_digital() {
        let f = file(
            cfg("ASCII", 1),
            b"1,0,1.5,2.25,-3.5,1\n2,1000,2.5,3.25,-4.5,0\n3,2000,3.5,4.25,-5.5,1\n".to_vec(),
        );
        let (r, _, _, _) = decode(&f, "COMTRADE", None, false, "gbt35721").unwrap();
        assert_eq!(r.currents[0], vec![1.75, 2.25, 2.75]);
        assert_eq!(r.currents[1], vec![3.5, 5.5, 7.5]);
        assert_eq!(r.sample_interval_ms, 1.0);
        let earlier = file(
            cfg("ASCII", 0).replace("31/12/2025,23:59:59.999000", "31/12/2025,23:59:59.998000"),
            b"1,0,1,2,3\n2,1000,2,3,4\n3,2000,3,4,5\n".to_vec(),
        );
        let (e, _, _, _) = decode(&earlier, "COMTRADE", None, false, "gbt35721").unwrap();
        assert!((r.trigger_ms - e.trigger_ms - 1.0).abs() < 1e-6);
    }
    #[test]
    fn binary_variants_skip_digital_words() {
        for kind in ["BINARY", "BINARY32", "FLOAT32"] {
            let mut bytes = Vec::new();
            for i in 0..3u32 {
                bytes.extend((i + 1).to_le_bytes());
                bytes.extend((i * 1000).to_le_bytes());
                for v in [2, 3, -4] {
                    match kind {
                        "BINARY" => bytes.extend((v as i16).to_le_bytes()),
                        "BINARY32" => bytes.extend((v as i32).to_le_bytes()),
                        _ => bytes.extend((v as f32 + 0.25).to_le_bytes()),
                    }
                }
                bytes.extend(1u16.to_le_bytes());
            }
            let (r, _, _, _) = decode(
                &file(cfg(kind, 1), bytes),
                "COMTRADE",
                None,
                false,
                "gbt35721",
            )
            .unwrap();
            assert_eq!(
                r.currents[0][0],
                if kind == "FLOAT32" { 2.125 } else { 2.0 }
            );
            assert_eq!(r.currents[1][2], if kind == "FLOAT32" { 5.5 } else { 5.0 });
        }
    }
    #[test]
    fn malformed_and_nonuniform_rejected() {
        let d = b"1,0,1,2,3\n2,1000,2,3,4\n3,5000,3,4,5\n".to_vec();
        assert!(decode(
            &file(cfg("ASCII", 0), d),
            "COMTRADE",
            None,
            false,
            "gbt35721"
        )
        .is_err());
        let f = file(
            cfg("ASCII", 0).replace("\n1\n1000,3", "\n2\n1000,2\n2000,3"),
            b"".to_vec(),
        );
        assert!(decode(&f, "COMTRADE", None, false, "gbt35721").is_err());
        let f = file(
            cfg("ASCII", 0)
                .replace(",A,0.5", ",V,0.5")
                .replace(",A,2", ",V,2")
                .replace(",A,1,0", ",V,1,0"),
            b"1,0,1,2,3\n2,1000,1,2,3\n3,2000,1,2,3\n".to_vec(),
        );
        assert!(decode(&f, "COMTRADE", None, false, "gbt35721").is_err());
    }
    #[test]
    fn all_keeps_fraction_and_cross_day_clock() {
        fn all(date: &str, us: &str) -> super::super::RecordingFile {
            let mut bytes = format!("1 2 {date} {us} 1000 1 0 0 0 0 0 \r\n").into_bytes();
            bytes.extend([0, 128, 1, 128, 2, 128]);
            let mut f = file(String::new(), bytes);
            f.cfg = None;
            f
        }
        let (a, w, sa, _) = decode(
            &all("2025 12 31 23 59 59", "999999.1234"),
            "ALL",
            None,
            false,
            "gbt35721",
        )
        .unwrap();
        let (b, _, sb, _) = decode(
            &all("2026 1 1 0 0 0", "0.2345"),
            "ALL",
            Some(0.0016),
            false,
            "gbt35721",
        )
        .unwrap();
        assert_eq!(a.currents[0].len(), 1);
        assert_eq!(a.currents[1], vec![1.0]);
        assert_eq!(a.currents[2], vec![2.0]);
        assert!(
            ((sb - sa) as f64 * 1000.0 + b.trigger_ms - a.trigger_ms - 0.0011111).abs() < 1e-10
        );
        assert!(!w.is_empty());
        assert_eq!(b.sample_interval_ms, 0.0016);
    }
    #[test]
    fn versions_raw_and_missing_phase() {
        let payload =
            b"1,0,1.25,2.5,-3.75\n2,1000,2.25,3.5,-4.75\n3,2000,3.25,4.5,-5.75\n".to_vec();
        for rev in ["1991", "1999", "2013"] {
            let mut c = cfg("ASCII", 0).replace("1999", rev);
            if rev == "1991" {
                c = c.trim_end_matches("1\n").to_string();
            }
            if rev == "2013" {
                c.push_str("UTC,UTC\nA,0\n");
            }
            let (r, _, _, _) = decode(
                &file(c, payload.clone()),
                "COMTRADE",
                None,
                false,
                "gbt35721",
            )
            .unwrap();
            assert_eq!(r.currents[2][0], -3.75);
        }
        let raw = cfg("ASCII", 0)
            .replace("IA,A,,A", "ch1,,,RAW")
            .replace("IB,B,,A", "ch2,,,RAW")
            .replace("IC,C,,A", "ch3,,,RAW");
        let (r, w, _, _) = decode(
            &file(raw, payload.clone()),
            "COMTRADE",
            None,
            false,
            "gbt35721",
        )
        .unwrap();
        assert_eq!(r.currents[0][0], 1.625);
        assert!(w.iter().any(|s| s.contains("顺序")));
        let missing = cfg("ASCII", 0).replace("IC,C,,A", "VC,C,,V");
        let (r, w, _, _) =
            decode(&file(missing, payload), "COMTRADE", None, false, "gbt35721").unwrap();
        assert_eq!(r.currents[2], vec![0.0; 3]);
        assert!(w.iter().any(|s| s.contains("C相")));
    }
    #[test]
    fn timestamp_quantization_and_hex_validation() {
        let c = cfg("ASCII", 0).replace("1000,3", "1250000,3");
        let payload = b"1,0,1,2,3\n2,1,2,3,4\n3,2,3,4,5\n".to_vec();
        let (r, _, _, _) = decode(&file(c, payload), "COMTRADE", None, false, "gbt35721").unwrap();
        assert_eq!(r.sample_interval_ms, 0.0008);
        let mut f = file(cfg("ASCII", 0), vec![]);
        for hex in ["0", "xy", "00 1"] {
            f.data_hex = hex.into();
            assert!(decode(&f, "COMTRADE", None, false, "gbt35721").is_err());
        }
    }
    #[test]
    fn mixed_voltage_current_and_unknown_extra_channel() {
        let c = cfg("ASCII", 0)
            .replace("3,3A,0D", "4,4A,0D")
            .replace("\n50\n", "\n4,UA,A,,V,1,0,0,-32768,32767,1,1,P\n50\n");
        let data = b"1,0,1,2,3,220\n2,1000,2,3,4,221\n3,2000,3,4,5,222\n".to_vec();
        let (r, _, _, _) = decode(
            &file(c.clone(), data.clone()),
            "COMTRADE",
            None,
            false,
            "gbt35721",
        )
        .unwrap();
        assert_eq!(r.currents[2], vec![3.0, 4.0, 5.0]);
        assert!(decode(
            &file(c.replace("UA,A,,V", "未知,,,RAW"), data),
            "COMTRADE",
            None,
            false,
            "gbt35721"
        )
        .is_err());
    }
}
