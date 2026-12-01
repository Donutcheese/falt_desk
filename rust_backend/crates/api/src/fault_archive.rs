//! 故障事件自动归档：把每个故障的归档包（ZIP）落到磁盘，并登记在 `jobs` 表里。
//!
//! 为什么用「扫描 + 后台 worker」而不是在某个 handler 里挂钩子：故障记录由
//! `crates/application/src/confirm.rs`（复核确认）与 `crates/application/src/diagnosis.rs`
//! （诊断）直接写库，API 层根本没有 `insert_fault` 调用点；任何「在故障创建接口里顺手归档」
//! 的写法都会漏掉这两条真实来源，也会漏掉历史故障。扫描式实现对所有来源一视同仁。
//!
//! 任务状态只用 `jobs` 表已有列，不新增表：`kind = "fault_archive"`、
//! `request_json = {"record_id": 故障号}`、`result_json` 存文件名/字节数/摘要/条目数与落盘路径。
//! 归档包内容与 `GET /api/v2/faults/{id}/package` 完全同源（都走 `fault_package::build`），
//! 区别只是这边落盘留存、那边即取即下。

use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Duration;

use serde_json::json;

use persistence::Store;

use crate::fault_package::{self, FaultPackage};
use crate::{line_name_for_device, AppState};

/// 归档任务在 `jobs.kind` 里的取值。
pub const ARCHIVE_JOB_KIND: &str = "fault_archive";

/// 归档口径：给界面与运维看，也进 `GET /api/v2/faults/{id}/archive` 响应。
pub const ARCHIVE_CALIBER: &str = "平台按固定间隔扫描故障记录，为每个未归档的故障生成一份归档包（ZIP）并落盘，内容与「下载故障归档包」同源：COMTRADE 波形 + manifest + 测距结果。归档只保留最新一次成功结果；失败的包不会写盘，原因写进任务记录。归档不改变故障记录本身，也不替代复核。";

/// 默认扫描间隔（秒）：太密没意义，太稀会让「刚发生的故障」等太久。
const DEFAULT_SWEEP_SECONDS: u64 = 60;
/// 单轮最多处理的任务数：一次扫太多会长时间占用启动线程。
const SWEEP_BATCH: i64 = 20;
/// 单轮最多检查的最近故障数。
const FAULT_SCAN_LIMIT: i64 = 200;

/// 扫描间隔；0 表示关闭定时任务（测试与离线环境用）。
pub fn configured_sweep_interval() -> Option<Duration> {
    let seconds = std::env::var("FAULT_PLATFORM_FAULT_ARCHIVE_SWEEP_SECONDS")
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_SWEEP_SECONDS);
    if seconds == 0 {
        None
    } else {
        Some(Duration::from_secs(seconds))
    }
}

/// 归档目录：优先 `FAULT_PLATFORM_FAULT_ARCHIVE_DIR`，否则 `%PROGRAMDATA%\FaultLocation\fault-packages`。
///
/// 不往安装目录（`Program Files`）里写业务数据：那是升级会覆盖的位置，归档包必须活过升级。
pub fn archive_dir() -> PathBuf {
    resolve_archive_dir(
        std::env::var("FAULT_PLATFORM_FAULT_ARCHIVE_DIR").ok().as_deref(),
        std::env::var("PROGRAMDATA").ok().as_deref(),
    )
}

/// 目录解析的纯函数版本：给测试用，避免测试互相改进程级环境变量。
fn resolve_archive_dir(explicit: Option<&str>, program_data: Option<&str>) -> PathBuf {
    if let Some(explicit) = explicit {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    if let Some(program_data) = program_data {
        let trimmed = program_data.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed).join("FaultLocation").join("fault-packages");
        }
    }
    PathBuf::from("fault-packages")
}

/// 故障号的落盘键。用原始字节的 SHA256，避免 `a/b` 与 `a_b` 被替换成同一个文件名。
pub fn archive_object_key(record_id: &str) -> String {
    persistence::sha256_hex(record_id.as_bytes())
}

/// 地区目录名。只接受稳定的标识字符；其余标识改用摘要，避免路径穿越。
pub fn archive_directory_key(database_id: &str) -> String {
    let safe = !database_id.is_empty()
        && database_id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_');
    if safe {
        database_id.to_string()
    } else {
        persistence::sha256_hex(database_id.as_bytes())
    }
}

pub fn archive_file_name(record_id: &str) -> String {
    format!("fault-{}.zip", archive_object_key(record_id))
}

/// `{归档根}/{database_id}/fault-{故障号摘要}.zip`。
pub fn archive_path(database_id: &str, record_id: &str) -> PathBuf {
    archive_dir()
        .join(archive_directory_key(database_id))
        .join(archive_file_name(record_id))
}

/// 加载故障归档包所需的一切，供归档 worker 与下载接口共用。
///
/// 返回 `Ok(None)` 表示故障记录不存在；`Err` 是存储层或渲染失败，调用方决定映射成
/// 什么状态码（接口给 5xx，worker 记进任务原因）。
pub async fn load_package(
    store: &Store,
    record_id: &str,
) -> Result<Option<FaultPackage>, String> {
    let record = match store.get_fault(record_id).await {
        Ok(Some(record)) => record,
        Ok(None) => return Ok(None),
        Err(error) => return Err(format!("读取故障记录失败：{error}")),
    };
    let span = store.fault_span(record_id).await.ok().flatten();
    let type_judgement = store.fault_type_judgement(record_id).await.ok().flatten();
    // wave_file_ids 是波形 id 数组（application 侧写入），去重但保留写入顺序。
    let mut wave_ids: Vec<String> = Vec::new();
    if let Some(items) = record.wave_file_ids.as_array() {
        for item in items {
            if let Some(text) = item.as_str() {
                if !wave_ids.iter().any(|known| known == text) {
                    wave_ids.push(text.to_string());
                }
            }
        }
    }
    let mut waves = Vec::new();
    let mut missing = Vec::new();
    for wave_id in &wave_ids {
        let wave = match store.get_wave(wave_id).await {
            Ok(Some(wave)) => wave,
            Ok(None) => {
                missing.push(wave_id.clone());
                continue;
            }
            Err(error) => return Err(format!("读取波形 {wave_id} 失败：{error}")),
        };
        let samples = match store.wave_samples(wave_id).await {
            Ok(Some(samples)) => samples,
            Ok(None) => Vec::new(),
            Err(error) => return Err(format!("读取波形样点 {wave_id} 失败：{error}")),
        };
        let line_name = line_name_for_device(store, &wave.device_id).await;
        waves.push(fault_package::PackageWave {
            wave,
            samples,
            line_name,
        });
    }
    let generated_at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    match fault_package::build(
        &record,
        span.as_ref(),
        type_judgement.as_ref(),
        waves,
        &missing,
        &generated_at,
    ) {
        Ok(package) => Ok(Some(package)),
        Err(message) => Err(format!("渲染故障归档包失败：{message}")),
    }
}

/// 把一份归档包写进该地区自己的目录，返回写盘路径。
async fn persist(package: &FaultPackage, database_id: &str, record_id: &str) -> Result<PathBuf, String> {
    let path = archive_path(database_id, record_id);
    let Some(directory) = path.parent() else {
        return Err("归档路径没有目录".into());
    };
    if let Err(error) = tokio::fs::create_dir_all(directory).await {
        return Err(format!("创建归档目录 {directory:?} 失败：{error}"));
    }
    if let Err(error) = tokio::fs::write(&path, &package.bytes).await {
        return Err(format!("写入归档包 {path:?} 失败：{error}"));
    }
    Ok(path)
}

/// 归档一条故障，返回可放进 `jobs.result_json` 的结果对象。
pub async fn archive_record(
    store: &Store,
    database_id: &str,
    record_id: &str,
) -> Result<serde_json::Value, String> {
    let Some(package) = load_package(store, record_id).await? else {
        return Err(format!("故障记录 {record_id} 不存在"));
    };
    let path = persist(&package, database_id, record_id).await?;
    Ok(json!({
        "record_id": record_id,
        "database_id": database_id,
        "object_key": archive_object_key(record_id),
        "file_name": archive_file_name(record_id),
        "bytes": package.bytes.len(),
        "digest": package.digest,
        "entries": package.entry_count,
        "path": path.to_string_lossy(),
        "archive_dir": archive_dir().to_string_lossy(),
    }))
}

/// 核对落盘文件仍属于这个地区，且字节摘要与任务记录一致。
/// 旧的平铺路径或摘要不符都不再当作有效归档。
pub async fn verify_saved_archive(database_id: &str, result: &serde_json::Value) -> Result<(), &'static str> {
    let recorded = result.get("database_id").and_then(|value| value.as_str()).unwrap_or("");
    if recorded.is_empty() {
        return Err("archive_unscoped");
    }
    if recorded != database_id {
        return Err("archive_region_mismatch");
    }
    let record_id = result.get("record_id").and_then(|value| value.as_str()).unwrap_or("");
    let digest = result.get("digest").and_then(|value| value.as_str()).unwrap_or("");
    let path = result.get("path").and_then(|value| value.as_str()).unwrap_or("");
    if record_id.is_empty() || digest.len() != 64 || path.is_empty() {
        return Err("archive_unscoped");
    }
    let expected = archive_path(database_id, record_id);
    if PathBuf::from(path) != expected {
        return Err("archive_unscoped");
    }
    let bytes = match tokio::fs::read(&expected).await {
        Ok(bytes) => bytes,
        Err(_) => return Err("archive_unreadable"),
    };
    if persistence::sha256_hex(&bytes) != digest {
        return Err("archive_digest_mismatch");
    }
    Ok(())
}

/// 为准入的任务建 job；同一条故障已有任务时跳过（靠已有 request_json 里的 record_id 判断）。
pub async fn enqueue_missing(store: &Store, database_id: &str) -> Result<usize, String> {
    let page = store
        .list_faults(None, None, None, None, None, None, 0, FAULT_SCAN_LIMIT)
        .await
        .map_err(|error| format!("扫描故障记录失败：{error}"))?;
    let existing = store
        .list_jobs_of_kind(ARCHIVE_JOB_KIND, 5000)
        .await
        .map_err(|error| format!("读取归档任务失败：{error}"))?;
    let mut covered: HashSet<String> = HashSet::new();
    let mut pending: HashSet<String> = HashSet::new();
    for (job_id, status, request) in &existing {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(request) else {
            continue;
        };
        let Some(record_id) = value.get("record_id").and_then(|item| item.as_str()) else {
            continue;
        };
        if status == "queued" || status == "running" {
            pending.insert(record_id.to_string());
            continue;
        }
        if status != "succeeded" {
            continue;
        }
        let Some(result) = job_result(store, job_id).await else {
            continue;
        };
        if verify_saved_archive(database_id, &result).await.is_ok() {
            covered.insert(record_id.to_string());
        }
    }
    let mut created = 0usize;
    for record in &page.records {
        if covered.contains(&record.record_id) || pending.contains(&record.record_id) {
            continue;
        }
        let request = json!({ "record_id": record.record_id, "database_id": database_id });
        match store
            .create_job(ARCHIVE_JOB_KIND, &request, None, None, "queued")
            .await
        {
            Ok(_) => created += 1,
            Err(error) => {
                tracing::warn!(%error, record_id = %record.record_id, "故障归档任务入队失败");
            }
        }
    }
    Ok(created)
}

/// 处理一批排队中的归档任务。
async fn job_result(store: &Store, job_id: &str) -> Option<serde_json::Value> {
    store.get_job(job_id).await.ok().flatten().and_then(|job| job.get("result").cloned())
}

pub async fn process_queue(store: &Store, database_id: &str) -> (usize, usize) {
    let jobs = match store
        .list_jobs_of_kind(ARCHIVE_JOB_KIND, 5000)
        .await
    {
        Ok(jobs) => jobs,
        Err(error) => {
            tracing::warn!(%error, "读取故障归档任务失败");
            return (0, 0);
        }
    };
    let mut succeeded = 0usize;
    let mut failed = 0usize;
    let mut handled = 0i64;
    for (job_id, status, request) in jobs {
        if status != "queued" || handled >= SWEEP_BATCH {
            continue;
        }
        let record_id = match serde_json::from_str::<serde_json::Value>(&request)
            .ok()
            .and_then(|value| value.get("record_id").and_then(|item| item.as_str()).map(str::to_string))
        {
            Some(record_id) => record_id,
            None => {
                let reason = "任务请求里缺少 record_id，无法归档".to_string();
                let _ = store
                    .finish_job(&job_id, "failed", None, Some(&reason))
                    .await;
                failed += 1;
                handled += 1;
                continue;
            }
        };
        match store.claim_job(&job_id, ARCHIVE_JOB_KIND).await {
            Ok(true) => {}
            Ok(false) => continue,
            Err(error) => {
                tracing::warn!(%error, job_id = %job_id, "抢占故障归档任务失败");
                continue;
            }
        }
        handled += 1;
        match archive_record(store, database_id, &record_id).await {
            Ok(result) => {
                match store
                    .finish_job(&job_id, "succeeded", Some(&result), None)
                    .await
                {
                    Ok(_) => succeeded += 1,
                    Err(error) => {
                        tracing::warn!(%error, job_id = %job_id, "写回归档任务结果失败");
                        failed += 1;
                    }
                }
            }
            Err(reason) => {
                tracing::warn!(job_id = %job_id, record_id = %record_id, %reason, "故障归档失败");
                let _ = store
                    .finish_job(&job_id, "failed", None, Some(&reason))
                    .await;
                failed += 1;
            }
        }
    }
    (succeeded, failed)
}

/// 跑一轮「补齐入队 + 处理队列」，返回计数（手动触发接口与 worker 共用）。
pub async fn run_once(state: &AppState) -> serde_json::Value {
    let targets = match crate::database_context::list_ready_business(state).await {
        Ok(targets) => targets,
        Err(error) => {
            tracing::warn!(%error, "故障归档读取就绪地区失败");
            Vec::new()
        }
    };
    let mut enqueued = 0usize;
    let mut succeeded = 0usize;
    let mut failed = 0usize;
    for target in &targets {
        let Ok(lease) = crate::database_context::checkout_business(state, target).await else {
            tracing::warn!(database_id = %target.database_id, "故障归档借出地区失败，继续其他地区");
            failed += 1;
            continue;
        };
        enqueued += enqueue_missing(&lease, &target.database_id).await.unwrap_or_else(|error| {
            tracing::warn!(%error, "故障归档入队失败");
            0
        });
        let (done, broken) = process_queue(&lease, &target.database_id).await;
        succeeded += done;
        failed += broken;
    }
    json!({
        "enqueued": enqueued,
        "succeeded": succeeded,
        "failed": failed,
        "archive_dir": archive_dir().to_string_lossy(),
        "caliber": ARCHIVE_CALIBER,
    })
}

/// 启动后台归档循环。第一次等满一个间隔才动手：重启后先让运维确认服务正常。
pub fn spawn_fault_archive_worker(state: AppState) {
    let Some(interval) = configured_sweep_interval() else {
        tracing::info!("故障自动归档定时任务已关闭（FAULT_PLATFORM_FAULT_ARCHIVE_SWEEP_SECONDS=0）");
        return;
    };
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(interval).await;
            let outcome = run_once(&state).await;
            if outcome["enqueued"].as_u64().unwrap_or(0) > 0 || outcome["succeeded"].as_u64().unwrap_or(0) > 0 {
                tracing::info!(%outcome, "故障自动归档循环完成");
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_names_do_not_collapse_different_ids() {
        assert_ne!(archive_object_key("a/b"), archive_object_key("a_b"));
        assert_ne!(archive_object_key("f-1"), archive_object_key("f_1"));
        assert_ne!(archive_path("region-a", "f-1"), archive_path("region-b", "f-1"));
        assert!(archive_file_name("a/b").starts_with("fault-"));
        assert!(archive_file_name("a/b").ends_with(".zip"));
        assert!(!archive_file_name("a/b").contains('/'));
    }

    #[test]
    fn caliber_states_what_is_archived() {
        assert!(ARCHIVE_CALIBER.contains("COMTRADE"));
        assert!(ARCHIVE_CALIBER.contains("同源"));
        assert!(!ARCHIVE_CALIBER.contains("静默"));
    }

    #[test]
    fn archive_dir_prefers_explicit_override() {
        assert_eq!(
            resolve_archive_dir(Some(r"D:\tmp\archives"), Some(r"C:\ProgramData")),
            PathBuf::from(r"D:\tmp\archives")
        );
        assert_eq!(
            resolve_archive_dir(Some("   "), Some(r"C:\ProgramData")),
            PathBuf::from(r"C:\ProgramData").join("FaultLocation").join("fault-packages")
        );
        assert_eq!(resolve_archive_dir(None, None), PathBuf::from("fault-packages"));
    }
}
