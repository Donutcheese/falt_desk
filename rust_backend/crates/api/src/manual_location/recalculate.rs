use super::*;
use algorithms::manual::Recording;
use axum::extract::Path;
use persistence::Store;

#[derive(Deserialize)]
pub struct RecalculateBody {
    algorithm: String,
    wave_id: String,
    expected_revision: i64,
    #[serde(default)]
    save: bool,
    #[serde(default)]
    marker_a_index: Option<usize>,
    #[serde(default)]
    marker_b_index: Option<usize>,
    #[serde(default)]
    wave_speed_km_per_ms: Option<f64>,
}

struct ManualCaliperOutcome {
    distance_a_km: f64,
    distance_b_km: f64,
    detail: String,
    markers: Vec<usize>,
    marker_a_index: usize,
    marker_b_index: usize,
}

async fn analyze_manual_caliper(
    store: &Store,
    id: &str,
    body: &RecalculateBody,
) -> Result<ManualCaliperOutcome, String> {
    let record = store
        .get_fault(id)
        .await
        .map_err(|_| "无法读取故障记录")?
        .ok_or("故障记录不存在")?;
    if record.review_revision != body.expected_revision {
        return Err("故障记录版本已变化，请刷新后重试".into());
    }
    let line_id = record.line_id.as_deref().ok_or("故障记录缺少线路关联")?;
    let ids = record.wave_file_ids.as_array().ok_or("故障没有关联录波")?;
    if ids.is_empty() || ids.len() > 2 || !ids.iter().any(|item| item.as_str() == Some(&body.wave_id)) {
        return Err("人工波头标定需要故障记录关联的单端或双端录波".into());
    }
    let line = store
        .get_generic("field_line_calc", line_id)
        .await
        .map_err(|_| "无法读取线路参数")?
        .or(store
            .get_generic("branches", line_id)
            .await
            .map_err(|_| "无法读取线路台账")?)
        .ok_or("线路不存在")?
        .0;
    let number = |field: &str| {
        line[field]
            .as_f64()
            .or_else(|| line[field].as_str()?.parse().ok())
    };
    let length = number("line_length_km")
        .or_else(|| number("length_km"))
        .filter(|v| v.is_finite() && *v > 0.0)
        .ok_or("没有有效的线路全长")?;
    let speed = match body.wave_speed_km_per_ms {
        Some(custom) => {
            if !custom.is_finite() || custom <= 0.0 || custom > 299.792458 {
                return Err("行波速度必须大于 0 且不超过光速 299.792458 km/ms".into());
            }
            custom
        }
        None => number("wave_speed_km_per_ms")
            .filter(|v| v.is_finite() && *v > 0.0 && *v <= 299.792458)
            .ok_or("请先配置线路波速或在复核栏填写有效波速")?,
    };

    let idx_a = body.marker_a_index.ok_or("缺少 M 端（或首波头）人工标定样点")?;
    let idx_b = body.marker_b_index.ok_or("缺少 N 端（或反射波头）人工标定样点")?;

    if ids.len() == 1 {
        let wave_id = ids[0].as_str().ok_or("录波关联无效")?;
        let wave = store
            .get_wave(wave_id)
            .await
            .map_err(|_| "无法读取录波")?
            .ok_or("关联录波不存在")?;
        let rate = wave
            .sample_rate_hz
            .filter(|v| v.is_finite() && *v > 0.0)
            .ok_or("录波采样率无效")?;
        let sample_len = wave.sample_count as usize;
        if idx_a >= sample_len || idx_b >= sample_len {
            return Err("人工标定样点超出录波长度范围".into());
        }
        if idx_a == idx_b {
            return Err("单端首波头与反射波头样点不能重合".into());
        }
        let endpoint = store
            .get_generic("device_communications", &wave.device_id)
            .await
            .ok()
            .flatten()
            .and_then(|(dev, _)| dev["endpoint"].as_str().map(str::to_owned))
            .unwrap_or_else(|| "A".into());
        let t1_ms = (idx_a as f64) * 1000.0 / rate;
        let t2_ms = (idx_b as f64) * 1000.0 / rate;
        let cands = algorithms::single_end_candidates(length, speed, t1_ms, t2_ms)?;
        let (dist_a, dist_b) = if endpoint == "B" {
            (cands.remote_km, cands.direct_km)
        } else {
            (cands.direct_km, cands.remote_km)
        };
        let detail = format!(
            "[波头校准 T1:#{idx_a} T2:#{idx_b} v:{speed:.3}km/ms] 人工标定单端测距：距M端 {dist_a:.3} km，距N端 {dist_b:.3} km"
        );
        return Ok(ManualCaliperOutcome {
            distance_a_km: dist_a,
            distance_b_km: dist_b,
            detail,
            markers: vec![idx_a, idx_b],
            marker_a_index: idx_a,
            marker_b_index: idx_b,
        });
    }

    let mut endpoints = Vec::new();
    let mut selected_endpoint = String::new();
    for item in ids {
        let wave_id = item.as_str().ok_or("录波关联无效")?;
        let wave = store
            .get_wave(wave_id)
            .await
            .map_err(|_| "无法读取录波")?
            .ok_or("关联录波不存在")?;
        if wave.integrity != "complete"
            || !wave.gps_valid
            || wave.channel_count != 1
            || wave.wave_kind != "traveling_wave_current"
            || wave.sample_count > 524_288
        {
            return Err("两端须为完整、具有 GPS 时标的单相行波录波".into());
        }
        let device = store
            .get_generic("device_communications", &wave.device_id)
            .await
            .map_err(|_| "无法核对装置")?
            .ok_or("装置未绑定")?
            .0;
        if device["line_id"].as_str() != Some(line_id) {
            return Err("装置线路与故障记录不匹配".into());
        }
        let phase = device["phase"]
            .as_str()
            .filter(|p| matches!(*p, "A" | "B" | "C"))
            .ok_or("请先配置装置相位")?;
        let endpoint = device["endpoint"]
            .as_str()
            .filter(|p| matches!(*p, "A" | "B"))
            .ok_or("请先配置线路端点")?;
        if wave_id == body.wave_id {
            selected_endpoint = endpoint.into();
        }
        let clock = wave
            .clock_text
            .as_deref()
            .and_then(application::arrival::parse_clock_ms)
            .ok_or("录波时标无效")?;
        let rate = wave
            .sample_rate_hz
            .filter(|v| v.is_finite() && *v > 0.0)
            .ok_or("录波采样率无效")?;
        endpoints.push((
            endpoint.to_owned(),
            phase.to_owned(),
            wave.sample_count as usize,
            rate,
            clock,
        ));
    }
    endpoints.sort_by(|a, b| a.0.cmp(&b.0));
    let [(m_end, m_phase, m_len, m_rate, m_clock), (n_end, n_phase, n_len, n_rate, n_clock)]: [_; 2] =
        endpoints.try_into().map_err(|_| "录波数量错误")?;
    if m_end != "A" || n_end != "B" || m_phase != n_phase {
        return Err("两端录波必须属于同线路、同相位的相对端点".into());
    }
    if idx_a >= m_len || idx_b >= n_len {
        return Err("人工标定样点超出对应端录波长度范围".into());
    }
    let clock_diff_ms = n_clock - m_clock;
    if !clock_diff_ms.is_finite() || clock_diff_ms.abs() > 5000.0 {
        return Err("两端录波时标相差过大".into());
    }
    let t_a_ms = (idx_a as f64) * 1000.0 / m_rate;
    let t_b_ms = clock_diff_ms + (idx_b as f64) * 1000.0 / n_rate;
    let pair = algorithms::double_end_by_times(length, speed, t_a_ms, t_b_ms)?;
    let detail = format!(
        "[波头校准 M:#{idx_a} N:#{idx_b} v:{speed:.3}km/ms] 人工标定双端测距：距M端 {:.3} km，距N端 {:.3} km",
        pair.distance_from_a_km, pair.distance_from_b_km
    );
    let markers = if selected_endpoint == "B" {
        vec![idx_b]
    } else {
        vec![idx_a]
    };
    Ok(ManualCaliperOutcome {
        distance_a_km: pair.distance_from_a_km,
        distance_b_km: pair.distance_from_b_km,
        detail,
        markers,
        marker_a_index: idx_a,
        marker_b_index: idx_b,
    })
}

async fn analyze_record(
    store: &Store,
    id: &str,
    body: &RecalculateBody,
) -> Result<(Analysis, String), String> {
    let record = store
        .get_fault(id)
        .await
        .map_err(|_| "无法读取故障记录")?
        .ok_or("故障记录不存在")?;
    if record.review_revision != body.expected_revision {
        return Err("故障记录版本已变化，请刷新后重试".into());
    }
    let line_id = record.line_id.as_deref().ok_or("故障记录缺少线路关联")?;
    let ids = record.wave_file_ids.as_array().ok_or("故障没有关联录波")?;
    if ids.len() != 2 || !ids.iter().any(|id| id.as_str() == Some(&body.wave_id)) {
        return Err("二次测距需要故障记录关联的两端录波".into());
    }
    let line = store
        .get_generic("field_line_calc", line_id)
        .await
        .map_err(|_| "无法读取线路参数")?
        .or(store
            .get_generic("branches", line_id)
            .await
            .map_err(|_| "无法读取线路台账")?)
        .ok_or("线路不存在")?
        .0;
    let number = |field: &str| {
        line[field]
            .as_f64()
            .or_else(|| line[field].as_str()?.parse().ok())
    };
    let length = number("line_length_km")
        .or_else(|| number("length_km"))
        .filter(|v| v.is_finite() && *v > 0.0)
        .ok_or("没有有效的线路全长")?;
    let speed = number("wave_speed_km_per_ms")
        .filter(|v| v.is_finite() && *v > 0.0 && *v <= 299.792458)
        .ok_or("请先配置线路波速")?;
    let mut endpoints = Vec::new();
    let mut selected_endpoint = String::new();
    for item in ids {
        let wave_id = item.as_str().ok_or("录波关联无效")?;
        let wave = store
            .get_wave(wave_id)
            .await
            .map_err(|_| "无法读取录波")?
            .ok_or("关联录波不存在")?;
        if wave.integrity != "complete"
            || !wave.gps_valid
            || wave.channel_count != 1
            || wave.wave_kind != "traveling_wave_current"
            || wave.sample_count > 524_288
        {
            return Err("两端须为完整、具有 GPS 时标的单相行波录波".into());
        }
        let device = store
            .get_generic("device_communications", &wave.device_id)
            .await
            .map_err(|_| "无法核对装置")?
            .ok_or("装置未绑定")?
            .0;
        if device["line_id"].as_str() != Some(line_id) {
            return Err("装置线路与故障记录不匹配".into());
        }
        let phase = device["phase"]
            .as_str()
            .filter(|p| matches!(*p, "A" | "B" | "C"))
            .ok_or("请先配置装置相位")?;
        let endpoint = device["endpoint"]
            .as_str()
            .filter(|p| matches!(*p, "A" | "B"))
            .ok_or("请先配置线路端点")?;
        if wave_id == body.wave_id {
            selected_endpoint = endpoint.into();
        }
        let clock = wave
            .clock_text
            .as_deref()
            .and_then(application::arrival::parse_clock_ms)
            .ok_or("录波时标无效")?;
        let rate = wave
            .sample_rate_hz
            .filter(|v| v.is_finite() && *v > 0.0)
            .ok_or("录波采样率无效")?;
        let samples = store
            .wave_samples(wave_id)
            .await
            .map_err(|_| "读取样点失败")?
            .ok_or("录波缺少样点")?;
        if samples.len() != wave.sample_count as usize {
            return Err("样点数与录波元数据不一致".into());
        }
        let samples: Vec<f64> = samples.into_iter().map(f64::from).collect();
        endpoints.push((
            endpoint.to_owned(),
            phase.to_owned(),
            Recording {
                currents: [samples.clone(), samples.clone(), samples],
                sample_interval_ms: 1000.0 / rate,
                trigger_ms: clock,
            },
        ));
    }
    endpoints.sort_by(|a, b| a.0.cmp(&b.0));
    let [(m_end, m_phase, mut m), (n_end, n_phase, mut n)]: [_; 2] =
        endpoints.try_into().map_err(|_| "录波数量错误")?;
    if m_end != "A" || n_end != "B" || m_phase != n_phase {
        return Err("两端录波必须属于同线路、同相位的相对端点".into());
    }
    n.trigger_ms -= m.trigger_ms;
    m.trigger_ms = 0.0;
    if !n.trigger_ms.is_finite() || n.trigger_ms.abs() > 5000.0 {
        return Err("两端录波时标相差过大".into());
    }
    let config = Config {
        line_length_km: length,
        wave_speed_km_per_ms: speed,
        first_wave_sigma: 5.0,
        search_window_us: 4000.0,
        phase: Some(0),
    };
    let result = tokio::task::spawn_blocking({
        let legacy = body.algorithm == "legacy";
        move || {
            if legacy {
                algorithms::manual::legacy::analyze(&m, Some(&n), &config)
            } else {
                algorithms::manual::enhanced::analyze(&m, Some(&n), &config)
            }
        }
    })
    .await
    .map_err(|_| "计算任务中断")??;
    if !result.distance_a_km.is_finite()
        || !(0.0..=length).contains(&result.distance_a_km)
        || !result
            .distance_b_km
            .is_some_and(|value| value.is_finite() && (0.0..=length).contains(&value))
        || result.ambiguous
    {
        return Err("计算结果越界或存在歧义，不能更新故障记录".into());
    }
    Ok((result, selected_endpoint))
}

pub async fn recalculate(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<RecalculateBody>,
) -> Response {
    if let Err(response) = require_v2(&state, &headers, "location.write").await {
        return response;
    }
    let reviewer = if body.save {
        match require_v2(&state, &headers, "faults.review").await {
            Ok(principal) => Some(principal),
            Err(response) => return response,
        }
    } else {
        None
    };
    if !matches!(body.algorithm.as_str(), "legacy" | "enhanced" | "manual_caliper") {
        return v2(
            StatusCode::UNPROCESSABLE_ENTITY,
            "algorithm",
            "未知测距算法",
        );
    }
    let store = match crate::scoped_business(&state, &headers, None).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    let Ok(_permit) = CALCULATIONS.clone().try_acquire_owned() else {
        return v2(
            StatusCode::SERVICE_UNAVAILABLE,
            "manual_location_busy",
            "测距任务繁忙",
        );
    };
    if body.algorithm == "manual_caliper" {
        let outcome = match analyze_manual_caliper(&store, &id, &body).await {
            Ok(outcome) => outcome,
            Err(error) => {
                return v2(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "recalculate_failed",
                    &error,
                )
            }
        };
        if let Some(reviewer) = reviewer {
            let note = format!("{} 人工波头校验更新。{}", reviewer.subject, outcome.detail);
            match store
                .replace_fault_distances(
                    &id,
                    body.expected_revision,
                    outcome.distance_a_km,
                    outcome.distance_b_km,
                    &note,
                )
                .await
            {
                Ok(true) => {
                    if let Ok(Some(fault)) = store.get_fault(&id).await {
                        if let Some(ids) = fault.wave_file_ids.as_array() {
                            if ids.len() == 1 {
                                if let Some(wid) = ids[0].as_str() {
                                    let _ = store
                                        .upsert_generic(
                                            "wave_calibrations",
                                            wid,
                                            &json!({
                                                "wave_id": wid,
                                                "fault_sample_index": outcome.marker_a_index,
                                                "reflection_sample_index": outcome.marker_b_index,
                                                "calibrated_by": reviewer.subject,
                                            }),
                                        )
                                        .await;
                                }
                            } else if ids.len() == 2 {
                                for wid in ids.iter().filter_map(|v| v.as_str()) {
                                    if let Ok(Some(w)) = store.get_wave(wid).await {
                                        let ep = store
                                            .get_generic("device_communications", &w.device_id)
                                            .await
                                            .ok()
                                            .flatten()
                                            .and_then(|(d, _)| d["endpoint"].as_str().map(str::to_owned))
                                            .unwrap_or_default();
                                        let cal_idx = if ep == "B" {
                                            outcome.marker_b_index
                                        } else {
                                            outcome.marker_a_index
                                        };
                                        let _ = store
                                            .upsert_generic(
                                                "wave_calibrations",
                                                wid,
                                                &json!({
                                                    "wave_id": wid,
                                                    "fault_sample_index": cal_idx,
                                                    "calibrated_by": reviewer.subject,
                                                }),
                                            )
                                            .await;
                                    }
                                }
                            }
                        }
                    }
                    let _ = store
                        .publish_entity_event(
                            "fault.changed",
                            &id,
                            &json!({"record_id":id,"status":"pending"}),
                        )
                        .await;
                }
                Ok(false) => {
                    return v2(
                        StatusCode::CONFLICT,
                        "revision_conflict",
                        "故障记录已变化，未覆盖",
                    )
                }
                Err(error) => return crate::store_response(error, true),
            }
        }
        return Json(json!({
            "distance_a_km": outcome.distance_a_km,
            "distance_b_km": outcome.distance_b_km,
            "saved": body.save,
            "markers": outcome.markers,
            "marker_a_index": outcome.marker_a_index,
            "marker_b_index": outcome.marker_b_index,
        }))
        .into_response();
    }
    let (result, endpoint) = match analyze_record(&store, &id, &body).await {
        Ok(result) => result,
        Err(error) => {
            return v2(
                StatusCode::UNPROCESSABLE_ENTITY,
                "recalculate_failed",
                &error,
            )
        }
    };
    let n = result.distance_b_km.unwrap_or_default();
    if let Some(reviewer) = reviewer {
        let note = format!(
            "{} 通过 {} 重新测距。{}",
            reviewer.subject, body.algorithm, result.detail
        );
        match store
            .replace_fault_distances(&id, body.expected_revision, result.distance_a_km, n, &note)
            .await
        {
            Ok(true) => {
                let _ = store
                    .publish_entity_event(
                        "fault.changed",
                        &id,
                        &json!({"record_id":id,"status":"pending"}),
                    )
                    .await;
            }
            Ok(false) => {
                return v2(
                    StatusCode::CONFLICT,
                    "revision_conflict",
                    "故障记录已变化，未覆盖",
                )
            }
            Err(error) => return crate::store_response(error, true),
        }
    }
    let end_label = format!("{endpoint}端");
    let matching = |series: &&algorithms::manual::Series| {
        series.name.starts_with(&end_label) || series.name.ends_with(&end_label)
    };
    let raw = result
        .series
        .iter()
        .filter(matching)
        .find(|series| series.name.contains("原始"));
    let markers = raw
        .and_then(|raw| {
            result
                .series
                .iter()
                .filter(matching)
                .find(|series| !series.markers.is_empty())
                .map(|detected| {
                    detected
                        .markers
                        .iter()
                        .map(|index| {
                            (((index + detected.start_index) as f64 * detected.sample_interval_ms)
                                / raw.sample_interval_ms)
                                .round() as usize
                        })
                        .filter(|index| *index < raw.values.len())
                        .collect::<Vec<_>>()
                })
        })
        .unwrap_or_default();
    Json(json!({"distance_a_km":result.distance_a_km,"distance_b_km":n,"saved":body.save,"markers":markers})).into_response()
}
