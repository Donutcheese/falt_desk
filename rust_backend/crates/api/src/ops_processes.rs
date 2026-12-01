//! 需求⑥：进程管理（Windows 服务）的后端实现。
//!
//! 口径先说清楚（与前端、运维手册、契约保持一致）：
//!
//! - 只管理本机这台机器上真实存在的服务：`FaultLocation-API`、`FaultLocation-Ingest`、
//!   `FaultLocation-MariaDB`，以及可选的 `FaultLocation-FRPC`（未安装时如实返回 `not_installed`，
//!   不伪造 Running）；
//! - 不做「杀任意进程」、不做远程控制、不管理 MariaDB 内部实例；
//! - WinSW 2.12 的内嵌 CLI 没有 kill，强制重启只能先 `taskkill /F /T /PID` 再 `sc start`；
//! - API 重启自己是自杀式操作：先回 202，再由独立进程在后台执行 stop → start，
//!   响应才不会变成连接中断。
//!
//! 服务状态的读取与动作执行都走「探测接口」`ServiceProbe`，生产实现调 `sc.exe`/`taskkill`，
//! 测试实现返回预置快照——这样契约测试不需要真的去重启本机服务。

use std::process::Command;
use std::sync::{Arc, OnceLock, RwLock};
use std::time::{Duration, Instant};

use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::auth;
use crate::{v2, AppState};

/// 进程管理页的口径，随接口一起返回，前端直接显示，避免两边各写一份。
pub const PROCESS_CALIBER: &str = "只管理本机 Windows 服务：FaultLocation-API（管理 + 算法 + Web 托管）、\
FaultLocation-Ingest（通讯与规约解析）、FaultLocation-MariaDB（数据库），以及可选的 FaultLocation-FRPC；\
WinSW 是「包装进程 + 业务子进程」双层结构，列表里的 pid 取服务状态里的真实 pid；\
强制重启先 taskkill /F /T 再 sc start，属于最后手段；不提供「杀任意进程」和远程控制。";

/// 服务依赖方向：停 API → 停 Ingest → 停 MariaDB，反向启动。契约与前端都按这个顺序提示。
pub const STOP_ORDER: &[&str] = &["FaultLocation-API", "FaultLocation-Ingest", "FaultLocation-MariaDB"];

/// 远程接入服务的固定名：进程管理、远程接入诊断与运维脚本共用这一个常量。
pub const FRPC_SERVICE_NAME: &str = "FaultLocation-FRPC";

/// 平台托管的服务（顺序即展示顺序）。
#[derive(Debug, Clone, Copy)]
pub struct ManagedService {
    /// Windows 服务名。
    pub name: &'static str,
    /// 中文名。
    pub label: &'static str,
    /// 职责说明。
    pub role: &'static str,
    /// 是否是平台必需服务（FRPC 为可选）。
    pub required: bool,
}

/// 服务清单：这里就是唯一真源，前端与契约测试都读这里。
pub const SERVICES: &[ManagedService] = &[
    ManagedService {
        name: "FaultLocation-API",
        label: "平台 API",
        role: "管理接口、测距算法、Web 界面托管（18443）",
        required: true,
    },
    ManagedService {
        name: "FaultLocation-Ingest",
        label: "采集入库",
        role: "链路通讯、规约解析、波形入库（控制面 18444）",
        required: true,
    },
    ManagedService {
        name: "FaultLocation-MariaDB",
        label: "数据库",
        role: "MariaDB 11.4 实例（3306），API 与 Ingest 都依赖它",
        required: true,
    },
    ManagedService {
        name: FRPC_SERVICE_NAME,
        label: "远程接入",
        role: "frp 客户端（可选，未安装时状态为 not_installed）",
        required: false,
    },
];

/// 服务状态：只映射 Windows 服务控制器给出的状态，不自造第三种含义。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceState {
    /// 正在运行。
    Running,
    /// 已停止。
    Stopped,
    /// 启动中。
    StartPending,
    /// 停止中。
    StopPending,
    /// 已暂停。
    Paused,
    /// 无法识别的状态字符串。
    Unknown,
}

impl ServiceState {
    /// 契约里的状态字符串。
    pub fn as_str(self) -> &'static str {
        match self {
            ServiceState::Running => "running",
            ServiceState::Stopped => "stopped",
            ServiceState::StartPending => "start_pending",
            ServiceState::StopPending => "stop_pending",
            ServiceState::Paused => "paused",
            ServiceState::Unknown => "unknown",
        }
    }

    /// 中文标签。
    pub fn label_cn(self) -> &'static str {
        match self {
            ServiceState::Running => "运行中",
            ServiceState::Stopped => "已停止",
            ServiceState::StartPending => "启动中",
            ServiceState::StopPending => "停止中",
            ServiceState::Paused => "已暂停",
            ServiceState::Unknown => "未知",
        }
    }

    /// 从 `sc queryex` 的状态行里认出状态；认不出返回 `None`。
    pub fn from_sc_token(token: &str) -> Option<Self> {
        let upper = token.to_ascii_uppercase();
        let state = if upper.contains("START_PENDING") {
            ServiceState::StartPending
        } else if upper.contains("STOP_PENDING") {
            ServiceState::StopPending
        } else if upper.contains("PAUSED") {
            ServiceState::Paused
        } else if upper.contains("RUNNING") {
            ServiceState::Running
        } else if upper.contains("STOPPED") {
            ServiceState::Stopped
        } else {
            return None;
        };
        Some(state)
    }

    /// 是否处于「稳定」状态（不在 pending 中）。
    pub fn is_settled(self) -> bool {
        matches!(self, ServiceState::Running | ServiceState::Stopped | ServiceState::Paused)
    }
}

/// 一次探测的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceSnapshot {
    /// 状态。
    pub state: ServiceState,
    /// 服务状态里的 pid（`sc queryex` 的 `PID` 行），拿不到为 None。
    pub pid: Option<u32>,
    /// 原始输出片段，排障时原样给出，便于运维核对。
    pub raw: String,
}

/// 探测失败：服务不存在（1060）与其它错误要分开，前端据此显示 not_installed 还是 failed。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeError {
    /// 服务未安装（Windows 错误 1060 / 输出里含 does not exist）。
    NotInstalled,
    /// 其它失败（权限、服务控制器无响应等），带中文原因。
    Failed(String),
}

impl ProbeError {
    /// 中文原因。
    pub fn reason(&self) -> String {
        match self {
            ProbeError::NotInstalled => "服务未安装".to_string(),
            ProbeError::Failed(reason) => reason.clone(),
        }
    }
}

/// 探测与动作执行接口：生产实现走 `sc.exe`，测试实现返回预置数据。
pub trait ServiceProbe: Send + Sync {
    /// 查询状态。
    fn query(&self, service: &str) -> Result<ServiceSnapshot, ProbeError>;
    /// 请求停止（`sc stop`）。
    fn stop(&self, service: &str) -> Result<(), String>;
    /// 请求启动（`sc start`）。
    fn start(&self, service: &str) -> Result<(), String>;
    /// 强制结束整棵进程树（`taskkill /F /T /PID`）。
    fn kill_tree(&self, pid: u32) -> Result<(), String>;
}

static PROBE: OnceLock<RwLock<Arc<dyn ServiceProbe>>> = OnceLock::new();

fn probe_slot() -> &'static RwLock<Arc<dyn ServiceProbe>> {
    PROBE.get_or_init(|| RwLock::new(Arc::new(SystemProbe)))
}

/// 当前探测实现。
pub fn current_probe() -> Arc<dyn ServiceProbe> {
    probe_slot().read().expect("进程探测锁被写坏").clone()
}

/// 替换探测实现：只给测试用。
pub fn set_service_probe(probe: Arc<dyn ServiceProbe>) {
    *probe_slot().write().expect("进程探测锁被写坏") = probe;
}

/// 恢复成生产实现：只给测试用。
pub fn reset_service_probe() {
    *probe_slot().write().expect("进程探测锁被写坏") = Arc::new(SystemProbe);
}

/// 是否允许真的执行「重启 API 自己」：测试里设 `FAULT_PLATFORM_OPS_PROCESS_DRY_RUN=1` 关掉，
/// 否则契约测试一跑就会把本机的 FaultLocation-API 服务停掉。
fn dry_run() -> bool {
    std::env::var("FAULT_PLATFORM_OPS_PROCESS_DRY_RUN")
        .map(|value| matches!(value.trim(), "1" | "true" | "yes"))
        .unwrap_or(false)
}

/// 生产实现：`sc.exe queryex|stop|start`、`taskkill /F /T /PID`。
pub struct SystemProbe;

impl SystemProbe {
    fn run(program: &str, args: &[&str]) -> Result<String, String> {
        let output = Command::new(program)
            .args(args)
            .output()
            .map_err(|error| format!("执行 {program} 失败：{error}"))?;
        let stdout = String::from_utf8_lossy(&output.stdout).to_string();
        let stderr = String::from_utf8_lossy(&output.stderr).to_string();
        if output.status.success() {
            Ok(stdout)
        } else {
            let detail = if stderr.trim().is_empty() { stdout } else { stderr };
            Err(format!("{program} 退出码 {:?}：{}", output.status.code(), detail.trim()))
        }
    }
}

impl ServiceProbe for SystemProbe {
    fn query(&self, service: &str) -> Result<ServiceSnapshot, ProbeError> {
        match Self::run("sc.exe", &["queryex", service]) {
            Ok(stdout) => parse_queryex(&stdout).ok_or_else(|| {
                ProbeError::Failed(format!("无法从 sc queryex 输出里认出状态：{}", stdout.trim()))
            }),
            Err(reason) => {
                if looks_like_missing_service(&reason) {
                    Err(ProbeError::NotInstalled)
                } else {
                    Err(ProbeError::Failed(reason))
                }
            }
        }
    }

    fn stop(&self, service: &str) -> Result<(), String> {
        Self::run("sc.exe", &["stop", service]).map(|_| ())
    }

    fn start(&self, service: &str) -> Result<(), String> {
        Self::run("sc.exe", &["start", service]).map(|_| ())
    }

    fn kill_tree(&self, pid: u32) -> Result<(), String> {
        Self::run("taskkill.exe", &["/F", "/T", "/PID", &pid.to_string()]).map(|_| ())
    }
}

/// `sc queryex` 的输出里是否有「服务不存在」的标志（英文与中文两种系统都认）。
fn looks_like_missing_service(output: &str) -> bool {
    let lower = output.to_ascii_lowercase();
    lower.contains("1060")
        || lower.contains("does not exist")
        || output.contains("不存在")
        || lower.contains("failed 1060")
}

/// 解析 `sc queryex` 的输出：状态行里认状态 token，`PID` 行取数字。
pub fn parse_queryex(stdout: &str) -> Option<ServiceSnapshot> {
    let mut state = None;
    let mut pid = None;
    for line in stdout.lines() {
        if state.is_none() {
            if let Some(found) = ServiceState::from_sc_token(line) {
                // 只认状态行（含 `STATE` / `状态`），避免把服务名里的词当状态。
                let upper = line.to_ascii_uppercase();
                if upper.contains("STATE") || line.contains("状态") {
                    state = Some(found);
                }
            }
        }
        if pid.is_none() {
            let upper = line.to_ascii_uppercase();
            if upper.contains("PID") {
                pid = line
                    .rsplit(|ch: char| !ch.is_ascii_digit())
                    .find(|part| !part.is_empty())
                    .and_then(|part| part.parse::<u32>().ok());
            }
        }
    }
    Some(ServiceSnapshot {
        state: state.unwrap_or(ServiceState::Unknown),
        pid,
        raw: stdout.trim().to_string(),
    })
}

/// 服务清单里的名字 → 定义。
pub fn service_by_name(name: &str) -> Option<&'static ManagedService> {
    SERVICES
        .iter()
        .find(|service| service.name.eq_ignore_ascii_case(name.trim()))
}

fn row_for(service: &ManagedService) -> Value {
    let probe = current_probe();
    match probe.query(service.name) {
        Ok(snapshot) => json!({
            "name": service.name,
            "label": service.label,
            "role": service.role,
            "required": service.required,
            "installed": true,
            "state": snapshot.state.as_str(),
            "state_label": snapshot.state.label_cn(),
            "pid": snapshot.pid,
            "reason": Value::Null,
        }),
        Err(ProbeError::NotInstalled) => json!({
            "name": service.name,
            "label": service.label,
            "role": service.role,
            "required": service.required,
            "installed": false,
            "state": "not_installed",
            "state_label": "未安装",
            "pid": Value::Null,
            "reason": "本机没有这个服务（FRPC 属于可选项）",
        }),
        Err(ProbeError::Failed(reason)) => json!({
            "name": service.name,
            "label": service.label,
            "role": service.role,
            "required": service.required,
            "installed": true,
            "state": "unknown",
            "state_label": "读取失败",
            "pid": Value::Null,
            "reason": reason,
        }),
    }
}

/// 需求⑥：列出本机托管服务的状态。
pub async fn list_processes(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(response) = auth::require_v2(&state, &headers, "ops.manage").await {
        return response;
    }
    let rows: Vec<Value> = SERVICES.iter().map(row_for).collect();
    let running = rows
        .iter()
        .filter(|row| row["state"] == "running")
        .count();
    Json(json!({
        "records": rows,
        "total": SERVICES.len(),
        "running": running,
        "api_pid": std::process::id(),
        "platform": std::env::consts::OS,
        "supported": cfg!(windows),
        "stop_order": STOP_ORDER,
        "generated_at": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        "caliber": PROCESS_CALIBER,
    }))
    .into_response()
}

/// 重启请求体。
#[derive(Debug, Deserialize)]
pub struct RestartBody {
    /// 是否强制：先 taskkill /F /T 再 sc start（最后手段）。
    pub force: Option<bool>,
    /// 二次确认：必须显式给 true，避免误点。
    pub confirm: Option<bool>,
}

/// 等待服务进入目标状态（`sc stop`/`sc start` 都是异步的，必须轮询）。
///
/// 这里用 `tokio::time::sleep` 而不是 `std::thread::sleep`：轮询最长等 30 秒，
/// 阻塞式睡眠会把 API 的异步运行时线程一起卡住，别的请求跟着排队。
async fn wait_for_state(
    probe: &Arc<dyn ServiceProbe>,
    service: &str,
    wanted: ServiceState,
    timeout: Duration,
) -> Result<ServiceSnapshot, String> {
    let started = Instant::now();
    let mut last = String::from("还没有拿到状态");
    while started.elapsed() < timeout {
        match probe.query(service) {
            Ok(snapshot) => {
                if snapshot.state == wanted || (wanted == ServiceState::Running && snapshot.state == ServiceState::Paused) {
                    return Ok(snapshot);
                }
                last = format!("当前状态 {}（{}）", snapshot.state.as_str(), snapshot.state.label_cn());
            }
            Err(error) => last = error.reason(),
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    Err(format!("等待 {service} 进入 {} 超时：{last}", wanted.as_str()))
}

/// 需求⑥：重启一个本机服务。
///
/// - 服务不存在 → 404 `unknown_service`；
/// - 不带 `confirm: true` → 400 `confirm_required`（重启是有副作用的动作）；
/// - 重启 API 自己 → 202 + `deferred: true`，由独立进程在后台执行；
/// - 其它服务 → 同步等状态收敛，返回前后快照。
pub async fn restart_process(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(name): Path<String>,
    payload: Result<Json<RestartBody>, JsonRejection>,
) -> Response {
    // 先鉴权再看请求体：否则未登录请求会因为 JSON 解析失败拿到 422 而不是 401。
    let principal = match auth::require_v2(&state, &headers, "ops.manage").await {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    let Some(service) = service_by_name(&name) else {
        return v2(StatusCode::NOT_FOUND, "unknown_service", "本机托管清单里没有这个服务");
    };
    let body = match payload {
        Ok(Json(body)) => body,
        Err(_) => return v2(StatusCode::UNPROCESSABLE_ENTITY, "bad_json", "请求体不是合法 JSON"),
    };
    if body.confirm != Some(true) {
        return v2(
            StatusCode::BAD_REQUEST,
            "confirm_required",
            "重启会短暂中断服务，请带 confirm: true 再调用",
        );
    }
    if !cfg!(windows) {
        return v2(
            StatusCode::NOT_IMPLEMENTED,
            "platform_unsupported",
            "进程管理只支持 Windows 服务，当前平台没有 sc.exe",
        );
    }
    let probe = current_probe();
    let before = match probe.query(service.name) {
        Ok(snapshot) => snapshot,
        Err(ProbeError::NotInstalled) => {
            return v2(StatusCode::CONFLICT, "service_not_installed", "本机没有安装这个服务，无法重启");
        }
        Err(ProbeError::Failed(reason)) => {
            return v2(StatusCode::SERVICE_UNAVAILABLE, "service_unreadable", &reason);
        }
    };
    let force = body.force.unwrap_or(false);
    let detail = format!(
        "重启 {}（force={force}），操作前状态 {} pid={:?}",
        service.name,
        before.state.as_str(),
        before.pid
    );

    // API 重启自己：先回 202，再交给独立进程去做，否则响应会随进程一起消失。
    if service.name == "FaultLocation-API" {
        if dry_run() {
            return (
                StatusCode::ACCEPTED,
                Json(json!({
                    "accepted": true,
                    "deferred": true,
                    "dry_run": true,
                    "service": service.name,
                    "before": { "state": before.state.as_str(), "pid": before.pid },
                    "message": "已受理（演练模式：未真的执行重启）",
                })),
            )
                .into_response();
        }
        let spawn = spawn_self_restart(force, before.pid);
        let note = match &spawn {
            Ok(note) => (*note).to_string(),
            Err(reason) => reason.clone(),
        };
        let outcome = if spawn.is_ok() { "success" } else { "failure" };
        audit(
            &state,
            &principal.subject,
            "ops.process.restart",
            service.name,
            outcome,
            &format!("{detail}；{note}"),
        )
        .await;
        let mut body = json!({
            "accepted": true,
            "deferred": true,
            "service": service.name,
            "before": { "state": before.state.as_str(), "pid": before.pid },
            "message": "已受理：API 会在响应写回之后由独立进程重启，界面约 20 秒内重连",
        });
        if let Err(reason) = spawn {
            body["detail"] = json!(reason);
        }
        return (StatusCode::ACCEPTED, Json(body)).into_response();
    }

    let started = Instant::now();
    let result: Result<ServiceSnapshot, String> = async {
        if force {
            let Some(pid) = before.pid else {
                return Err("拿不到服务 pid，无法强制结束；请改用普通重启".to_string());
            };
            probe.kill_tree(pid)?;
            wait_for_state(&probe, service.name, ServiceState::Stopped, Duration::from_secs(15)).await?;
            probe.start(service.name)?;
            wait_for_state(&probe, service.name, ServiceState::Running, Duration::from_secs(30)).await
        } else if matches!(before.state, ServiceState::Running | ServiceState::Paused) {
            probe.stop(service.name)?;
            wait_for_state(&probe, service.name, ServiceState::Stopped, Duration::from_secs(20)).await?;
            probe.start(service.name)?;
            wait_for_state(&probe, service.name, ServiceState::Running, Duration::from_secs(30)).await
        } else {
            probe.start(service.name)?;
            wait_for_state(&probe, service.name, ServiceState::Running, Duration::from_secs(30)).await
        }
    }
    .await;

    match result {
        Ok(after) => {
            let detail = format!("{detail}；新状态 {} pid={:?}", after.state.as_str(), after.pid);
            audit(&state, &principal.subject, "ops.process.restart", service.name, "success", &detail).await;
            Json(json!({
                "accepted": true,
                "deferred": false,
                "force": force,
                "service": service.name,
                "before": { "state": before.state.as_str(), "pid": before.pid },
                "after": { "state": after.state.as_str(), "pid": after.pid },
                "took_ms": started.elapsed().as_millis() as u64,
            }))
            .into_response()
        }
        Err(reason) => {
            audit(&state, &principal.subject, "ops.process.restart", service.name, "failure", &format!("{detail}；失败：{reason}")).await;
            v2(StatusCode::BAD_GATEWAY, "restart_failed", &reason)
        }
    }
}

async fn audit(state: &AppState, subject: &str, action: &str, resource: &str, outcome: &str, detail: &str) {
    let _ = state
        .store
        .append_audit(subject, subject, action, "windows_service", resource, outcome, detail)
        .await;
}

/// 用独立进程执行「停 API → 等 → 起 API」：当前进程随后会被停掉，不能在 tokio 任务里做。
fn spawn_self_restart(force: bool, pid: Option<u32>) -> Result<&'static str, String> {
    let script = if force {
        let pid = pid.ok_or_else(|| "拿不到 pid，无法强制重启".to_string())?;
        format!(
            "taskkill /F /T /PID {pid} >NUL 2>&1 & timeout /t 2 /nobreak >NUL & sc start FaultLocation-API >NUL 2>&1"
        )
    } else {
        "sc stop FaultLocation-API >NUL 2>&1 & timeout /t 3 /nobreak >NUL & sc start FaultLocation-API >NUL 2>&1".to_string()
    };
    let mut command = Command::new("cmd.exe");
    command.args(["/c", &script]).stdin(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW(0x0800_0000) | DETACHED_PROCESS(0x0000_0008) | CREATE_NEW_PROCESS_GROUP(0x0000_0200)
        command.creation_flags(0x0800_0000 | 0x0000_0008 | 0x0000_0200);
    }
    command
        .spawn()
        .map(|_| "已交给独立的 cmd 进程执行")
        .map_err(|error| format!("拉起重启脚本失败：{error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn queryex(state_line: &str, pid_line: &str) -> String {
        format!(
            "SERVICE_NAME: FaultLocation-Ingest\n        TYPE               : 10  WIN32_OWN_PROCESS\n        STATE              : {state_line}\n        WIN32_EXIT_CODE    : 0  (0x0)\n        PID                : {pid_line}\n"
        )
    }

    #[test]
    fn parses_running_state_and_pid() {
        let snapshot = parse_queryex(&queryex("4  RUNNING", "4321")).expect("应能解析");
        assert_eq!(snapshot.state, ServiceState::Running);
        assert_eq!(snapshot.pid, Some(4321));
    }

    #[test]
    fn parses_pending_and_stopped_states() {
        let pending = parse_queryex(&queryex("2  START_PENDING", "0")).expect("应能解析");
        assert_eq!(pending.state, ServiceState::StartPending);
        assert!(!pending.state.is_settled());
        let stopped = parse_queryex(&queryex("1  STOPPED", "0")).expect("应能解析");
        assert_eq!(stopped.state, ServiceState::Stopped);
        assert_eq!(stopped.pid, Some(0));
    }

    #[test]
    fn missing_service_is_recognised_from_output() {
        assert!(looks_like_missing_service("FAILED 1060: The specified service does not exist as an installed service."));
        assert!(looks_like_missing_service("失败 1060: 指定的服务未安装。"));
        assert!(!looks_like_missing_service("FAILED 5: Access is denied."));
    }

    #[test]
    fn every_managed_service_is_in_stop_order() {
        for service in SERVICES.iter().filter(|service| service.required) {
            assert!(
                STOP_ORDER.contains(&service.name),
                "必需服务 {} 必须在停止顺序里",
                service.name
            );
        }
    }

    #[test]
    fn caliber_mentions_boundaries() {
        assert!(PROCESS_CALIBER.contains("不提供"));
        assert!(PROCESS_CALIBER.contains("远程"));
        assert!(PROCESS_CALIBER.contains("taskkill"));
    }
}
