//! 故障杆塔与故障区间定位（docx 817 §4.3 段 88「定位故障杆塔、故障区间」）。
//!
//! 口径：杆塔台账是人工维护的线路参数（每基杆塔距 A 端公里数，严格递增），
//! 诊断给出「距 A 端」之后，按台账把公里数换算成「上一基塔 — 下一基塔」的区间与区间内偏移；
//! 台账缺失或越界时明确返回 `None`，不做插值猜测。

use serde::Serialize;

/// 杆塔台账条目：`distance_km` 为距 A 端公里数。
#[derive(Debug, Clone, Serialize)]
pub struct TowerPoint {
    pub tower_no: i64,
    pub name: String,
    pub distance_km: f64,
}

/// 故障落点所在区间。
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct SpanLocation {
    pub line_id: String,
    /// 落点前（含落点本身）最近杆塔。
    pub from_tower: i64,
    pub from_name: String,
    pub from_distance_km: f64,
    /// 落点后最近杆塔；落点超出末塔时为 `None`。
    pub to_tower: Option<i64>,
    pub to_name: Option<String>,
    pub to_distance_km: Option<f64>,
    /// 距上一基塔的偏移公里数。
    pub offset_km: f64,
    /// 区间长度；落在末塔之后为 `None`。
    pub span_km: Option<f64>,
    /// 展示用区间名：`3#—4#`（连续编号）或 `3#（终端塔之外）`。
    pub label: String,
}

/// 按台账定位落点区间。
///
/// 规则：
/// - 台账为空 → `None`；
/// - 落点小于首塔距离 → 归入「首塔之前」，`from_tower` 记为 0 号（线路首端）；
/// - 落点大于等于末塔距离 → `to_tower = None`，`label = "末塔之后"`；
/// - 杆塔号按台账原样输出，不假设连续。
pub fn locate_span(line_id: &str, distance_km: f64, towers: &[TowerPoint]) -> Option<SpanLocation> {
    if towers.is_empty() || !distance_km.is_finite() || distance_km < 0.0 {
        return None;
    }
    let mut sorted: Vec<&TowerPoint> = towers.iter().collect();
    sorted.sort_by(|a, b| a.distance_km.total_cmp(&b.distance_km));

    let first = sorted[0];
    if distance_km < first.distance_km {
        return Some(SpanLocation {
            line_id: line_id.to_string(),
            from_tower: 0,
            from_name: "线路首端".into(),
            from_distance_km: 0.0,
            to_tower: Some(first.tower_no),
            to_name: Some(first.name.clone()),
            to_distance_km: Some(first.distance_km),
            offset_km: distance_km,
            span_km: Some(first.distance_km),
            label: format!("0#—{}#", first.tower_no),
        });
    }

    let last = sorted[sorted.len() - 1];
    if distance_km >= last.distance_km {
        return Some(SpanLocation {
            line_id: line_id.to_string(),
            from_tower: last.tower_no,
            from_name: last.name.clone(),
            from_distance_km: last.distance_km,
            to_tower: None,
            to_name: None,
            to_distance_km: None,
            offset_km: distance_km - last.distance_km,
            span_km: None,
            label: format!("{}#之后", last.tower_no),
        });
    }

    let index = sorted
        .windows(2)
        .position(|pair| distance_km >= pair[0].distance_km && distance_km < pair[1].distance_km)?;
    let from = sorted[index];
    let to = sorted[index + 1];
    Some(SpanLocation {
        line_id: line_id.to_string(),
        from_tower: from.tower_no,
        from_name: from.name.clone(),
        from_distance_km: from.distance_km,
        to_tower: Some(to.tower_no),
        to_name: Some(to.name.clone()),
        to_distance_km: Some(to.distance_km),
        offset_km: distance_km - from.distance_km,
        span_km: Some(to.distance_km - from.distance_km),
        label: format!("{}#—{}#", from.tower_no, to.tower_no),
    })
}

/// 台账写入校验问题（与 `param_validation` 同样的「逐条定位」口径）。
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct TowerIssue {
    pub index: usize,
    pub tower_no: Option<i64>,
    pub field: String,
    pub message: String,
}

/// 校验整线上报的杆塔台账。
///
/// 约束：
/// - 至少 2 基塔（1 基塔无法构成区间）；
/// - 杆塔号唯一且为正整数；
/// - 距 A 端距离有限、非负、严格递增；
/// - 末塔距离不得超过线路长度（有线路长度时）。
pub fn validate_towers(towers: &[TowerPoint], line_length_km: Option<f64>) -> Vec<TowerIssue> {
    let mut issues = Vec::new();
    if towers.len() < 2 {
        issues.push(TowerIssue {
            index: 0,
            tower_no: towers.first().map(|tower| tower.tower_no),
            field: "towers".into(),
            message: "至少需要 2 基杆塔才能定位区间".into(),
        });
        return issues;
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut previous: Option<(usize, f64)> = None;
    for (index, tower) in towers.iter().enumerate() {
        if tower.tower_no <= 0 {
            issues.push(TowerIssue {
                index,
                tower_no: Some(tower.tower_no),
                field: "tower_no".into(),
                message: "杆塔号必须为正整数".into(),
            });
        }
        if !seen.insert(tower.tower_no) {
            issues.push(TowerIssue {
                index,
                tower_no: Some(tower.tower_no),
                field: "tower_no".into(),
                message: format!("杆塔号 {} 重复", tower.tower_no),
            });
        }
        if !tower.distance_km.is_finite() || tower.distance_km < 0.0 {
            issues.push(TowerIssue {
                index,
                tower_no: Some(tower.tower_no),
                field: "distance_km".into(),
                message: "距 A 端距离必须为非负有限数值".into(),
            });
            continue;
        }
        if let Some((previous_index, previous_distance)) = previous {
            if tower.distance_km <= previous_distance {
                issues.push(TowerIssue {
                    index,
                    tower_no: Some(tower.tower_no),
                    field: "distance_km".into(),
                    message: format!(
                        "距 A 端距离必须严格递增：第 {} 基为 {previous_distance} km，第 {index} 基为 {} km",
                        previous_index + 1,
                        tower.distance_km
                    ),
                });
            }
        }
        previous = Some((index, tower.distance_km));
    }
    if let Some(length) = line_length_km {
        if let Some(last) = towers.last() {
            if length.is_finite() && length > 0.0 && last.distance_km > length {
                issues.push(TowerIssue {
                    index: towers.len() - 1,
                    tower_no: Some(last.tower_no),
                    field: "distance_km".into(),
                    message: format!(
                        "末塔距 A 端 {} km 超过线路长度 {length} km",
                        last.distance_km
                    ),
                });
            }
        }
    }
    issues
}

#[cfg(test)]
mod tests {
    use super::*;

    fn towers() -> Vec<TowerPoint> {
        vec![
            TowerPoint {
                tower_no: 1,
                name: "1#".into(),
                distance_km: 0.0,
            },
            TowerPoint {
                tower_no: 2,
                name: "2#".into(),
                distance_km: 1.5,
            },
            TowerPoint {
                tower_no: 3,
                name: "3#".into(),
                distance_km: 4.0,
            },
            TowerPoint {
                tower_no: 4,
                name: "4#".into(),
                distance_km: 9.5,
            },
        ]
    }

    #[test]
    fn locates_middle_span_with_offset() {
        let span = locate_span("line-a", 2.0, &towers()).expect("应能定位");
        assert_eq!(span.from_tower, 2);
        assert_eq!(span.to_tower, Some(3));
        assert_eq!(span.label, "2#—3#");
        assert!((span.offset_km - 0.5).abs() < 1e-9);
        assert!((span.span_km.unwrap() - 2.5).abs() < 1e-9);
    }

    #[test]
    fn locates_exact_tower_as_span_start() {
        let span = locate_span("line-a", 1.5, &towers()).expect("应能定位");
        assert_eq!(span.from_tower, 2);
        assert_eq!(span.to_tower, Some(3));
        assert!(span.offset_km.abs() < 1e-9);
    }

    #[test]
    fn locates_before_first_and_after_last_tower() {
        let before = locate_span("line-a", -0.2, &towers());
        assert!(before.is_none(), "负距离应被拒绝");
        let after = locate_span("line-a", 10.0, &towers()).expect("末塔之后仍应定位");
        assert_eq!(after.from_tower, 4);
        assert_eq!(after.to_tower, None);
        assert_eq!(after.label, "4#之后");
        assert!(after.span_km.is_none());
    }

    #[test]
    fn empty_ledger_yields_none() {
        assert!(locate_span("line-a", 3.0, &[]).is_none());
    }

    #[test]
    fn validation_reports_duplicate_and_non_increasing() {
        let bad = vec![
            TowerPoint {
                tower_no: 1,
                name: "1#".into(),
                distance_km: 2.0,
            },
            TowerPoint {
                tower_no: 1,
                name: "1#".into(),
                distance_km: 2.0,
            },
            TowerPoint {
                tower_no: 3,
                name: "3#".into(),
                distance_km: 1.0,
            },
        ];
        let issues = validate_towers(&bad, Some(10.0));
        assert!(issues.iter().any(|issue| issue.message.contains("重复")));
        assert!(issues.iter().any(|issue| issue.message.contains("严格递增")));
    }

    #[test]
    fn validation_rejects_short_ledger_and_overflow() {
        let single = vec![TowerPoint {
            tower_no: 1,
            name: "1#".into(),
            distance_km: 0.5,
        }];
        assert_eq!(validate_towers(&single, None).len(), 1);
        let too_long = vec![
            TowerPoint {
                tower_no: 1,
                name: "1#".into(),
                distance_km: 0.0,
            },
            TowerPoint {
                tower_no: 2,
                name: "2#".into(),
                distance_km: 12.0,
            },
        ];
        let issues = validate_towers(&too_long, Some(10.0));
        assert!(issues.iter().any(|issue| issue.message.contains("超过线路长度")));
    }
}
