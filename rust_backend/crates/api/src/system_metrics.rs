//! 需求①（工业级稳定性）：系统指标与阈值告警。
//!
//! 只读：把已经存在的运行时计数（入站护栏、入库延迟窗口、过载闸门）与数据面计数
//! （故障记录、异常留存、冷归档）汇成一份 JSON，再给 Prometheus 抓取用的文本格式。
//! 阈值判断放在 [`evaluate`] 的纯函数里，`/api/v2/system/alerts` 直接复用它，
//! 这样「界面看到红灯」和「脚本判定失败」永远是同一套规则。

use std::collections::{BTreeMap, BTreeSet};

use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde::Serialize;
use serde_json::{json, Value};

use crate::{auth, latency, overload, AppState};

/// 指标口径：说清「只读、现算、不改状态」，以及 Prometheus 文本给谁用。
pub const METRICS_CALIBER: &str = "系统指标由服务端现算：运行时（运行时长、入站护栏计数、入库延迟窗口、过载闸门）+ 数据面（故障记录数、异常留存、冷归档）+ 环境（schema 版本、前端产物、PDF 字体）。指标只读，不触发任何写操作。Prometheus 文本接口给外部监控抓取，字段名稳定；阈值判断见 /api/v2/system/alerts。";

/// 告警口径：讲清 state 的三档含义与「不发通知」的边界。
pub const ALERTS_CALIBER: &str = "告警按阈值现算，state 只有 ok / warn / critical：schema 与预期不一致、前端产物缺失属 critical；请求超时、被限流、在途接近上限、入库延迟超 SLO、异常留存积压、装置在线率偏低、采集质量差、入库静默、进程内存到预警线属 warn。规则只读、不发通知——通知走告警推送接口。";

/// 需求①「采集数据质量」：窗口内入库波形与隔离报文的口径说明。
pub const INGEST_QUALITY_CALIBER: &str = "采集数据质量只算窗口内平台收到并落库/留存的记录：入库波形条数、被隔离报文条数、最集中的隔离原因。装置侧丢包没有计数器，本平台测不了；没有波形也不等于质量好（可能现场无故障或装置没接入）。";
pub const DEFAULT_INGEST_WINDOW_HOURS: i64 = 24;
pub const MIN_INGEST_WINDOW_HOURS: i64 = 1;
pub const MAX_INGEST_WINDOW_HOURS: i64 = 168;

/// 采集数据质量窗口：env 越界回落默认（24 小时），并给出 RFC3339 秒精度的起点。
pub(crate) fn ingest_window() -> (i64, String) {
    let hours = std::env::var("FAULT_PLATFORM_INGEST_QUALITY_WINDOW_HOURS")
        .ok()
        .and_then(|raw| raw.trim().parse::<i64>().ok())
        .filter(|hours| (*hours >= MIN_INGEST_WINDOW_HOURS) && (*hours <= MAX_INGEST_WINDOW_HOURS))
        .unwrap_or(DEFAULT_INGEST_WINDOW_HOURS);
    let since = (chrono::Utc::now() - chrono::Duration::hours(hours))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    (hours, since)
}

/// 采集数据质量 → JSON（health 与 metrics 共用同一份字段与口径）。
pub(crate) fn ingest_json(quality: &domain::IngestQuality) -> Value {
    json!({
        "available": true,
        "window_hours": quality.window_hours,
        "waves_in_window": quality.waves_in_window,
        "last_wave_at": quality.last_wave_at,
        "quarantine_in_window": quality.quarantine_in_window,
        "quarantine_pending": quality.quarantine_pending,
        "reasons": quality.reasons.iter().map(|(reason, count)| json!({ "reason": reason, "count": count })).collect::<Vec<_>>(),
        "caliber": INGEST_QUALITY_CALIBER,
    })
}

/// 读不到时的 JSON：把失败原因写出来，不把 null 当 0。
pub(crate) fn ingest_unavailable(hours: i64, reason: &str) -> Value {
    json!({
        "available": false,
        "window_hours": hours,
        "reason": reason,
        "caliber": INGEST_QUALITY_CALIBER,
    })
}

/// Prometheus 文本格式的内容类型（v0.0.4 是抓取端通用版本）。
pub const PROMETHEUS_CONTENT_TYPE: &str = "text/plain; version=0.0.4; charset=utf-8";

/// 一条阈值判定结果。
#[derive(Debug, Clone, Serialize)]
pub struct Alert {
    /// 稳定的机器码，脚本按它判定失败。
    pub code: &'static str,
    /// 中文标签，给界面和值班看。
    pub label: &'static str,
    /// `ok` / `warn` / `critical`。
    pub state: &'static str,
    /// 判定摘要，带具体数字。
    pub detail: String,
    /// 触发判定时读的指标名（Prometheus 文本里同名）。
    pub metric: &'static str,
}

fn alert(code: &'static str, label: &'static str, state: &'static str, metric: &'static str, detail: String) -> Alert {
    Alert { code, label, state, detail, metric }
}

fn number(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.parse::<f64>().ok(),
        _ => None,
    }
}

/// 按快照判定告警。纯函数：给同一份指标永远给同一份结论。
/// 本进程的常驻内存、峰值与句柄数（Windows 用 psapi 现读；其它平台返回不可用，不编造 0）。
#[cfg(windows)]
fn process_sample() -> serde_json::Value {
    use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};

    let process = unsafe { GetCurrentProcess() };
    let mut counters: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
    counters.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    let memory_ok = unsafe { GetProcessMemoryInfo(process, &mut counters, counters.cb) } != 0;
    if !memory_ok {
        return serde_json::json!({
            "available": false,
            "reason": "读不到本进程内存（GetProcessMemoryInfo 失败）",
        });
    }
    let mut handles: u32 = 0;
    let handles_ok = unsafe { GetProcessHandleCount(process, &mut handles) } != 0;
    let round = |bytes: usize| (bytes as f64 / 1_048_576.0 * 10.0).round() / 10.0;
    serde_json::json!({
        "available": true,
        "pid": std::process::id(),
        "rss_mb": round(counters.WorkingSetSize),
        "peak_rss_mb": round(counters.PeakWorkingSetSize),
        "handles": if handles_ok { serde_json::json!(handles) } else { serde_json::Value::Null },
    })
}

#[cfg(not(windows))]
fn process_sample() -> serde_json::Value {
    serde_json::json!({
        "available": false,
        "reason": "只有 Windows 部署才读本进程内存",
    })
}

/// 内存预警线（MB）：默认 512，可用 `FAULT_PLATFORM_RSS_WARN_MB` 调（64..=65536）。
fn rss_warn_threshold_mb() -> f64 {
    std::env::var("FAULT_PLATFORM_RSS_WARN_MB")
        .ok()
        .and_then(|value| value.trim().parse::<f64>().ok())
        .filter(|value| (64.0..=65_536.0).contains(value))
        .unwrap_or(512.0)
}

pub fn evaluate(snapshot: &Value) -> Vec<Alert> {
    let guard = &snapshot["guard"];
    let latency = &snapshot["latency"];
    let mut alerts = Vec::new();

    let migration = snapshot["db"]["migration"].as_str().unwrap_or("unknown");
    alerts.push(if migration == "current" {
        alert("schema_mismatch", "数据库 schema 版本", "ok", "fault_platform_migration_current",
            format!("当前 {migration}，与预期一致。"))
    } else {
        alert("schema_mismatch", "数据库 schema 版本", "critical", "fault_platform_migration_current",
            format!("当前 {migration}，与预期不一致：先跑 init-schema，再排查业务是否连错库。"))
    });

    let web_installed = snapshot["web"]["installed"].as_bool().unwrap_or(false);
    alerts.push(if web_installed {
        alert("web_missing", "前端产物", "ok", "fault_platform_web_installed", "前端产物已就位。".to_string())
    } else {
        alert("web_missing", "前端产物", "critical", "fault_platform_web_installed",
            "没有找到前端产物：页面会打不开，先投放 web 产物。".to_string())
    });

    let timeouts = number(guard.get("timeout_total")).unwrap_or(0.0);
    alerts.push(if timeouts > 0.0 {
        alert("request_timeouts", "请求超时", "warn", "fault_platform_guard_timeout_total",
            format!("进程启动以来累计 {timeouts} 次请求超时（超过 {} ms），看是否有人拉大报表或查重时间窗。",
                number(guard.get("request_timeout_ms")).unwrap_or(0.0) as u64))
    } else {
        alert("request_timeouts", "请求超时", "ok", "fault_platform_guard_timeout_total", "没有请求超时。".to_string())
    });

    let limited = number(guard.get("rate_limited_total")).unwrap_or(0.0);
    alerts.push(if limited > 0.0 {
        alert("rate_limited", "按客户端限流", "warn", "fault_platform_guard_rate_limited_total",
            format!("累计 {limited} 次请求被限流（上限 {} 次/分钟、突发 {}）。若持续增长，确认是脚本还是有人在扫。",
                number(guard.get("rate_limit_per_minute")).unwrap_or(0.0) as u64,
                number(guard.get("rate_burst")).unwrap_or(0.0) as u64))
    } else {
        alert("rate_limited", "按客户端限流", "ok", "fault_platform_guard_rate_limited_total", "没有被限流的请求。".to_string())
    });

    let inflight = number(guard.get("inflight")).unwrap_or(0.0);
    let max_inflight = number(guard.get("max_inflight")).unwrap_or(0.0).max(1.0);
    alerts.push(if inflight >= max_inflight * 0.8 {
        alert("inflight_saturation", "在途请求", "warn", "fault_platform_guard_inflight",
            format!("在途 {inflight} / 上限 {max_inflight}，已到 80%：再多就会被快速回 503。"))
    } else {
        alert("inflight_saturation", "在途请求", "ok", "fault_platform_guard_inflight",
            format!("在途 {inflight} / 上限 {max_inflight}。"))
    });

    let slo = number(Some(&latency["slo_ms"])).unwrap_or(latency::SLO_MS as f64);
    for (code, label, section, metric) in [
        ("ingest_latency_upload", "入库延迟（上传→落库）", "upload", "fault_platform_latency_upload_p95_ms"),
        ("ingest_latency_process", "入库延迟（解析→可用）", "process", "fault_platform_latency_process_p95_ms"),
    ] {
        let p95 = number(latency[section].get("p95_ms"));
        alerts.push(match p95 {
            None => alert(code, label, "ok", metric, "样本不足，暂不判定（不空口宣称达标）。".to_string()),
            Some(p95) if p95 <= slo => {
                alert(code, label, "ok", metric, format!("p95 {p95} ms，未超 {slo} ms。"))
            }
            Some(p95) => alert(code, label, "warn", metric, format!("p95 {p95} ms，已超 {slo} ms 的契约。")),
        });
    }

    let pool_size = number(snapshot["db"]["pool"].get("size")).unwrap_or(0.0);
    let pool_idle = number(snapshot["db"]["pool"].get("idle")).unwrap_or(0.0);
    let pool_max = number(snapshot["db"]["pool"].get("max")).unwrap_or(0.0).max(1.0);
    alerts.push(if pool_size >= pool_max && pool_idle <= 0.0 {
        alert("db_pool_saturation", "数据库连接池", "warn", "fault_platform_db_pool_size",
            format!("连接 {pool_size} / 上限 {pool_max}，空闲 0：新请求会排队，查是否有慢查询或连接泄漏。"))
    } else {
        alert("db_pool_saturation", "数据库连接池", "ok", "fault_platform_db_pool_size",
            format!("连接 {pool_size} / 上限 {pool_max}，空闲 {pool_idle}。"))
    });

    let connections = &guard["connections"];
    let connections_active = number(connections.get("active")).unwrap_or(0.0);
    let connections_max = number(connections.get("max")).unwrap_or(1.0).max(1.0);
    alerts.push(if connections.get("enforced").and_then(Value::as_bool).unwrap_or(false) && connections_active >= connections_max {
        alert("connection_saturation", "入站连接", "warn", "fault_platform_connections_active",
            format!("入站连接 {connections_active} / 上限 {connections_max}：新连接会被 503 拒绝并关闭，查是否有长连接泄漏或压测。"))
    } else {
        alert("connection_saturation", "入站连接", "ok", "fault_platform_connections_active",
            format!("入站连接 {connections_active} / 上限 {connections_max}。"))
    });

    let quarantine = number(snapshot.get("quarantine_pending")).unwrap_or(0.0);
    alerts.push(if quarantine > 0.0 {
        alert("quarantine_pending", "异常留存积压", "warn", "fault_platform_quarantine_pending",
            format!("有 {quarantine} 条异常留存待人工核查（异常数据留存页）。"))
    } else {
        alert("quarantine_pending", "异常留存积压", "ok", "fault_platform_quarantine_pending", "没有待核查的异常留存。".to_string())
    });

    // 第 12 条：采集数据质量。样本不足 20 条不判定；隔离率 ≥5% 报 warn；读不到不能当 0。
    let ingest = &snapshot["ingest"];
    let ingest_available = ingest.get("available").and_then(Value::as_bool).unwrap_or(false);
    let waves = number(ingest.get("waves_in_window")).unwrap_or(0.0);
    let quarantined = number(ingest.get("quarantine_in_window")).unwrap_or(0.0);
    let ingest_reasons = ingest["reasons"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .take(2)
                .filter_map(|row| {
                    let reason = row.get("reason").and_then(Value::as_str)?;
                    let count = number(row.get("count")).unwrap_or(0.0) as u64;
                    Some(format!("{reason} {count} 条"))
                })
                .collect::<Vec<_>>()
                .join("、")
        })
        .unwrap_or_default();
    alerts.push(if !ingest_available {
        alert("ingest_quality", "采集数据质量", "warn", "fault_platform_ingest_quality_ratio",
            "读不到入库质量（数据库读取失败）：先查数据库，别把空数据当成质量好。".to_string())
    } else if waves + quarantined < 20.0 {
        alert("ingest_quality", "采集数据质量", "ok", "fault_platform_ingest_quality_ratio",
            format!("窗口内入库 {waves} 条波形、隔离 {quarantined} 条：样本不足 20 条，暂不判定质量。"))
    } else {
        let ratio = quarantined / (waves + quarantined);
        if ratio >= 0.05 {
            alert("ingest_quality", "采集数据质量", "warn", "fault_platform_ingest_quality_ratio",
                format!("窗口内入库 {waves} 条、隔离 {quarantined} 条（{:.1}%，阈值 5%）：先看隔离原因（{ingest_reasons}）。", ratio * 100.0))
        } else {
            alert("ingest_quality", "采集数据质量", "ok", "fault_platform_ingest_quality_ratio",
                format!("窗口内入库 {waves} 条、隔离 {quarantined} 条（{:.1}%），低于 5% 阈值。", ratio * 100.0))
        }
    });

    // 装置在线率：不看「离线绝对条数」，而看「不健康的占比」——现场常备几台备机不该长期报警。
    // 阈值取 0.5：一半以上装置不在线（含从未上报）才会 warn；读不到计数时也 warn（不能当 0 糊过去）。
    let devices = &snapshot["devices"];
    let device_total = number(devices.get("total"));
    let device_online = number(devices.get("online")).unwrap_or(0.0);
    let device_offline = number(devices.get("offline")).unwrap_or(0.0);
    let device_unknown = number(devices.get("unknown")).unwrap_or(0.0);
    let device_timeout = number(devices.get("timeout_seconds")).unwrap_or(180.0);
    alerts.push(match device_total {
        None => alert("device_offline", "装置在线率", "warn", "fault_platform_devices_total",
            "读不到装置计数（数据库读取失败）：无法判断在线率，先查数据库。".to_string()),
        Some(total) if total <= 0.0 => alert("device_offline", "装置在线率", "ok", "fault_platform_devices_total",
            "台账与上报里都还没有装置：先去「设备配置 → 参数定值」登记，或让装置上报一次工况/波形。".to_string()),
        Some(total) => {
            let not_online = device_offline + device_unknown;
            let detail = format!(
                "在线 {device_online} / 共 {total}（离线 {device_offline}、从未上报 {device_unknown}），阈值 {device_timeout} 秒。"
            );
            if not_online / total >= 0.5 {
                alert("device_offline", "装置在线率", "warn", "fault_platform_devices_total",
                    format!("{detail} 一半以上装置不健康，先看「设备配置 → 设备总览」里的最近上报与证据。"))
            } else {
                alert("device_offline", "装置在线率", "ok", "fault_platform_devices_total", detail)
            }
        }
    });

    // 第 13 条：入库静默。台账里已经有装置，但窗口内一条波形都没有 —— 这和「样本不足」不是一回事：
    // 样本不足是没法定量质量；静默要提示「可能采集/传输断了，也可能现场确实没有故障」，让人去看设备总览。
    let ingest_hours = number(ingest.get("window_hours")).unwrap_or(24.0);
    alerts.push(if !ingest_available {
        alert("ingest_silence", "入库静默", "ok", "fault_platform_waves_ingested_window",
            "读不到入库质量时不单独判定静默（上面「采集数据质量」已报读取失败）。".to_string())
    } else if device_total.unwrap_or(0.0) > 0.0 && waves <= 0.0 {
        alert("ingest_silence", "入库静默", "warn", "fault_platform_waves_ingested_window",
            format!(
                "台账里有 {} 台装置，但窗口内 0 条波形（窗口 {ingest_hours} 小时）：可能是采集/传输中断，也可能现场确实没有故障；先去「设备配置 → 设备总览」看最近上报与证据。",
                device_total.unwrap_or(0.0)
            ))
    } else if device_total.unwrap_or(0.0) > 0.0 {
        alert("ingest_silence", "入库静默", "ok", "fault_platform_waves_ingested_window",
            format!("窗口内入库 {waves} 条波形，不是静默。"))
    } else {
        alert("ingest_silence", "入库静默", "ok", "fault_platform_waves_ingested_window",
            "台账里还没有装置：没有可对比的上报来源，不判静默。".to_string())
    });


    // 第 14 条：进程内存。3 年以上的长期运行，最该盯的是「斜率」而不是「绝对值」，
    // 但进程自己算不了斜率（快照无状态），所以这里只报「到预警线没有」，斜率交给
    // 指标采样历史与外部监控（Prometheus 侧建议对 fault_platform_process_rss_mb 配 rate 告警）。
    let process = &snapshot["process"];
    let process_available = process.get("available").and_then(Value::as_bool).unwrap_or(false);
    let rss = number(process.get("rss_mb"));
    let rss_warn = rss_warn_threshold_mb();
    let peak = number(process.get("peak_rss_mb"));
    let handles = number(process.get("handles"));
    alerts.push(match (process_available, rss) {
        (true, Some(current)) if current >= rss_warn => alert(
            "memory_pressure",
            "进程内存",
            "warn",
            "fault_platform_process_rss_mb",
            format!(
                "本进程常驻内存 {current:.1} MB（峰值 {:.1} MB、句柄 {}），已到预警线 {rss_warn:.0} MB：长期运行请对照「运行采样」看是否持续上涨，必要时安排重启窗口。",
                peak.unwrap_or(0.0),
                handles.map(|value| value as u64).map(|value| value.to_string()).unwrap_or_else(|| "—".into())
            ),
        ),
        (true, Some(current)) => alert(
            "memory_pressure",
            "进程内存",
            "ok",
            "fault_platform_process_rss_mb",
            format!(
                "本进程常驻内存 {current:.1} MB（峰值 {:.1} MB、句柄 {}），预警线 {rss_warn:.0} MB。",
                peak.unwrap_or(0.0),
                handles.map(|value| value as u64).map(|value| value.to_string()).unwrap_or_else(|| "—".into())
            ),
        ),
        _ => alert(
            "memory_pressure",
            "进程内存",
            "ok",
            "fault_platform_process_rss_mb",
            "读不到本进程内存时不误报；只有 Windows 部署才现读。".to_string(),
        ),
    });

    alerts
}

/// 把指标快照渲染成 Prometheus 文本。缺样本的延迟指标写 NaN，不编 0。
pub fn prometheus_text(snapshot: &Value, alerts: &[Alert]) -> String {
    let mut out = String::new();
    let gauge = |out: &mut String, name: &str, help: &str, value: String| {
        out.push_str(&format!("# HELP {name} {help}\n# TYPE {name} gauge\n{name} {value}\n"));
    };
    let counter = |out: &mut String, name: &str, help: &str, value: f64| {
        out.push_str(&format!("# HELP {name} {help}\n# TYPE {name} counter\n{name} {value}\n"));
    };
    let guard = &snapshot["guard"];
    let num = |value: Option<&Value>| number(value).map(|n| n.to_string()).unwrap_or_else(|| "NaN".to_string());

    gauge(&mut out, "fault_platform_uptime_seconds", "自进程启动以来的秒数", num(snapshot.get("uptime_seconds")));
    let process = &snapshot["process"];
    gauge(&mut out, "fault_platform_process_rss_mb", "本进程常驻内存（MB）", num(process.get("rss_mb")));
    gauge(&mut out, "fault_platform_process_peak_rss_mb", "本进程峰值常驻内存（MB）", num(process.get("peak_rss_mb")));
    gauge(&mut out, "fault_platform_process_handles", "本进程打开的句柄数", num(process.get("handles")));
    gauge(&mut out, "fault_platform_migration_current", "schema 与预期一致为 1，否则 0",
        if snapshot["db"]["migration"] == "current" { "1".into() } else { "0".into() });
    gauge(&mut out, "fault_platform_web_installed", "前端产物已就位为 1，否则 0",
        if snapshot["web"]["installed"].as_bool().unwrap_or(false) { "1".into() } else { "0".into() });
    gauge(&mut out, "fault_platform_faults_total", "故障记录条数", num(snapshot.get("faults_total")));
    gauge(&mut out, "fault_platform_quarantine_pending", "待人工核查的异常留存条数", num(snapshot.get("quarantine_pending")));
    gauge(&mut out, "fault_platform_devices_total", "台账与上报里的装置总数", num(Some(&snapshot["devices"]["total"])));
    gauge(&mut out, "fault_platform_devices_online", "最近上报未超阈值的装置数", num(Some(&snapshot["devices"]["online"])));
    gauge(&mut out, "fault_platform_devices_offline", "有上报但已超阈值的装置数", num(Some(&snapshot["devices"]["offline"])));
    gauge(&mut out, "fault_platform_devices_unknown", "从未上报（含时间戳异常）的装置数", num(Some(&snapshot["devices"]["unknown"])));
    gauge(&mut out, "fault_platform_waves_ingested_window", "窗口内入库波形条数", num(Some(&snapshot["ingest"]["waves_in_window"])));
    gauge(&mut out, "fault_platform_quarantine_window", "窗口内被隔离报文条数", num(Some(&snapshot["ingest"]["quarantine_in_window"])));
        gauge(&mut out, "fault_platform_jobs_total", "任务表总行数（含已结束）", num(Some(&snapshot["jobs"]["total"])));
        gauge(&mut out, "fault_platform_jobs_running", "未结束的任务数", num(Some(&snapshot["jobs"]["running"])));
        counter(&mut out, "fault_platform_jobs_pruned_total", "进程启动以来清理掉的已结束任务数", number(Some(&snapshot["jobs"]["pruned_total"])).unwrap_or(0.0));
    gauge(&mut out, "fault_platform_ingest_quality_ratio", "窗口内隔离条数占入库总数的比例", {
        let waves = number(Some(&snapshot["ingest"]["waves_in_window"])).unwrap_or(0.0);
        let quarantined = number(Some(&snapshot["ingest"]["quarantine_in_window"])).unwrap_or(0.0);
        if snapshot["ingest"]["available"].as_bool().unwrap_or(false) && waves + quarantined > 0.0 {
            format!("{:.4}", quarantined / (waves + quarantined))
        } else {
            "NaN".to_string()
        }
    });
    gauge(&mut out, "fault_platform_guard_inflight", "当前在途请求数", num(guard.get("inflight")));
    gauge(&mut out, "fault_platform_guard_max_inflight", "在途请求上限", num(guard.get("max_inflight")));
    gauge(&mut out, "fault_platform_latency_upload_p95_ms", "上传到落库的 p95 毫秒", num(snapshot["latency"]["upload"].get("p95_ms")));
    gauge(&mut out, "fault_platform_latency_process_p95_ms", "解析到可用的 p95 毫秒", num(snapshot["latency"]["process"].get("p95_ms")));
    gauge(&mut out, "fault_platform_db_pool_size", "已建立的数据库连接数", num(Some(&snapshot["db"]["pool"]["size"])));
    gauge(&mut out, "fault_platform_db_pool_idle", "空闲的数据库连接数", num(Some(&snapshot["db"]["pool"]["idle"])));
    gauge(&mut out, "fault_platform_db_pool_max", "数据库连接池上限", num(Some(&snapshot["db"]["pool"]["max"])));
    gauge(&mut out, "fault_platform_connections_active", "当前占用的入站连接名额", num(Some(&guard["connections"]["active"])));
    gauge(&mut out, "fault_platform_connections_max", "入站连接名额上限", num(Some(&guard["connections"]["max"])));
    counter(&mut out, "fault_platform_guard_timeout_total", "进程启动以来被 504 中止的请求数", number(guard.get("timeout_total")).unwrap_or(0.0));
    counter(&mut out, "fault_platform_guard_rejected_total", "进程启动以来因在途上限被 503 拒绝的请求数", number(guard.get("rejected_total")).unwrap_or(0.0));
    counter(&mut out, "fault_platform_guard_rate_limited_total", "进程启动以来被 429 限流的请求数", number(guard.get("rate_limited_total")).unwrap_or(0.0));
    counter(&mut out, "fault_platform_guard_login_lockouts_total", "进程启动以来登录失败触发锁定的次数", number(guard.get("login_lockouts_total")).unwrap_or(0.0));
    counter(&mut out, "fault_platform_connections_rejected_total", "进程启动以来因连接上限被 503 拒绝的连接数", number(guard["connections"].get("rejected_total")).unwrap_or(0.0));

    let critical = alerts.iter().filter(|alert| alert.state == "critical").count();
    let warn = alerts.iter().filter(|alert| alert.state == "warn").count();
    gauge(&mut out, "fault_platform_alerts_critical", "critical 级告警条数", critical.to_string());
    gauge(&mut out, "fault_platform_alerts_warn", "warn 级告警条数", warn.to_string());
    out
}

/// 组装指标快照。读失败的计数写 null，不写 0——0 会被当成「真的没有」。
pub(crate) async fn snapshot(state: &AppState) -> Value {
    let revision = state.store.schema_revision().await.ok();
    let migration = match revision.as_deref() {
        Some(revision) if revision == crate::SCHEMA_REVISION => "current",
        Some(_) => "mismatch",
        None => "unknown",
    };
    let faults = state.store.count_faults().await.ok();
    let quarantine = state.store.ingest_quarantine_count().await.ok();
    let retention = state.store.retention_summary().await.ok();
    let availability = crate::report_pdf::PdfFont::availability();
    let pool = state.store.pool_stats();
    // 需求①「采集数据质量」：窗口内入库波形与隔离报文，读不到就写 available:false + 原因。
    let (ingest_hours, ingest_since) = ingest_window();
    let ingest = match state.store.ingest_quality(&ingest_since, ingest_hours).await {
        Ok(quality) => ingest_json(&quality),
        Err(error) => ingest_unavailable(ingest_hours, &error.to_string()),
    };
    // 需求①：装置侧也进可观测。口径与「设备配置 → 设备总览」一致：
    // 台账（device_communications）∪ 在线证据（device_presence）；
    // online = 最后上报距今 ≤ 阈值，offline = 有上报但超时，unknown = 从未上报（含时间戳解析不了）。
    let device_timeout = crate::device_presence_timeout_seconds();
    let now = chrono::Utc::now();
    let mut device_ids: BTreeSet<String> = BTreeSet::new();
    if let Ok(rows) = state.store.all_generic("device_communications").await {
        for record in rows {
            if let Some(device_id) = record.get("device_id").and_then(Value::as_str) {
                if !device_id.is_empty() {
                    device_ids.insert(device_id.to_string());
                }
            }
        }
    }
    let mut device_seen: BTreeMap<String, String> = BTreeMap::new();
    if let Ok(rows) = state.store.list_device_presence().await {
        for row in rows {
            device_ids.insert(row.device_id.clone());
            device_seen.insert(row.device_id, row.last_seen_at);
        }
    }
    let mut devices_online = 0u64;
    let mut devices_offline = 0u64;
    let mut devices_unknown = 0u64;
    for device_id in &device_ids {
        match device_seen.get(device_id) {
            None => devices_unknown += 1,
            Some(seen_at) => match chrono::DateTime::parse_from_rfc3339(seen_at) {
                Err(_) => devices_unknown += 1,
                Ok(parsed) => {
                    let age = (now - parsed.with_timezone(&chrono::Utc)).num_seconds().max(0);
                    if age <= device_timeout {
                        devices_online += 1;
                    } else {
                        devices_offline += 1;
                    }
                }
            },
        }
    }
    let devices_total = device_ids.len() as u64;
    // 需求①：任务表也要有规模指标——它没有保留策略时只会单向增长（单端测距/导入/归档各写一行）。
    let (jobs_total, jobs_running) = state.store.count_jobs().await.unwrap_or((0, 0));
    json!({
        "process": process_sample(),
        "generated_at": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        "started_at": latency::started_at(),
        "uptime_seconds": latency::uptime_seconds(),
        "pid": std::process::id(),
        "db": {
            "schema_revision": revision,
            "expected_schema_revision": crate::SCHEMA_REVISION,
            "migration": migration,
            "pool": {
                "size": pool.0,
                "idle": pool.1,
                "max": pool.2,
            },
        },
        "guard": crate::http_guard::snapshot(),
        "overload": overload::snapshot(),
        "latency": latency::snapshot(),
        "faults_total": faults,
        "quarantine_pending": quarantine,
        "ingest": ingest,
        "retention": retention,
        "devices": {
            "total": devices_total,
            "online": devices_online,
            "offline": devices_offline,
            "unknown": devices_unknown,
            "timeout_seconds": device_timeout,
        },
        "jobs": {
            "total": jobs_total,
            "running": jobs_running,
            "pruned_total": crate::job_retention::pruned_total(),
        },
        "web": { "installed": state.web.is_installed() },
        "report_pdf": { "available": availability.available, "font_path": availability.path, "reason": availability.reason },
        "exempt_from_timeout": crate::http_guard::snapshot()["bypass_prefixes"].clone(),
    })
}

/// `GET /api/v2/system/metrics`：一份 JSON，界面与脚本共用。
pub async fn metrics(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(response) = auth::require_v2(&state, &headers, "ops.manage").await {
        return response;
    }
    let snapshot = snapshot(&state).await;
    Json(json!({ "metrics": snapshot, "caliber": METRICS_CALIBER })).into_response()
}

/// `GET /api/v2/system/alerts`：阈值判定的三档结果。
pub async fn alerts(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(response) = auth::require_v2(&state, &headers, "ops.manage").await {
        return response;
    }
    let snapshot = snapshot(&state).await;
    let alerts = evaluate(&snapshot);
    let critical = alerts.iter().filter(|alert| alert.state == "critical").count();
    let warn = alerts.iter().filter(|alert| alert.state == "warn").count();
    Json(json!({
        "alerts": alerts,
        "critical": critical,
        "warn": warn,
        "ok": alerts.len() - critical - warn,
        "generated_at": snapshot["generated_at"],
        "caliber": ALERTS_CALIBER,
    }))
    .into_response()
}

/// `GET /api/v2/system/metrics/prometheus`：给外部监控抓取的文本格式。
///
/// 刻意不做匿名放行：指标里有故障条数与内网拓扑线索，抓取端带 Bearer 令牌取。
pub async fn prometheus(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(response) = auth::require_v2(&state, &headers, "ops.manage").await {
        return response;
    }
    let snapshot = snapshot(&state).await;
    let alerts = evaluate(&snapshot);
    let body = prometheus_text(&snapshot, &alerts);
    (
        StatusCode::OK,
        [
            ("content-type", PROMETHEUS_CONTENT_TYPE.to_string()),
            ("cache-control", "no-store".to_string()),
        ],
        body,
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clean_snapshot() -> Value {
        json!({
            "uptime_seconds": 3600,
            "faults_total": 7,
            "quarantine_pending": 0,
            "db": {
                "migration": "current",
                "schema_revision": crate::SCHEMA_REVISION,
                "pool": { "size": 2, "idle": 1, "max": 16 },
            },
            "web": { "installed": true },
            "devices": { "total": 3, "online": 3, "offline": 0, "unknown": 0, "timeout_seconds": 180 },
            "jobs": { "total": 3, "running": 1, "pruned_total": 4 },
            "process": { "available": true, "pid": 4242, "rss_mb": 120.5, "peak_rss_mb": 180.0, "handles": 210 },
            "ingest": {
                "available": true,
                "window_hours": 24,
                "waves_in_window": 40,
                "last_wave_at": "2026-10-22T08:00:00Z",
                "quarantine_in_window": 0,
                "quarantine_pending": 0,
                "reasons": [],
            },
            "latency": {
                "slo_ms": 1000,
                "upload": { "p95_ms": 12 },
                "process": { "p95_ms": null },
            },
            "guard": {
                "inflight": 1,
                "max_inflight": 64,
                "timeout_total": 0,
                "rejected_total": 0,
                "rate_limited_total": 0,
                "login_lockouts_total": 0,
                "request_timeout_ms": 30000,
                "rate_limit_per_minute": 600,
                "rate_burst": 120,
                "connections": {
                    "active": 2,
                    "max": 256,
                    "rejected_total": 0,
                    "acquire_timeout_ms": 100,
                    "enforced": true,
                },
            },
        })
    }

    #[test]
    fn clean_snapshot_has_no_warnings() {
        let alerts = evaluate(&clean_snapshot());
        assert!(alerts.iter().all(|alert| alert.state == "ok"), "干净的快照不该报警：{alerts:?}");
        // 规则表：schema、前端产物、超时、限流、在途、上传延迟、处理延迟、连接池、入站连接、异常留存、装置在线率、采集数据质量、入库静默。
        assert_eq!(alerts.len(), 14);
    }

    #[test]
    fn schema_mismatch_and_missing_web_are_critical() {
        let mut snapshot = clean_snapshot();
        snapshot["db"]["migration"] = json!("mismatch");
        snapshot["web"]["installed"] = json!(false);
        let alerts = evaluate(&snapshot);
        let critical: Vec<&str> = alerts
            .iter()
            .filter(|alert| alert.state == "critical")
            .map(|alert| alert.code)
            .collect();
        assert_eq!(critical, vec!["schema_mismatch", "web_missing"]);
    }

    #[test]
    fn saturations_and_slow_latency_are_warnings() {
        let mut snapshot = clean_snapshot();
        snapshot["guard"]["inflight"] = json!(60);
        snapshot["guard"]["timeout_total"] = json!(3);
        snapshot["guard"]["rate_limited_total"] = json!(9);
        snapshot["latency"]["upload"]["p95_ms"] = json!(1500);
        snapshot["quarantine_pending"] = json!(2);
        let alerts = evaluate(&snapshot);
        let warned: Vec<&str> = alerts
            .iter()
            .filter(|alert| alert.state == "warn")
            .map(|alert| alert.code)
            .collect();
        assert_eq!(
            warned,
            vec!["request_timeouts", "rate_limited", "inflight_saturation", "ingest_latency_upload", "quarantine_pending"]
        );
    }

    #[test]
    fn saturated_connection_pool_is_a_warning() {
        let mut snapshot = clean_snapshot();
        snapshot["db"]["pool"] = serde_json::json!({ "size": 16, "idle": 0, "max": 16 });
        let alerts = evaluate(&snapshot);
        let pool = alerts.iter().find(|alert| alert.code == "db_pool_saturation").expect("必须有连接池规则");
        assert_eq!(pool.state, "warn");
        assert!(pool.detail.contains("空闲 0"), "{}", pool.detail);
        assert_eq!(pool.metric, "fault_platform_db_pool_size");
    }

    #[test]
    fn saturated_connections_are_a_warning() {
        let mut snapshot = clean_snapshot();
        snapshot["guard"]["connections"]["active"] = json!(256);
        let alerts = evaluate(&snapshot);
        let connections = alerts
            .iter()
            .find(|alert| alert.code == "connection_saturation")
            .expect("必须有入站连接规则");
        assert_eq!(connections.state, "warn");
        assert!(connections.detail.contains("503"), "{}", connections.detail);
        assert_eq!(connections.metric, "fault_platform_connections_active");
    }

    #[test]
    fn memory_above_threshold_is_a_warning() {
        let mut snapshot = clean_snapshot();
        snapshot["process"] = json!({ "available": true, "pid": 4242, "rss_mb": 640.2, "peak_rss_mb": 700.0, "handles": 260 });
        let alerts = evaluate(&snapshot);
        let memory = alerts.iter().find(|alert| alert.code == "memory_pressure").expect("必须有进程内存规则");
        assert_eq!(memory.state, "warn", "{}", memory.detail);
        assert!(memory.detail.contains("预警线"), "{}", memory.detail);
        assert_eq!(memory.metric, "fault_platform_process_rss_mb");
    }

    #[test]
    fn unreadable_process_memory_is_not_reported_as_leak() {
        let mut snapshot = clean_snapshot();
        snapshot["process"] = json!({ "available": false, "reason": "读不到本进程内存（GetProcessMemoryInfo 失败）" });
        let alerts = evaluate(&snapshot);
        let memory = alerts.iter().find(|alert| alert.code == "memory_pressure").expect("必须有进程内存规则");
        assert_eq!(memory.state, "ok", "读不到时不误报");
        assert!(memory.detail.contains("不误报"), "{}", memory.detail);
    }

    #[test]
    fn silent_ingest_with_devices_is_a_warning() {
        let mut snapshot = clean_snapshot();
        snapshot["devices"] = json!({ "total": 2, "online": 2, "offline": 0, "unknown": 0, "timeout_seconds": 180 });
        snapshot["ingest"]["waves_in_window"] = json!(0);
        snapshot["ingest"]["quarantine_in_window"] = json!(0);
        let alerts = evaluate(&snapshot);
        let silence = alerts.iter().find(|alert| alert.code == "ingest_silence").expect("必须有入库静默规则");
        assert_eq!(silence.state, "warn", "{}", silence.detail);
        assert!(silence.detail.contains("窗口内 0 条波形"), "{}", silence.detail);
        assert!(silence.detail.contains("设备总览"), "{}", silence.detail);
        assert_eq!(silence.metric, "fault_platform_waves_ingested_window");
    }

    #[test]
    fn silent_ingest_without_devices_is_not_judged() {
        let mut snapshot = clean_snapshot();
        snapshot["devices"] = json!({ "total": 0, "online": 0, "offline": 0, "unknown": 0, "timeout_seconds": 180 });
        snapshot["ingest"]["waves_in_window"] = json!(0);
        snapshot["ingest"]["quarantine_in_window"] = json!(0);
        let alerts = evaluate(&snapshot);
        let silence = alerts.iter().find(|alert| alert.code == "ingest_silence").expect("必须有入库静默规则");
        assert_eq!(silence.state, "ok", "{}", silence.detail);
        assert!(silence.detail.contains("还没有装置"), "{}", silence.detail);
    }

    #[test]
    fn unreadable_ingest_does_not_double_report_silence() {
        let mut snapshot = clean_snapshot();
        snapshot["devices"] = json!({ "total": 2, "online": 2, "offline": 0, "unknown": 0, "timeout_seconds": 180 });
        snapshot["ingest"] = json!({ "available": false, "reason": "database is gone" });
        let alerts = evaluate(&snapshot);
        let silence = alerts.iter().find(|alert| alert.code == "ingest_silence").expect("必须有入库静默规则");
        assert_eq!(silence.state, "ok", "读不到时由采集质量那条报 warn，静默不重复报警");
        let quality = alerts.iter().find(|alert| alert.code == "ingest_quality").expect("必须有采集质量规则");
        assert_eq!(quality.state, "warn");
    }

    #[test]
    fn offline_devices_are_a_warning() {
        let mut snapshot = clean_snapshot();
        snapshot["devices"] = json!({ "total": 4, "online": 1, "offline": 2, "unknown": 1, "timeout_seconds": 180 });
        let alerts = evaluate(&snapshot);
        let devices = alerts.iter().find(|alert| alert.code == "device_offline").expect("必须有装置在线率规则");
        assert_eq!(devices.state, "warn", "{}", devices.detail);
        assert!(devices.detail.contains("在线 1 / 共 4"), "{}", devices.detail);
        assert_eq!(devices.metric, "fault_platform_devices_total");
    }

    #[test]
    fn unreadable_device_counts_are_a_warning_not_zero() {
        let mut snapshot = clean_snapshot();
        snapshot.as_object_mut().unwrap().remove("devices");
        let alerts = evaluate(&snapshot);
        let devices = alerts.iter().find(|alert| alert.code == "device_offline").expect("必须有装置在线率规则");
        assert_eq!(devices.state, "warn", "读不到计数不能当 0");
        assert!(devices.detail.contains("读取失败"), "{}", devices.detail);
    }

    #[test]
    fn high_quarantine_ratio_is_a_warning() {
        let mut snapshot = clean_snapshot();
        snapshot["ingest"]["waves_in_window"] = json!(90);
        snapshot["ingest"]["quarantine_in_window"] = json!(10);
        snapshot["ingest"]["reasons"] = json!([{ "reason": "decode_failed", "count": 8 }]);
        let alerts = evaluate(&snapshot);
        let ingest = alerts.iter().find(|alert| alert.code == "ingest_quality").expect("必须有采集数据质量规则");
        assert_eq!(ingest.state, "warn", "{}", ingest.detail);
        assert!(ingest.detail.contains("decode_failed"), "{}", ingest.detail);
        assert!(ingest.detail.contains("10.0%"), "{}", ingest.detail);
    }

    #[test]
    fn thin_samples_are_not_judged() {
        let mut snapshot = clean_snapshot();
        snapshot["ingest"]["waves_in_window"] = json!(3);
        snapshot["ingest"]["quarantine_in_window"] = json!(1);
        let alerts = evaluate(&snapshot);
        let ingest = alerts.iter().find(|alert| alert.code == "ingest_quality").expect("必须有采集数据质量规则");
        assert_eq!(ingest.state, "ok", "样本不足不能判质量差：{}", ingest.detail);
        assert!(ingest.detail.contains("样本不足"), "{}", ingest.detail);
    }

    #[test]
    fn unreadable_ingest_quality_is_a_warning() {
        let mut snapshot = clean_snapshot();
        snapshot["ingest"] = json!({ "available": false, "window_hours": 24, "reason": "database is gone" });
        let alerts = evaluate(&snapshot);
        let ingest = alerts.iter().find(|alert| alert.code == "ingest_quality").expect("必须有采集数据质量规则");
        assert_eq!(ingest.state, "warn", "读不到不能当质量好");
        assert!(ingest.detail.contains("读不到"), "{}", ingest.detail);
    }

    #[test]
    fn prometheus_text_has_help_type_and_values() {
        let snapshot = clean_snapshot();
        let text = prometheus_text(&snapshot, &evaluate(&snapshot));
        assert!(text.contains("# TYPE fault_platform_uptime_seconds gauge"));
        assert!(text.contains("fault_platform_uptime_seconds 3600"));
        assert!(text.contains("fault_platform_migration_current 1"));
        assert!(text.contains("fault_platform_web_installed 1"));
        assert!(text.contains("fault_platform_guard_max_inflight 64"));
        assert!(text.contains("fault_platform_alerts_critical 0"));
        assert!(text.contains("# TYPE fault_platform_jobs_total gauge"));
        assert!(text.contains("fault_platform_jobs_total 3"));
        assert!(text.contains("fault_platform_jobs_running 1"));
        assert!(text.contains("fault_platform_jobs_pruned_total 4"), "清理计数是 counter：{text}");
        // 样本不足的延迟指标写 NaN，不能编 0。
        assert!(text.contains("fault_platform_latency_process_p95_ms NaN"));
        assert!(text.contains("fault_platform_db_pool_max 16"));
        assert!(text.contains("fault_platform_devices_total 3"));
        assert!(text.contains("fault_platform_devices_online 3"));
        assert!(text.contains("fault_platform_devices_unknown 0"));
        assert!(text.contains("fault_platform_connections_active 2"));
        assert!(text.contains("fault_platform_connections_max 256"));
        assert!(text.contains("fault_platform_connections_rejected_total 0"));
        assert!(text.contains("fault_platform_db_pool_size 2"));
        assert!(text.contains("# TYPE fault_platform_guard_timeout_total counter"));
    }

    #[test]
    fn metrics_read_failures_stay_null_instead_of_zero() {
        // 计数读失败时快照里是 null：判定不能把它当真 0（这里只验证 number() 的行为）。
        assert_eq!(number(Some(&Value::Null)), None);
        assert_eq!(number(Some(&json!(0))), Some(0.0));
        assert_eq!(number(Some(&json!("12"))), Some(12.0));
    }
}
