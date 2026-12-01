//! 故障包：把一次故障的记录、测距结果、区间、类型判断和波形打包成一个 ZIP。
//!
//! 现场取证的现实是「一次故障散在库里」：记录在 `fault_records`、区间在 `fault_spans`、
//! 类型判断在 `fault_type_judgements`、波形在 `waves`（原始样点串，没有文件）。这里把它们
//! 收成一个可直接归档/发给厂家的压缩包。
//!
//! 口径（写进 manifest 与 README，页面上也照抄）：
//! - 波形用 COMTRADE 1999 ASCII 现渲染，不改原始样点，也不做滤波/重采样；
//! - 渲染不了的波形不猜：列进 `skipped` 并写明错误码，其余照常打包；
//! - 测距结果取「故障记录字段」（复核前值），逐端算法原始输出目前没有入库，不伪造。

use std::fmt::Write as _;

use domain::{FaultRecord, WaveMetadata};
use serde_json::{json, Value};

use crate::comtrade;
use crate::report_docx::zip_stored;

/// 包格式版本：字段增删时改这里，消费方据此判断兼容性。
pub const FAULT_PACKAGE_VERSION: &str = "fault-package-1";

pub const FAULT_PACKAGE_CALIBER: &str = "故障包由服务端现渲染：波形按 COMTRADE 1999 ASCII 导出原始样点（不改样点、不重采样），测距结果取故障记录字段（复核前值），渲染不了的波形列进 manifest 的 skipped 并注明错误码，不猜测补齐。";

/// 一条准备进包的波形：元数据 + 交错样点串 + 线路名（只影响 `.cfg` 的厂站名）。
pub struct PackageWave {
    pub wave: WaveMetadata,
    pub samples: Vec<i32>,
    pub line_name: Option<String>,
}

/// 一条渲染不了、但必须在 manifest 里如实交代的波形。
#[derive(serde::Serialize)]
pub struct SkippedWave {
    pub wave_id: String,
    pub code: String,
    pub reason: String,
}

struct Entry {
    name: String,
    bytes: Vec<u8>,
}

pub struct FaultPackage {
    pub file_name: String,
    pub bytes: Vec<u8>,
    pub digest: String,
    pub entry_count: usize,
}

/// 渲染整份故障包。`missing` 是在 `wave_file_ids` 里但库里查不到的波形 id。
pub fn build(
    record: &FaultRecord,
    span: Option<&Value>,
    type_judgement: Option<&Value>,
    waves: Vec<PackageWave>,
    missing: &[String],
    generated_at: &str,
) -> Result<FaultPackage, String> {
    let mut entries: Vec<Entry> = Vec::new();
    let mut skipped: Vec<SkippedWave> = Vec::new();
    let mut exported: Vec<Value> = Vec::new();

    for PackageWave {
        wave,
        samples,
        line_name,
    } in waves
    {
        match comtrade::build(&wave, &samples, line_name.as_deref()) {
            Ok(files) => {
                exported.push(json!({
                    "wave_id": wave.wave_id,
                    "device_id": wave.device_id,
                    "file_base": files.file_base,
                    "channel_ids": files.channel_ids,
                    "channel_count": files.channel_count(),
                    "sample_count": files.sample_count,
                    "sample_rate_hz": files.sample_rate_hz,
                    "start_at": files.start_at,
                    "cfg_digest": files.cfg_digest,
                    "dat_digest": files.dat_digest,
                }));
                entries.push(Entry {
                    name: format!("waves/{}/{}/{}.cfg", persistence::sha256_hex(wave.wave_id.as_bytes()), files.file_base, files.file_base),
                    bytes: files.cfg.into_bytes(),
                });
                entries.push(Entry {
                    name: format!("waves/{}/{}/{}.dat", persistence::sha256_hex(wave.wave_id.as_bytes()), files.file_base, files.file_base),
                    bytes: files.dat.into_bytes(),
                });
            }
            Err(error) => skipped.push(SkippedWave {
                wave_id: wave.wave_id,
                code: error.code().to_string(),
                reason: error.message(),
            }),
        }
    }

    // 查不到的波形单独记一笔：这通常说明台账里的 wave_file_ids 指向了已被清理的波形。
    for wave_id in missing {
        skipped.push(SkippedWave {
            wave_id: wave_id.clone(),
            code: "wave_not_found".to_string(),
            reason: "故障记录里登记了这个波形 id，但波形库里已经查不到".to_string(),
        });
    }

    let result = json!({
        "source": "fault_records",
        "fault_id": record.record_id,
        "occurred_at": record.occurred_at,
        "line": record.line,
        "line_id": record.line_id,
        "fault_type": record.fault_type,
        "distance_km": record.distance_km,
        "distance_a_km": record.distance_a_km,
        "distance_b_km": record.distance_b_km,
        "confidence": record.confidence,
        "status": record.status,
        "review_note": record.review_note,
        "review_revision": record.review_revision,
        "span": span.cloned(),
        "type_judgement": type_judgement.cloned(),
        "caliber": "测距结果取故障记录字段（复核前值）；逐端算法原始输出尚未入库，包内不提供。",
    });

    entries.push(Entry {
        name: "fault.json".to_string(),
        bytes: to_pretty(&json!(record)),
    });
    entries.push(Entry {
        name: "result.json".to_string(),
        bytes: to_pretty(&result),
    });
    if let Some(span) = span {
        entries.push(Entry {
            name: "span.json".to_string(),
            bytes: to_pretty(span),
        });
    }
    if let Some(type_judgement) = type_judgement {
        entries.push(Entry {
            name: "type_judgement.json".to_string(),
            bytes: to_pretty(type_judgement),
        });
    }

    let manifest_entries: Vec<Value> = entries
        .iter()
        .map(|entry| {
            json!({
                "name": entry.name,
                "bytes": entry.bytes.len(),
                "sha256": persistence::sha256_hex(&entry.bytes),
            })
        })
        .collect();
    let manifest = json!({
        "package_version": FAULT_PACKAGE_VERSION,
        "generated_at": generated_at,
        "fault_id": record.record_id,
        "caliber": FAULT_PACKAGE_CALIBER,
        "counts": {
            "files": entries.len(),
            "waves": exported.len(),
            "skipped": skipped.len(),
        },
        "waves": exported,
        "skipped": skipped,
        "files": manifest_entries,
    });
    entries.insert(0, Entry {
        name: "README.txt".to_string(),
        bytes: readme(record).into_bytes(),
    });
    entries.insert(0, Entry {
        name: "manifest.json".to_string(),
        bytes: to_pretty(&manifest),
    });

    let pairs: Vec<(&str, Vec<u8>)> = entries
        .iter()
        .map(|entry| (entry.name.as_str(), entry.bytes.clone()))
        .collect();
    let bytes = zip_stored(&pairs, generated_at).map_err(|error| format!("打包失败：{error}"))?;
    let digest = persistence::sha256_hex(&bytes);
    let entry_count = entries.len();
    Ok(FaultPackage {
        file_name: format!("fault-{}.zip", record.record_id),
        bytes,
        digest,
        entry_count,
    })
}

fn to_pretty(value: &Value) -> Vec<u8> {
    let mut text = serde_json::to_string_pretty(value).unwrap_or_else(|_| "{}".to_string());
    text.push('\n');
    text.into_bytes()
}

fn readme(record: &FaultRecord) -> String {
    let mut text = String::new();
    let _ = writeln!(
        text,
        "故障包：{}（{}）",
        record.record_id, record.occurred_at
    );
    let _ = writeln!(text, "线路：{}", record.line);
    let _ = writeln!(text);
    let _ = writeln!(text, "包内文件：");
    let _ = writeln!(text, "  manifest.json       包清单：每个文件的字节数与 sha256、波形清单、未导出清单");
    let _ = writeln!(text, "  fault.json          故障记录原样（含复核状态与备注）");
    let _ = writeln!(text, "  result.json         测距结果视图（距离、置信度、区间、类型判断）");
    let _ = writeln!(text, "  span.json           杆塔区间（有台账时才有）");
    let _ = writeln!(text, "  type_judgement.json 故障类型判断（有诊断记录时才有）");
    let _ = writeln!(text, "  waves/*.cfg|.dat    COMTRADE 1999 ASCII，按波形逐个导出原始样点");
    let _ = writeln!(text);
    let _ = writeln!(text, "口径：{FAULT_PACKAGE_CALIBER}");
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wave(wave_id: &str, channel_count: u8, sample_count: u64) -> WaveMetadata {
        WaveMetadata {
            wave_id: wave_id.to_string(),
            device_id: "dev-a".to_string(),
            packet_type: 1,
            wave_kind: "traveling_wave_current".to_string(),
            profile: "cepri".to_string(),
            encoding: "i16_be_single".to_string(),
            channel_count,
            sample_count,
            sample_rate_hz: Some(1_000_000.0),
            sample_rate_source: "frame".to_string(),
            ratio_u32: Some(1000),
            gps_valid: true,
            clock_text: Some("2026-10-19T11:00:01.250+08:00".to_string()),
            integrity: "complete".to_string(),
            pack_status: None,
            raw_digest: format!("digest-{wave_id}"),
            received_at: "2026-10-19T03:00:02+00:00".to_string(),
        }
    }

    fn record(wave_ids: Value) -> FaultRecord {
        FaultRecord {
            record_id: "f-1".to_string(),
            occurred_at: "2026-10-19T03:00:00+00:00".to_string(),
            line: "甲线 220kV".to_string(),
            line_id: Some("line-a".to_string()),
            fault_type: "single_phase_ground".to_string(),
            distance_km: Some(12.5),
            distance_a_km: Some(12.5),
            distance_b_km: Some(7.5),
            confidence: Some(0.91),
            status: "confirmed".to_string(),
            wave_file_ids: wave_ids,
            review_note: "现场复核一致".to_string(),
            review_revision: 2,
        }
    }

    fn entry_names(package: &FaultPackage) -> Vec<String> {
        // ZIP 中央目录里的名字以「文件名 + UTF-8」形式出现，直接按字节搜即可。
        let text = String::from_utf8_lossy(&package.bytes).to_string();
        let mut names: Vec<String> = Vec::new();
        for candidate in [
            "manifest.json",
            "README.txt",
            "fault.json",
            "result.json",
            "span.json",
        ] {
            if text.contains(candidate) {
                names.push(candidate.to_string());
            }
        }
        names
    }

    #[test]
    fn package_contains_record_result_and_comtrade_entries() {
        let record = record(json!(["wave-a"]));
        let span = json!({"from_tower": 12, "to_tower": 13});
        let waves = vec![PackageWave {
            wave: wave("wave-a", 1, 5),
            samples: vec![100, 120, 130, 9_000, 12_000],
            line_name: Some("甲线 220kV".to_string()),
        }];
        let package = build(
            &record,
            Some(&span),
            None,
            waves,
            &[],
            "2026-10-20T03:15:00+00:00",
        )
        .expect("故障包应当渲染成功");

        let names = entry_names(&package);
        for expected in ["manifest.json", "README.txt", "fault.json", "result.json", "span.json"] {
            assert!(names.contains(&expected.to_string()), "缺少条目 {expected}");
        }
        let text = String::from_utf8_lossy(&package.bytes);
        // 波形文件名由「厂站名-波形 id 前 8 位」决定，用后缀断言而不是写死中文厂站名。
        assert!(text.contains("waves/"), "波形应当放在 waves/ 目录下");
        assert!(text.contains(".cfg") && text.contains(".dat"), "COMTRADE 两个文件都要有");
        assert_eq!(package.file_name, "fault-f-1.zip");
        assert!(package.bytes.starts_with(b"PK\x03\x04"), "必须是 ZIP 头");
        assert_eq!(package.digest.len(), 64);
        // manifest + README + fault/result + span + cfg/dat = 7
        assert_eq!(package.entry_count, 7);

        assert!(text.contains("fault-package-1"));
        assert!(text.contains("COMTRADE"));
    }

    #[test]
    fn package_records_unrepresentable_wave_as_skipped() {
        // 声明 2 通道却只给 5 个样点：不猜，列进 skipped。
        let waves = vec![PackageWave {
            wave: wave("wave-bad", 2, 5),
            samples: vec![100, 120, 130, 9_000, 12_000],
            line_name: None,
        }];
        let package = build(
            &record(json!(["wave-bad", "wave-gone"])),
            None,
            None,
            waves,
            &["wave-gone".to_string()],
            "2026-10-20T03:15:00+00:00",
        )
        .expect("故障包应当渲染成功");

        let text = String::from_utf8_lossy(&package.bytes);
        assert!(text.contains("sample_layout_mismatch"), "应当记下布局不一致的错误码");
        assert!(text.contains("wave_not_found"), "查不到的波形也要如实记");
        assert!(!text.contains("waves/wave-bad.cfg"), "渲染不了的波形不能写出文件");
    }

    #[test]
    fn package_without_waves_still_has_record_and_manifest() {
        let package = build(
            &record(json!([])),
            None,
            Some(&json!({"type": "single_phase_ground", "confidence": 0.9})),
            Vec::new(),
            &[],
            "2026-10-20T03:15:00+00:00",
        )
        .expect("没有波形也要能打包记录");

        let text = String::from_utf8_lossy(&package.bytes);
        assert!(text.contains("fault.json"));
        assert!(text.contains("type_judgement.json"));
        assert!(text.contains("caliber"));
        assert_eq!(package.entry_count, 5);
    }
}
