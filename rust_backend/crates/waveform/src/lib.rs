//! 波形窗口与离线文件入口。包络只服务绘制；精确读值走原始样点。

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvelopeBin {
    pub start_index: usize,
    pub end_index_exclusive: usize,
    pub min: i32,
    pub max: i32,
    pub min_index: usize,
    pub max_index: usize,
}

pub fn envelope(
    samples: &[i32],
    start: usize,
    end_exclusive: usize,
    max_bins: usize,
) -> Vec<EnvelopeBin> {
    let end = end_exclusive.min(samples.len());
    let start = start.min(end);
    let span = end - start;
    if span == 0 {
        return Vec::new();
    }
    let bins = max_bins.clamp(1, span);
    let mut out = Vec::with_capacity(bins);
    for bin in 0..bins {
        let left = start + span * bin / bins;
        let mut right = start + span * (bin + 1) / bins;
        if right <= left {
            right = left + 1;
        }
        let slice = &samples[left..right];
        let mut min_v = slice[0];
        let mut max_v = slice[0];
        let mut min_i = left;
        let mut max_i = left;
        for (offset, value) in slice.iter().copied().enumerate() {
            if value < min_v {
                min_v = value;
                min_i = left + offset;
            }
            if value > max_v {
                max_v = value;
                max_i = left + offset;
            }
        }
        out.push(EnvelopeBin {
            start_index: left,
            end_index_exclusive: right,
            min: min_v,
            max: max_v,
            min_index: min_i,
            max_index: max_i,
        });
    }
    out
}

pub fn sample_at(samples: &[i32], index: usize) -> Option<i32> {
    samples.get(index).copied()
}

/// 极简 COMTRADE CFG/DAT（ASCII）写出与独立读回。不是历史简化 DAT 的别名。
pub fn write_comtrade_ascii(
    station: &str,
    samples: &[i32],
    sample_rate_hz: f64,
) -> (String, String) {
    let rate = if sample_rate_hz.is_finite() && sample_rate_hz > 0.0 {
        sample_rate_hz
    } else {
        1.0
    };
    let cfg = format!(
        "{station},fault-platform,1999\n1,1A,0D\n1,Ia,,,A,1,0,0,-32768,32767,1,1,S\n50\n1\n{rate},1\n01/01/2026,00:00:00.000000\n01/01/2026,00:00:00.000000\nASCII\n1\n"
    );
    let mut dat = String::new();
    for (index, value) in samples.iter().enumerate() {
        dat.push_str(&format!("{},{value}\n", index + 1));
    }
    (cfg, dat)
}

pub fn read_comtrade_ascii_dat(dat: &str) -> Vec<i32> {
    dat.lines()
        .filter(|line| !line.trim().is_empty())
        .filter_map(|line| line.split(',').nth(1)?.trim().parse::<i32>().ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn impulse_survives_envelope_and_exact_sample() {
        let mut samples = vec![0; 100];
        samples[37] = -32000;
        let bins = envelope(&samples, 0, samples.len(), 8);
        assert!(bins
            .iter()
            .any(|bin| bin.min == -32000 && bin.min_index == 37));
        assert_eq!(sample_at(&samples, 37), Some(-32000));
        assert_eq!(sample_at(&samples, 100), None);
    }

    #[test]
    fn comtrade_roundtrip() {
        let samples = vec![1, -2, 3];
        let (_cfg, dat) = write_comtrade_ascii("宁夏", &samples, 1_000_000.0);
        assert_eq!(read_comtrade_ascii_dat(&dat), samples);
    }
}
