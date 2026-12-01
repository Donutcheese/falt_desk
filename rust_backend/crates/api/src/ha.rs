//! docx 817 段 13「双机主从备份」与段 238「主备切换」的运行态实现。
//!
//! 分工：
//!
//! - 持久层（`persistence::ha`）只管租约这一行：谁持有、纪元多少、心跳是否过期；
//! - 这里负责运行态：读环境变量决定模式与节点标识、起后台心跳循环、缓存当前角色、
//!   拦截备机写请求、提供主备状态查询与交接接口；
//! - 模式默认 `single`，也就是说不开 `FAULT_PLATFORM_HA_MODE=lease` 时行为与轮 58 完全一致，
//!   生产部署不会因为这次升级突然多出一个「备机只读」的拦截。
//!
//! 口径上必须说清楚的三件事：
//!
//! 1. 租约只解决「谁是主」，不做数据库复制，也没有 VIP 漂移。换主后客户端仍要把地址指到新主机；
//! 2. 备机写请求统一 503 `standby_read_only`，唯一的例外是切换接口本身（否则备机永远升不了主）；
//! 3. 强制接管（`force=true`）会直接抢占未过期的租约，只在确认主机已停机时使用，且必写审计。

use std::sync::{Arc, RwLock};

use axum::extract::rejection::JsonRejection;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Json;
use persistence::{HaLease, Store, StoreResult};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{auth, store_response, v2, AppState};

/// 主备模式开关：`single`（缺省）或 `lease`。
pub const HA_MODE_ENV: &str = "FAULT_PLATFORM_HA_MODE";
/// 节点标识；缺省用 `COMPUTERNAME:端口`，两台机器必须不同，否则会被当成同一个主。
pub const HA_NODE_ID_ENV: &str = "FAULT_PLATFORM_NODE_ID";
/// 租约心跳过期时间（毫秒）；缺省 15 秒。
pub const HA_TTL_ENV: &str = "FAULT_PLATFORM_HA_LEASE_TTL_MS";
/// 缺省 TTL：15 秒。心跳间隔取 TTL 的三分之一，最多 5 秒。
pub const DEFAULT_HA_TTL_MS: i64 = 15_000;
const MIN_TTL_MS: i64 = 3_000;
const MAX_TTL_MS: i64 = 300_000;

/// 主备状态口径，随接口一起返回。
pub const HA_RUNTIME_CALIBER: &str = "主备靠数据库单行租约协调：持有者周期性续约心跳，\
超过 TTL 未续约即视为主机失联，备用实例在下一轮循环里用条件 UPDATE 接管并把 epoch 加一；\
epoch 是围栏令牌，换主后旧主的续约必然失败。租约只决定「谁是主」，不做数据库复制，\
也没有 VIP 漂移——换主后客户端地址仍需运维指到新主机。备机上的写请求统一 503 standby_read_only，\
唯一例外是切换接口本身。";

/// 部署模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HaMode {
    /// 单实例：恒为主，不读写租约（缺省，行为与升级前一致）。
    Single,
    /// 租约模式：多实例共用同一数据库，靠租约决定主从。
    Lease,
}

impl HaMode {
    pub fn as_str(self) -> &'static str {
        match self {
            HaMode::Single => "single",
            HaMode::Lease => "lease",
        }
    }
}

/// 当前节点角色。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HaRole {
    Primary,
    Standby,
}

impl HaRole {
    pub fn as_str(self) -> &'static str {
        match self {
            HaRole::Primary => "primary",
            HaRole::Standby => "standby",
        }
    }
}

#[derive(Debug, Clone)]
struct HaState {
    role: HaRole,
    lease: Option<HaLease>,
    last_error: Option<String>,
    /// 最近一次心跳/接管尝试的时间（毫秒），用于界面显示「多久没刷新」。
    checked_ms: i64,
}

/// 主备运行态：可克隆，内部共享一把短锁（只在读写几个字段时持有，不跨 await）。
#[derive(Clone)]
pub struct HaRuntime {
    mode: HaMode,
    node_id: String,
    ttl_ms: i64,
    state: Arc<RwLock<HaState>>,
}

impl HaRuntime {
    /// 读环境变量决定模式、节点标识与 TTL；非法值回落缺省并打日志，不静默。
    pub fn from_env() -> Self {
        let raw_mode = std::env::var(HA_MODE_ENV).unwrap_or_default();
        let mode = match raw_mode.trim().to_ascii_lowercase().as_str() {
            "" | "single" => HaMode::Single,
            "lease" => HaMode::Lease,
            other => {
                tracing::warn!(
                    value = other,
                    "{} 只支持 single / lease，按 single 处理",
                    HA_MODE_ENV
                );
                HaMode::Single
            }
        };
        let node_id = std::env::var(HA_NODE_ID_ENV)
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(default_node_id);
        let ttl_ms = std::env::var(HA_TTL_ENV)
            .ok()
            .and_then(|value| value.trim().parse::<i64>().ok())
            .map(|value| value.clamp(MIN_TTL_MS, MAX_TTL_MS))
            .unwrap_or(DEFAULT_HA_TTL_MS);
        if mode == HaMode::Lease {
            tracing::info!(
                node_id = %node_id,
                ttl_ms,
                "主备租约模式已启用（docx 段 13/238）"
            );
        }
        Self {
            mode,
            node_id,
            ttl_ms,
            state: Arc::new(RwLock::new(HaState {
                // 单机模式恒为主；租约模式启动时先按备机待命，扫到租约无人持有或已过期再接管。
                role: if mode == HaMode::Lease {
                    HaRole::Standby
                } else {
                    HaRole::Primary
                },
                lease: None,
                last_error: None,
                checked_ms: 0,
            })),
        }
    }

    /// 供集成测试直接构造：模式、节点标识、TTL 显式给出，不读环境变量。
    #[doc(hidden)]
    pub fn for_test(mode: HaMode, node_id: &str, ttl_ms: i64) -> Self {
        Self {
            mode,
            node_id: node_id.to_string(),
            ttl_ms,
            state: Arc::new(RwLock::new(HaState {
                role: if mode == HaMode::Lease {
                    HaRole::Standby
                } else {
                    HaRole::Primary
                },
                lease: None,
                last_error: None,
                checked_ms: 0,
            })),
        }
    }

    pub fn mode(&self) -> HaMode {
        self.mode
    }

    pub fn node_id(&self) -> &str {
        &self.node_id
    }

    pub fn ttl_ms(&self) -> i64 {
        self.ttl_ms
    }

    /// 备机才拦截写请求；单机模式永远不拦截。
    pub fn is_standby(&self) -> bool {
        self.mode == HaMode::Lease && self.role() == HaRole::Standby
    }

    pub fn role(&self) -> HaRole {
        self.read_state(|state| state.role)
    }

    fn read_state<T>(&self, f: impl FnOnce(&HaState) -> T) -> T {
        match self.state.read() {
            Ok(guard) => f(&guard),
            Err(poisoned) => f(&poisoned.into_inner()),
        }
    }

    fn write_state(&self, f: impl FnOnce(&mut HaState)) {
        match self.state.write() {
            Ok(mut guard) => f(&mut guard),
            Err(poisoned) => f(&mut poisoned.into_inner()),
        }
    }

    fn heartbeat_interval(&self) -> std::time::Duration {
        std::time::Duration::from_millis((self.ttl_ms / 3).clamp(1_000, 5_000) as u64)
    }

    /// 记下租约与角色，并把角色变化写成日志（现场只看日志也能追出换主时间点）。
    fn apply_lease(&self, lease: HaLease, role: HaRole) {
        let previous = self.role();
        self.write_state(|state| {
            state.role = role;
            state.lease = Some(lease.clone());
            state.last_error = None;
            state.checked_ms = persistence::current_time_ms();
        });
        if previous != role {
            tracing::warn!(
                node_id = %self.node_id,
                role = role.as_str(),
                epoch = lease.epoch,
                holder = ?lease.holder_node,
                "主备角色发生变化"
            );
        }
    }

    fn record_error(&self, message: String) {
        tracing::warn!(node_id = %self.node_id, error = %message, "主备心跳失败");
        self.write_state(|state| {
            state.last_error = Some(message);
            state.checked_ms = persistence::current_time_ms();
        });
    }

    /// 一轮心跳：主续约、备抢租约。抽成独立函数，便于测试直接驱动而不等定时器。
    pub async fn tick(&self, store: &Store) {
        if self.mode == HaMode::Single {
            return;
        }
        let now = persistence::current_time_ms();
        match self.role() {
            HaRole::Primary => match store.ha_renew(&self.node_id, self.ttl_ms).await {
                Ok(true) => {
                    if let Ok(lease) = store.ha_lease().await {
                        self.apply_lease(lease, HaRole::Primary);
                    }
                }
                Ok(false) => {
                    // 被别人接管了：立刻降为备机，写请求从下一条开始被拦。
                    tracing::warn!(
                        node_id = %self.node_id,
                        "租约已被其他节点接管，本节点降为备机"
                    );
                    self.write_state(|state| {
                        state.role = HaRole::Standby;
                        state.checked_ms = now;
                    });
                }
                Err(error) => self.record_error(error.to_string()),
            },
            HaRole::Standby => match store.ha_try_acquire(&self.node_id, self.ttl_ms).await {
                Ok(Some(lease)) => self.apply_lease(lease, HaRole::Primary),
                Ok(None) => {
                    if let Ok(lease) = store.ha_lease().await {
                        self.apply_lease(lease, HaRole::Standby);
                    }
                }
                Err(error) => self.record_error(error.to_string()),
            },
        }
    }

    /// 拼当前主备状态；`store` 只用来读租约与就绪检查，不改任何东西。
    pub async fn status_json(&self, store: &Store) -> StoreResult<Value> {
        let (role, lease, last_error, checked_ms) = self.read_state(|state| {
            (
                state.role,
                state.lease.clone(),
                state.last_error.clone(),
                state.checked_ms,
            )
        });
        // 缓存里还没有租约（刚启动、还没跑过心跳）时直接读一次库：
        // 状态接口不该因为「循环还没跑」把租约表报成不可用。
        let lease = match lease {
            Some(lease) => Some(lease),
            None if self.mode == HaMode::Lease => store.ha_lease().await.ok(),
            None => None,
        };
        let mut body = store
            .ha_status_with(
                self.mode.as_str(),
                &self.node_id,
                role.as_str(),
                self.ttl_ms,
                lease.as_ref(),
            )
            .await?;
        if let Some(object) = body.as_object_mut() {
            object.insert("last_error".into(), json!(last_error));
            object.insert("checked_ms".into(), json!(checked_ms));
            object.insert(
                "heartbeat_interval_ms".into(),
                json!(self.heartbeat_interval().as_millis() as i64),
            );
            object.insert("runtime_caliber".into(), json!(HA_RUNTIME_CALIBER));
        }
        Ok(body)
    }

    /// 健康视图里的精简版（一条命令能看出谁是主、纪元多少）。
    pub fn health_json(&self) -> Value {
        let (role, lease) = self.read_state(|state| (state.role, state.lease.clone()));
        json!({
            "mode": self.mode.as_str(),
            "role": role.as_str(),
            "node_id": self.node_id,
            "epoch": lease.as_ref().map(|value| value.epoch).unwrap_or(0),
            "holder_node": lease.as_ref().and_then(|value| value.holder_node.clone()),
            "switchover_supported": self.mode == HaMode::Lease,
            "deferred": self.mode != HaMode::Lease,
            "caliber": HA_RUNTIME_CALIBER,
        })
    }

    /// 起后台心跳循环：不管主备，每 TTL/3 走一轮 `tick`。
    pub fn spawn_heartbeat(self, store: Store) {
        if self.mode == HaMode::Single {
            return;
        }
        let interval = self.heartbeat_interval();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(interval);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                ticker.tick().await;
                self.tick(&store).await;
            }
        });
    }
}

fn default_node_id() -> String {
    let host = std::env::var("COMPUTERNAME")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| std::env::var("HOSTNAME").ok().filter(|value| !value.trim().is_empty()))
        .unwrap_or_else(|| "node".to_string());
    let port = std::env::var("FAULT_PLATFORM_API_PORT")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "api".to_string());
    format!("{}:{}", host.trim(), port.trim())
}

/// docx 段 238：主备状态查询（`audit.read`，与切换动作分开授权）。
pub async fn read_ha_status(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(response) = auth::require_v2(&state, &headers, "audit.read").await {
        return response;
    }
    match state.ha.status_json(&state.store).await {
        Ok(body) => Json(body).into_response(),
        Err(error) => store_response(error, true),
    }
}

#[derive(Debug, Deserialize)]
pub struct HaSwitchoverBody {
    /// 目标节点：给出时把租约交给它（当前必须是主，交完自己降为备机）。
    pub target_node: Option<String>,
    /// 强制接管：目标节点心跳仍新鲜时也能抢，只在确认主机已停机时使用。
    pub force: Option<bool>,
}

/// docx 段 238：主备切换。
///
/// 两种用法：
///
/// - 备机调用、不带 `target_node`：自己接管（主机失联时自动模式已经会做，这里是人工兜底）；
/// - 主机调用、带 `target_node`：主动把租约交给指定节点，配合计划内维护。
pub async fn switchover_ha(
    State(state): State<AppState>,
    headers: HeaderMap,
    payload: Result<Json<HaSwitchoverBody>, JsonRejection>,
) -> Response {
    // 先鉴权再看请求体：否则未登录请求会因为 JSON 解析失败拿到 422 而不是 401。
    let principal = match auth::require_v2(&state, &headers, "ops.ha.switchover").await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let body = match payload {
        Ok(Json(body)) => body,
        Err(_) => return v2(StatusCode::UNPROCESSABLE_ENTITY, "bad_json", "请求体不是合法 JSON"),
    };
    if state.ha.mode() != HaMode::Lease {
        return v2(
            StatusCode::CONFLICT,
            "ha_single_mode",
            "当前是单机模式（FAULT_PLATFORM_HA_MODE 缺省 single），没有备用节点可切换；\
             要启用主备请在两个实例上设 FAULT_PLATFORM_HA_MODE=lease 并连同一数据库",
        );
    }
    let node_id = state.ha.node_id().to_string();
    match body.target_node.as_deref().map(str::trim).filter(|value| !value.is_empty()) {
        Some(target) => {
            if state.ha.role() != HaRole::Primary {
                return v2(
                    StatusCode::CONFLICT,
                    "ha_not_primary",
                    &format!("本节点 {node_id} 当前不是主，无法把租约交给别的节点；要自己接管请不要带 target_node"),
                );
            }
            if target == node_id {
                return v2(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "ha_invalid_target",
                    "目标节点不能是自己；要自己接管请不要带 target_node",
                );
            }
            match state.store.ha_handover(&node_id, Some(target)).await {
                Ok(lease) => {
                    // 交接成功：本节点立刻降为备机，写请求从下一条开始被拦。
                    state.ha.apply_lease(lease.clone(), HaRole::Standby);
                    audit_switchover(&state, &principal.subject, &format!(
                        "主备交接：{node_id} 把租约交给 {target}，新纪元 {}",
                        lease.epoch
                    ))
                    .await;
                    switchover_response(&state, &node_id, target).await
                }
                Err(error) => store_response(error, true),
            }
        }
        None => {
            if state.ha.role() == HaRole::Primary {
                return v2(
                    StatusCode::CONFLICT,
                    "ha_already_primary",
                    &format!("本节点 {node_id} 已经是主，无需接管；要给别的节点请带 target_node"),
                );
            }
            let force = body.force.unwrap_or(false);
            let ttl = if force { 0 } else { state.ha.ttl_ms() };
            match state.store.ha_try_acquire(&node_id, ttl).await {
                Ok(Some(lease)) => {
                    state.ha.apply_lease(lease.clone(), HaRole::Primary);
                    let how = if force { "强制接管" } else { "人工接管" };
                    audit_switchover(&state, &principal.subject, &format!(
                        "主备切换：{node_id} {how}，新纪元 {}",
                        lease.epoch
                    ))
                    .await;
                    switchover_response(&state, &node_id, &node_id).await
                }
                Ok(None) => {
                    let holder = state
                        .store
                        .ha_lease()
                        .await
                        .ok()
                        .and_then(|lease| lease.holder_node)
                        .unwrap_or_else(|| "未知节点".to_string());
                    v2(
                        StatusCode::CONFLICT,
                        "ha_lease_held",
                        &format!(
                            "主备租约仍由 {holder} 持有且心跳未过期；确认主机已停机后可带 force=true 强制接管"
                        ),
                    )
                }
                Err(error) => store_response(error, true),
            }
        }
    }
}

async fn switchover_response(state: &AppState, node_id: &str, target: &str) -> Response {
    match state.ha.status_json(&state.store).await {
        Ok(body) => {
            let mut body = body;
            if let Some(object) = body.as_object_mut() {
                object.insert("switched".into(), json!(true));
                object.insert("actor_node".into(), json!(node_id));
                object.insert("target_node".into(), json!(target));
            }
            Json(body).into_response()
        }
        Err(error) => store_response(error, true),
    }
}

async fn audit_switchover(state: &AppState, subject: &str, detail: &str) {
    let _ = state
        .store
        .append_audit(
            subject,
            subject,
            "ha.switchover",
            "ha_lease",
            "primary",
            "success",
            detail,
        )
        .await;
}

/// 备机写保护：备机上的写请求统一 503 `standby_read_only`。
///
/// 两类 POST 必须放行，否则备机连看都看不了、也没法接管：
/// - `POST /api/v2/auth/login`：登录是只读入口（不改业务数据），备机也要能登录看状态；
/// - `POST /api/v2/ops/ha/switchover`：接管动作本身。
///
/// 单机模式、主节点、以及所有 GET/HEAD/OPTIONS 请求都不受影响。
pub async fn standby_write_guard(State(state): State<AppState>, request: axum::extract::Request, next: Next) -> Response {
    if state.ha.is_standby()
        && is_write_method(request.method())
        && !is_lease_control_path(request.uri().path())
    {
        return v2(
            StatusCode::SERVICE_UNAVAILABLE,
            "standby_read_only",
            &format!(
                "本节点 {} 当前是备机，写请求一律拒绝；请把请求发到主节点，或确认主机已停机后调用 \
                 POST /api/v2/ops/ha/switchover 接管",
                state.ha.node_id()
            ),
        );
    }
    next.run(request).await
}

fn is_write_method(method: &Method) -> bool {
    matches!(
        *method,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    )
}

/// 主备租约的控制面路径：切换动作 + 登录入口（备机也要能登录）。 */
fn is_lease_control_path(path: &str) -> bool {
    let trimmed = path.trim_end_matches('/');
    trimmed == "/api/v2/ops/ha/switchover" || trimmed == "/api/v2/auth/login"
}
