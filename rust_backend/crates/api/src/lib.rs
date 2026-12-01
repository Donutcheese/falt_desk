//! Axum API。V1 错误保持 `detail`；V2 使用 `code/message/request_id`。
// 鉴权辅助函数直接以 `Response` 作为错误分支交给 handler 早返回。
#![allow(clippy::result_large_err)]

use std::collections::BTreeMap;

use axum::extract::{Path, Query, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{from_fn, from_fn_with_state, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, patch, post, put};
use axum::{Json, Router};
use chrono::Utc;
use domain::parse_rules::{ParseRule, RuleSet};
use domain::{Principal, WaveMetadata, SCHEMA_REVISION};
use persistence::{
    legacy_principal, sha256_hex, wave_kind, LinkCommLogQuery, LinkCommLogRecord, ParseHit, Store,
    StoreError, WorkingStatusUpsert,
};

mod auth;
mod migrations;
mod param_validation;
mod correction_validation;
pub mod default_admin;
pub mod platform_log;
pub mod platform_tracing;
pub mod latency;
pub mod overload;
pub mod http_guard;
pub mod metric_history;
pub mod job_retention;
pub mod backup_drill;
pub mod system_metrics;
pub mod ops_frp;
pub mod ops_processes;
pub mod audit_watchdog;
pub mod push_outbox;
pub mod push_email;
pub mod push_ftp;
pub mod wave_import;
pub mod wave_imports;
pub mod manual_location;
pub mod users;
pub mod event_history;
pub mod topology_import;
pub mod push_gateway;
pub mod pairing;
pub mod alarm_policy;
pub mod backup_schedule;
pub mod comtrade;
mod wave_presentation;
pub mod report_docx;
pub mod report_pdf;
pub mod fault_package;
pub mod fault_archive;
pub mod docx_compat;
pub mod db_browser;
pub mod db_usage;
pub mod regional_databases;
pub mod field_link;
pub mod field_pipeline;
mod database_context;
pub use database_context::{checkout_business, list_ready_business};
pub mod regional_ingest;
pub mod runtime_database;
pub mod web_assets;
pub mod retention;
mod secrets;
pub mod session_store;
#[cfg(windows)]
mod windows_acl;

pub use auth::{
    dev_static_tokens_enabled, emit_dev_static_tokens_warning, gateway_internal_v1_middleware,
    gateway_internal_v2_middleware, require_gateway_v1, require_gateway_v2, require_v1, require_v2,
    session_principal_v2, warn_dev_static_tokens_misconfigured,
};
// 集成测试复用会话校验（禁用用户回归）
pub use secrets::{
    gateway_token_path, init_control_key_at, random_control_secret, read_gateway_token_file,
    InitControlKeyError, ENV_GATEWAY_TOKEN_PATH, GATEWAY_TOKEN_FILE,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tower_http::cors::CorsLayer;

pub mod ha;
mod ingest_control;
mod links_openapi;
mod links_v2;

use ingest_control::IngestControlClient;
use platform_log::PlatformLogWriter;
use session_store::SessionStore;

#[derive(Clone)]
pub struct AppState {
    pub store: Store,
    pub sessions: SessionStore,
    pub platform_log: PlatformLogWriter,
    pub gateway_token: String,
    operator_token: String,
    admin_token: String,
    pub ingest_control: Option<IngestControlClient>,
    /// docx 段 10「WEB 发布」：前端产物托管配置（目录缺失时按 `web_not_installed` 输出，不静默）。
    pub web: web_assets::WebAssets,
    /// docx 段 243「防篡改」：内部入库接口的报文签名器；`None` 表示未配置密钥，校验关闭。
    pub frame_signing: Option<domain::frame_signature::FrameSigner>,
    /// docx 段 72「告警推送拓展」：邮件渠道的 SMTP 配置；未配置时只登记缺口，不伪造发送。
    pub email: push_email::EmailStatus,
    /// docx 段 73「告警推送拓展」：短信与 APP 推送的 HTTP 网关配置。
    pub gateways: push_gateway::Gateways,
    /// docx 段 45「初步数据预处理」：极值过滤/空值剔除的阈值口径，入库时逐帧套用。
    pub wave_quality: domain::wave_quality::WaveQualityPolicy,
    /// docx 段 13/238：主备运行态（模式、节点标识、当前角色、租约缓存）。
    pub ha: ha::HaRuntime,
    /// 地区建库使用的服务器引用。连接串只留在内存，响应里不出现。
    pub regional: persistence::ProvisionConfig,
    /// 按 database_id 复用的业务库连接。认证和地区登记仍走 `store`。
    pub pools: persistence::RegionalPoolRegistry,
    /// 仅 `dev-static-tokens` feature 下 `with_tokens_for_integration_test` 置位。
    #[cfg(feature = "dev-static-tokens")]
    injected_test_tokens: bool,
}

impl AppState {
    /// 集成测试注入已签发的 `SessionStore`（不复制私有 token 字段）。
    #[doc(hidden)]
    pub fn with_session_store(mut self, sessions: SessionStore) -> Self {
        self.sessions = sessions;
        self
    }

    /// 集成测试注入前端产物目录，避免依赖进程级环境变量。
    #[doc(hidden)]
    pub fn with_web_assets(mut self, web: web_assets::WebAssets) -> Self {
        self.web = web;
        self
    }

    /// 前端产物目录；`None` 表示这台机器没配置托管。
    pub fn web_root(&self) -> Option<&std::path::Path> {
        self.web.root()
    }

    /// 集成测试注入报文签名器，避免依赖进程级环境变量。
    #[doc(hidden)]
    pub fn with_frame_signing(mut self, signer: Option<domain::frame_signature::FrameSigner>) -> Self {
        self.frame_signing = signer;
        self
    }

    /// 集成测试注入地区建库配置，避免依赖进程环境里的连接串。
    #[doc(hidden)]
    pub fn with_regional(mut self, regional: persistence::ProvisionConfig) -> Self {
        self.regional = regional;
        self
    }

    /// 集成测试注入主备运行态，避免依赖进程级环境变量。
    #[doc(hidden)]
    pub fn with_ha(mut self, ha: ha::HaRuntime) -> Self {
        self.ha = ha;
        self
    }

    /// 内部入库接口是否要求报文签名。
    pub fn frame_signing_enabled(&self) -> bool {
        self.frame_signing.is_some()
    }

    /// 集成测试注入 SMTP 配置，避免依赖进程级环境变量。
    #[doc(hidden)]
    pub fn with_email_delivery(mut self, email: push_email::EmailStatus) -> Self {
        self.email = email;
        self
    }

    /// 集成测试注入波形预处理阈值，避免依赖进程级环境变量。
    #[doc(hidden)]
    pub fn with_wave_quality(mut self, policy: domain::wave_quality::WaveQualityPolicy) -> Self {
        self.wave_quality = policy;
        self
    }

    /// 集成测试注入短信/APP 网关配置，避免依赖进程级环境变量。
    #[doc(hidden)]
    pub fn with_push_gateways(mut self, gateways: push_gateway::Gateways) -> Self {
        self.gateways = gateways;
        self
    }

    pub(crate) fn operator_token(&self) -> &str {
        &self.operator_token
    }

    pub(crate) fn admin_token(&self) -> &str {
        &self.admin_token
    }

    pub(crate) fn bearer_static_tokens_active(&self) -> bool {
        #[cfg(feature = "dev-static-tokens")]
        if self.injected_test_tokens {
            return true;
        }
        dev_static_tokens_enabled()
    }
}

impl AppState {
    /// 按契约加载网关令牌（文件优先；开发静态开关下可读 `GATEWAY_API_TOKEN`）。
    pub fn from_env(
        store: Store,
        db_path: &std::path::Path,
        platform_log: PlatformLogWriter,
    ) -> Self {
        let sessions = SessionStore::new();
        let gateway_token = read_gateway_token_file(&gateway_token_path(db_path))
            .unwrap_or_default()
            .trim()
            .to_string();

        #[cfg(feature = "dev-static-tokens")]
        let gateway_token = {
            let mut gateway_token = gateway_token;
            if dev_static_tokens_enabled() && gateway_token.is_empty() {
                gateway_token = std::env::var("GATEWAY_API_TOKEN")
                    .unwrap_or_default()
                    .trim()
                    .to_string();
            }
            gateway_token
        };

        #[cfg(feature = "dev-static-tokens")]
        let (operator_token, admin_token) = if dev_static_tokens_enabled() {
            (
                std::env::var("OPERATOR_API_TOKEN")
                    .unwrap_or_default()
                    .trim()
                    .to_string(),
                std::env::var("ADMIN_API_TOKEN")
                    .unwrap_or_default()
                    .trim()
                    .to_string(),
            )
        } else {
            (String::new(), String::new())
        };
        #[cfg(not(feature = "dev-static-tokens"))]
        let operator_token = String::new();
        #[cfg(not(feature = "dev-static-tokens"))]
        let admin_token = String::new();

        let regional = persistence::ProvisionConfig::from_env();
        let pools = persistence::RegionalPoolRegistry::new(store.clone(), regional.clone());
        Self {
            store,
            sessions,
            platform_log,
            gateway_token,
            operator_token,
            admin_token,
            ingest_control: load_ingest_control_client(),
            web: web_assets::WebAssets::from_env(),
            frame_signing: match domain::frame_signature::FrameSigner::from_env() {
                Ok(signer) => signer,
                Err(error) => {
                    tracing::warn!("报文签名密钥无效，内部入库接口按未配置处理: {error}");
                    None
                }
            },
            email: load_email_delivery(),
            gateways: load_push_gateways(),
            wave_quality: load_wave_quality(),
            ha: ha::HaRuntime::from_env(),
            regional,
            pools,
            #[cfg(feature = "dev-static-tokens")]
            injected_test_tokens: false,
        }
    }

    /// 仅供启用 `dev-static-tokens` 时的集成测试注入 token；release 默认构建不可调用。
    #[cfg(feature = "dev-static-tokens")]
    #[doc(hidden)]
    pub fn with_tokens_for_integration_test(
        store: Store,
        gateway: &str,
        operator: &str,
        admin: &str,
    ) -> Self {
        let log_root = std::env::temp_dir().join(format!(
            "fault-platform-it-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&log_root).expect("integration test logs root");
        let db_path = log_root.join("platform.sqlite");
        std::fs::write(&db_path, b"").expect("touch sqlite path");
        let platform_log = PlatformLogWriter::open(&db_path).expect("integration test logs dir");
        let regional = persistence::ProvisionConfig::unavailable();
        let pools = persistence::RegionalPoolRegistry::new(store.clone(), regional.clone());
        Self {
            store,
            sessions: SessionStore::new(),
            platform_log,
            gateway_token: gateway.to_string(),
            operator_token: operator.to_string(),
            admin_token: admin.to_string(),
            ingest_control: load_ingest_control_client(),
            web: web_assets::WebAssets::from_env(),
            frame_signing: match domain::frame_signature::FrameSigner::from_env() {
                Ok(signer) => signer,
                Err(error) => {
                    tracing::warn!("报文签名密钥无效，内部入库接口按未配置处理: {error}");
                    None
                }
            },
            email: load_email_delivery(),
            gateways: load_push_gateways(),
            wave_quality: load_wave_quality(),
            ha: ha::HaRuntime::for_test(ha::HaMode::Single, "integration-test", ha::DEFAULT_HA_TTL_MS),
            regional,
            pools,
            #[cfg(feature = "dev-static-tokens")]
            injected_test_tokens: true,
        }
    }
}

fn load_ingest_control_client() -> Option<IngestControlClient> {
    match IngestControlClient::from_env() {
        Ok(client) => Some(client),
        Err(error) => {
            tracing::warn!("ingest 控制面客户端未就绪: {error}");
            None
        }
    }
}

/// 读 SMTP 配置：配好就真实投递，没配只记一条日志（渠道台账里会写明缺哪个变量）。
fn load_email_delivery() -> push_email::EmailStatus {
    let status = push_email::EmailStatus::from_env();
    match status.config() {
        Some(config) => tracing::info!(
            host = config.host,
            port = config.port,
            recipients = config.default_recipients.len(),
            auth = config.has_auth(),
            "邮件通知渠道已就绪（明文 SMTP，无 TLS）"
        ),
        None => tracing::warn!(
            missing = %status.missing_config().join(","),
            "邮件通知渠道未配置，入队会返回 422 channel_unavailable"
        ),
    }
    status
}

/// 读短信/APP/FTP 渠道配置：配好就真实投递，没配只记一条日志（台账里写明缺哪个变量）。
fn load_push_gateways() -> push_gateway::Gateways {
    let gateways = push_gateway::Gateways::from_env();
    match gateways.sms.config() {
        Some(config) => tracing::info!(
            endpoint = %format!("http://{}:{}{}", config.endpoint.host, config.endpoint.port, config.endpoint.path),
            targets = config.default_targets.len(),
            auth = config.user.is_some(),
            "短信通知渠道已就绪（HTTP 网关）"
        ),
        None => tracing::warn!(
            missing = %gateways.sms.missing_config().join(","),
            "短信通知渠道未配置，入队会返回 422 channel_unavailable"
        ),
    }
    match gateways.app.config() {
        Some(config) => tracing::info!(
            endpoint = %format!("http://{}:{}{}", config.endpoint.host, config.endpoint.port, config.endpoint.path),
            auth = config.has_token(),
            "APP 推送渠道已就绪（HTTP 网关）"
        ),
        None => tracing::warn!(
            missing = %gateways.app.missing_config().join(","),
            "APP 推送渠道未配置，入队会返回 422 channel_unavailable"
        ),
    }
    match gateways.ftp.config() {
        Some(config) => tracing::info!(
            endpoint = %format!("ftp://{}:{}", config.host, config.port),
            dir = config.dir.as_deref().unwrap_or("."),
            auth = config.has_password(),
            "FTP 文件投递渠道已就绪（被动模式）"
        ),
        None => tracing::warn!(
            missing = %gateways.ftp.missing_config().join(","),
            "FTP 文件投递渠道未配置，入队会返回 422 channel_unavailable"
        ),
    }
    gateways
}

/// 读波形预处理阈值：非法值回落默认并在日志里点名，避免现场改了环境变量却没生效还查不出原因。
fn load_wave_quality() -> domain::wave_quality::WaveQualityPolicy {
    let (policy, warnings) = domain::wave_quality::WaveQualityPolicy::from_lookup(|name| {
        std::env::var(name).ok().filter(|value| !value.trim().is_empty())
    });
    for warning in warnings {
        tracing::warn!("{warning}");
    }
    tracing::info!(
        full_scale = policy.full_scale,
        min_samples = policy.min_samples,
        max_zero_run = policy.max_zero_run,
        min_nonzero_ratio = policy.min_nonzero_ratio,
        "波形预处理阈值已生效（docx 段 45）"
    );
    policy
}
pub fn router(state: AppState) -> Router {
    // 需求①：入站护栏（请求超时 + 在途上限）。装在路由最外层，先挡慢请求再进业务。
    let guard = http_guard::install(http_guard::GuardConfig::from_env());
    // V2 internal（oas L1414/L1530）后端尚未实现；接路由前不得挂空 nest + route_layer（axum 0.7.9 会 panic）。
    let internal_v1 = Router::new()
        .route("/waves", post(register_wave))
        // docx 段 234：批量入库，一次请求提交多条装置波形。
        .route("/waves/batch", post(register_wave_batch))
        .route_layer(from_fn_with_state(
            state.clone(),
            gateway_internal_v1_middleware,
        ))
        .with_state(state.clone());

    // docx 段 227：采集端把通讯事件实时上报给平台，只认网关令牌（与波形入库同一口径）。
    let internal_v2 = Router::new()
        .route("/link-events", post(report_link_events))
        // docx 段 39：采集端把装置工况（线路电流、电池、温度、电源）上报进实时库。
        .route("/device-working-status", post(report_device_working_status))
        .route_layer(from_fn_with_state(
            state.clone(),
            gateway_internal_v2_middleware,
        ))
        .with_state(state.clone());

    Router::new()
        // docx 段 10「WEB 发布」：把 web/dist 挂到兜底路由，浏览器直接打开发布页面；
        // `/api*` 未命中仍走 JSON 404，不会被前端产物接管。
        .fallback(web_assets::serve_web)
        .route("/api/v1/health", get(health))
        .route("/api/v1/tables", get(tables))
        .route(
            "/api/v1/tables/:table_id/records",
            get(list_legacy).post(create_legacy),
        )
        .route(
            "/api/v1/tables/:table_id/records/:key",
            put(update_legacy).delete(delete_legacy),
        )
        .route(
            "/api/v1/parameters/:table_id",
            get(list_parameters).post(create_parameter),
        )
        .route(
            "/api/v1/parameters/:table_id/:key",
            put(update_parameter).delete(delete_parameter),
        )
        .route("/api/v1/realtime/:table_id", get(list_realtime))
        .route("/api/v1/operations/fault-records", get(list_faults))
        .route("/api/v1/operations/fault-records/:id", patch(patch_fault))
        .route("/api/v1/dashboard/summary", get(summary))
        .route("/api/v1/alarms", get(list_alarms).post(create_alarm))
        .route("/api/v1/alarms/:id/:transition", post(transition_alarm))
        .route("/api/v1/audit-logs", get(audit_logs))
        .route(
            "/api/v1/notifications/outbox",
            get(list_notifications).post(enqueue_notification),
        )
        .route("/api/v1/admin/backups", post(create_backup))
        .nest("/api/v1/internal", internal_v1)
        .nest("/api/v2/internal", internal_v2)
        .route("/api/v2/auth/login", post(login))
        .route("/api/v2/auth/logout", post(logout))
        .route("/api/v2/auth/password", post(change_password))
        .route("/api/v2/auth/me", get(me))
    // docx 段 92：用户与角色维护（V2 账号管理）。
    .route("/api/v2/users", get(crate::users::list_users).post(crate::users::create_user))
    .route("/api/v2/users/:id", patch(crate::users::update_user))
    .route("/api/v2/users/:id/password", post(crate::users::reset_password))
    .route(
        "/api/v2/databases",
        get(crate::regional_databases::list_databases).post(crate::regional_databases::create_database),
    )
    .route(
        "/api/v2/databases/runtime",
        get(crate::runtime_database::status).post(crate::runtime_database::switch),
    )
    .route(
        "/api/v2/databases/:id",
        get(crate::regional_databases::get_database)
            .patch(crate::regional_databases::patch_database)
            .delete(crate::regional_databases::delete_database),
    )
    .route(
        "/api/v2/databases/:id/check",
        post(crate::regional_databases::check_database),
    )
    .route(
        "/api/v2/databases/:id/initialize",
        post(crate::regional_databases::initialize_database),
    )
    .route(
        "/api/v2/databases/:id/drop-preview",
        post(crate::regional_databases::drop_preview),
    )
    .route(
        "/api/v2/databases/:id/drop",
        post(crate::regional_databases::drop_physical),
    )
    .route(
        "/api/v2/databases/:id/copy-parameters",
        post(crate::regional_databases::copy_parameters),
    )
    .route("/api/v2/field/comtrade-policy", get(crate::field_pipeline::get_policy).put(crate::field_pipeline::put_policy).patch(crate::field_pipeline::patch_policy))
    .route("/api/v2/field/link", get(crate::field_pipeline::get_link))
    .route("/api/v2/field/link/inspect", post(crate::field_pipeline::inspect_link))
    .route("/api/v2/field/link/start", post(crate::field_pipeline::start_link))
    .route("/api/v2/field/link/stop", post(crate::field_pipeline::stop_link))
    .route(
        "/api/v2/device-bindings",
        get(crate::regional_ingest::list_bindings).put(crate::regional_ingest::put_binding),
    )
    .route(
        "/api/v2/ingest/routes",
        get(crate::regional_ingest::list_routes),
    )
    .route(
        "/api/v2/ingest/routes/:route_id/retry",
        post(crate::regional_ingest::retry_route),
    )
        .route("/api/v2/admin/migrations/preview", post(migrations::preview))
        .route("/api/v2/admin/migrations/execute", post(migrations::execute))
        .route("/api/v2/admin/migrations/cleanup", post(migrations::cleanup))
        .route("/api/v2/admin/backups", get(migrations::backups).post(migrations::create_backup))
        .route(
            "/api/v2/admin/backups/schedule",
            get(backup_schedule::schedule_view),
        )
        .route(
            "/api/v2/admin/backups/prune",
            post(backup_schedule::prune_backups_center),
        )
        .route(
            "/api/v2/admin/backups/:backup_id/verify",
            get(backup_schedule::verify_backup_center),
        )
        .route(
            "/api/v2/admin/backups/drill",
            post(backup_drill::drill),
        )
        .route("/api/v2/alarms", get(list_alarm_center).post(create_alarm_center))
        .route("/api/v2/alarms/stats", get(alarm_center_stats))
        .route("/api/v2/alarms/:id", get(get_alarm_center))
        .route(
            "/api/v2/parameters/:table_id",
            get(list_parameters_v2).post(import_parameters_v2),
        )
        .route(
            "/api/v2/parameters/:table_id/:key",
            put(put_parameter_v2).delete(delete_parameter_v2),
        )
        .route(
            "/api/v2/parameters/:table_id/:key/versions",
            get(param_versions_v2),
        )
        .route(
            "/api/v2/parameters/:table_id/:key/rollback",
            post(rollback_param_v2),
        )
        .route("/api/v2/alarms/policies", get(list_alarm_policies))
            .route(
                "/api/v2/alarms/policies/:category",
                put(upsert_alarm_policy).delete(delete_alarm_policy),
            )
            .route("/api/v2/alarms/:id/:action", post(alarm_action))
        .route(
            "/api/v2/corrections",
            get(list_corrections_center).put(upsert_correction_center),
        )
        .route("/api/v2/corrections/suggest", post(suggest_correction))
        .route(
            "/api/v2/corrections/:correction_id",
            delete(delete_correction_center),
        )
        .route("/api/v2/packets", get(list_packets_center).post(build_packets))
        .route("/api/v2/packets/diagnose", post(diagnose_packets))
        .route(
            "/api/v2/packets/pairing-evictions",
            get(list_pairing_evictions_center).post(sweep_pairing_evictions),
        )
        .route(
            "/api/v2/packets/pairing-evictions/:wave_id/requeue",
            post(requeue_pairing_eviction_center),
        )
        .route("/api/v2/packets/:packet_id", get(get_packet_center))
        .route(
            "/api/v2/packets/:packet_id/diagnose",
            post(diagnose_packet),
        )
        .route(
            "/api/v2/compute/batches",
            get(compute_batch_list).post(compute_batch_run),
        )
        .route(
            "/api/v2/compute/batches/:batch_id",
            get(compute_batch_detail),
        )
        .route("/api/v2/compute/isolated", get(compute_isolated_lines))
        .route("/api/v2/audit-logs", get(list_audit_center))
        .route("/api/v2/audit-logs/stats", get(audit_center_stats))
        .route("/api/v2/audit-logs/export", get(export_audit_logs))
        .route(
            "/api/v2/audit-logs/integrity",
            get(audit_integrity_center),
        )
        .route(
            "/api/v2/audit-logs/integrity/check",
            post(audit_integrity_check_center),
        )
        .route(
            "/api/v2/audit-logs/archive",
            post(archive_audit_center),
        )
        .route(
            "/api/v2/audit-logs/archives",
            get(list_audit_archives_center),
        )
        .route(
            "/api/v2/audit-logs/archives/:archive_id/export",
            get(export_archive_center),
        )
        .route("/api/v2/push/outbox", get(push_outbox_list).post(push_outbox_enqueue))
        .route("/api/v2/push/channels", get(push_channels_list))
        // docx 段 117–225：12 张表的只读兼容视图（表名/列名按 docx 原文）。
        .route("/api/v2/compat/docx-tables", get(docx_compat::list_docx_tables))
        .route(
            "/api/v2/compat/docx-tables/:key/rows",
            get(docx_compat::docx_table_rows),
        )
        // 需求⑤：数据库浏览（只读分页/筛选/排序/导出），底层仍是 docx 第 6 章的兼容视图。
        .route("/api/v2/db/tables", get(db_browser::list_db_tables))
        .route("/api/v2/db/tables/:key/rows", get(db_browser::db_table_rows))
        .route("/api/v2/push/outbox/flush", post(push_outbox_flush))
        .route("/api/v2/push/outbox/:id/rearm", post(push_outbox_rearm))
        // docx 段 39：装置工况实时库（5.2.4 的电流来自这里，电池/温度/电源只在这里）。
        .route("/api/v2/realtime/device-statuses", get(list_device_working_status))
        .route(
            "/api/v2/realtime/device-statuses/:device_id",
            get(get_device_working_status),
        )
        // 需求④：设备总览（在线三态 + 最新工况遥测）。在线态是本轮融合口径，不是装置自报。
        .route("/api/v2/devices/overview", get(devices_overview))
        .route("/api/v2/lines/:line_id/towers", get(list_line_towers).put(put_line_towers))
        .route(
            "/api/v2/lines/:line_id/towers/:tower_no",
            delete(delete_line_tower),
        )
        .route("/api/v2/lines/:line_id/span", get(line_span_lookup))

        .route("/api/v2/reports/overview", get(report_overview_center))
        .route("/api/v2/reports/faults", get(report_fault_center))
        .route("/api/v2/reports/alarms", get(report_alarm_center))
        .route("/api/v2/reports/devices", get(report_device_center))
        .route(
            "/api/v2/reports/communication",
            get(report_comm_center),
        )
        .route("/api/v2/reports/export", get(export_report))
        .route("/api/v2/waves", get(list_waves))
        // 本地录波文件导入：契约里的 202 排队入口，支持 .all/.csv/.txt/.npy 上传字节；
        // COMTRADE 的 .cfg/.dat 文件对语义不同，另走一条同步返回的路径。
        .route(
            "/api/v2/waves/imports",
            post(wave_imports::import_wave),
        )
        .route(
            "/api/v2/waves/comtrade-imports",
            post(wave_import::import_comtrade),
        )
        .route("/api/v2/waves/:id", get(get_wave))
        .route("/api/v2/waves/:id/samples", get(wave_sample))
        // 等间隔真实采样点（单相降采样），供缩略图与详细波形快速预览使用。
        .route("/api/v2/waves/:id/decimated", get(wave_decimated))
        // 原始样点去直流峰值归一化小端 f32 二进制流，供 2D/3D 精密示波零拷贝直读。
        .route("/api/v2/waves/:id/f32", get(wave_f32))
        // 人工校验后保存录波新波头样点索引（不校验保存前原波头不变）。
        .route("/api/v2/waves/:id/calibration", post(save_wave_calibration))
        // docx 段 45：波形预处理标记（极值钳位/饱和/长零段/低信号）。
        .route("/api/v2/waves/:id/quality", get(wave_quality))
        .route("/api/v2/waves/:id/window", get(wave_window))
        .route("/api/v2/manual-location/analyze", post(manual_location::analyze).layer(axum::extract::DefaultBodyLimit::max(64 * 1024 * 1024)))
        .route("/api/v2/manual-location/archive", post(manual_location::archive_result).layer(axum::extract::DefaultBodyLimit::max(64 * 1024 * 1024)))
        .route("/api/v2/manual-location/recalculate/:id", post(manual_location::recalculate))
        // docx 段 47：波形封装成 COMTRADE 标准文件（只导出，不改库）
        .route("/api/v2/waves/:id/comtrade", get(wave_comtrade))
        .route("/api/v2/ingest/quarantine", get(list_ingest_quarantine_center))
        .route(
            "/api/v2/ingest/quarantine/:quarantine_id/resolve",
            post(resolve_ingest_quarantine_center),
        )
    .route("/api/v2/ingest/latency", get(read_ingest_latency))
        .route("/api/v2/links/comm-logs", get(list_link_comm_logs))
        .route(
            "/api/v2/retention/policies",
            get(list_retention_policies_center),
        )
        .route(
            "/api/v2/retention/policies/:table_name",
            put(update_retention_policy_center),
        )
        .route("/api/v2/retention/run", post(run_retention_center))
        .route(
            "/api/v2/retention/archives",
            get(list_cold_archives_center),
        )
        .route(
            "/api/v2/retention/archives/:archive_id/export",
            get(export_cold_archive_center),
        )
        .route(
            "/api/v2/retention/archives/:archive_id/restore",
            post(restore_cold_archive_center),
        )
        .route(
            "/api/v2/retention/restores",
            get(list_cold_archive_restores_center),
        )
        .route("/api/v2/ops/ha-status", get(ha::read_ha_status))
        // docx 段 238：主备切换/交接动作（备机接管或主机交棒），必写审计。
        .route("/api/v2/ops/ha/switchover", post(ha::switchover_ha))
        .route("/api/v2/ops/processes", get(ops_processes::list_processes))
        .route("/api/v2/ops/processes/:name/restart", post(ops_processes::restart_process))
        .route("/api/v2/ops/frp", get(ops_frp::remote_access))
        // 需求①：系统指标与阈值告警（只读，供界面与外部监控抓取）。
        .route("/api/v2/system/metrics/history", get(metric_history::history))
        .route("/api/v2/system/metrics", get(system_metrics::metrics))
        .route("/api/v2/system/alerts", get(system_metrics::alerts))
        .route("/api/v2/system/database", get(db_usage::database_usage))
        .route(
            "/api/v2/system/metrics/prometheus",
            get(system_metrics::prometheus),
        )
        .route("/api/v2/faults/:id", get(fault_detail))
        .route("/api/v2/faults/:id/reviews", post(review_fault))
        .route("/api/v2/faults/:id/package", get(fault_package))
        .route(
            "/api/v2/faults/:id/archive",
            get(fault_archive_status).post(fault_archive_trigger),
        )
        .route(
            "/api/v2/faults/:id/archive/file",
            get(fault_archive_download),
        )
        .route("/api/v2/topology", get(get_topology).put(put_topology))
        .route("/api/v2/location/jobs", post(location_job))
        .route("/api/v2/diagnosis/jobs", post(diagnosis_job))
        .route("/api/v2/diagnosis/classify", post(diagnosis_classify))
        .route(
            "/api/v2/diagnosis/jobs/:job_id/confirm",
            post(confirm_diagnosis_candidate),
        )
        .route("/api/v2/filters/jobs", post(filter_job))
        .route("/api/v2/jobs/:id", get(get_job))
        // 迁移 parity：通用任务取消（契约 x-slice job-cancel；逻辑终态，不表示执行器已停）。
        .route("/api/v2/jobs/:id/cancel", post(cancel_job))
        .route("/api/v2/exports", get(export_faults).post(export_faults))
        .route("/api/v2/events", get(events))
        // 迁移 parity：事件历史回放（打开页面之前的事件也能翻看）。
        .route("/api/v2/events/history", get(event_history::events_history))
        // 迁移 parity：拓扑导入与整版校验（capability.topo.import）。
        .route(
            "/api/v2/topology/validations",
            post(topology_import::validate_topology_document),
        )
        .route(
            "/api/v2/topology/replacements",
            post(topology_import::import_topology),
        )
        .route("/api/v2/protocol/preview", post(protocol_preview))
        .route(
            "/api/v2/links",
            get(links_v2::list_links).post(links_v2::create_link),
        )
        .route("/api/v2/links/ports", get(links_v2::list_link_ports))
        .route(
            "/api/v2/links/:id",
            get(links_v2::get_link).delete(links_v2::close_link),
        )
        // 新建只登记配置，打开传输要显式 POST（控制面 open），异步推进阶段。
        .route("/api/v2/links/:id/open", post(links_v2::open_link))
        .route(
            "/api/v2/links/:id/commands",
            post(links_v2::submit_link_command),
        )
        .route("/api/v2/commands/:id", get(links_v2::get_command))
        .route(
            "/api/v2/commands/:id/cancel",
            post(links_v2::cancel_command),
        )
        // docx 段 79：自定义报文解析规则（不同型号采集终端私有报文抽字段）。
        .route("/api/v2/parse-rules", get(list_parse_rules))
        .route("/api/v2/parse-rules/hits", get(list_parse_rule_hits))
        .route("/api/v2/parse-rules/preview", post(preview_parse_rules))
        .route(
            "/api/v2/parse-rules/:name",
            put(upsert_parse_rule).delete(delete_parse_rule),
        )
        // docx 段 13/238：备机写保护（只拦写方法，切换接口自身放行）。
        .layer(from_fn_with_state(state.clone(), ha::standby_write_guard))
        // 入站护栏要在 capture_client_ip 里面：限流按来源 IP 分桶，必须等 task-local 里
        // 有客户端标识之后才跑。CORS 在护栏外面，预检请求不进限流桶。
        .layer(from_fn_with_state(guard, http_guard::guard_middleware))
        .layer(CorsLayer::permissive())
        .layer(from_fn(capture_client_ip))
        .with_state(state)
}

/// docx 段 101「审计日志记录操作 IP」：把来源 IP 挂到当前请求的任务上下文。
///
/// 中间件比逐个 handler 透传 `HeaderMap` 更稳妥：审计写入点有几十处，
/// `Store::append_audit` 直接从 task-local 读取即可；没有代理头时保持 `None`，
/// 后台定时任务不在作用域内同样写空，不会把「服务端自己」伪装成某个客户端。
async fn capture_client_ip(request: Request, next: Next) -> Response {
    let candidate = request
        .headers()
        .get("x-forwarded-for")
        .or_else(|| request.headers().get("x-real-ip"))
        .and_then(|value| value.to_str().ok())
        .and_then(persistence::client_ip::normalize);
    match candidate {
        Some(ip) => persistence::client_ip::scope(ip, next.run(request)).await,
        None => next.run(request).await,
    }
}

const WRITABLE: &[&str] = &[
    "device_communications",
    "device_settings",
    "trunks",
    "branches",
];
const READONLY: &[&str] = &[
    "traveling_wave_files",
    "power_frequency_files",
    "hazard_current_files",
    "device_statuses",
];
const LEGACY: &[&str] = &["hist_files", "rtus", "lines"];

fn v1(status: StatusCode, detail: impl Into<String>) -> Response {
    (status, Json(json!({"detail": detail.into()}))).into_response()
}

pub(crate) fn v2(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        Json(json!({"code": code, "message": message, "request_id": uuid::Uuid::new_v4().to_string()})),
    )
        .into_response()
}

pub(crate) async fn scoped_business(
    state: &AppState,
    headers: &HeaderMap,
    query_database_id: Option<&str>,
) -> Result<persistence::StoreLease, Response> {
    scoped_business_parts(state, headers, query_database_id, None, None).await
}

pub(crate) async fn scoped_business_parts(
    state: &AppState,
    headers: &HeaderMap,
    query_database_id: Option<&str>,
    body_database_id: Option<&str>,
    path_database_id: Option<&str>,
) -> Result<persistence::StoreLease, Response> {
    database_context::business_store(
        state,
        headers,
        query_database_id,
        body_database_id,
        path_database_id,
    )
    .await
}

pub(crate) fn store_response(error: StoreError, v2_shape: bool) -> Response {
    let message = error.to_string();
    let status = if message.contains("不存在") {
        StatusCode::NOT_FOUND
    } else if message.contains("conflict")
        || message.contains("引用")
        || message.contains("不能这样")
    {
        StatusCode::CONFLICT
    } else {
        StatusCode::UNPROCESSABLE_ENTITY
    };
    if v2_shape {
        v2(status, "store", &message)
    } else {
        v1(status, message)
    }
}

/// 精确权限匹配；不含 `*` 通配。用于 `links.commands.debug_frame`（admin 不隐含）。
pub(crate) fn principal_has_exact_permission(principal: &Principal, permission: &str) -> bool {
    principal.permissions.iter().any(|item| item == permission)
}
#[derive(Deserialize)]
struct QuarantineQuery {
    limit: Option<i64>,
    offset: Option<i64>,
    /// 状态过滤：`pending` / `replayed` / `discarded`，留空表示全部。
    status: Option<String>,
}

/// docx 段 228：异常留存处置请求。`action` 为 `discard`（丢弃）或 `replay`（补录）。
#[derive(Deserialize)]
struct QuarantineResolveBody {
    action: String,
    /// 补录时可人工给出采样率（原始报文采样率非法时这是唯一来源）。
    sample_rate_hz: Option<f64>,
    /// 补录时的样点编码；缺省按 `i16_be_single` 处理，并在结果里如实回显。
    encoding: Option<String>,
    note: Option<String>,
}

/// docx 段 237：入库延迟观测（采集端发送 → 平台可查询，以及平台内处理耗时）。
async fn read_ingest_latency(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(response) = require_v2(&state, &headers, "waves.read").await {
        return response;
    }
    let mut body = latency::snapshot();
    if let Some(object) = body.as_object_mut() {
        object.insert(
            "caliber".into(),
            json!(
                "上报延迟＝平台收到入库请求的时刻 − 采集端在请求体里带的 sent_at，覆盖「采集端发送 → 平台可查询」；装置到采集端的串口/网络时延不在其中。处理延迟＝平台内从收到请求（含过载排队）到波形落库、事件可查询的耗时。分位数按最近 512 次采样计算，样本不足时 within_slo 为 null。"
            ),
        );
        object.insert("uptime_seconds".into(), json!(latency::uptime_seconds()));
        object.insert("started_at".into(), json!(latency::started_at()));
    }
    Json(body).into_response()
}

/// docx 段 228：异常数据留存清单，供人工核查后决定补录或丢弃。
async fn list_ingest_quarantine_center(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<QuarantineQuery>,
) -> Response {
    if let Err(response) = require_v2(&state, &headers, "waves.read").await {
        return response;
    }
    let limit = query.limit.unwrap_or(20).clamp(1, 200);
    let offset = query.offset.unwrap_or(0).max(0);
    let status = query
        .status
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if let Some(status) = status {
        if !QUARANTINE_STATUSES.contains(&status) {
            return v2(
                StatusCode::UNPROCESSABLE_ENTITY,
                "unknown_status",
                &format!("status 只能是 pending / replayed / discarded，收到: {status}"),
            );
        }
    }
    match state
        .store
        .list_ingest_quarantine(limit, offset, status)
        .await
    {
        Ok(page) => Json(json!({
            "records": page.records,
            "total": page.total,
            "limit": page.limit,
            "offset": page.offset,
            "caliber": "异常报文不进正式波形表：样点为空、采样率非法会被单独留存标记；留存样点最多 2000 点，供人工核查后补录或丢弃。处置是终态动作，一条留存只能处置一次，处置记录单独保存（动作、操作人、说明、补录生成的波形 ID）。",
        }))
        .into_response(),
        Err(error) => store_response(error, true),
    }
}

/// docx 段 228：异常留存的终态动作。补录会按留存样点生成一条正式波形（`wave.ready` 照常发布），
/// 丢弃只标记状态；两者都写审计，且一条留存只能处置一次。
async fn resolve_ingest_quarantine_center(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(quarantine_id): Path<String>,
    Json(body): Json<QuarantineResolveBody>,
) -> Response {
    let principal = match require_v2(&state, &headers, "waves.import").await {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    // 请求本身的合法性先判，避免「动作写错」被状态冲突掩盖。
    let action = body.action.trim().to_string();
    if action != "discard" && action != "replay" {
        return v2(
            StatusCode::UNPROCESSABLE_ENTITY,
            "unsupported_action",
            &format!("不支持的处置动作: {action}（只能是 discard 或 replay）"),
        );
    }
    let entry = match state.store.ingest_quarantine_entry(&quarantine_id).await {
        Ok(Some(entry)) => entry,
        Ok(None) => {
            return v2(
                StatusCode::NOT_FOUND,
                "quarantine_not_found",
                "异常留存不存在（可能已被清理或 ID 不对）",
            );
        }
        Err(error) => return store_response(error, true),
    };
    if entry.status != "pending" {
        return v2(
            StatusCode::CONFLICT,
            "already_resolved",
            &format!("该异常留存已处置（{}），不能重复处置", entry.status),
        );
    }
    let note = body
        .note
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| value.chars().take(200).collect::<String>());
    let (wave_id, replay_rate) = match action.as_str() {
        "discard" => (None, None),
        "replay" => {
            if entry.samples.is_empty() {
                return v2(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "empty_samples_not_replayable",
                    "原始报文没有留存样点，无法补录；请确认丢弃，或让装置重发该报文",
                );
            }
            let rate = body
                .sample_rate_hz
                .or(entry.sample_rate_hz)
                .filter(|value| value.is_finite() && *value > 0.0 && *value <= 1e9);
            let Some(rate) = rate else {
                return v2(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "sample_rate_required",
                    "补录需要有效采样率：原始报文采样率非法时必须人工给出 sample_rate_hz（0 < 值 ≤ 1e9）",
                );
            };
            let packet_type = match u8::try_from(entry.packet_type) {
                Ok(value) => value,
                Err(_) => {
                    return v2(
                        StatusCode::UNPROCESSABLE_ENTITY,
                        "invalid_packet_type",
                        &format!("报文类型 {} 超出 0-255，无法补录", entry.packet_type),
                    );
                }
            };
            let encoding = body
                .encoding
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .unwrap_or("i16_be_single")
                .to_string();
            let samples_json = serde_json::to_string(&entry.samples).unwrap_or_default();
            let wave = domain::WaveMetadata {
                wave_id: uuid::Uuid::new_v4().to_string(),
                device_id: entry.device_id.clone(),
                packet_type,
                wave_kind: wave_kind(packet_type).to_string(),
                profile: "quarantine_replay".into(),
                encoding,
                channel_count: 1,
                sample_count: entry.samples.len() as u64,
                sample_rate_hz: Some(rate),
                sample_rate_source: "manual_replay".into(),
                ratio_u32: None,
                gps_valid: false,
                clock_text: None,
                integrity: "complete".into(),
                pack_status: Some("not_requested".into()),
                raw_digest: sha256_hex(samples_json.as_bytes()),
                received_at: Utc::now().to_rfc3339(),
            };
            let idempotency_key = format!("quarantine-{quarantine_id}");
            match state
                .store
                .register_wave(&wave, &entry.samples, &idempotency_key)
                .await
            {
                Ok(saved) => (Some(saved.wave_id), Some(rate)),
                Err(error) => return store_response(error, true),
            }
        }
        other => {
            return v2(
                StatusCode::UNPROCESSABLE_ENTITY,
                "unsupported_action",
                &format!("不支持的处置动作: {other}（只能是 discard 或 replay）"),
            );
        }
    };
    let wave_id_ref = wave_id.as_deref();
    if let Err(error) = state
        .store
        .resolve_ingest_quarantine(
            &quarantine_id,
            if action == "replay" { "replay" } else { "discard" },
            &principal.subject,
            note.as_deref(),
            wave_id_ref,
        )
        .await
    {
        return store_response(error, true);
    }
    let detail = match action.as_str() {
        "replay" => format!(
            "异常留存 {quarantine_id} 已补录为波形 {}（采样率 {} Hz）",
            wave_id.as_deref().unwrap_or("-"),
            replay_rate.unwrap_or_default()
        ),
        _ => format!("异常留存 {quarantine_id} 已确认丢弃"),
    };
    let _ = state
        .store
        .append_audit(
            &principal.subject,
            &principal.subject,
            "quarantine.resolve",
            "ingest_quarantine",
            &quarantine_id,
            "success",
            &detail,
        )
        .await;
    let _ = state
        .store
        .publish_entity_event(
            "wave.quarantine_resolved",
            &quarantine_id,
            &json!({
                "quarantine_id": quarantine_id,
                "action": action,
                "wave_id": wave_id,
                "actor": principal.subject,
            }),
        )
        .await;
    Json(json!({
        "quarantine_id": quarantine_id,
        "action": action,
        "status": if action == "replay" { "replayed" } else { "discarded" },
        "wave_id": wave_id,
        "actor": principal.subject,
        "note": note,
        "recorded_at": Utc::now().to_rfc3339(),
        "caliber": "补录按留存样点生成正式波形（profile=quarantine_replay、采样率来源 manual_replay），并照常发布 wave.ready；丢弃只改状态。处置是终态动作，一条留存只能处置一次。",
    }))
    .into_response()
}

/// docx 段 236：保留策略保存请求。`hot_days` 是热数据保留天数，`enabled=false` 表示该表不参与自动归档。
#[derive(Deserialize)]
struct RetentionPolicyBody {
    hot_days: Option<i64>,
    enabled: Option<bool>,
}

/// docx 段 236：手动触发归档（`dry_run=true` 只统计候选行）。
#[derive(Deserialize)]
struct RetentionRunBody {
    dry_run: Option<bool>,
    #[serde(default)]
    database_id: Option<String>,
}

#[derive(Deserialize)]
struct RetentionArchiveQuery {
    limit: Option<i64>,
    offset: Option<i64>,
    #[serde(default)]
    database_id: Option<String>,
}

/// `GET /api/v2/retention/policies`：各历史数据表的热保留天数与可归档行数。
async fn list_retention_policies_center(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    let store = match scoped_business(&state, &headers, None).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    if let Err(response) = require_v2(&state, &headers, "audit.read").await {
        return response;
    }
    match store.list_retention_policies().await {
        Ok(policies) => Json(json!({
            "policies": policies,
            "tables": persistence::cold_archive_tables(),
            "batch_limit": 500,
            "interval_seconds": retention::configured_archive_interval_seconds(),
            "caliber": "冷热分离按表配置：超过热数据保留天数的行由定时任务或手动归档搬进冷归档并按校验和留存，在线表只保留热数据。线路、杆塔、参数当前值等配置表不在归档清单内。",
        }))
        .into_response(),
        Err(error) => store_response(error, true),
    }
}

/// `PUT /api/v2/retention/policies/{table_name}`：保存单表保留策略。
async fn update_retention_policy_center(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(table_name): Path<String>,
    Json(body): Json<RetentionPolicyBody>,
) -> Response {
    let store = match scoped_business(&state, &headers, None).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    let principal = match require_v2(&state, &headers, "admin.backups.write").await {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    if !persistence::cold_archive_tables().contains(&table_name.as_str()) {
        return v2(
            StatusCode::UNPROCESSABLE_ENTITY,
            "unsupported_table",
            &format!("不支持归档的表: {table_name}"),
        );
    }
    let Some(hot_days) = body.hot_days else {
        return v2(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_hot_days",
            "hot_days 必填（0-3650 天）",
        );
    };
    if !(0..=3650).contains(&hot_days) {
        return v2(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_hot_days",
            "hot_days 必须在 0-3650 天之间",
        );
    }
    let enabled = body.enabled.unwrap_or(true);
    match store
        .update_retention_policy(&table_name, hot_days, enabled, &principal.subject)
        .await
    {
        Ok(policy) => {
            let _ = state
                .store
                .append_audit(
                    &principal.subject,
                    &principal.subject,
                    "retention.policy",
                    "retention",
                    &table_name,
                    "success",
                    &format!("热数据保留 {hot_days} 天，启用={enabled}"),
                )
                .await;
            Json(policy).into_response()
        }
        Err(error) => store_response(error, true),
    }
}

/// `POST /api/v2/retention/run`：立即执行一次冷归档（可先预演）。
async fn run_retention_center(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<RetentionRunBody>,
) -> Response {
    let store = match scoped_business_parts(&state, &headers, None, body.database_id.as_deref(), None).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    let principal = match require_v2(&state, &headers, "admin.backups.write").await {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    let dry_run = body.dry_run.unwrap_or(true);
    match store
        .run_cold_retention(dry_run, &principal.subject)
        .await
    {
        Ok(outcome) => {
            let archived = outcome["archived_total"].as_i64().unwrap_or(0);
            if !dry_run && archived > 0 {
                let _ = state
                    .store
                    .append_audit(
                        &principal.subject,
                        &principal.subject,
                        "retention.run",
                        "cold_archives",
                        "",
                        "success",
                        &format!("冷归档 {archived} 行"),
                    )
                    .await;
            }
            Json(outcome).into_response()
        }
        Err(error) => store_response(error, true),
    }
}

/// `GET /api/v2/retention/archives`：冷归档列表（不含快照正文）。
async fn list_cold_archives_center(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<RetentionArchiveQuery>,
) -> Response {
    let store = match scoped_business(&state, &headers, query.database_id.as_deref()).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    if let Err(response) = require_v2(&state, &headers, "audit.read").await {
        return response;
    }
    let limit = query.limit.unwrap_or(20).clamp(1, 200);
    let offset = query.offset.unwrap_or(0).max(0);
    match store.list_cold_archives(limit, offset).await {
        Ok(page) => Json(json!({
            "records": page.records,
            "total": page.total,
            "limit": page.limit,
            "offset": page.offset,
            "caliber": "每条冷归档记录搬运的表、截止时刻、行数与快照校验和；快照正文按归档导出，用于长期留存与追溯。",
        }))
        .into_response(),
        Err(error) => store_response(error, true),
    }
}

/// `GET /api/v2/retention/archives/{archive_id}/export`：导出冷归档快照 JSON。
async fn export_cold_archive_center(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(archive_id): Path<String>,
) -> Response {
    let store = match scoped_business(&state, &headers, None).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    if let Err(response) = require_v2(&state, &headers, "audit.read").await {
        return response;
    }
    match store.cold_archive_payload(&archive_id).await {
        Ok(Some(payload)) => {
            let body = serde_json::to_string_pretty(&payload).unwrap_or_default();
            // 快照里含样点等长文本：文件名只用归档 ID，避免表名拼进响应头。
            let filename = format!("cold-archive-{archive_id}.json");
            (
                StatusCode::OK,
                [
                    (
                        header::CONTENT_TYPE.as_str(),
                        "application/json; charset=utf-8".to_string(),
                    ),
                    (
                        header::CONTENT_DISPOSITION.as_str(),
                        format!("attachment; filename=\"{filename}\""),
                    ),
                ],
                body,
            )
                .into_response()
        }
        Ok(None) => v2(StatusCode::NOT_FOUND, "archive_not_found", "归档不存在"),
        Err(error) => store_response(error, true),
    }
}

/// `POST /api/v2/retention/archives/{archive_id}/restore`：把冷归档快照回灌回在线表。
async fn restore_cold_archive_center(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(archive_id): Path<String>,
) -> Response {
    let store = match scoped_business(&state, &headers, None).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    let principal = match require_v2(&state, &headers, "admin.backups.write").await {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    // 先取元数据：不存在的归档给 404，审计归档给 422，都不该落到「通用回灌」分支上。
    match store.cold_archive_payload(&archive_id).await {
        Ok(None) => return v2(StatusCode::NOT_FOUND, "archive_not_found", "归档不存在"),
        Ok(Some(payload)) => {
            let table = payload["table_name"].as_str().unwrap_or("");
            if table == "audit_logs" {
                return v2(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "unsupported_audit_restore",
                    "审计日志归档带固化链，回灌会破坏链序，请走审计归档接口",
                );
            }
        }
        Err(error) => return store_response(error, true),
    }
    match store.restore_cold_archive(&archive_id, &principal.subject).await {
        Ok(outcome) => {
            let restored = outcome["restored"].as_i64().unwrap_or(0);
            let skipped = outcome["skipped"].as_i64().unwrap_or(0);
            if restored > 0 {
                let _ = state
                    .store
                    .append_audit(
                        &principal.subject,
                        &principal.subject,
                        "retention.restore",
                        "cold_archives",
                        &archive_id,
                        "success",
                        &format!("回灌 {restored} 行（跳过 {skipped} 行）"),
                    )
                    .await;
            }
            Json(outcome).into_response()
        }
        Err(StoreError::Message(message)) if message.contains("校验和") => {
            v2(StatusCode::CONFLICT, "checksum_mismatch", &message)
        }
        Err(StoreError::Message(message)) => {
            v2(StatusCode::UNPROCESSABLE_ENTITY, "restore_failed", &message)
        }
        Err(error) => store_response(error, true),
    }
}

/// `GET /api/v2/retention/restores`：冷归档回灌记录。
async fn list_cold_archive_restores_center(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<RetentionArchiveQuery>,
) -> Response {
    let store = match scoped_business(&state, &headers, query.database_id.as_deref()).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    if let Err(response) = require_v2(&state, &headers, "audit.read").await {
        return response;
    }
    let limit = query.limit.unwrap_or(20).clamp(1, 200);
    let offset = query.offset.unwrap_or(0).max(0);
    match store.list_cold_archive_restores(limit, offset).await {
        Ok(page) => Json(json!({
            "records": page.records,
            "total": page.total,
            "limit": page.limit,
            "offset": page.offset,
            "caliber": "回灌记录按时间倒序：每条记录哪批冷归档在什么时刻被谁搬回在线表，以及实际插入/跳过的行数（已存在的行按主键跳过，不产生重复）。",
        }))
        .into_response(),
        Err(error) => store_response(error, true),
    }
}

/// docx 段 227：通讯事件白名单。未知事件直接 422，避免任意文本灌进时间线。
/// 异常留存的三种状态（docx 段 228）：待处置、已补录、已丢弃。
const QUARANTINE_STATUSES: [&str; 3] = ["pending", "replayed", "discarded"];

const LINK_COMM_EVENTS: &[&str] = &[
    "connected",
    "disconnected",
    "connect_failed",
    "reconnect_scheduled",
    "reconnect_succeeded",
    "closed",
    "frame_filtered",
    // docx 段 42：采集端分帧器的帧级过滤计数（每链路 30 秒最多一条累计快照）。
    "frame_stats",
    "command_discarded",
];

const LINK_EVENT_MAX_BATCH: usize = 50;

#[derive(Deserialize)]
struct LinkEventItem {
    link_id: Option<String>,
    device_id: Option<String>,
    transport: Option<String>,
    event: Option<String>,
    phase: Option<String>,
    reason: Option<String>,
    detail: Option<String>,
    occurred_at: Option<String>,
}

#[derive(Deserialize)]
struct LinkEventBatch {
    records: Vec<LinkEventItem>,
}

/// docx 段 39：采集端一次工况上报的批量体。
#[derive(Deserialize)]
struct WorkingStatusBatch {
    reports: Vec<WorkingStatusReportItem>,
}

#[derive(Deserialize)]
struct WorkingStatusReportItem {
    device_id: Option<String>,
    records: Vec<WorkingStatusRecordItem>,
}

/// 一条工况记录（表 G.30 的 49 字节解出量）。数值都按协议原文单位，不做换算。
#[derive(Deserialize)]
struct WorkingStatusRecordItem {
    clock: Option<String>,
    power_source: Option<i64>,
    battery_mv: Option<i64>,
    temperature_c: Option<i64>,
    current_a: Option<i64>,
}

/// 单批上限：一台装置一次最多多少条记录、一次请求最多多少台装置。
const WORKING_STATUS_MAX_RECORDS: usize = 256;
const WORKING_STATUS_MAX_REPORTS: usize = 64;

fn optional_text(value: Option<String>, max_chars: usize) -> Option<String> {
    value
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
        .map(|text| text.chars().take(max_chars).collect())
}

/// docx 段 227：采集端实时上报通讯事件（连接/断开/重连/报文过滤），平台落库形成时间线。
async fn report_link_events(
    State(state): State<AppState>,
    Json(body): Json<LinkEventBatch>,
) -> Response {
    if body.records.is_empty() {
        return v2(
            StatusCode::UNPROCESSABLE_ENTITY,
            "empty_batch",
            "上报批次为空，至少需要一条通讯事件",
        );
    }
    if body.records.len() > LINK_EVENT_MAX_BATCH {
        return v2(
            StatusCode::UNPROCESSABLE_ENTITY,
            "batch_too_large",
            &format!("单批最多 {LINK_EVENT_MAX_BATCH} 条通讯事件"),
        );
    }
    // 1000 台设备的心跳/报文都走这条路，不排队就会把波形入库挤死；
    // 超载时按 overload 的口径回 429 + Retry-After，采集端本来就是有损退避。
    let _slot = match acquire_ingest_slot(&state).await {
        Ok(slot) => slot,
        Err(response) => return response,
    };
    let mut records = Vec::with_capacity(body.records.len());
    for (index, item) in body.records.into_iter().enumerate() {
        let Some(link_id) = optional_text(item.link_id, 191) else {
            return v2(
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_link_event",
                &format!("第 {} 条缺少 link_id", index + 1),
            );
        };
        let Some(event) = optional_text(item.event, 48) else {
            return v2(
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_link_event",
                &format!("第 {} 条缺少 event", index + 1),
            );
        };
        if !LINK_COMM_EVENTS.contains(&event.as_str()) {
            return v2(
                StatusCode::UNPROCESSABLE_ENTITY,
                "unknown_link_event",
                &format!("第 {} 条通讯事件 `{event}` 不在白名单内", index + 1),
            );
        }
        let occurred_at = match optional_text(item.occurred_at, 64) {
            Some(text) => match chrono::DateTime::parse_from_rfc3339(&text) {
                Ok(_) => Some(text),
                Err(_) => {
                    return v2(
                        StatusCode::UNPROCESSABLE_ENTITY,
                        "invalid_occurred_at",
                        &format!("第 {} 条 occurred_at 不是 RFC3339 时刻：{text}", index + 1),
                    )
                }
            },
            None => None,
        };
        records.push(LinkCommLogRecord {
            link_id,
            device_id: optional_text(item.device_id, 191),
            transport: optional_text(item.transport, 32).unwrap_or_else(|| "unknown".into()),
            event,
            phase: optional_text(item.phase, 32),
            reason: optional_text(item.reason, 191),
            detail: optional_text(item.detail, 1000),
            occurred_at,
        });
    }
    let count = records.len();
    let mut pending_routes = Vec::new();
    let mut retry_routes = Vec::new();
    let mut buckets: Vec<(persistence::StoreLease, Vec<LinkCommLogRecord>, Vec<String>)> = Vec::new();
    for record in records {
        let device = record
            .device_id
            .clone()
            .unwrap_or_else(|| format!("link:{}", record.link_id));
        let identity = format!(
            "link:{}:{}:{}:{}",
            record.link_id,
            device,
            record.event,
            record.occurred_at.clone().unwrap_or_default()
        );
        let payload = json!({"link_id": record.link_id, "device_id": device, "event": record.event}).to_string();
        let plan = match crate::regional_ingest::plan_device_write(&state, &device, &identity, &payload).await {
            Ok(plan) => plan,
            Err(error) => return store_response(error, true),
        };
        if plan.pending_reason.is_some() {
            pending_routes.push(plan.route_id);
            continue;
        }
        if plan.unavailable {
            retry_routes.push(plan.route_id);
            continue;
        }
        let key = if plan.legacy_management {
            "legacy".to_string()
        } else {
            plan.database_id.clone().unwrap_or_default()
        };
        if let Some((_, batch, marks)) = buckets.iter_mut().find(|item| item.2.first().is_some_and(|saved| saved == &key)) {
            batch.push(record);
            marks.push(plan.route_id);
            continue;
        }
        let lease = if plan.legacy_management {
            state.pools.management_lease()
        } else {
            match persistence::regional_pools::read_region(&state.store, key.as_str()).await {
                Ok(Some(region)) if region.state == "ready" => match state.pools.checkout(region.target).await {
                    Ok(lease) => lease,
                    Err(message) => {
                        let _ = persistence::ingest_routing::mark_pending_retry(&state.store, &plan.route_id, &message).await;
                        retry_routes.push(plan.route_id);
                        continue;
                    }
                },
                _ => {
                    retry_routes.push(plan.route_id);
                    continue;
                }
            }
        };
        buckets.push((lease, vec![record], vec![key, plan.route_id]));
    }
    if buckets.is_empty() && !retry_routes.is_empty() {
        let mut response = v2(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable", "目标地区不可用，通讯事件未写入其他库");
        response.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
        return response;
    }
    if buckets.is_empty() {
        return (
            StatusCode::ACCEPTED,
            Json(json!({
                "accepted": 0,
                "received": count,
                "pending": true,
                "reason": "unbound_device",
                "routes": pending_routes,
            })),
        )
            .into_response();
    }
    let mut accepted = 0usize;
    for (lease, batch, marks) in &buckets {
        match lease.append_link_comm_logs(batch).await {
            Ok(written) => {
                accepted += written;
                for route_id in marks.iter().skip(1) {
                    let _ = persistence::ingest_routing::mark_committed(&state.store, route_id).await;
                }
            }
            Err(error) => {
                let message = error.to_string();
                for route_id in marks.iter().skip(1) {
                    let _ = persistence::ingest_routing::mark_pending_retry(&state.store, route_id, &message).await;
                }
                if matches!(error, StoreError::Sql(_)) {
                    let mut response = v2(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "database_unavailable",
                        &format!("数据库暂时不可用，请稍后重试：{message}"),
                    );
                    response.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
                    return response;
                }
                return store_response(error, true);
            }
        }
    }
    Json(json!({
        "accepted": accepted,
        "received": count,
        "recorded_at": Utc::now().to_rfc3339(),
    }))
    .into_response()
}

/// docx 段 39：采集端上报装置工况（线路电流、电池状态、设备状态）→ 写实时库。
///
/// 实时库是「每台装置最新一条」，所以这里按批 upsert：同一台装置在一批里出现多次时取最后一条。
/// 缺字段一律拒绝而不是补 0——量测缺失和「量到 0」是两件事。
async fn report_device_working_status(
    State(state): State<AppState>,
    Json(body): Json<WorkingStatusBatch>,
) -> Response {
    if body.reports.is_empty() {
        return v2(
            StatusCode::UNPROCESSABLE_ENTITY,
            "empty_batch",
            "上报批次为空，至少需要一台装置的工况",
        );
    }
    if body.reports.len() > WORKING_STATUS_MAX_REPORTS {
        return v2(
            StatusCode::UNPROCESSABLE_ENTITY,
            "batch_too_large",
            &format!("单批最多 {WORKING_STATUS_MAX_REPORTS} 台装置"),
        );
    }
    // 与波形入库共用同一个过载闸门：心跳洪峰不该把故障录波堵在门外。
    let _slot = match acquire_ingest_slot(&state).await {
        Ok(slot) => slot,
        Err(response) => return response,
    };
    let mut rows: Vec<WorkingStatusUpsert> = Vec::new();
    for (index, report) in body.reports.into_iter().enumerate() {
        let Some(device_id) = optional_text(report.device_id, 191) else {
            return v2(
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_working_status",
                &format!("第 {} 台装置缺少 device_id", index + 1),
            );
        };
        if report.records.is_empty() {
            return v2(
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_working_status",
                &format!("装置 {device_id} 没有工况记录"),
            );
        }
        if report.records.len() > WORKING_STATUS_MAX_RECORDS {
            return v2(
                StatusCode::UNPROCESSABLE_ENTITY,
                "batch_too_large",
                &format!("装置 {device_id} 单批最多 {WORKING_STATUS_MAX_RECORDS} 条工况记录"),
            );
        }
        let count = report.records.len() as i64;
        let mut last: Option<WorkingStatusUpsert> = None;
        for (record_index, record) in report.records.into_iter().enumerate() {
            let Some(clock) = optional_text(record.clock, 64) else {
                return v2(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "invalid_working_status",
                    &format!("装置 {device_id} 第 {} 条工况缺少 clock", record_index + 1),
                );
            };
            let (Some(power_source), Some(battery_mv), Some(temperature_c), Some(current_a)) = (
                record.power_source,
                record.battery_mv,
                record.temperature_c,
                record.current_a,
            ) else {
                return v2(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "invalid_working_status",
                    &format!(
                        "装置 {device_id} 第 {} 条工况缺 power_source/battery_mv/temperature_c/current_a 中的字段",
                        record_index + 1
                    ),
                );
            };
            last = Some(WorkingStatusUpsert {
                device_id: device_id.clone(),
                clock_text: clock,
                power_source,
                battery_mv,
                temperature_c,
                current_a,
                record_count: count,
            });
        }
        if let Some(row) = last {
            rows.push(row);
        }
    }
    // 需求④：收到工况本身就是「装置活着」的证据。在线证据与实时库最新值同事务落库，
    // 避免出现「灯亮了但实时库没值」的半截状态；1000 台心跳时也只往返两条多行 upsert。
    let seen_at = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let received = rows.len();
    let mut pending_routes = Vec::new();
    let mut retry_routes = Vec::new();
    let mut buckets: Vec<(persistence::StoreLease, Vec<WorkingStatusUpsert>, Vec<String>, Vec<String>)> = Vec::new();
    for row in rows {
        let identity = format!("status:{}:{}", row.device_id, row.clock_text);
        let payload = json!({
            "device_id": row.device_id,
            "clock": row.clock_text,
            "current_a": row.current_a,
        })
        .to_string();
        let plan = match crate::regional_ingest::plan_device_write(&state, &row.device_id, &identity, &payload).await {
            Ok(plan) => plan,
            Err(error) => return store_response(error, true),
        };
        if plan.pending_reason.is_some() {
            pending_routes.push(plan.route_id);
            continue;
        }
        if plan.unavailable {
            retry_routes.push(plan.route_id);
            continue;
        }
        let key = if plan.legacy_management {
            "legacy".to_string()
        } else {
            plan.database_id.clone().unwrap_or_default()
        };
        if let Some(bucket) = buckets.iter_mut().find(|item| item.3.first().map(|item| item == &key).unwrap_or(false)) {
            bucket.1.push(row.clone());
            bucket.2.push(row.device_id.clone());
            bucket.3.push(plan.route_id);
            continue;
        }
        let lease = if plan.legacy_management {
            state.pools.management_lease()
        } else {
            match persistence::regional_pools::read_region(&state.store, key.as_str()).await {
                Ok(Some(region)) if region.state == "ready" => match state.pools.checkout(region.target).await {
                    Ok(lease) => lease,
                    Err(message) => {
                        let _ = persistence::ingest_routing::mark_pending_retry(&state.store, &plan.route_id, &message).await;
                        retry_routes.push(plan.route_id);
                        continue;
                    }
                },
                _ => {
                    let _ = persistence::ingest_routing::mark_pending_retry(&state.store, &plan.route_id, "target_unavailable").await;
                    retry_routes.push(plan.route_id);
                    continue;
                }
            }
        };
        buckets.push((lease, vec![row.clone()], vec![row.device_id.clone()], vec![key, plan.route_id]));
    }
    if buckets.is_empty() && !retry_routes.is_empty() {
        let mut response = v2(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable", "目标地区不可用，工况未写入其他库");
        response.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
        return response;
    }
    if buckets.is_empty() {
        return (
            StatusCode::ACCEPTED,
            Json(json!({
                "accepted": 0,
                "received": received,
                "pending": true,
                "state": "pending_assignment",
                "reason": "unbound_device",
                "routes": pending_routes,
            })),
        )
            .into_response();
    }
    let mut accepted = 0usize;
    let mut devices = Vec::new();
    for (lease, batch_rows, batch_devices, marks) in &buckets {
        match lease.record_heartbeat_batch(batch_rows, "working_status", Some("g30"), &seen_at).await {
            Ok(summary) => {
                accepted += summary.working_status;
                devices.extend(batch_devices.clone());
                for route_id in marks.iter().skip(1) {
                    let _ = persistence::ingest_routing::mark_committed(&state.store, route_id).await;
                }
            }
            Err(error) => {
                let message = error.to_string();
                for route_id in marks.iter().skip(1) {
                    let _ = persistence::ingest_routing::mark_pending_retry(&state.store, route_id, &message).await;
                }
                if matches!(error, StoreError::Sql(_)) {
                    let mut response = v2(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "database_unavailable",
                        &format!("数据库暂时不可用，请稍后重试：{message}"),
                    );
                    response.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
                    return response;
                }
                return store_response(error, true);
            }
        }
    }
    Json(json!({
        "accepted": accepted,
        "received": received,
        "devices": devices,
        "pending_routes": pending_routes,
        "recorded_at": Utc::now().to_rfc3339(),
    }))
    .into_response()
}

#[derive(Deserialize)]
struct DeviceOverviewParams {
    state: Option<String>,
    keyword: Option<String>,
    offset: Option<i64>,
    limit: Option<i64>,
    database_id: Option<String>,
}

/// 需求④：在线阈值（秒）。默认 180 秒 = 3 个 60 秒心跳周期；配置非法时回退默认值。
pub(crate) fn device_presence_timeout_seconds() -> i64 {
    std::env::var("FAULT_PLATFORM_DEVICE_PRESENCE_TIMEOUT_SECONDS")
        .ok()
        .and_then(|value| value.trim().parse::<i64>().ok())
        .filter(|value| (30..=86_400).contains(value))
        .unwrap_or(180)
}

/// `GET /api/v2/devices/overview`：设备总览（需求④）。
///
/// 三态口径：`online` = 最后一次心跳/工况/波形上报距今 ≤ 阈值；`offline` = 有上报但已超时；
/// `unknown` = 从未上报。把「从未上报」算成「离线」会掩盖新装未联调的装置，所以单列。
async fn devices_overview(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<DeviceOverviewParams>,
) -> Response {
    if let Err(response) = require_v2(&state, &headers, "devices.read").await {
        return response;
    }
    let timeout_seconds = device_presence_timeout_seconds();
    let now = Utc::now();
    let limit = params.limit.unwrap_or(500).clamp(1, 1000);
    let store = match scoped_business(&state, &headers, params.database_id.as_deref()).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    let communications = match store.all_generic("device_communications").await {
        Ok(rows) => rows,
        Err(error) => return store_response(error, true),
    };
    let presence = match store.list_device_presence().await {
        Ok(rows) => rows,
        Err(error) => return store_response(error, true),
    };
    let working = match store.list_device_working_status(500).await {
        Ok(rows) => rows,
        Err(error) => return store_response(error, true),
    };

    // 台账：一台装置一行；同 device_id 多条时以最后一条为准（参数表按 key 唯一，理应不会重复）。
    let mut ledger: BTreeMap<String, (Option<String>, Option<String>)> = BTreeMap::new();
    for record in &communications {
        let Some(device_id) = record.get("device_id").and_then(Value::as_str) else {
            continue;
        };
        if device_id.is_empty() {
            continue;
        }
        ledger.insert(
            device_id.to_string(),
            (
                record.get("line_id").and_then(Value::as_str).map(str::to_string),
                record.get("line_name").and_then(Value::as_str).map(str::to_string),
            ),
        );
    }
    let presence_by_device: BTreeMap<&str, &persistence::DevicePresence> = presence
        .iter()
        .map(|item| (item.device_id.as_str(), item))
        .collect();
    let working_by_device: BTreeMap<&str, &Value> = working
        .iter()
        .filter_map(|item| item.get("device_id").and_then(Value::as_str).map(|id| (id, item)))
        .collect();

    let mut ids: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    ids.extend(ledger.keys().cloned());
    ids.extend(presence_by_device.keys().map(|id| (*id).to_string()));
    ids.extend(working_by_device.keys().map(|id| (*id).to_string()));

    let mut counts = (0usize, 0usize, 0usize);
    let mut rows: Vec<Value> = Vec::with_capacity(ids.len());
    for device_id in ids {
        let presence_row = presence_by_device.get(device_id.as_str());
        let (state_name, age_seconds, unparsable) = match presence_row {
            None => ("unknown", Value::Null, false),
            Some(item) => match chrono::DateTime::parse_from_rfc3339(&item.last_seen_at) {
                Err(_) => ("unknown", Value::Null, true),
                Ok(seen_at) => {
                    let age = (now - seen_at.with_timezone(&Utc)).num_seconds().max(0);
                    if age <= timeout_seconds {
                        ("online", json!(age), false)
                    } else {
                        ("offline", json!(age), false)
                    }
                }
            },
        };
        match state_name {
            "online" => counts.0 += 1,
            "offline" => counts.1 += 1,
            _ => counts.2 += 1,
        }
        let (line_id, line_name) = ledger.get(&device_id).cloned().unwrap_or((None, None));
        rows.push(json!({
            "device_id": device_id,
            "line_id": line_id,
            "line_name": line_name,
            "state": state_name,
            "age_seconds": age_seconds,
            "last_seen_at": presence_row.map(|item| item.last_seen_at.clone()),
            "last_evidence": presence_row.map(|item| item.last_evidence.clone()),
            "protocol": presence_row.and_then(|item| item.protocol.clone()),
            "last_seen_unparsable": unparsable,
            "telemetry": working_by_device.get(device_id.as_str()).map(|item| (*item).clone()),
        }));
    }

    // 过滤只影响返回行，counts 与 filtered_total 分开给：筛了状态也能看到全局统计。
    let keyword = params
        .keyword
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_lowercase);
    let state_filter = params
        .state
        .as_deref()
        .map(str::trim)
        .filter(|value| matches!(*value, "online" | "offline" | "unknown"));
    let filtered: Vec<Value> = rows
        .iter()
        .filter(|row| {
            let state_ok = match state_filter {
                Some(wanted) => row.get("state").and_then(Value::as_str) == Some(wanted),
                None => true,
            };
            if !state_ok {
                return false;
            }
            match &keyword {
                None => true,
                Some(needle) => ["device_id", "line_id", "line_name"].iter().any(|field| {
                    row.get(*field)
                        .and_then(Value::as_str)
                        .map(|value| value.to_lowercase().contains(needle))
                        .unwrap_or(false)
                }),
            }
        })
        .cloned()
        .collect();
    let filtered_total = filtered.len();
    let offset = params.offset.unwrap_or(0).max(0) as usize;
    let records: Vec<Value> = filtered.into_iter().skip(offset).take(limit as usize).collect();
    Json(json!({
        "records": records,
        "total": records.len(),
        "filtered_total": filtered_total,
        "offset": offset,
        "limit": limit,
        "counts": {
            "online": counts.0,
            "offline": counts.1,
            "unknown": counts.2,
            "total": rows.len(),
        },
        "timeout_seconds": timeout_seconds,
        "caliber": "在线 = 最后一次心跳/工况上报/波形入库距今不超过阈值（默认 180 秒，可用 FAULT_PLATFORM_DEVICE_PRESENCE_TIMEOUT_SECONDS 调整）；有上报但超时为「离线」，从未上报为「未知」——两者现场含义不同，不合并。遥测取装置工况帧最新值，装置没上报的量测不补 0（本平台没有工频电压字段）。",
        "generated_at": now.to_rfc3339(),
    }))
    .into_response()
}

#[derive(Deserialize)]
struct RealtimeStatusParams {
    limit: Option<i64>,
    database_id: Option<String>,
}

/// `GET /api/v2/realtime/device-statuses`：装置实时库当前值（docx 5.2.4 / 段 39）。
async fn list_device_working_status(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<RealtimeStatusParams>,
) -> Response {
    if let Err(response) = require_v2(&state, &headers, "realtime.read").await {
        return response;
    }
    let store = match scoped_business(&state, &headers, params.database_id.as_deref()).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    let limit = params.limit.unwrap_or(200).clamp(1, 500);
    match store.list_device_working_status(limit).await {
        Ok(rows) => Json(json!({
            "records": rows,
            "total": rows.len(),
            "limit": limit,
            "caliber": "实时库：每台装置只保留最新一次工况上报（device_working_status）；数值保持协议原文单位（mV、℃、A），不做换算，缺量测不补默认值。",
        }))
        .into_response(),
        Err(error) => store_response(error, true),
    }
}

/// `GET /api/v2/realtime/device-statuses/:device_id`：单台装置实时状态，无记录回 404。
async fn get_device_working_status(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(device_id): Path<String>,
    Query(query): Query<DatabaseQuery>,
) -> Response {
    if let Err(response) = require_v2(&state, &headers, "realtime.read").await {
        return response;
    }
    let store = match scoped_business(&state, &headers, query.database_id.as_deref()).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    match store.device_working_status(&device_id).await {
        Ok(Some(row)) => Json(row).into_response(),
        Ok(None) => v2(
            StatusCode::NOT_FOUND,
            "device_status_not_found",
            &format!("装置 {device_id} 尚未上报工况，实时库没有该装置"),
        ),
        Err(error) => store_response(error, true),
    }
}

#[derive(Deserialize)]
struct LinkCommLogParams {
    link_id: Option<String>,
    event: Option<String>,
    limit: Option<i64>,
    offset: Option<i64>,
    database_id: Option<String>,
}

/// docx 段 227：通讯故障日志查询。采集端写、界面读，两边共用同一份口径说明。
async fn list_link_comm_logs(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<LinkCommLogParams>,
) -> Response {
    if let Err(response) = require_v2(&state, &headers, "links.read").await {
        return response;
    }
    let store = match scoped_business(&state, &headers, params.database_id.as_deref()).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    let event = optional_text(params.event, 48);
    if let Some(event) = event.as_deref() {
        if !LINK_COMM_EVENTS.contains(&event) {
            return v2(
                StatusCode::UNPROCESSABLE_ENTITY,
                "unknown_link_event",
                &format!("通讯事件 `{event}` 不在白名单内"),
            );
        }
    }
    let query = LinkCommLogQuery {
        link_id: optional_text(params.link_id, 191),
        event,
        limit: params.limit.unwrap_or(20).clamp(1, 200),
        offset: params.offset.unwrap_or(0).max(0),
    };
    match store.list_link_comm_logs(&query).await {
        Ok(page) => {
            let summary = match store.link_comm_log_summary().await {
                Ok(summary) => summary,
                Err(_) => json!({"total": Value::Null, "by_event": {}, "latest_occurred_at": Value::Null}),
            };
            Json(json!({
                "records": page.records,
                "total": page.total,
                "limit": page.limit,
                "offset": page.offset,
                "summary": summary,
                "caliber": "通讯日志由采集端实时上报（连接、断开、重连安排、重连成功、报文过滤、命令丢弃），平台只追加不改写；时间以采集端上报的时刻为准，服务端另记入库时刻。",
            }))
            .into_response()
        }
        Err(error) => store_response(error, true),
    }
}

async fn health(State(state): State<AppState>) -> Response {
    match state.store.schema_revision().await {
        Ok(revision) => {
            let admin_initialized = match state.store.count_enabled_admins().await {
                Ok(count) => count > 0,
                Err(_) => false,
            };
            // docx 段 228：异常留存数进健康视图，界面据此提示人工核查。
            let quarantine = match state.store.ingest_quarantine_count().await {
                Ok(pending) => json!({ "pending": pending, "available": true }),
                Err(_) => json!({ "pending": Value::Null, "available": false }),
            };
            // 需求①「采集数据质量」：窗口内入库波形与隔离报文数，读不到就写 available:false + 原因。
            let (ingest_hours, ingest_since) = system_metrics::ingest_window();
            let ingest = match state.store.ingest_quality(&ingest_since, ingest_hours).await {
                Ok(quality) => system_metrics::ingest_json(&quality),
                Err(error) => system_metrics::ingest_unavailable(ingest_hours, &error.to_string()),
            };
            // docx 段 236：冷归档规模进健康视图，界面据此提示冷热分离状态。
            let retention = match state.store.retention_summary().await {
                Ok(summary) => summary,
                Err(_) => json!({
                    "cold_archives": Value::Null,
                    "last_archived_at": Value::Null,
                    "enabled_tables": Value::Null,
                    "available": false,
                }),
            };
            // 契约要求 health 反映真实背压；读不到就报 null + available:false，不再写死 0。
            let backpressure = match state.store.notification_backpressure().await {
                Ok((pending, dead)) => json!({
                    "pending": pending,
                    "dead_count": dead,
                    "source": "notifications",
                    "available": true,
                }),
                Err(_) => json!({
                    "pending": Value::Null,
                    "dead_count": Value::Null,
                    "source": "notifications",
                    "available": false,
                }),
            };
            // docx 段 10「WEB 发布」：健康视图暴露前端产物是否就位，部署后一条命令就能验收。
            let web = json!({
                "installed": state.web.is_installed(),
                "root": state.web_root().map(|root| root.display().to_string()),
                "caliber": web_assets::WEB_HOSTING_CALIBER,
            });
            // docx 段 243「防篡改」：暴露内部入库接口是否在要求报文签名，部署后一条命令能验收。
            let frame_signing = json!({
                "enabled": state.frame_signing_enabled(),
                "header": domain::frame_signature::FRAME_SIGNATURE_HEADER,
                "timestamp_header": domain::frame_signature::FRAME_TIMESTAMP_HEADER,
                "window_seconds": domain::frame_signature::FRAME_SIGNATURE_WINDOW_SECONDS,
                "caliber": domain::frame_signature::FRAME_SIGNATURE_CALIBER,
            });
            // docx 段 72「告警推送拓展」：邮件渠道是否真的能发，health 一条命令能验收。
            let email_delivery = json!({
                "configured": state.email.configured(),
                "transport": state.email.transport_json(),
                "missing_config": state.email.missing_config(),
                "reason": state.email.reason(),
                "caliber": push_email::EMAIL_CALIBER,
            });
            // docx 段 45「初步数据预处理」：入库时实际套用的阈值，现场能一条命令确认改没改上。
            let wave_quality = json!({
                "policy": state.wave_quality.to_json(),
                "caliber": domain::wave_quality::WAVE_QUALITY_CALIBER,
            });
            // docx 段 73「告警推送拓展」：短信与 APP 推送网关是否真的能发。
            let push_gateways = state.gateways.detail_json();
            // 报表 PDF：中文字体靠本机操作系统字体，健康视图直接说清能不能出、用的哪一份。
            let report = {
                let availability = report_pdf::PdfFont::availability();
                json!({
                    "pdf": {
                        "available": availability.available,
                        "font_path": availability.path,
                        "reason": availability.reason,
                        "size_note": "PDF 只嵌入用到的字形轮廓（按字形号裁剪、不改字形号），单份报表约 70 KB；字体不随安装包分发",
                        "font_env": report_pdf::PDF_FONT_ENV,
                    },
                })
            };
            // docx 段 79「报文解析」：规则条数进健康视图，现场一条命令知道规则装没装上。
            let parse_rules = match state.store.list_parse_rules().await {
                Ok(rules) => json!({
                    "total": rules.len(),
                    "enabled": rules.iter().filter(|rule| rule["enabled"].as_bool().unwrap_or(false)).count(),
                    "available": true,
                    "caliber": domain::parse_rules::PARSE_RULE_CALIBER,
                }),
                Err(error) => json!({
                    "total": Value::Null,
                    "enabled": Value::Null,
                    "available": false,
                    "reason": error.to_string(),
                    "caliber": domain::parse_rules::PARSE_RULE_CALIBER,
                }),
            };
            Json(json!({
            "db": "ok",
            "overload": overload::snapshot(),
            // 需求①：入站护栏的阈值、在途数与命中计数，运维不用翻日志就能看背压。
            "guard": http_guard::snapshot(),
            "schema_revision": revision,
            "expected_schema_revision": SCHEMA_REVISION,
            "migration_status": if revision == SCHEMA_REVISION { "current" } else { "mismatch" },
            "backpressure": backpressure,
            "quarantine": quarantine,
            "ingest": ingest,
            "retention": retention,
            "web": web,
            "frame_signing": frame_signing,
            "email_delivery": email_delivery,
            "wave_quality": wave_quality,
            "push_gateways": push_gateways,
            "parse_rules": parse_rules,
            "report": report,
            // docx 段 238：主备角色与纪元进健康视图，一条命令能看出谁是主。
            "ha": state.ha.health_json(),
            // docx 段 237：延迟观测与连续运行时长进健康视图，界面据此显示是否满足 1 秒约束。
            "latency": latency::snapshot(),
            "uptime_seconds": latency::uptime_seconds(),
            "started_at": latency::started_at(),
            "admin_initialized": admin_initialized,
        }))
        .into_response()
        }
        Err(_) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"detail": "数据库不可用"})),
        )
            .into_response(),
    }
}

async fn tables(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(response) = require_v1(&state, &headers, "parameters.read").await {
        return response;
    }
    let mut items = Vec::new();
    for (id, title, writable) in catalog() {
        items.push(json!({"table_id": id, "title": title, "writable": writable, "primary_key": primary_key(id)}));
    }
    Json(json!({"tables": items})).into_response()
}

fn catalog() -> Vec<(&'static str, &'static str, bool)> {
    let items = vec![
        ("hist_files", "历史文件数据", true),
        ("rtus", "RTU 参数", true),
        ("lines", "线路参数", true),
        ("device_communications", "装置通信参数", true),
        ("device_settings", "装置定值", true),
        ("trunks", "干线参数", true),
        ("branches", "支线参数", true),
        ("traveling_wave_files", "行波文件", false),
        ("power_frequency_files", "工频文件", false),
        ("hazard_current_files", "隐患电流文件", false),
        ("device_statuses", "装置实时状态", false),
    ];
    let _ = items.len();
    items
}

fn primary_key(table_id: &str) -> &'static str {
    match table_id {
        "hist_files" => "文件名称",
        "rtus" | "lines" => "代码",
        "device_communications" | "device_settings" | "device_statuses" => "device_id",
        "trunks" => "trunk_id",
        "branches" => "branch_id",
        _ => "id",
    }
}

fn known_table(table_id: &str) -> bool {
    WRITABLE.contains(&table_id) || READONLY.contains(&table_id) || LEGACY.contains(&table_id)
}

#[derive(Deserialize)]
struct PageQuery {
    offset: Option<i64>,
    limit: Option<i64>,
    line_id: Option<String>,
    line: Option<String>,
    fault_type: Option<String>,
    status: Option<String>,
    start_at: Option<String>,
    end_at: Option<String>,
    index: Option<usize>,
    start_sample: Option<usize>,
    end_sample_exclusive: Option<usize>,
    max_bins: Option<usize>,
    after: Option<String>,
    device_id: Option<String>,
    integrity: Option<String>,
    wave_kind: Option<String>,
    profile: Option<String>,
    sort: Option<String>,
    trunk_id: Option<String>,
    file_integrity: Option<String>,
    database_id: Option<String>,
    record_key: Option<String>,
}

fn page_bounds(query: &PageQuery) -> (i64, i64) {
    (
        query.offset.unwrap_or(0),
        query.limit.unwrap_or(100).clamp(1, 1000),
    )
}

const PARAM_CALIBER: &str = "参数版本永久留存、按记录键递增；回滚会写回历史快照并追加一条 rollback 版本";

fn writable_param_table(table_id: &str) -> bool {
    WRITABLE.contains(&table_id)
}

fn invalid_parameter_response(issues: &[Value]) -> Response {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({
            "code": "invalid_parameter",
            "message": "参数校验未通过",
            "issues": issues,
            "request_id": uuid::Uuid::new_v4().to_string(),
        })),
    )
        .into_response()
}

#[derive(Deserialize, Default)]
struct DatabaseQuery {
    database_id: Option<String>,
}

#[derive(Deserialize, Default)]
struct ParamListParams {
    offset: Option<i64>,
    limit: Option<i64>,
    format: Option<String>,
    database_id: Option<String>,
}

fn param_csv(table_id: &str, records: &[Value]) -> String {
    // 表头取所有记录键的并集并排序，保证同一张表导出的列稳定。
    let mut columns: Vec<String> = Vec::new();
    for record in records {
        if let Some(object) = record.as_object() {
            for key in object.keys() {
                if !columns.contains(key) {
                    columns.push(key.clone());
                }
            }
        }
    }
    columns.sort();
    let mut body = String::from("\u{feff}");
    body.push_str(
        &columns
            .iter()
            .map(|column| csv_cell(Some(&Value::String(column.clone()))))
            .collect::<Vec<_>>()
            .join(","),
    );
    body.push('\n');
    for record in records {
        let row = columns
            .iter()
            .map(|column| csv_cell(record.get(column)))
            .collect::<Vec<_>>()
            .join(",");
        body.push_str(&row);
        body.push('\n');
    }
    let _ = table_id;
    body
}

#[derive(serde::Deserialize)]
struct BuildPacketsBody {
    /// 组包周期（毫秒），默认 60000，允许 1000–86400000。
    #[serde(default)]
    database_id: Option<String>,
    #[serde(default)]
    window_ms: Option<i64>,
    /// 只对指定线路组包（线路 ID 或线路名）。
    #[serde(default)]
    line_id: Option<String>,
    /// 只处理该时刻之后入库的波形（RFC3339）。
    #[serde(default)]
    since: Option<String>,
    #[serde(default)]
    limit: Option<i64>,
}

#[derive(serde::Deserialize)]
struct DiagnosePacketsBody {
    #[serde(default)]
    database_id: Option<String>,
    /// 指定组包；缺省时用于单包接口。
    #[serde(default)]
    packet_ids: Option<Vec<String>>,
    line_length_km: f64,
    wave_speed_km_per_ms: f64,
}

#[derive(serde::Deserialize)]
struct PacketListParams {
    #[serde(default)]
    offset: Option<i64>,
    #[serde(default)]
    limit: Option<i64>,
    #[serde(default)]
    database_id: Option<String>,
}

/// docx 817 §4.3：按「线路 × 时间窗」自动组包。
async fn build_packets(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<BuildPacketsBody>,
) -> Response {
    let store = match scoped_business_parts(&state, &headers, None, body.database_id.as_deref(), None).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    let principal = match require_v2(&state, &headers, "analysis.run").await {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    let window_ms = body.window_ms.unwrap_or(60_000);
    if !(1_000..=86_400_000).contains(&window_ms) {
        return v2(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_window",
            &format!("window_ms 必须在 [1000, 86400000] 之间，收到 {window_ms}"),
        );
    }
    let options = persistence::PackOptions {
        window_ms,
        line_id: body.line_id.clone(),
        since: body.since.clone(),
        limit: body.limit.unwrap_or(500),
    };
    match store
        .pack_waves(&options, &principal.subject)
        .await
    {
        Ok(summary) => {
            let packets = summary
                .get("packets")
                .and_then(|value| value.as_array())
                .map(|value| value.len())
                .unwrap_or(0);
            let packed_waves = summary
                .get("packed_waves")
                .and_then(|value| value.as_i64())
                .unwrap_or(0);
            let _ = state
                .store
                .append_audit(
                    &principal.subject,
                    &principal.subject,
                    "packet.build",
                    "packet",
                    &options.line_id.clone().unwrap_or_else(|| "all".into()),
                    "success",
                    &format!(
                        "自动组包：周期 {window_ms} ms，生成 {packets} 个组包，覆盖 {packed_waves} 条波形"
                    ),
                )
                .await;
            (StatusCode::CREATED, Json(summary)).into_response()
        }
        Err(error) => store_response(error, true),
    }
}

/// 组包列表（按时间窗倒序）。
#[derive(Debug, Deserialize)]
struct CorrectionListParams {
    scope: Option<String>,
    target_id: Option<String>,
    #[serde(default)]
    database_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CorrectionBody {
    scope: String,
    target_id: String,
    #[serde(default)]
    temperature_c: Option<f64>,
    #[serde(default)]
    wave_speed_factor: Option<f64>,
    #[serde(default)]
    amplitude_gain: Option<f64>,
    #[serde(default)]
    amplitude_offset: Option<f64>,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    note: Option<String>,
}

const CORRECTION_CALIBER: &str = "线路级修正作用于波速（温度或显式系数），装置级修正作用于样点（幅值增益与零漂）；修正只在诊断时读取，不改写已入库波形。";

/// `GET /api/v2/corrections`：查询修正配置。
async fn list_corrections_center(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<CorrectionListParams>,
) -> Response {
    let store = match scoped_business(&state, &headers, params.database_id.as_deref()).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    if let Err(response) = require_v2(&state, &headers, "analysis.read").await {
        return response;
    }
    match store
        .list_corrections(params.scope.as_deref(), params.target_id.as_deref())
        .await
    {
        Ok(records) => Json(json!({
            "records": records,
            "total": records.len(),
            "scopes": ["line", "device"],
            "caliber": CORRECTION_CALIBER,
        }))
        .into_response(),
        Err(error) => store_response(error, true),
    }
}

/// `PUT /api/v2/corrections`：新增或更新一份修正配置。
async fn upsert_correction_center(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let store = match scoped_business(&state, &headers, None).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    let principal = match require_v2(&state, &headers, "analysis.run").await {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    let issues = correction_validation::validate_correction(&body);
    if !issues.is_empty() {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({
                "code": "invalid_correction",
                "message": format!("修正配置校验未通过（{} 项）", issues.len()),
                "issues": issues,
            })),
        )
            .into_response();
    }
    let form: CorrectionBody = match serde_json::from_value(body.clone()) {
        Ok(form) => form,
        Err(error) => {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({ "code": "invalid_request", "message": error.to_string() })),
            )
                .into_response()
        }
    };
    let input = persistence::CorrectionInput {
        scope: form.scope.clone(),
        target_id: form.target_id.clone(),
        temperature_c: form.temperature_c,
        wave_speed_factor: form.wave_speed_factor,
        amplitude_gain: form.amplitude_gain,
        amplitude_offset: form.amplitude_offset,
        source: form.source.unwrap_or_else(|| "manual".to_string()),
        note: form.note.unwrap_or_default(),
        updated_by: principal.subject.clone(),
    };
    match store.upsert_correction(&input).await {
        Ok(record) => {
            let _ = state
                .store
                .append_audit(
                    &principal.subject,
                    &principal.subject,
                    "correction.upsert",
                    "correction",
                    &format!("{}/{}", form.scope, form.target_id),
                    "success",
                    &format!("写入 {} 级修正配置：{}", form.scope, form.target_id),
                )
                .await;
            Json(json!({ "record": record, "caliber": CORRECTION_CALIBER })).into_response()
        }
        Err(error) => store_response(error, true),
    }
}

/// `DELETE /api/v2/corrections/{id}`：删除一份修正配置。
async fn delete_correction_center(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(correction_id): Path<String>,
) -> Response {
    let store = match scoped_business(&state, &headers, None).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    let principal = match require_v2(&state, &headers, "analysis.run").await {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    match store.delete_correction(&correction_id).await {
        Ok(true) => {
            let _ = state
                .store
                .append_audit(
                    &principal.subject,
                    &principal.subject,
                    "correction.delete",
                    "correction",
                    &correction_id,
                    "success",
                    "删除修正配置",
                )
                .await;
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(false) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "code": "correction_not_found", "message": "修正配置不存在" })),
        )
            .into_response(),
        Err(error) => store_response(error, true),
    }
}

/// `POST /api/v2/corrections/suggest`：AI 修正建议通道（docx 要求的预留接口）。
async fn suggest_correction(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if let Err(response) = require_v2(&state, &headers, "analysis.read").await {
        return response;
    }
    let scope = body.get("scope").and_then(Value::as_str).unwrap_or("line");
    let target_id = body
        .get("target_id")
        .and_then(Value::as_str)
        .unwrap_or_default();
    Json(json!({
        "scope": scope,
        "target_id": target_id,
        "provider": "ai_placeholder",
        "available": false,
        "applied": false,
        "suggested": {
            "temperature_c": Value::Null,
            "wave_speed_factor": Value::Null,
            "amplitude_gain": Value::Null,
            "amplitude_offset": Value::Null,
        },
        "message": "AI 修正建议通道已预留，当前版本未接入模型；请在修正配置中手工填写环境参数或设备误差。",
    }))
    .into_response()
}

async fn list_packets_center(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<PacketListParams>,
) -> Response {
    let store = match scoped_business(&state, &headers, params.database_id.as_deref()).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    if let Err(response) = require_v2(&state, &headers, "analysis.read").await {
        return response;
    }
    let offset = params.offset.unwrap_or(0).max(0);
    let limit = params.limit.unwrap_or(20);
    match store.list_packets(offset, limit).await {
        Ok(page) => (StatusCode::OK, Json(page)).into_response(),
        Err(error) => store_response(error, true),
    }
}

/// 单个组包详情。
async fn get_packet_center(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(packet_id): Path<String>,
) -> Response {
    let store = match scoped_business(&state, &headers, None).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    if let Err(response) = require_v2(&state, &headers, "analysis.read").await {
        return response;
    }
    match store.get_packet(&packet_id).await {
        Ok(Some(packet)) => (StatusCode::OK, Json(packet)).into_response(),
        Ok(None) => v2(
            StatusCode::NOT_FOUND,
            "packet_not_found",
            &format!("组包不存在：{packet_id}"),
        ),
        Err(error) => store_response(error, true),
    }
}

/// 配对等待超时清退列表（docx 段 48）。
#[derive(Debug, Deserialize)]
struct PairingEvictionParams {
    #[serde(default)]
    offset: Option<i64>,
    #[serde(default)]
    limit: Option<i64>,
}

async fn list_pairing_evictions_center(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<PairingEvictionParams>,
) -> Response {
    let store = match scoped_business(&state, &headers, None).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    if let Err(response) = require_v2(&state, &headers, "analysis.read").await {
        return response;
    }
    let offset = params.offset.unwrap_or(0).max(0);
    let limit = params.limit.unwrap_or(20);
    match store.list_pairing_evictions(offset, limit).await {
        Ok(page) => {
            let mut body = serde_json::to_value(&page).unwrap_or_else(|_| serde_json::json!({}));
            if let Some(object) = body.as_object_mut() {
                object.insert(
                    "ttl_seconds".into(),
                    serde_json::json!(pairing::configured_ttl_seconds()),
                );
                object.insert(
                    "sweep_interval_seconds".into(),
                    serde_json::json!(pairing::configured_sweep_interval_seconds()),
                );
                object.insert(
                    "caliber".into(),
                    serde_json::json!(pairing::EVICTION_CALIBER),
                );
            }
            (StatusCode::OK, Json(body)).into_response()
        }
        Err(error) => store_response(error, true),
    }
}

/// 手动执行一次配对超时清退（与后台定时任务同一套逻辑）。
#[derive(Debug, Deserialize)]
struct PairingSweepBody {
    #[serde(default)]
    ttl_seconds: Option<i64>,
    #[serde(default)]
    limit: Option<i64>,
}

async fn sweep_pairing_evictions(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Option<Json<PairingSweepBody>>,
) -> Response {
    let store = match scoped_business(&state, &headers, None).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    let principal = match require_v2(&state, &headers, "analysis.run").await {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    let body = body.map(|Json(body)| body).unwrap_or(PairingSweepBody {
        ttl_seconds: None,
        limit: None,
    });
    let ttl = body
        .ttl_seconds
        .unwrap_or_else(pairing::configured_ttl_seconds);
    if !(60..=30 * 24 * 3600).contains(&ttl) {
        return v2(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_ttl",
            &format!("ttl_seconds 必须在 [60, 2592000] 之间，收到 {ttl}"),
        );
    }
    let limit = body.limit.unwrap_or(2_000);
    match store.evict_stale_pairing_waves(ttl, limit).await {
        Ok(outcome) => {
            let evicted = outcome["evicted"].as_i64().unwrap_or(0);
            let _ = state
                .store
                .append_audit(
                    &principal.subject,
                    &principal.subject,
                    "packet.pairing.evict",
                    "wave",
                    "pairing",
                    "success",
                    &format!("配对超时清退：TTL {ttl} 秒，清退 {evicted} 条未配对波形"),
                )
                .await;
            (StatusCode::CREATED, Json(outcome)).into_response()
        }
        Err(error) => store_response(error, true),
    }
}

/// 把已清退的波形重新放回配对 FIFO。
async fn requeue_pairing_eviction_center(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(wave_id): Path<String>,
) -> Response {
    let store = match scoped_business(&state, &headers, None).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    let principal = match require_v2(&state, &headers, "analysis.run").await {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    match store
        .requeue_pairing_eviction(&wave_id, &principal.subject)
        .await
    {
        Ok(Some(record)) => {
            let _ = state
                .store
                .append_audit(
                    &principal.subject,
                    &principal.subject,
                    "packet.pairing.requeue",
                    "wave",
                    &wave_id,
                    "success",
                    &format!("波形 {wave_id} 重新入队，等待下一次组包"),
                )
                .await;
            (StatusCode::OK, Json(record)).into_response()
        }
        Ok(None) => v2(
            StatusCode::NOT_FOUND,
            "eviction_not_found",
            &format!("没有找到该波形的配对清退记录：{wave_id}"),
        ),
        Err(error) => store_response(error, true),
    }
}


async fn diagnose_packet_inner(
    store: &Store,
    principal: &Principal,
    packet_id: &str,
    body: &DiagnosePacketsBody,
) -> Result<serde_json::Value, Response> {
    let Some(packet) = store
        .get_packet(packet_id)
        .await
        .map_err(|error| store_response(error, true))?
    else {
        return Err(v2(
            StatusCode::NOT_FOUND,
            "packet_not_found",
            &format!("组包不存在：{packet_id}"),
        ));
    };
    let wave_ids = packet
        .get("wave_ids")
        .and_then(|value| value.as_array())
        .map(|value| {
            value
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if wave_ids.len() < 2 {
        return Err(v2(
            StatusCode::UNPROCESSABLE_ENTITY,
            "packet_not_diagnosable",
            &format!("组包 {packet_id} 只有 {} 条波形，双端复盘至少需要 2 条", wave_ids.len()),
        ));
    }
    if body.line_length_km.is_nan() || body.line_length_km <= 0.0 {
        return Err(v2(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "line_length_km 必须大于 0",
        ));
    }
    if body.wave_speed_km_per_ms.is_nan()
        || body.wave_speed_km_per_ms <= 0.0
        || body.wave_speed_km_per_ms > 299.792_458
    {
        return Err(v2(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "wave_speed_km_per_ms 必须在 (0, 299.792458] 之间",
        ));
    }
    let line_id = packet
        .get("line_id")
        .and_then(|value| value.as_str())
        .unwrap_or("unassigned")
        .to_string();
    let line_name = packet
        .get("line_name")
        .and_then(|value| value.as_str())
        .map(str::to_string)
        .unwrap_or_else(|| line_id.clone());
    let occurred_at = packet
        .get("window_start")
        .and_then(|value| value.as_str())
        .map(str::to_string);
    let request = application::DoubleEndRequest {
        line_id: line_id.clone(),
        line_name,
        line_length_km: body.line_length_km,
        wave_speed_km_per_ms: body.wave_speed_km_per_ms,
        endpoint_a_wave: wave_ids[0].clone(),
        endpoint_b_wave: wave_ids[1].clone(),
        fault_type: None,
        occurred_at,
        requested_by: principal.subject.clone(),
    };
    match application::run_double_end(store, request).await {
        Ok(outcome) => {
            let status = outcome.status.as_str().to_string();
            let packet_status = if outcome.status == application::DiagnosisStatus::Succeeded {
                "diagnosed"
            } else {
                "diagnosis_failed"
            };
            let _ = store
                .set_packet_diagnosis(packet_id, packet_status, Some(&outcome.job_id))
                .await;
            let _ = store.append_audit(
                    &principal.subject,
                    &principal.subject,
                    "packet.diagnose",
                    "packet",
                    packet_id,
                    "success",
                    &format!("组包复盘：线路 {line_id}，任务 {}，状态 {status}", outcome.job_id),
                )
                .await;
            // 组包复盘同样回带区间：前端 toast 直接显示「N#—M#」。
            let span = match outcome.distance_from_a_km {
                Some(distance) => locate_span_for(store, &line_id, distance).await,
                None => None,
            };
            if let (Some(mut span_value), Some(record_id)) =
                (span.clone(), outcome.record_id.clone())
            {
                if let Some(object) = span_value.as_object_mut() {
                    object.insert("record_id".into(), serde_json::json!(record_id));
                }
                let _ = store.save_fault_span(&span_value).await;
            }
            Ok(serde_json::json!({
                "packet_id": packet_id,
                "status": packet_status,
                "job_id": outcome.job_id,
                "record_id": outcome.record_id,
                "distance_from_a_km": outcome.distance_from_a_km,
                "confidence": outcome.confidence,
                "reason": outcome.reason,
                "diagnosis_status": status,
                "span": span,
            }))
        }
        Err(application::DiagnosisError::Invalid(message)) => Err(v2(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            &message,
        )),
        Err(application::DiagnosisError::Store(error)) => Err(store_response(error, true)),
    }
}

/// 单包复盘入口。
async fn diagnose_packet(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(packet_id): Path<String>,
    Json(body): Json<DiagnosePacketsBody>,
) -> Response {
    let store = match scoped_business_parts(&state, &headers, None, body.database_id.as_deref(), None).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    let principal = match require_v2(&state, &headers, "analysis.run").await {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    match diagnose_packet_inner(&store, &principal, &packet_id, &body).await {
        Ok(result) => (StatusCode::ACCEPTED, Json(result)).into_response(),
        Err(response) => response,
    }
}

/// 批量复盘：对指定组包（或全部待复盘组包）逐个执行双端测距。
async fn diagnose_packets(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<DiagnosePacketsBody>,
) -> Response {
    let store = match scoped_business_parts(&state, &headers, None, body.database_id.as_deref(), None).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    let principal = match require_v2(&state, &headers, "analysis.run").await {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    let packet_ids = match body.packet_ids.clone() {
        Some(ids) if !ids.is_empty() => {
            if ids.len() > 50 {
                return v2(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "invalid_request",
                    "批量复盘一次最多 50 个组包",
                );
            }
            ids
        }
        _ => {
            let page = match store.list_packets(0, 50).await {
                Ok(page) => page,
                Err(error) => return store_response(error, true),
            };
            page.records
                .iter()
                .filter(|record| {
                    record.get("status").and_then(|value| value.as_str()) == Some("packed")
                })
                .filter_map(|record| {
                    record
                        .get("packet_id")
                        .and_then(|value| value.as_str())
                        .map(str::to_string)
                })
                .collect::<Vec<_>>()
        }
    };
    let mut results = Vec::new();
    let mut diagnosed = 0usize;
    let mut failed = 0usize;
    for packet_id in &packet_ids {
        match diagnose_packet_inner(&store, &principal, packet_id, &body).await {
            Ok(value) => {
                let status = value
                    .get("status")
                    .and_then(|item| item.as_str())
                    .unwrap_or("unknown")
                    .to_string();
                if status == "diagnosed" {
                    diagnosed += 1;
                } else {
                    failed += 1;
                }
                results.push(serde_json::json!({
                    "packet_id": packet_id,
                    "outcome": value,
                }));
            }
            Err(response) => {
                failed += 1;
                results.push(serde_json::json!({
                    "packet_id": packet_id,
                    "error": response.status().as_u16(),
                }));
            }
        }
    }
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "requested": packet_ids.len(),
            "diagnosed": diagnosed,
            "failed": failed,
            "results": results,
        })),
    )
        .into_response()
}
async fn list_parameters_v2(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(table_id): Path<String>,
    Query(params): Query<ParamListParams>,
) -> Response {
    if let Err(response) = require_v2(&state, &headers, "parameters.read").await {
        return response;
    }
    let store = match scoped_business(&state, &headers, params.database_id.as_deref()).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    if !writable_param_table(&table_id) && !READONLY.contains(&table_id.as_str()) {
        return v2(StatusCode::NOT_FOUND, "unknown_table", "未知参数表");
    }
    let format = params
        .format
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_ascii_lowercase)
        .unwrap_or_else(|| "json".to_string());
    if format != "csv" && format != "json" {
        return v2(
            StatusCode::UNPROCESSABLE_ENTITY,
            "unsupported_format",
            &format!("format 只支持 csv 或 json，收到 {format}"),
        );
    }
    if format == "csv" {
        let records = match store.all_generic(&table_id).await {
            Ok(records) => records,
            Err(error) => return store_response(error, true),
        };
        return (
            StatusCode::OK,
            [
                ("content-type", "text/csv; charset=utf-8"),
                (
                    "content-disposition",
                    &format!("attachment; filename=\"{table_id}.csv\""),
                ),
            ],
            param_csv(&table_id, &records),
        )
            .into_response();
    }
    let offset = params.offset.unwrap_or(0).max(0);
    let limit = params.limit.unwrap_or(100).clamp(1, 1000);
    match store.list_generic(&table_id, offset, limit).await {
        Ok(page) => (StatusCode::OK, Json(page)).into_response(),
        Err(error) => store_response(error, true),
    }
}

async fn put_parameter_v2(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((table_id, key)): Path<(String, String)>,
    Json(body): Json<RecordBody>,
) -> Response {
    let principal = match require_v2(&state, &headers, "parameters.write").await {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    if READONLY.contains(&table_id.as_str()) {
        return v2(StatusCode::FORBIDDEN, "readonly_table", "只读表拒绝写入");
    }
    let store = match scoped_business_parts(&state, &headers, None, body.database_id.as_deref(), None).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    if !writable_param_table(&table_id) {
        return v2(StatusCode::NOT_FOUND, "unknown_table", "未知参数表");
    }
    let issues: Vec<Value> = param_validation::validate_record(&table_id, &body.record)
        .iter()
        .map(|issue| issue.to_json())
        .collect();
    if !issues.is_empty() {
        return invalid_parameter_response(&issues);
    }
    let written = if let Some(expected) = body.expected_version {
        store
            .upsert_generic_expect(&table_id, &key, &body.record, &principal.subject, expected)
            .await
    } else {
        store
            .upsert_generic_versioned(&table_id, &key, &body.record, &principal.subject)
            .await
    };
    match written {
        Ok(meta) => {
            let action = meta
                .get("action")
                .and_then(Value::as_str)
                .unwrap_or("update")
                .to_string();
            let version = meta.get("version").and_then(Value::as_i64).unwrap_or(0);
            let _ = state
                .store
                .append_audit(
                    &principal.subject,
                    &principal.subject,
                    &format!("parameter.{action}"),
                    "parameter",
                    &format!("{table_id}/{key}"),
                    "success",
                    &format!("参数表 {table_id} 记录 {key} 写入版本 {version}"),
                )
                .await;
            let saved = meta.get("record").cloned().unwrap_or_else(|| body.record.clone());
            (
                StatusCode::OK,
                Json(json!({"record": saved, "version": version, "action": action})),
            )
                .into_response()
        }
        Err(error) => {
            if error.to_string().contains("revision_conflict") {
                return v2(StatusCode::CONFLICT, "revision_conflict", "参数版本已变化，未覆盖原记录");
            }
            store_response(error, true)
        }
    }
}

async fn delete_parameter_v2(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((table_id, key)): Path<(String, String)>,
) -> Response {
    let principal = match require_v2(&state, &headers, "parameters.write").await {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    if READONLY.contains(&table_id.as_str()) {
        return v2(StatusCode::FORBIDDEN, "readonly_table", "只读表拒绝写入");
    }
    let store = match scoped_business(&state, &headers, None).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    if !writable_param_table(&table_id) {
        return v2(StatusCode::NOT_FOUND, "unknown_table", "未知参数表");
    }
    match store
        .delete_generic_versioned(&table_id, &key, &principal.subject)
        .await
    {
        Ok(true) => {
            let _ = state
                .store
                .append_audit(
                    &principal.subject,
                    &principal.subject,
                    "parameter.delete",
                    "parameter",
                    &format!("{table_id}/{key}"),
                    "success",
                    "删除参数记录并留存快照",
                )
                .await;
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(false) => v2(StatusCode::NOT_FOUND, "record_not_found", "记录不存在"),
        Err(error) => store_response(error, true),
    }
}

async fn param_versions_v2(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((table_id, key)): Path<(String, String)>,
) -> Response {
    if let Err(response) = require_v2(&state, &headers, "parameters.read").await {
        return response;
    }
    let store = match scoped_business(&state, &headers, None).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    if !writable_param_table(&table_id) {
        return v2(StatusCode::NOT_FOUND, "unknown_table", "未知参数表");
    }
    match store.list_param_versions(&table_id, &key).await {
        Ok(versions) => {
            Json(json!({"versions": versions, "caliber": PARAM_CALIBER})).into_response()
        }
        Err(error) => store_response(error, true),
    }
}

#[derive(Deserialize)]
struct RollbackBody {
    version: i64,
    #[serde(default)]
    database_id: Option<String>,
}

async fn rollback_param_v2(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((table_id, key)): Path<(String, String)>,
    Json(body): Json<RollbackBody>,
) -> Response {
    let principal = match require_v2(&state, &headers, "parameters.write").await {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    let store = match scoped_business_parts(&state, &headers, None, body.database_id.as_deref(), None).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    if !writable_param_table(&table_id) {
        return v2(StatusCode::NOT_FOUND, "unknown_table", "未知参数表");
    }
    if body.version < 1 {
        return v2(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_version",
            "version 必须为正整数",
        );
    }
    match store
        .rollback_param(&table_id, &key, body.version, &principal.subject)
        .await
    {
        Ok(Some(result)) => {
            let _ = state
                .store
                .append_audit(
                    &principal.subject,
                    &principal.subject,
                    "parameter.rollback",
                    "parameter",
                    &format!("{table_id}/{key}"),
                    "success",
                    &format!("回滚到版本 {}", body.version),
                )
                .await;
            Json(result).into_response()
        }
        Ok(None) => v2(StatusCode::NOT_FOUND, "version_not_found", "指定版本不存在"),
        Err(error) => store_response(error, true),
    }
}

#[derive(Deserialize)]
struct ImportRow {
    record_key: String,
    record: Value,
}

#[derive(Deserialize)]
struct ImportBody {
    #[serde(default)]
    dry_run: bool,
    records: Vec<ImportRow>,
    #[serde(default)]
    database_id: Option<String>,
}

async fn import_parameters_v2(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(table_id): Path<String>,
    Json(body): Json<ImportBody>,
) -> Response {
    let store = match scoped_business_parts(&state, &headers, None, body.database_id.as_deref(), None).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    let principal = match require_v2(&state, &headers, "parameters.write").await {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    if READONLY.contains(&table_id.as_str()) {
        return v2(StatusCode::FORBIDDEN, "readonly_table", "只读表拒绝写入");
    }
    if !writable_param_table(&table_id) {
        return v2(StatusCode::NOT_FOUND, "unknown_table", "未知参数表");
    }
    if body.records.is_empty() {
        return v2(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "records 不能为空",
        );
    }
    let mut issues: Vec<Value> = Vec::new();
    for row in &body.records {
        for issue in param_validation::validate_record(&table_id, &row.record) {
            let mut value = issue.to_json();
            if let Some(object) = value.as_object_mut() {
                object.insert("record_key".into(), Value::String(row.record_key.clone()));
            }
            issues.push(value);
        }
    }
    if !issues.is_empty() {
        // 前端只展示 message，这里把前 3 条具体问题拼进去，避免只看到「校验未通过」。
        let detail = issues
            .iter()
            .take(3)
            .map(|issue| {
                let key = issue
                    .get("record_key")
                    .and_then(Value::as_str)
                    .unwrap_or("?");
                let field = issue.get("field").and_then(Value::as_str).unwrap_or("?");
                let message = issue.get("message").and_then(Value::as_str).unwrap_or("");
                format!("{key}.{field}：{message}")
            })
            .collect::<Vec<_>>()
            .join("；");
        let suffix = if issues.len() > 3 {
            format!("（另有 {} 条）", issues.len() - 3)
        } else {
            String::new()
        };
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({
                "code": "invalid_parameter",
                "message": format!("导入数据存在校验未通过的记录，未写入任何参数：{detail}{suffix}"),
                "issues": issues,
                "request_id": uuid::Uuid::new_v4().to_string(),
            })),
        )
            .into_response();
    }
    // dry-run 只回报将新增/更新多少条，不落库。
    if body.dry_run {
        let existing: Vec<String> = match store.all_generic(&table_id).await {
            Ok(records) => {
                let key_field = primary_key(&table_id);
                records
                    .iter()
                    .filter_map(|record| {
                        record.get(key_field).and_then(Value::as_str).map(str::to_string)
                    })
                    .collect()
            }
            Err(error) => return store_response(error, true),
        };
        let mut created = 0usize;
        let mut updated = 0usize;
        for row in &body.records {
            if existing.iter().any(|key| key == &row.record_key) {
                updated += 1;
            } else {
                created += 1;
            }
        }
        return Json(json!({
            "dry_run": true,
            "table_id": table_id,
            "total": body.records.len(),
            "created": created,
            "updated": updated,
            "valid": true,
        }))
        .into_response();
    }
    let entries: Vec<(String, Value)> = body
        .records
        .iter()
        .map(|row| (row.record_key.clone(), row.record.clone()))
        .collect();
    match store
        .import_generic_versioned(&table_id, &entries, &principal.subject)
        .await
    {
        Ok((created, updated)) => {
            let _ = state
                .store
                .append_audit(
                    &principal.subject,
                    &principal.subject,
                    "parameter.import",
                    "parameter",
                    &table_id,
                    "success",
                    &format!("批量导入 {created} 条新增、{updated} 条更新"),
                )
                .await;
            Json(json!({
                "dry_run": false,
                "table_id": table_id,
                "total": entries.len(),
                "created": created,
                "updated": updated,
                "valid": true,
            }))
            .into_response()
        }
        Err(error) => store_response(error, true),
    }
}

async fn list_parameters(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(table_id): Path<String>,
    Query(query): Query<PageQuery>,
) -> Response {
    let store = match scoped_business(&state, &headers, query.database_id.as_deref()).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    if let Err(response) = require_v1(&state, &headers, "parameters.read").await {
        return response;
    }
    if !WRITABLE.contains(&table_id.as_str()) && !READONLY.contains(&table_id.as_str()) {
        return v1(StatusCode::NOT_FOUND, "未知参数表");
    }
    if let Some(key) = query.record_key.clone() {
        return match store.get_generic(&table_id, &key).await {
            Ok(Some((record, version))) => {
                Json(json!({"records": [record], "version": version, "total": 1})).into_response()
            }
            Ok(None) => Json(json!({"records": [], "version": 0, "total": 0})).into_response(),
            Err(error) => store_response(error, false),
        };
    }
    let (offset, limit) = page_bounds(&query);
    match store.list_generic(&table_id, offset, limit).await {
        Ok(page) => Json(page).into_response(),
        Err(error) => store_response(error, false),
    }
}

#[derive(Deserialize)]
struct RecordBody {
    record: Value,
    #[serde(default)]
    database_id: Option<String>,
    #[serde(default)]
    expected_version: Option<i64>,
}

async fn create_parameter(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(table_id): Path<String>,
    Json(body): Json<RecordBody>,
) -> Response {
    let store = match scoped_business_parts(&state, &headers, None, body.database_id.as_deref(), None).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    if let Err(response) = require_v1(&state, &headers, "parameters.write").await {
        return response;
    }
    if READONLY.contains(&table_id.as_str()) {
        return v1(StatusCode::FORBIDDEN, "只读表拒绝写入");
    }
    if !WRITABLE.contains(&table_id.as_str()) {
        return v1(StatusCode::NOT_FOUND, "未知参数表");
    }
    let key = body
        .record
        .get(primary_key(&table_id))
        .and_then(|value| value.as_str())
        .unwrap_or("");
    if key.is_empty() {
        return v1(StatusCode::UNPROCESSABLE_ENTITY, "缺少主键");
    }
    match store
        .upsert_generic(&table_id, key, &body.record)
        .await
    {
        Ok(()) => (StatusCode::CREATED, Json(json!({"record": body.record}))).into_response(),
        Err(error) => store_response(error, false),
    }
}

async fn update_parameter(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((table_id, key)): Path<(String, String)>,
    Json(body): Json<RecordBody>,
) -> Response {
    let store = match scoped_business_parts(&state, &headers, None, body.database_id.as_deref(), None).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    if let Err(response) = require_v1(&state, &headers, "parameters.write").await {
        return response;
    }
    if READONLY.contains(&table_id.as_str()) {
        return v1(StatusCode::FORBIDDEN, "只读表拒绝写入");
    }
    match store
        .upsert_generic(&table_id, &key, &body.record)
        .await
    {
        Ok(()) => Json(json!({"record": body.record})).into_response(),
        Err(error) => store_response(error, false),
    }
}

async fn delete_parameter(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((table_id, key)): Path<(String, String)>,
) -> Response {
    let store = match scoped_business(&state, &headers, None).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    if let Err(response) = require_v1(&state, &headers, "parameters.write").await {
        return response;
    }
    if READONLY.contains(&table_id.as_str()) {
        return v1(StatusCode::FORBIDDEN, "只读表拒绝写入");
    }
    match store.delete_generic(&table_id, &key).await {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => v1(StatusCode::NOT_FOUND, "记录不存在"),
        Err(error) => store_response(error, false),
    }
}

async fn list_realtime(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(table_id): Path<String>,
    Query(query): Query<PageQuery>,
) -> Response {
    let store = match scoped_business(&state, &headers, query.database_id.as_deref()).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    if let Err(response) = require_v1(&state, &headers, "parameters.read").await {
        return response;
    }
    if !READONLY.contains(&table_id.as_str()) {
        return v1(StatusCode::NOT_FOUND, "未知实时表");
    }
    // 这 4 张实时表的真源是 docx 第 6 章的兼容视图（底层 waves / device_working_status 等），
    // 不是 generic_records —— 以前读 generic_records 恒空，等于假接口。这里改成读视图。
    let Some(table) = persistence::docx_views::table_by_key(&table_id) else {
        return v1(StatusCode::NOT_FOUND, "未知实时表");
    };
    let (offset, limit) = page_bounds(&query);
    let page = persistence::docx_views::DocxPageQuery {
        offset,
        limit,
        ..Default::default()
    };
    match store.docx_view_page(table, &page).await {
        Ok((total, rows)) => Json(serde_json::json!({
            "table": table.view,
            "offset": offset,
            "limit": limit,
            "total": total,
            "returned": rows.len(),
            "rows": rows,
            "read_only": true,
            "caliber": "v1 兼容接口：数据取自 docx 第 6 章的只读视图（与 /api/v2/db/tables 同源）；分页与筛选请优先用 /api/v2/db/tables/{key}/rows。",
        }))
        .into_response(),
        Err(error) => store_response(error, false),
    }
}

async fn list_legacy(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(table_id): Path<String>,
    Query(query): Query<PageQuery>,
) -> Response {
    let store = match scoped_business(&state, &headers, query.database_id.as_deref()).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    if let Err(response) = require_v1(&state, &headers, "parameters.read").await {
        return response;
    }
    if !known_table(&table_id) {
        return v1(StatusCode::NOT_FOUND, "未知表");
    }
    let (offset, limit) = page_bounds(&query);
    match store.list_generic(&table_id, offset, limit).await {
        Ok(page) => Json(page).into_response(),
        Err(error) => store_response(error, false),
    }
}

async fn create_legacy(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(table_id): Path<String>,
    Json(body): Json<RecordBody>,
) -> Response {
    let store = match scoped_business_parts(&state, &headers, None, body.database_id.as_deref(), None).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    if let Err(response) = require_v1(&state, &headers, "parameters.write").await {
        return response;
    }
    if !LEGACY.contains(&table_id.as_str()) && !WRITABLE.contains(&table_id.as_str()) {
        return v1(StatusCode::NOT_FOUND, "未知表");
    }
    let key = body
        .record
        .get(primary_key(&table_id))
        .and_then(|value| value.as_str())
        .unwrap_or("");
    if key.is_empty() {
        return v1(StatusCode::UNPROCESSABLE_ENTITY, "缺少主键");
    }
    match store
        .upsert_generic(&table_id, key, &body.record)
        .await
    {
        Ok(()) => (StatusCode::CREATED, Json(json!({"record": body.record}))).into_response(),
        Err(error) => store_response(error, false),
    }
}

async fn update_legacy(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((table_id, key)): Path<(String, String)>,
    Json(body): Json<RecordBody>,
) -> Response {
    update_parameter(State(state), headers, Path((table_id, key)), Json(body)).await
}

async fn delete_legacy(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((table_id, key)): Path<(String, String)>,
) -> Response {
    delete_parameter(State(state), headers, Path((table_id, key))).await
}

async fn list_faults(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<PageQuery>,
) -> Response {
    if let Err(response) = require_v1(&state, &headers, "faults.read").await {
        return response;
    }
    let store = match scoped_business(&state, &headers, query.database_id.as_deref()).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    let (offset, limit) = page_bounds(&query);
    match store
        .list_faults(
            query.line_id.as_deref(),
            query.line.as_deref(),
            query.fault_type.as_deref(),
            query.status.as_deref(),
            query.start_at.as_deref(),
            query.end_at.as_deref(),
            offset,
            limit,
        )
        .await
    {
        Ok(page) => Json(page).into_response(),
        Err(error) => store_response(error, false),
    }
}

#[derive(Deserialize)]
struct ReviewBody {
    status: String,
    note: Option<String>,
    actor: Option<String>,
    expected_revision: Option<i64>,
    #[serde(default)]
    database_id: Option<String>,
}

async fn patch_fault(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<ReviewBody>,
) -> Response {
    if let Err(response) = require_v1(&state, &headers, "faults.review").await {
        return response;
    }
    let principal = require_v1(&state, &headers, "faults.review")
        .await
        .unwrap_or_else(|_| legacy_principal("operator"));
    let display = body.actor.unwrap_or_else(|| principal.subject.clone());
    let store = match scoped_business_parts(&state, &headers, None, body.database_id.as_deref(), None).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    match store
        .review_fault(
            &id,
            &body.status,
            body.note.as_deref().unwrap_or(""),
            None,
            &principal,
            &display,
        )
        .await
    {
        Ok(record) => Json(json!({"record": record})).into_response(),
        Err(error) => store_response(error, false),
    }
}

async fn review_fault(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<ReviewBody>,
) -> Response {
    let principal = match require_v2(&state, &headers, "faults.review").await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let store = match scoped_business_parts(&state, &headers, None, body.database_id.as_deref(), None).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    match store
        .review_fault(
            &id,
            &body.status,
            body.note.as_deref().unwrap_or(""),
            body.expected_revision,
            &principal,
            &principal.subject,
        )
        .await
    {
        Ok(record) => Json(record).into_response(),
        Err(error) => store_response(error, true),
    }
}

async fn fault_detail(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<DatabaseQuery>,
) -> Response {
    if let Err(response) = require_v2(&state, &headers, "faults.read").await {
        return response;
    }
    let store = match scoped_business(&state, &headers, query.database_id.as_deref()).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    match store.get_fault(&id).await {
        Ok(Some(record)) => {
            let span = store.fault_span(&id).await.ok().flatten();
            let type_judgement = store.fault_type_judgement(&id).await.ok().flatten();
            Json(json!({
                "record": record,
                "result": null,
                "waves": record.wave_file_ids,
                "span": span,
                "type_judgement": type_judgement,
            }))
            .into_response()
        }
        Ok(None) => v2(StatusCode::NOT_FOUND, "not_found", "故障记录不存在"),
        Err(error) => store_response(error, true),
    }
}

/// 把一次故障打成归档 ZIP：记录、测距结果、区间、类型判断与 COMTRADE 波形。
///
/// 波形渲染不了不猜，交给 manifest 的 skipped 交代；`wave_file_ids` 里查不到的波形同样记一笔。
async fn fault_package(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<DatabaseQuery>,
) -> Response {
    if let Err(response) = require_v2(&state, &headers, "faults.read").await {
        return response;
    }
    let store = match scoped_business(&state, &headers, query.database_id.as_deref()).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    // 取包逻辑与后台自动归档同源，统一走 fault_archive::load_package，避免两处口径漂移。
    let package = match fault_archive::load_package(&store, &id).await {
        Ok(Some(package)) => package,
        Ok(None) => return v2(StatusCode::NOT_FOUND, "not_found", "故障记录不存在"),
        Err(message) => return v2(StatusCode::INTERNAL_SERVER_ERROR, "package_failed", &message),
    };
    (
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/zip"),
            ),
            (
                header::CONTENT_DISPOSITION,
                HeaderValue::from_str(&format!(
                    "attachment; filename=\"{}\"",
                    package.file_name
                ))
                .unwrap_or_else(|_| HeaderValue::from_static("attachment")),
            ),
            (
                header::HeaderName::from_static("x-package-digest"),
                HeaderValue::from_str(&package.digest)
                    .unwrap_or_else(|_| HeaderValue::from_static("")),
            ),
            (
                header::HeaderName::from_static("x-package-entries"),
                HeaderValue::from_str(&package.entry_count.to_string())
                    .unwrap_or_else(|_| HeaderValue::from_static("0")),
            ),
        ],
        package.bytes,
    )
        .into_response()
}

async fn fault_archive_status(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    let store = match scoped_business(&state, &headers, None).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    if let Err(response) = require_v2(&state, &headers, "faults.read").await {
        return response;
    }
    match store.get_fault(&id).await {
        Ok(Some(_)) => {}
        Ok(None) => return v2(StatusCode::NOT_FOUND, "not_found", "故障记录不存在"),
        Err(error) => return store_response(error, true),
    }
    let jobs = match store
        .list_jobs_of_kind(fault_archive::ARCHIVE_JOB_KIND, 5000)
        .await
    {
        Ok(jobs) => jobs,
        Err(error) => return store_response(error, true),
    };
    // 同一条故障只保留一个归档任务：取最近一次（列表按 created_at 升序，反向找）。
    let mut found: Option<String> = None;
    for (job_id, _, request) in &jobs {
        let record_id = serde_json::from_str::<serde_json::Value>(request)
            .ok()
            .and_then(|value| value.get("record_id").and_then(|item| item.as_str()).map(str::to_string));
        if record_id.as_deref() == Some(id.as_str()) {
            found = Some(job_id.clone());
        }
    }
    let Some(job_id) = found else {
        return Json(json!({
            "record_id": id,
            "status": "none",
            "file_name": serde_json::Value::Null,
            "bytes": serde_json::Value::Null,
            "digest": serde_json::Value::Null,
            "entries": serde_json::Value::Null,
            "finished_at": serde_json::Value::Null,
            "reason": serde_json::Value::Null,
            "caliber": fault_archive::ARCHIVE_CALIBER,
        }))
        .into_response();
    };
    let database_id = match database_context::business_database_id(&state, &headers, None, None, None).await {
        Ok(database_id) => database_id,
        Err(response) => return response,
    };
    let job = match store.get_job(&job_id).await {
        Ok(Some(job)) => job,
        Ok(None) => return v2(StatusCode::NOT_FOUND, "not_found", "归档任务不存在"),
        Err(error) => return store_response(error, true),
    };
    let verified = fault_archive::verify_saved_archive(&database_id, &job["result"]).await;
    let status_name = if job["status"] == "succeeded" && verified.is_err() {
        verified.err().unwrap_or("archive_stale")
    } else {
        job["status"].as_str().unwrap_or("unknown")
    };
    Json(json!({
        "record_id": id,
        "database_id": database_id,
        "job_id": job_id,
        "status": status_name,
        "file_name": job["result"]["file_name"],
        "bytes": job["result"]["bytes"],
        "digest": job["result"]["digest"],
        "entries": job["result"]["entries"],
        "finished_at": job["finished_at"],
        "reason": job["reason"],
        "caliber": fault_archive::ARCHIVE_CALIBER,
    }))
    .into_response()
}

async fn fault_archive_trigger(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    let store = match scoped_business(&state, &headers, None).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    if let Err(response) = require_v2(&state, &headers, "faults.review").await {
        return response;
    }
    match store.get_fault(&id).await {
        Ok(Some(_)) => {}
        Ok(None) => return v2(StatusCode::NOT_FOUND, "not_found", "故障记录不存在"),
        Err(error) => return store_response(error, true),
    }
    let database_id = match database_context::business_database_id(&state, &headers, None, None, None).await {
        Ok(database_id) => database_id,
        Err(response) => return response,
    };
    let jobs = match store
        .list_jobs_of_kind(fault_archive::ARCHIVE_JOB_KIND, 5000)
        .await
    {
        Ok(jobs) => jobs,
        Err(error) => return store_response(error, true),
    };
    for (job_id, status, request) in &jobs {
        let record_id = serde_json::from_str::<serde_json::Value>(request)
            .ok()
            .and_then(|value| value.get("record_id").and_then(|item| item.as_str()).map(str::to_string));
        if record_id.as_deref() != Some(id.as_str()) {
            continue;
        }
        if status == "queued" || status == "running" {
            return (
                StatusCode::ACCEPTED,
                Json(json!({"record_id": id, "job_id": job_id, "status": status, "existing": true})),
            )
                .into_response();
        }
        if status == "succeeded" {
            let current = store.get_job(job_id).await.ok().flatten();
            let result = current.as_ref().and_then(|job| job.get("result"));
            if let Some(result) = result {
                if fault_archive::verify_saved_archive(&database_id, result).await.is_ok() {
                    return Json(json!({
                        "record_id": id,
                        "database_id": database_id,
                        "job_id": job_id,
                        "status": status,
                        "existing": true,
                        "caliber": fault_archive::ARCHIVE_CALIBER,
                    }))
                    .into_response();
                }
            }
        }
    }
    let request = json!({ "record_id": id, "database_id": database_id });
    let job_id = match store
        .create_job(fault_archive::ARCHIVE_JOB_KIND, &request, None, None, "queued")
        .await
    {
        Ok(job_id) => job_id,
        Err(error) => return store_response(error, true),
    };
    (
        StatusCode::ACCEPTED,
        Json(json!({
            "record_id": id,
            "job_id": job_id,
            "status": "queued",
            "existing": false,
            "caliber": fault_archive::ARCHIVE_CALIBER,
        })),
    )
        .into_response()
}

async fn fault_archive_download(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    let store = match scoped_business(&state, &headers, None).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    if let Err(response) = require_v2(&state, &headers, "faults.read").await {
        return response;
    }
    let jobs = match store
        .list_jobs_of_kind(fault_archive::ARCHIVE_JOB_KIND, 5000)
        .await
    {
        Ok(jobs) => jobs,
        Err(error) => return store_response(error, true),
    };
    let mut found: Option<String> = None;
    for (job_id, status, request) in &jobs {
        if status != "succeeded" {
            continue;
        }
        let record_id = serde_json::from_str::<serde_json::Value>(request)
            .ok()
            .and_then(|value| value.get("record_id").and_then(|item| item.as_str()).map(str::to_string));
        if record_id.as_deref() == Some(id.as_str()) {
            found = Some(job_id.clone());
        }
    }
    let Some(job_id) = found else {
        return v2(
            StatusCode::NOT_FOUND,
            "archive_missing",
            "这条故障还没有成功归档，请先触发归档",
        );
    };
    let job = match store.get_job(&job_id).await {
        Ok(Some(job)) => job,
        Ok(None) => return v2(StatusCode::NOT_FOUND, "not_found", "归档任务不存在"),
        Err(error) => return store_response(error, true),
    };
    let database_id = match database_context::business_database_id(&state, &headers, None, None, None).await {
        Ok(database_id) => database_id,
        Err(response) => return response,
    };
    if let Err(code) = fault_archive::verify_saved_archive(&database_id, &job["result"]).await {
        let message = match code {
            "archive_digest_mismatch" => "归档文件内容与记录摘要不一致，不能继续当作该地区的有效归档",
            "archive_region_mismatch" => "归档记录不属于当前地区",
            "archive_unreadable" => "归档文件无法读取",
            _ => "归档没有地区身份或仍使用旧的平铺路径，需要重新归档",
        };
        return v2(StatusCode::CONFLICT, code, message);
    }
    let path = job["result"]["path"].as_str().unwrap_or_default().to_string();
    let bytes = match tokio::fs::read(&path).await {
        Ok(bytes) => bytes,
        Err(error) => {
            return v2(
                StatusCode::INTERNAL_SERVER_ERROR,
                "archive_unreadable",
                &format!("读取归档包失败：{error}"),
            )
        }
    };
    let file_name = job["result"]["file_name"]
        .as_str()
        .unwrap_or("fault.zip")
        .to_string();
    let digest = job["result"]["digest"].as_str().unwrap_or_default().to_string();
    (
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/zip"),
            ),
            (
                header::CONTENT_DISPOSITION,
                HeaderValue::from_str(&format!("attachment; filename=\"{file_name}\""))
                    .unwrap_or_else(|_| HeaderValue::from_static("attachment")),
            ),
            (
                header::HeaderName::from_static("x-package-digest"),
                HeaderValue::from_str(&digest).unwrap_or_else(|_| HeaderValue::from_static("")),
            ),
        ],
        bytes,
    )
        .into_response()
}

async fn summary(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<DatabaseQuery>,
) -> Response {
    if let Err(response) = require_v1(&state, &headers, "faults.read").await {
        return response;
    }
    let store = match scoped_business(&state, &headers, query.database_id.as_deref()).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    // 统计失败必须报错，不能伪装成 0：查询失败=零记录会让现场误判“没有故障”。
    let faults = match store.count_faults().await {
        Ok(count) => count,
        Err(_) => return v1(StatusCode::SERVICE_UNAVAILABLE, "故障总数统计失败"),
    };
    let waves = match store.list_waves(0, 1).await {
        Ok(page) => page.total,
        Err(_) => return v1(StatusCode::SERVICE_UNAVAILABLE, "波形总数统计失败"),
    };
    Json(json!({
        "fault_records": faults,
        "waves": waves,
        "schema_revision": SCHEMA_REVISION,
        "sources": ["fault_records", "waves"],
    }))
    .into_response()
}

#[derive(Deserialize)]
struct AlarmBody {
    title: String,
}

async fn create_alarm(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<AlarmBody>,
) -> Response {
    if let Err(response) = require_v1(&state, &headers, "alarms.write").await {
        return response;
    }
    let store = match scoped_business(&state, &headers, None).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    match store.insert_alarm(&body.title).await {
        Ok(id) => (
            StatusCode::CREATED,
            Json(json!({"id": id, "status": "active"})),
        )
            .into_response(),
        Err(error) => store_response(error, false),
    }
}

async fn list_alarms(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(response) = require_v1(&state, &headers, "alarms.read").await {
        return response;
    }
    let store = match scoped_business(&state, &headers, None).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    match store.list_alarms().await {
        Ok(records) => Json(json!({"records": records, "total": records.len(), "offset": 0, "limit": records.len()})).into_response(),
        Err(error) => store_response(error, false),
    }
}

async fn transition_alarm(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, transition)): Path<(i64, String)>,
) -> Response {
    let principal = match require_v1(&state, &headers, "alarms.write").await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let store = match scoped_business(&state, &headers, None).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    match store.transition_alarm(id, &transition, &principal).await
    {
        Ok(status) => Json(json!({"id": id, "status": status})).into_response(),
        Err(error) => store_response(error, false),
    }
}

/// docx §4.4 三级分级告警：创建告警记录（一级紧急/二级预警/三级提示）。
#[derive(Deserialize)]
struct AlarmCreateBody {
    level: String,
    #[serde(default)]
    category: String,
    title: String,
    #[serde(default)]
    content: String,
    line_id: Option<String>,
    line_name: Option<String>,
    device_id: Option<String>,
    #[serde(default)]
    source: Option<String>,
    occurred_at: Option<String>,
    dedup_key: Option<String>,
    /// 上报的数值（电流/温度/偏移量等），只有配置了阈值的分类才用它做判定。
    metric_value: Option<f64>,
    #[serde(default)]
    database_id: Option<String>,
}

#[derive(Deserialize, Default)]
struct AlarmParams {
    level: Option<String>,
    status: Option<String>,
    category: Option<String>,
    line_id: Option<String>,
    device_id: Option<String>,
    start_at: Option<String>,
    end_at: Option<String>,
    #[serde(default)]
    active: bool,
    #[serde(default)]
    hide_silenced: bool,
    sort: Option<String>,
    offset: Option<i64>,
    limit: Option<i64>,
    database_id: Option<String>,
}

#[derive(Deserialize, Default)]
struct AlarmActionBody {
    #[serde(default)]
    note: String,
    #[serde(default = "default_silence_minutes")]
    minutes: i64,
}

fn default_silence_minutes() -> i64 {
    30
}

fn alarm_query_from_params(params: AlarmParams) -> Result<persistence::AlarmQuery, Response> {
    let normalize = |label: &str, value: Option<String>| -> Result<Option<String>, Response> {
        match value.as_deref().map(str::trim).filter(|text| !text.is_empty()) {
            None => Ok(None),
            Some(text) => normalize_filter_time(text).map(Some).ok_or_else(|| {
                v2(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "invalid_time_format",
                    &format!("{label} 不是合法的 UTC 时间"),
                )
            }),
        }
    };
    let start_at = normalize("start_at", params.start_at)?;
    let end_at = normalize("end_at", params.end_at)?;
    if let (Some(start), Some(end)) = (start_at.as_deref(), end_at.as_deref()) {
        if start > end {
            return Err(v2(
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_time_range",
                "start_at 不能晚于 end_at",
            ));
        }
    }
    let ascending = match params.sort.as_deref() {
        None | Some("occurred_at_desc") => false,
        Some("occurred_at_asc") => true,
        Some(other) => {
            return Err(v2(
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_sort",
                &format!("sort 只支持 occurred_at_desc/occurred_at_asc，收到 {other}"),
            ))
        }
    };
    Ok(persistence::AlarmQuery {
        level: params.level.map(|value| value.trim().to_string()).filter(|value| !value.is_empty()),
        status: params.status.map(|value| value.trim().to_string()).filter(|value| !value.is_empty()),
        category: params.category.map(|value| value.trim().to_string()).filter(|value| !value.is_empty()),
        line_id: params.line_id.map(|value| value.trim().to_string()).filter(|value| !value.is_empty()),
        device_id: params.device_id.map(|value| value.trim().to_string()).filter(|value| !value.is_empty()),
        start_at,
        end_at,
        active_only: params.active,
        hide_silenced: params.hide_silenced,
        ascending,
        offset: params.offset.unwrap_or(0).max(0),
        limit: params.limit.unwrap_or(50).clamp(1, 200),
    })
}

async fn list_alarm_center(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<AlarmParams>,
) -> Response {
    if let Err(response) = require_v2(&state, &headers, "alarms.read").await {
        return response;
    }
    let database_id = params.database_id.clone();
    let query = match alarm_query_from_params(params) {
        Ok(query) => query,
        Err(response) => return response,
    };
    let store = match scoped_business(&state, &headers, database_id.as_deref()).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    match store.list_alarm_records(&query).await {
        Ok(page) => Json(json!({
            "records": page.records,
            "total": page.total,
            "offset": page.offset,
            "limit": page.limit,
        }))
        .into_response(),
        Err(error) => store_response(error, true),
    }
}

async fn alarm_center_stats(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<DatabaseQuery>,
) -> Response {
    if let Err(response) = require_v2(&state, &headers, "alarms.read").await {
        return response;
    }
    let store = match scoped_business(&state, &headers, query.database_id.as_deref()).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    match store.alarm_stats().await {
        Ok(stats) => Json(stats).into_response(),
        Err(error) => store_response(error, true),
    }
}

async fn get_alarm_center(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Query(query): Query<DatabaseQuery>,
) -> Response {
    if let Err(response) = require_v2(&state, &headers, "alarms.read").await {
        return response;
    }
    let store = match scoped_business(&state, &headers, query.database_id.as_deref()).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    match store.get_alarm_record(id).await {
        Ok(Some(record)) => Json(record).into_response(),
        Ok(None) => v2(StatusCode::NOT_FOUND, "not_found", "告警不存在"),
        Err(error) => store_response(error, true),
    }
}

async fn create_alarm_center(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<DatabaseQuery>,
    Json(body): Json<AlarmCreateBody>,
) -> Response {
    let principal = match require_v2(&state, &headers, "alarms.write").await {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    let store = match scoped_business_parts(
        &state,
        &headers,
        query.database_id.as_deref(),
        body.database_id.as_deref(),
        None,
    )
    .await
    {
        Ok(store) => store,
        Err(response) => return response,
    };
    let level = body.level.trim().to_lowercase();
    if !domain::ALARM_LEVELS.contains(&level.as_str()) {
        return v2(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_level",
            "level 只支持 critical（一级紧急）、warning（二级预警）、info（三级提示）",
        );
    }
    if body.title.trim().is_empty() {
        return v2(StatusCode::UNPROCESSABLE_ENTITY, "invalid_request", "title 不能为空");
    }
    let occurred_at = match body.occurred_at.as_deref().map(str::trim).filter(|text| !text.is_empty()) {
        None => chrono::Utc::now().to_rfc3339(),
        Some(text) => match normalize_filter_time(text) {
            Some(normalized) => normalized,
            None => {
                return v2(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "invalid_time_format",
                    "occurred_at 不是合法的 UTC 时间",
                )
            }
        },
    };
    let input = persistence::AlarmInput {
        occurred_at,
        level,
        category: body.category.trim().to_string(),
        title: body.title.trim().to_string(),
        content: body.content.trim().to_string(),
        line_id: body.line_id.filter(|value| !value.trim().is_empty()),
        line_name: body.line_name.filter(|value| !value.trim().is_empty()),
        device_id: body.device_id.filter(|value| !value.trim().is_empty()),
        source: body
            .source
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "manual".into()),
        dedup_key: body.dedup_key.filter(|value| !value.trim().is_empty()),
    };
    match store.admit_alarm_record(&input, body.metric_value).await
    {
        Ok(admission) => {
            let created = admission.id.is_some();
            // docx §4.5：数据修改类审计留痕（谁在什么时候产生了哪条告警）。
            let _ = state
                .store
                .append_audit(
                    &principal.subject,
                    &principal.subject,
                    "alarm.create",
                    "alarm",
                    &admission
                        .id
                        .map(|id| id.to_string())
                        .unwrap_or_else(|| "-".into()),
                    "success",
                    &format!(
                        "创建 {} 级告警（上报 {}）：{}；策略判定 {}",
                        admission.level,
                        admission.requested_level,
                        input.title,
                        admission.outcome
                    ),
                )
                .await;
            let payload = json!({
                "id": admission.id,
                "deduplicated": admission.deduplicated,
                "revision": admission.revision,
                "level": admission.level,
                "requested_level": admission.requested_level,
                "status": match admission.outcome.as_str() {
                    "created" | "deduplicated" => "active",
                    "silenced" => "active",
                    "delayed" => "pending",
                    _ => "skipped",
                },
                "policy": {
                    "applied": admission.policy_applied,
                    "category": admission.category,
                    "outcome": admission.outcome,
                    "code": admission.code,
                    "message": admission.message,
                    "level_overridden": admission.level_overridden,
                    "fires_in_seconds": admission.fires_in_seconds,
                    "confirmed_after_seconds": admission.confirmed_after_seconds,
                },
            });
            if created {
                (StatusCode::CREATED, Json(payload)).into_response()
            } else {
                // 延时未到 / 阈值未过：请求被策略收下但不是一条告警，用 202 表达。
                (StatusCode::ACCEPTED, Json(payload)).into_response()
            }
        }
        Err(error) => store_response(error, true),
    }
}

/// 告警策略台账：GET /api/v2/alarms/policies（docx 段 62）。
async fn list_alarm_policies(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<DatabaseQuery>,
) -> Response {
    if let Err(response) = require_v2(&state, &headers, "alarms.read").await {
        return response;
    }
    let store = match scoped_business(&state, &headers, query.database_id.as_deref()).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    match store.list_alarm_policies().await {
        Ok(policies) => Json(alarm_policy::policy_list_json(&policies)).into_response(),
        Err(error) => store_response(error, true),
    }
}

/// 告警策略写入：PUT /api/v2/alarms/policies/:category（同分类重复写入即更新）。
async fn upsert_alarm_policy(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(category): Path<String>,
    Query(query): Query<DatabaseQuery>,
    Json(body): Json<alarm_policy::AlarmPolicyBody>,
) -> Response {
    let principal = match require_v2(&state, &headers, "alarms.write").await {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    let store = match scoped_business(&state, &headers, query.database_id.as_deref()).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    let input = match alarm_policy::normalize_policy_body(&category, &body, &principal.subject) {
        Ok(input) => input,
        Err(error) => return alarm_policy::invalid_policy_response(error),
    };
    match store.upsert_alarm_policy(&input).await {
        Ok(policy) => {
            let _ = state
                .store
                .append_audit(
                    &principal.subject,
                    &principal.subject,
                    "alarm.policy.update",
                    "alarm_policy",
                    &policy.category,
                    "success",
                    &format!(
                        "写入告警策略：等级={} 阈值={:?} 延时={}s 屏蔽={}s 启用={} 版本={}",
                        policy.level.as_deref().unwrap_or("沿用上报"),
                        policy.threshold_value,
                        policy.delay_seconds,
                        policy.silence_seconds,
                        policy.enabled,
                        policy.revision
                    ),
                )
                .await;
            Json(json!({
                "policy": alarm_policy::policy_json(&policy),
                "caliber": alarm_policy::ALARM_POLICY_CALIBER,
            }))
            .into_response()
        }
        Err(error) => store_response(error, true),
    }
}

/// 删除（复位）告警策略：DELETE /api/v2/alarms/policies/:category。
async fn delete_alarm_policy(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(category): Path<String>,
    Query(query): Query<DatabaseQuery>,
) -> Response {
    let principal = match require_v2(&state, &headers, "alarms.write").await {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    let store = match scoped_business(&state, &headers, query.database_id.as_deref()).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    match store.delete_alarm_policy(category.trim()).await {
        Ok(true) => {
            let _ = state
                .store
                .append_audit(
                    &principal.subject,
                    &principal.subject,
                    "alarm.policy.delete",
                    "alarm_policy",
                    category.trim(),
                    "success",
                    &format!("删除告警策略：{}（该分类恢复为按上报内容原样入库）", category.trim()),
                )
                .await;
            Json(json!({
                "deleted": true,
                "category": category.trim(),
                "caliber": alarm_policy::ALARM_POLICY_CALIBER,
            }))
            .into_response()
        }
        Ok(false) => v2(
            StatusCode::NOT_FOUND,
            "not_found",
            &format!("分类 {} 没有配置告警策略", category.trim()),
        ),
        Err(error) => store_response(error, true),
    }
}

/// 告警处置动作：acknowledge / resolve / suppress / reopen / recover。
async fn alarm_action(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, action)): Path<(i64, String)>,
    Query(query): Query<DatabaseQuery>,
    body: Option<Json<AlarmActionBody>>,
) -> Response {
    let principal = match require_v2(&state, &headers, "alarms.write").await {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    let store = match scoped_business(&state, &headers, query.database_id.as_deref()).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    let body = body.map(|Json(body)| body).unwrap_or_default();
    match action.as_str() {
        "acknowledge" | "resolve" | "suppress" | "reopen" | "recover" => {}
        other => {
            return v2(
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_request",
                &format!("不支持的告警动作 {other}"),
            )
        }
    }
    match store
        .change_alarm(id, &action, &principal.subject, &body.note, body.minutes)
        .await
    {
        Ok(record) => Json(record).into_response(),
        Err(error) => store_response(error, true),
    }
}

#[derive(Deserialize, Default)]
struct AuditParams {
    subject: Option<String>,
    action: Option<String>,
    resource_type: Option<String>,
    resource_id: Option<String>,
    outcome: Option<String>,
    start_at: Option<String>,
    end_at: Option<String>,
    sort: Option<String>,
    offset: Option<i64>,
    limit: Option<i64>,
    format: Option<String>,
}

/// 审计查询参数校验：时间必须能归一化成 UTC，排序只允许两个白名单值。
fn audit_query_from_params(params: AuditParams) -> Result<persistence::AuditQuery, Response> {
    let normalize = |label: &str, value: Option<String>| -> Result<Option<String>, Response> {
        match value.as_deref().map(str::trim).filter(|text| !text.is_empty()) {
            None => Ok(None),
            Some(text) => normalize_filter_time(text).map(Some).ok_or_else(|| {
                v2(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "invalid_time_format",
                    &format!("{label} 不是合法的 UTC 时间"),
                )
            }),
        }
    };
    let start_at = normalize("start_at", params.start_at)?;
    let end_at = normalize("end_at", params.end_at)?;
    if let (Some(start), Some(end)) = (start_at.as_deref(), end_at.as_deref()) {
        if start > end {
            return Err(v2(
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_time_range",
                "start_at 不能晚于 end_at",
            ));
        }
    }
    let ascending = match params.sort.as_deref() {
        None | Some("occurred_at_desc") => false,
        Some("occurred_at_asc") => true,
        Some(other) => {
            return Err(v2(
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_sort",
                &format!("sort 只支持 occurred_at_desc/occurred_at_asc，收到 {other}"),
            ))
        }
    };
    let clean = |value: Option<String>| -> Option<String> {
        value
            .map(|text| text.trim().to_string())
            .filter(|text| !text.is_empty())
    };
    Ok(persistence::AuditQuery {
        subject: clean(params.subject),
        action: clean(params.action),
        resource_type: clean(params.resource_type),
        resource_id: clean(params.resource_id),
        outcome: clean(params.outcome),
        start_at,
        end_at,
        ascending,
        offset: params.offset.unwrap_or(0).max(0),
        limit: params.limit.unwrap_or(50).clamp(1, 200),
    })
}

#[derive(Debug, Deserialize)]
struct ArchiveAuditBody {
    before_at: String,
}

/// `GET /api/v2/audit-logs/integrity`：校验日志固化链。
async fn audit_integrity_center(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(response) = require_v2(&state, &headers, "audit.read").await {
        return response;
    }
    match state.store.verify_audit_chain().await {
        Ok(mut report) => {
            // 挂上自动巡检状态，页面不用再单独请求一次。
            if let Some(object) = report.as_object_mut() {
                object.insert("watchdog".into(), audit_watchdog::status_json());
            }
            Json(report).into_response()
        }
        Err(error) => store_response(error, true),
    }
}

/// `POST /api/v2/audit-logs/integrity/check`：立即巡检固化链，异常时生成预警告警。
async fn audit_integrity_check_center(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(response) = require_v2(&state, &headers, "admin.backups.write").await {
        return response;
    }
    Json(audit_watchdog::check_once(&state.store).await).into_response()
}

/// `POST /api/v2/audit-logs/archive`：归档（硬化留存）截止时间之前的日志。
async fn archive_audit_center(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<ArchiveAuditBody>,
) -> Response {
    let principal = match require_v2(&state, &headers, "admin.backups.write").await {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    // before_at 必须是合法时间；缺省或格式错误一律 422，避免误归档全部日志。
    let before_at = match normalize_filter_time(&body.before_at) {
        Some(value) => value,
        None => {
            return v2(
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_time_format",
                "before_at 必须是 YYYY-MM-DD 或 YYYY-MM-DDTHH:MM[:SS] 格式",
            )
        }
    };
    match state
        .store
        .archive_audit_logs(&before_at, &principal.subject)
        .await
    {
        Ok(result) => {
            let archived = result["archived"].as_i64().unwrap_or(0);
            if archived > 0 {
                let _ = state
                    .store
                    .append_audit(
                        &principal.subject,
                        &principal.subject,
                        "audit.archive",
                        "audit",
                        result["archive_id"].as_str().unwrap_or_default(),
                        "success",
                        &format!("归档 {archived} 条日志（截止 {before_at}）"),
                    )
                    .await;
            }
            Json(result).into_response()
        }
        Err(error) => store_response(error, true),
    }
}

/// `GET /api/v2/audit-logs/archives`：归档列表。
async fn list_audit_archives_center(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    if let Err(response) = require_v2(&state, &headers, "audit.read").await {
        return response;
    }
    match state.store.list_audit_archives().await {
        Ok(archives) => Json(json!({
            "archives": archives,
            "total": archives.len(),
            "caliber": "归档保存整段日志与固化链校验和，可按归档导出 CSV 长期留存。",
        }))
        .into_response(),
        Err(error) => store_response(error, true),
    }
}

/// `GET /api/v2/audit-logs/archives/{archive_id}/export`：导出归档日志 CSV。
async fn export_archive_center(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(archive_id): Path<String>,
) -> Response {
    if let Err(response) = require_v2(&state, &headers, "audit.read").await {
        return response;
    }
    let rows = match state.store.archive_audit_rows(&archive_id).await {
        Ok(rows) => rows,
        Err(error) => return store_response(error, true),
    };
    if rows.is_empty() {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "code": "archive_not_found", "message": "归档不存在或没有日志" })),
        )
            .into_response();
    }
    let mut csv = String::from("\u{feff}");
    csv.push_str("序号,发生时间,操作人,显示名,动作,资源类型,资源ID,结果,详情,前序哈希,本条哈希\n");
    for row in &rows {
        let cells = [
            csv_cell(row.get("id")),
            csv_cell(row.get("occurred_at")),
            csv_cell(row.get("subject")),
            csv_cell(row.get("display_actor")),
            csv_cell(row.get("action")),
            csv_cell(row.get("resource_type")),
            csv_cell(row.get("resource_id")),
            csv_cell(row.get("outcome")),
            csv_cell(row.get("detail")),
            csv_cell(row.get("prev_hash")),
            csv_cell(row.get("entry_hash")),
        ];
        csv.push_str(&cells.join(","));
        csv.push('\n');
    }
    (
        StatusCode::OK,
        [
            ("content-type", "text/csv; charset=utf-8"),
            (
                "content-disposition",
                "attachment; filename=\"audit-archive.csv\"",
            ),
        ],
        csv,
    )
        .into_response()
}

async fn list_audit_center(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<AuditParams>,
) -> Response {
    if let Err(response) = require_v2(&state, &headers, "audit.read").await {
        return response;
    }
    let query = match audit_query_from_params(params) {
        Ok(query) => query,
        Err(response) => return response,
    };
    match state.store.list_audit_filtered(&query).await {
        Ok(page) => Json(json!({
            "records": page.records,
            "total": page.total,
            "offset": page.offset,
            "limit": page.limit,
        }))
        .into_response(),
        Err(error) => store_response(error, true),
    }
}

async fn audit_center_stats(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(response) = require_v2(&state, &headers, "audit.read").await {
        return response;
    }
    match state.store.audit_stats().await {
        Ok(stats) => Json(stats).into_response(),
        Err(error) => store_response(error, true),
    }
}

/// CSV 单元格：统一加双引号并转义内部引号，空值留空。
fn csv_cell(value: Option<&Value>) -> String {
    let text = match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
    };
    format!("\"{}\"", text.replace('"', "\"\""))
}

async fn export_audit_logs(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<AuditParams>,
) -> Response {
    if let Err(response) = require_v2(&state, &headers, "audit.read").await {
        return response;
    }
    if let Some(format) = params.format.as_deref().map(str::trim).filter(|text| !text.is_empty()) {
        if !format.eq_ignore_ascii_case("csv") {
            return v2(
                StatusCode::UNPROCESSABLE_ENTITY,
                "unsupported_format",
                &format!("format 暂只支持 csv，收到 {format}"),
            );
        }
    }
    let mut query = match audit_query_from_params(params) {
        Ok(query) => query,
        Err(response) => return response,
    };
    // 导出上限 10000 条，避免一次拉空审计库；超限由调用方缩小时间窗。
    query.limit = 10_000;
    let records = match state.store.audit_export(&query).await {
        Ok(records) => records,
        Err(error) => return store_response(error, true),
    };
    // docx 段 101：导出同样带上「操作 IP」，便于把日志交给第三方取证时不用回查页面。
    let mut body =
        String::from("\u{feff}序号,发生时间,操作人,显示名,动作,资源类型,资源ID,结果,详情,操作IP\n");
    for (index, record) in records.iter().enumerate() {
        body.push_str(&(index + 1).to_string());
        body.push(',');
        body.push_str(&csv_cell(record.get("occurred_at")));
        body.push(',');
        body.push_str(&csv_cell(record.get("subject")));
        body.push(',');
        body.push_str(&csv_cell(record.get("display_actor")));
        body.push(',');
        body.push_str(&csv_cell(record.get("action")));
        body.push(',');
        body.push_str(&csv_cell(record.get("resource_type")));
        body.push(',');
        body.push_str(&csv_cell(record.get("resource_id")));
        body.push(',');
        body.push_str(&csv_cell(record.get("outcome")));
        body.push(',');
        body.push_str(&csv_cell(record.get("detail")));
        body.push(',');
        body.push_str(&csv_cell(record.get("client_ip")));
        body.push('\n');
    }
    (
        [
            (axum::http::header::CONTENT_TYPE, "text/csv; charset=utf-8"),
            (
                axum::http::header::CONTENT_DISPOSITION,
                "attachment; filename=\"audit-logs.csv\"",
            ),
        ],
        body,
    )
        .into_response()
}

#[derive(Deserialize, Default)]
struct ReportParams {
    start_at: Option<String>,
    end_at: Option<String>,
    /// 导出类型：faults / alarms / devices / overview。
    #[serde(rename = "type")]
    kind: Option<String>,
    format: Option<String>,
    database_id: Option<String>,
}

/// 报表时间窗校验：时间必须能归一化成 UTC，起止顺序需合法。
fn report_window_from_params(params: &ReportParams) -> Result<persistence::ReportWindow, Response> {
    let normalize = |label: &str, value: Option<&String>| -> Result<Option<String>, Response> {
        match value.map(|text| text.trim()).filter(|text| !text.is_empty()) {
            None => Ok(None),
            Some(text) => normalize_filter_time(text).map(Some).ok_or_else(|| {
                v2(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "invalid_time_format",
                    &format!("{label} 不是合法的 UTC 时间"),
                )
            }),
        }
    };
    let start_at = normalize("start_at", params.start_at.as_ref())?;
    let end_at = normalize("end_at", params.end_at.as_ref())?;
    if let (Some(start), Some(end)) = (start_at.as_deref(), end_at.as_deref()) {
        if start > end {
            return Err(v2(
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_time_range",
                "start_at 不能晚于 end_at",
            ));
        }
    }
    Ok(persistence::ReportWindow { start_at, end_at })
}

async fn report_overview_center(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<ReportParams>,
) -> Response {
    if let Err(response) = require_v2(&state, &headers, "reports.create").await {
        return response;
    }
    let store = match scoped_business(&state, &headers, params.database_id.as_deref()).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    let window = match report_window_from_params(&params) {
        Ok(window) => window,
        Err(response) => return response,
    };
    match store.report_overview(&window).await {
        Ok(report) => Json(report).into_response(),
        Err(error) => store_response(error, true),
    }
}

async fn report_fault_center(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<ReportParams>,
) -> Response {
    if let Err(response) = require_v2(&state, &headers, "reports.create").await {
        return response;
    }
    let store = match scoped_business(&state, &headers, params.database_id.as_deref()).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    let window = match report_window_from_params(&params) {
        Ok(window) => window,
        Err(response) => return response,
    };
    match store.report_fault_stats(&window).await {
        Ok(report) => Json(report).into_response(),
        Err(error) => store_response(error, true),
    }
}

async fn report_alarm_center(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<ReportParams>,
) -> Response {
    if let Err(response) = require_v2(&state, &headers, "reports.create").await {
        return response;
    }
    let store = match scoped_business(&state, &headers, params.database_id.as_deref()).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    let window = match report_window_from_params(&params) {
        Ok(window) => window,
        Err(response) => return response,
    };
    match store.report_alarm_stats(&window).await {
        Ok(report) => Json(report).into_response(),
        Err(error) => store_response(error, true),
    }
}

async fn report_device_center(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<ReportParams>,
) -> Response {
    if let Err(response) = require_v2(&state, &headers, "reports.create").await {
        return response;
    }
    let store = match scoped_business(&state, &headers, params.database_id.as_deref()).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    let window = match report_window_from_params(&params) {
        Ok(window) => window,
        Err(response) => return response,
    };
    match store.report_device_stats(&window).await {
        Ok(report) => Json(report).into_response(),
        Err(error) => store_response(error, true),
    }
}

/// 通讯状态报表（docx §4.1）：上传频率、报文完整性与终端离线次数。
async fn report_comm_center(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<ReportParams>,
) -> Response {
    if let Err(response) = require_v2(&state, &headers, "reports.create").await {
        return response;
    }
    let store = match scoped_business(&state, &headers, params.database_id.as_deref()).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    let window = match report_window_from_params(&params) {
        Ok(window) => window,
        Err(response) => return response,
    };
    match store.report_communication_stats(&window).await {
        Ok(report) => Json(report).into_response(),
        Err(error) => store_response(error, true),
    }
}

/// 报表导出：按 type 输出对应报表的 CSV（UTF-8 BOM + 中文表头）。
async fn export_report(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<ReportParams>,
) -> Response {
    if let Err(response) = require_v2(&state, &headers, "reports.create").await {
        return response;
    }
    let store = match scoped_business(&state, &headers, params.database_id.as_deref()).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    let format = params
        .format
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .unwrap_or("csv")
        .to_ascii_lowercase();
    if format != "csv" && format != "docx" && format != "pdf" {
        return v2(
            StatusCode::UNPROCESSABLE_ENTITY,
            "unsupported_format",
            &format!("format 只支持 csv / docx / pdf，收到 {format}"),
        );
    }
    let kind = params
        .kind
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .unwrap_or(if format == "csv" { "overview" } else { "all" });
    if kind == "all" && format == "csv" {
        return v2(
            StatusCode::UNPROCESSABLE_ENTITY,
            "unsupported_type",
            "type=all 只用于 docx / pdf 合并报表；CSV 请指定 overview/faults/alarms/devices/communication",
        );
    }
    let window = match report_window_from_params(&params) {
        Ok(window) => window,
        Err(response) => return response,
    };
    if format == "docx" {
        return match render_report_docx(&state, &window, kind).await {
            Ok(bytes) => (
                [
                    (
                        axum::http::header::CONTENT_TYPE,
                        "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
                            .to_string(),
                    ),
                    (
                        axum::http::header::CONTENT_DISPOSITION,
                        format!("attachment; filename=\"report-{kind}.docx\""),
                    ),
                ],
                bytes,
            )
                .into_response(),
            Err(response) => response,
        };
    }
    if format == "pdf" {
        return match render_report_pdf(&state, &window, kind).await {
            Ok(bytes) => {
                let available = report_pdf::PdfFont::availability();
                let source = available
                    .path
                    .unwrap_or_else(|| "本机操作系统字体".to_string());
                (
                    [
                        (
                            axum::http::header::CONTENT_TYPE,
                            "application/pdf".to_string(),
                        ),
                        (
                            axum::http::header::CONTENT_DISPOSITION,
                            format!("attachment; filename=\"report-{kind}.pdf\""),
                        ),
                        (
                            axum::http::header::HeaderName::from_static("x-report-font"),
                            source,
                        ),
                    ],
                    bytes,
                )
                    .into_response()
            }
            Err(response) => response,
        };
    }

    let body = match kind {
        "faults" => {
            let report = match store.report_fault_stats(&window).await {
                Ok(report) => report,
                Err(error) => return store_response(error, true),
            };
            let mut body =
                String::from("\u{feff}线路ID,线路名称,故障次数,最近发生时间,平均置信度\n");
            if let Some(rows) = report.get("by_line").and_then(Value::as_array) {
                for row in rows {
                    body.push_str(&csv_cell(row.get("line_id")));
                    body.push(',');
                    body.push_str(&csv_cell(row.get("line_name")));
                    body.push(',');
                    body.push_str(&csv_cell(row.get("count")));
                    body.push(',');
                    body.push_str(&csv_cell(row.get("last_occurred_at")));
                    body.push(',');
                    body.push_str(&csv_cell(row.get("avg_confidence")));
                    body.push('\n');
                }
            }
            body
        }
        "alarms" => {
            let report = match store.report_alarm_stats(&window).await {
                Ok(report) => report,
                Err(error) => return store_response(error, true),
            };
            let mut body = String::from("\u{feff}线路ID,线路名称,告警次数\n");
            if let Some(rows) = report.get("by_line").and_then(Value::as_array) {
                for row in rows {
                    body.push_str(&csv_cell(row.get("line_id")));
                    body.push(',');
                    body.push_str(&csv_cell(row.get("line_name")));
                    body.push(',');
                    body.push_str(&csv_cell(row.get("count")));
                    body.push('\n');
                }
            }
            body
        }
        "devices" => {
            let report = match store.report_device_stats(&window).await {
                Ok(report) => report,
                Err(error) => return store_response(error, true),
            };
            let mut body = String::from("\u{feff}装置ID,波形数,最近上送时间\n");
            if let Some(rows) = report.get("devices").and_then(Value::as_array) {
                for row in rows {
                    body.push_str(&csv_cell(row.get("device_id")));
                    body.push(',');
                    body.push_str(&csv_cell(row.get("waves")));
                    body.push(',');
                    body.push_str(&csv_cell(row.get("last_received_at")));
                    body.push('\n');
                }
            }
            body
        }
        "communication" => {
            let report = match store.report_communication_stats(&window).await {
                Ok(report) => report,
                Err(error) => return store_response(error, true),
            };
            let mut body = String::from(
                "\u{feff}装置ID,波形数,首次上送时间,最近上送时间,平均上送间隔秒\n",
            );
            if let Some(rows) = report.get("devices").and_then(Value::as_array) {
                for row in rows {
                    body.push_str(&csv_cell(row.get("device_id")));
                    body.push(',');
                    body.push_str(&csv_cell(row.get("waves")));
                    body.push(',');
                    body.push_str(&csv_cell(row.get("first_received_at")));
                    body.push(',');
                    body.push_str(&csv_cell(row.get("last_received_at")));
                    body.push(',');
                    body.push_str(&csv_cell(row.get("avg_interval_seconds")));
                    body.push('\n');
                }
            }
            body
        }
        "overview" => {
            let report = match store.report_overview(&window).await {
                Ok(report) => report,
                Err(error) => return store_response(error, true),
            };
            let mut body = String::from("\u{feff}指标,数值\n");
            let rows = [
                ("故障总数", report["faults"]["total"].clone()),
                ("待复核故障", report["faults"]["pending"].clone()),
                ("告警总数", report["alarms"]["total"].clone()),
                ("一级紧急告警", report["alarms"]["critical"].clone()),
                ("未结案告警", report["alarms"]["open"].clone()),
                ("已恢复告警", report["alarms"]["recovered"].clone()),
                ("登记装置数", report["devices"]["registered"].clone()),
                ("活跃装置数", report["devices"]["active"].clone()),
                ("入库波形数", report["waves"]["total"].clone()),
            ];
            for (label, value) in rows {
                body.push_str(&csv_cell(Some(&Value::String(label.to_string()))));
                body.push(',');
                body.push_str(&csv_cell(Some(&value)));
                body.push('\n');
            }
            body
        }
        other => {
            return v2(
                StatusCode::UNPROCESSABLE_ENTITY,
                "unsupported_type",
                &format!("type 只支持 faults/alarms/devices/communication/overview，收到 {other}"),
            )
        }
    };
    (
        [
            (axum::http::header::CONTENT_TYPE, "text/csv; charset=utf-8"),
            (
                axum::http::header::CONTENT_DISPOSITION,
                "attachment; filename=\"report.csv\"",
            ),
        ],
        body,
    )
        .into_response()
}


/// 报表单元格文本：`null` / 缺失统一显示破折号，避免把「没数据」写成 0。
fn docx_cell(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => "—".to_string(),
        Some(Value::String(text)) if text.is_empty() => "—".to_string(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Number(number)) => number.to_string(),
        Some(Value::Bool(flag)) => flag.to_string(),
        Some(other) => other.to_string(),
    }
}

fn docx_column(title: &'static str, weight: u16) -> report_docx::DocxColumn {
    report_docx::DocxColumn { title, weight }
}

fn docx_rows(report: &Value, field: &str, keys: &[&str]) -> Vec<Vec<String>> {
    report
        .get(field)
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .take(50)
                .map(|row| keys.iter().map(|key| docx_cell(row.get(*key))).collect())
                .collect()
        })
        .unwrap_or_default()
}

/// 报表 Word 渲染：把服务端已经聚合好的报表拼成一份 `.docx`。
///
/// 数字全部来自 `store.report_*`，与页面、CSV 同源；本函数只负责选节、排版与文案，
/// 不做任何二次统计。`kind` 支持 `all` 与五类报表，未知取值按 422 返回。
/// 报表 Word 产物：把公共报表模型渲染成 OOXML。
async fn render_report_docx(
    state: &AppState,
    window: &persistence::ReportWindow,
    kind: &str,
) -> Result<Vec<u8>, Response> {
    let mut report = build_report_model(state, window, kind).await?;
    // Word 产物特有的说明放在这里，PDF 用同样的模型但换自己的说明。
    report
        .caliber
        .push(report_docx::REPORT_DOCX_CALIBER.to_string());
    report_docx::build_report_docx(&report).map_err(|error| {
        v2(
            StatusCode::INTERNAL_SERVER_ERROR,
            "report_render_failed",
            &format!("报表渲染失败：{error}"),
        )
    })
}

/// 报表 PDF 产物：同一份报表模型，换成 PDF 渲染器。
///
/// 字体来自本机操作系统（见 `report_pdf::PDF_FONT_ENV` 与候选路径）；没有可用字体时
/// 明确返回 422 `pdf_font_unavailable`，不生成没有中文的假 PDF。
async fn render_report_pdf(
    state: &AppState,
    window: &persistence::ReportWindow,
    kind: &str,
) -> Result<Vec<u8>, Response> {
    let report = build_report_model(state, window, kind).await?;
    let font = match report_pdf::PdfFont::discover() {
        Ok(font) => font,
        Err(error) => {
            return Err(v2(
                StatusCode::UNPROCESSABLE_ENTITY,
                "pdf_font_unavailable",
                &error.reason(),
            ))
        }
    };
    report_pdf::build_report_pdf(&font, &report).map_err(|error| {
        v2(
            StatusCode::INTERNAL_SERVER_ERROR,
            "report_render_failed",
            &format!("PDF 报表渲染失败：{error}"),
        )
    })
}

/// 组装报表模型（CSV / docx / pdf 共用同一组聚合，保证三类产物数字同源）。
async fn build_report_model(
    state: &AppState,
    window: &persistence::ReportWindow,
    kind: &str,
) -> Result<report_docx::DocxReport, Response> {
    use report_docx::{DocxReport, DocxSection, DocxTable};

    if !matches!(
        kind,
        "all" | "overview" | "faults" | "alarms" | "devices" | "communication"
    ) {
        return Err(v2(
            StatusCode::UNPROCESSABLE_ENTITY,
            "unsupported_type",
            &format!("type 只支持 faults/alarms/devices/communication/overview/all，收到 {kind}"),
        ));
    }
    let wants = |name: &str| kind == "all" || kind == name;
    let numerals = ["一", "二", "三", "四", "五"];
    let mut sections: Vec<DocxSection> = Vec::new();

    if wants("overview") {
        let report = state
            .store
            .report_overview(window)
            .await
            .map_err(|error| store_response(error, true))?;
        let rows = vec![
            vec![
                "故障总数".to_string(),
                docx_cell(report.get("faults").and_then(|item| item.get("total"))),
            ],
            vec![
                "待复核故障".to_string(),
                docx_cell(report.get("faults").and_then(|item| item.get("pending"))),
            ],
            vec![
                "告警总数".to_string(),
                docx_cell(report.get("alarms").and_then(|item| item.get("total"))),
            ],
            vec![
                "一级紧急告警".to_string(),
                docx_cell(report.get("alarms").and_then(|item| item.get("critical"))),
            ],
            vec![
                "未结案告警".to_string(),
                docx_cell(report.get("alarms").and_then(|item| item.get("open"))),
            ],
            vec![
                "已恢复告警".to_string(),
                docx_cell(report.get("alarms").and_then(|item| item.get("recovered"))),
            ],
            vec![
                "登记装置数".to_string(),
                docx_cell(report.get("devices").and_then(|item| item.get("registered"))),
            ],
            vec![
                "活跃装置数".to_string(),
                docx_cell(report.get("devices").and_then(|item| item.get("active"))),
            ],
            vec![
                "入库波形数".to_string(),
                docx_cell(report.get("waves").and_then(|item| item.get("total"))),
            ],
        ];
        sections.push(DocxSection {
            heading: format!("{}、总览指标", numerals[sections.len()]),
            paragraphs: vec![format!(
                "生成时间 {}；指标按当前统计时间窗聚合，与「报告与导出」页面顶部数字同源。",
                docx_cell(report.get("generated_at"))
            )],
            table: Some(DocxTable {
                columns: vec![docx_column("指标", 3), docx_column("数值", 2)],
                rows,
            }),
        });
    }

    if wants("faults") {
        let report = state
            .store
            .report_fault_stats(window)
            .await
            .map_err(|error| store_response(error, true))?;
        let total = docx_cell(report.get("total"));
        let mut paragraphs = vec![format!("统计时间窗内共 {total} 条故障。")];
        if let Some(by_status) = report.get("by_status").and_then(Value::as_array) {
            let parts: Vec<String> = by_status
                .iter()
                .map(|row| {
                    format!(
                        "{} {} 条",
                        docx_cell(row.get("key")),
                        docx_cell(row.get("count"))
                    )
                })
                .collect();
            if !parts.is_empty() {
                paragraphs.push(format!("按复核状态：{}。", parts.join("；")));
            }
        }
        if let Some(by_type) = report.get("by_type").and_then(Value::as_array) {
            let parts: Vec<String> = by_type
                .iter()
                .map(|row| {
                    format!(
                        "{} {} 条",
                        docx_cell(row.get("key")),
                        docx_cell(row.get("count"))
                    )
                })
                .collect();
            if !parts.is_empty() {
                paragraphs.push(format!("按故障类型：{}。", parts.join("；")));
            }
        }
        sections.push(DocxSection {
            heading: format!("{}、故障统计", numerals[sections.len()]),
            paragraphs,
            table: Some(DocxTable {
                columns: vec![
                    docx_column("线路ID", 3),
                    docx_column("线路名称", 3),
                    docx_column("故障次数", 1),
                    docx_column("最近发生时间", 3),
                    docx_column("平均置信度", 2),
                ],
                rows: docx_rows(
                    &report,
                    "by_line",
                    &["line_id", "line_name", "count", "last_occurred_at", "avg_confidence"],
                ),
            }),
        });
    }

    if wants("alarms") {
        let report = state
            .store
            .report_alarm_stats(window)
            .await
            .map_err(|error| store_response(error, true))?;
        let level = report.get("by_level");
        let mut paragraphs = vec![format!(
            "统计时间窗内共 {} 条告警：一级 {} 条、二级 {} 条、三级 {} 条；未结案 {} 条、已恢复 {} 条、已屏蔽 {} 条。",
            docx_cell(report.get("total")),
            docx_cell(level.and_then(|item| item.get("critical"))),
            docx_cell(level.and_then(|item| item.get("warning"))),
            docx_cell(level.and_then(|item| item.get("info"))),
            docx_cell(report.get("open")),
            docx_cell(report.get("recovered")),
            docx_cell(report.get("suppressed")),
        )];
        paragraphs.push("按线路聚合前 50 条，用于定位告警集中的线路。".to_string());
        sections.push(DocxSection {
            heading: format!("{}、告警统计", numerals[sections.len()]),
            paragraphs,
            table: Some(DocxTable {
                columns: vec![
                    docx_column("线路ID", 3),
                    docx_column("线路名称", 3),
                    docx_column("告警次数", 1),
                ],
                rows: docx_rows(&report, "by_line", &["line_id", "line_name", "count"]),
            }),
        });
    }

    if wants("devices") {
        let report = state
            .store
            .report_device_stats(window)
            .await
            .map_err(|error| store_response(error, true))?;
        sections.push(DocxSection {
            heading: format!("{}、装置运行统计", numerals[sections.len()]),
            paragraphs: vec![
                "按装置统计入库波形数与最近上送时间；最近上送时间为空表示该装置只有历史数据。"
                    .to_string(),
            ],
            table: Some(DocxTable {
                columns: vec![
                    docx_column("装置ID", 3),
                    docx_column("波形数", 1),
                    docx_column("最近上送时间", 3),
                ],
                rows: docx_rows(&report, "devices", &["device_id", "waves", "last_received_at"]),
            }),
        });
    }

    if wants("communication") {
        let report = state
            .store
            .report_communication_stats(window)
            .await
            .map_err(|error| store_response(error, true))?;
        sections.push(DocxSection {
            heading: format!("{}、通讯状态报表", numerals[sections.len()]),
            paragraphs: vec![
                "按装置统计波形数、首次与最近上送时间、平均上送间隔；平均间隔为空表示样本不足两条。"
                    .to_string(),
            ],
            table: Some(DocxTable {
                columns: vec![
                    docx_column("装置ID", 3),
                    docx_column("波形数", 1),
                    docx_column("首次上送时间", 3),
                    docx_column("最近上送时间", 3),
                    docx_column("平均上送间隔秒", 2),
                ],
                rows: docx_rows(
                    &report,
                    "devices",
                    &[
                        "device_id",
                        "waves",
                        "first_received_at",
                        "last_received_at",
                        "avg_interval_seconds",
                    ],
                ),
            }),
        });
    }

    let window_text = match (window.start_at.as_deref(), window.end_at.as_deref()) {
        (None, None) => "统计时间窗：全部历史（未指定起止时间）".to_string(),
        (start, end) => format!(
            "统计时间窗：{} 至 {}",
            start.unwrap_or("最早"),
            end.unwrap_or("最新")
        ),
    };
    let generated_at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    Ok(DocxReport {
        title: "行波故障测距数据统计报表".to_string(),
        subtitle: "输电线路分布式故障诊断系统 · 报表与导出".to_string(),
        generated_at: generated_at.clone(),
        window_text,
        sections,
        caliber: vec![
            // 机型无关的口径放模型里；Word / PDF 各自的产物说明由渲染器追加。
            "报表产物：由服务端按当前时间窗聚合后渲染，数字与页面、CSV 同源。".to_string(),
            "统计口径：故障按发生时间、告警按发生时间、装置按波形入库时间过滤；不填时间窗表示全部历史。"
                .to_string(),
            "同一时间窗下重复下载得到同样的数字（生成时间戳除外）。".to_string(),
        ],
    })
}

async fn audit_logs(State(state): State<AppState>, headers: HeaderMap) -> Response {    if let Err(response) = require_v1(&state, &headers, "audit.read").await {
        return response;
    }
    match state.store.list_audit(200).await {
        Ok(records) => Json(json!({"records": records, "total": records.len()})).into_response(),
        Err(error) => store_response(error, false),
    }
}

#[derive(Deserialize)]
struct PushQueueQuery {
    status: Option<String>,
    limit: Option<i64>,
    offset: Option<i64>,
    #[serde(default)]
    database_id: Option<String>,
}

#[derive(Deserialize)]
struct PushEnqueueBody {
    #[serde(default)]
    database_id: Option<String>,
    target: String,
    payload: String,
    /// 通知渠道；缺省 `web_http`（当前唯一真正可投递的渠道）。
    #[serde(default)]
    channel: Option<String>,
}

/// `GET /api/v2/push/outbox`：推送队列分页 + 计数 + 补发配置（docx §4.7 段 111）。
async fn push_outbox_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<PushQueueQuery>,
) -> Response {
    let store = match scoped_business(&state, &headers, query.database_id.as_deref()).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    if let Err(response) = require_v2(&state, &headers, "notifications.read").await {
        return response;
    }
    let status = query
        .status
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let limit = query.limit.unwrap_or(20).clamp(1, 200);
    let offset = query.offset.unwrap_or(0).max(0);
    let (records, total) = match store.list_notifications(status, limit, offset).await {
        Ok(page) => page,
        Err(error) => return store_response(error, false),
    };
    let stats = store.notification_stats().await.unwrap_or((0, 0, 0, 0));
    Json(json!({
        "records": records,
        "total": total,
        "stats": {
            "pending": stats.0,
            "sent": stats.1,
            "failed": stats.2,
            "tries": stats.3,
        },
        "dispatcher": push_outbox::config_json(),
    }))
    .into_response()
}

/// 入队前的渠道与载荷校验结果。
///
/// 返回规范化后的 `(target, payload)`：邮件渠道会把 `target` 规范成 `;` 分隔的收件人、
/// 把 `payload` 规范成 `{"subject","body"}`，这样后台补发时不需要再懂业务格式。
type EnqueueCheck = Result<(String, String), (StatusCode, &'static str, String)>;

fn channel_unavailable(channel: &str, item: &serde_json::Value) -> (StatusCode, &'static str, String) {
    // 只说「未接入」对现场没用，必须把缺的配置项一起报出来，运维才知道该配什么。
    let needed = item["required_config"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|value| value.as_str())
                .collect::<Vec<_>>()
                .join("、")
        })
        .unwrap_or_default();
    let detail = if needed.is_empty() {
        String::new()
    } else {
        format!("；需配置：{needed}")
    };
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        "channel_unavailable",
        format!(
            "渠道 {channel}（{}）尚未接入：{}{detail}",
            item["label"].as_str().unwrap_or("未知渠道"),
            item["deferred_reason"].as_str().unwrap_or("缺少对接配置")
        ),
    )
}

/// 按渠道校验并规范化入队参数。
fn normalize_enqueue(
    channel: &str,
    target: &str,
    payload: &str,
    email: &push_email::EmailStatus,
    gateways: &push_gateway::Gateways,
) -> EnqueueCheck {
    let catalog = push_outbox::channels_json(email, gateways);
    let known = catalog["channels"]
        .as_array()
        .and_then(|items| {
            items
                .iter()
                .find(|item| item["channel"].as_str() == Some(channel))
                .cloned()
        })
        .ok_or((
            StatusCode::UNPROCESSABLE_ENTITY,
            "unknown_channel",
            format!("未知通知渠道 {channel}；可用渠道见 GET /api/v2/push/channels"),
        ))?;
    if known["available"] != true {
        return Err(channel_unavailable(channel, &known));
    }
    match channel {
        push_outbox::CHANNEL_EMAIL => {
            let config = email.config().ok_or_else(|| {
                (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "channel_unavailable",
                    email
                        .reason()
                        .unwrap_or("邮件渠道未配置")
                        .to_string(),
                )
            })?;
            // target 留空或写的不像地址时回落到 FAULT_PLATFORM_SMTP_TO 的默认收件人。
            let recipients = match push_email::parse_recipients(target) {
                Ok(list) => list,
                Err(_) => config.default_recipients.clone(),
            };
            if recipients.is_empty() {
                return Err((
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "invalid_target",
                    "邮件渠道缺少收件人：请在 target 里给出收件人，或配置 FAULT_PLATFORM_SMTP_TO 作为默认收件人"
                        .to_string(),
                ));
            }
            let (subject, body) = push_email::parse_payload(payload)
                .map_err(|message| (StatusCode::UNPROCESSABLE_ENTITY, "empty_payload", message))?;
            let normalized = json!({"subject": subject, "body": body}).to_string();
            Ok((recipients.join(";"), normalized))
        }
        push_outbox::CHANNEL_HTTP => {
            if !target.starts_with("http://") {
                return Err((
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "invalid_target",
                    "推送目标必须是以 http:// 开头的地址".to_string(),
                ));
            }
            if payload.is_empty() {
                return Err((
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "empty_payload",
                    "推送内容不能为空".to_string(),
                ));
            }
            Ok((target.to_string(), payload.to_string()))
        }
        push_gateway::CHANNEL_SMS => {
            let config = gateways.sms.config().ok_or_else(|| {
                (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "channel_unavailable",
                    gateways
                        .sms
                        .reason()
                        .unwrap_or("短信渠道未配置")
                        .to_string(),
                )
            })?;
            let (payload_targets, content) = push_gateway::parse_sms_payload(payload)
                .map_err(|message| (StatusCode::UNPROCESSABLE_ENTITY, "invalid_payload", message))?;
            let mut phones = payload_targets;
            if phones.is_empty() {
                // target 可以是手机号列表，也可以留空用 FAULT_PLATFORM_SMS_TO 的默认接收人。
                phones = push_gateway::parse_targets(target).unwrap_or_default();
            }
            if phones.is_empty() {
                phones = config.default_targets.clone();
            }
            if phones.is_empty() {
                return Err((
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "invalid_target",
                    "短信渠道缺少接收人：请在 target 里给出手机号，或配置 FAULT_PLATFORM_SMS_TO 作为默认接收人"
                        .to_string(),
                ));
            }
            for phone in &phones {
                if !push_gateway::looks_like_mobile(phone) {
                    return Err((
                        StatusCode::UNPROCESSABLE_ENTITY,
                        "invalid_target",
                        format!("手机号不合法：{phone}"),
                    ));
                }
            }
            let joined = phones.join(";");
            let normalized = json!({"to": phones, "content": content}).to_string();
            Ok((joined, normalized))
        }
        push_gateway::CHANNEL_APP => {
            let (title, body, payload_targets) = push_gateway::parse_app_payload(payload)
                .map_err(|message| (StatusCode::UNPROCESSABLE_ENTITY, "invalid_payload", message))?;
            let mut targets = payload_targets;
            if targets.is_empty() {
                targets = push_gateway::parse_targets(target).unwrap_or_default();
            }
            let joined = targets.join(";");
            let normalized = json!({"title": title, "body": body, "targets": targets}).to_string();
            Ok((joined, normalized))
        }
        push_ftp::CHANNEL_FTP => {
            gateways.ftp.config().ok_or_else(|| {
                (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "channel_unavailable",
                    gateways
                        .ftp
                        .reason()
                        .unwrap_or("FTP 渠道未配置")
                        .to_string(),
                )
            })?;
            let (payload_name, content, remote_dir) = push_ftp::parse_ftp_payload(payload)
                .map_err(|message| (StatusCode::UNPROCESSABLE_ENTITY, "invalid_payload", message))?;
            // FTP 渠道的 target 就是远端文件名：留空表示按 FAULT_PLATFORM_FTP_FILE_NAME 模板生成，
            // 写了就必须是一个合法文件名——绝不把路径分隔符或奇怪字符拼进 STOR 命令。
            let file_name = match payload_name {
                Some(name) => push_ftp::validate_file_name(&name)
                    .map_err(|message| (StatusCode::UNPROCESSABLE_ENTITY, "invalid_target", message))?,
                None => {
                    let trimmed = target.trim();
                    if trimmed.is_empty() {
                        String::new()
                    } else {
                        let name = push_ftp::validate_file_name(trimmed).map_err(|message| {
                            (StatusCode::UNPROCESSABLE_ENTITY, "invalid_target", message)
                        })?;
                        if !name.contains('.') || name.contains(char::is_whitespace) {
                            return Err((
                                StatusCode::UNPROCESSABLE_ENTITY,
                                "invalid_target",
                                format!(
                                    "FTP 渠道的 target 要写成文件名（含扩展名，如 alarm-1.json）：{name}"
                                ),
                            ));
                        }
                        name
                    }
                }
            };
            let normalized = json!({
                "file_name": file_name,
                "content": content,
                "remote_dir": remote_dir,
            })
            .to_string();
            Ok((file_name, normalized))
        }
        _ => {
            // 台账里标了可投递但没有实现分支：宁可报错也不假装成功。
            if payload.is_empty() {
                return Err((
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "empty_payload",
                    "推送内容不能为空".to_string(),
                ));
            }
            Ok((target.to_string(), payload.to_string()))
        }
    }
}

/// `POST /api/v2/push/outbox`：入队一条推送（本地缓存，等补发）。
async fn push_outbox_enqueue(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<PushEnqueueBody>,
) -> Response {
    let store = match scoped_business_parts(&state, &headers, None, body.database_id.as_deref(), None).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    let principal = match require_v2(&state, &headers, "notifications.write").await {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    let channel = body
        .channel
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(push_outbox::CHANNEL_HTTP)
        .to_ascii_lowercase();
    // 未接入的渠道直接拒绝：既不入队也不返回「已推送」，避免界面显示假成功。
    let (target, payload) = match normalize_enqueue(
        &channel,
        body.target.trim(),
        body.payload.trim(),
        &state.email,
        &state.gateways,
    ) {
        Ok(normalized) => normalized,
        Err((status, code, message)) => return v2(status, code, &message),
    };
    match store.enqueue_notification(&target, &payload, &channel).await {
        Ok(id) => {
            let _ = state
                .store
                .append_audit(
                    &principal.subject,
                    &principal.subject,
                    "push.enqueue",
                    "notification",
                    &id.to_string(),
                    "success",
                    &format!("推送入队：渠道 {channel}，目标 {target}"),
                )
                .await;
            (
                StatusCode::CREATED,
                Json(json!({"id": id, "status": "pending", "channel": channel})),
            )
                .into_response()
        }
        Err(error) => store_response(error, false),
    }
}

/// `GET /api/v2/push/channels`：通知渠道能力台账（docx 段 71/72）。
///
/// 只读：已接入渠道与未接入渠道如实分列，未接入的写清「缺什么配置」。
async fn push_channels_list(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(response) = require_v2(&state, &headers, "notifications.read").await {
        return response;
    }
    let mut body = push_outbox::channels_json(&state.email, &state.gateways);
    body["http_dispatcher"] = push_outbox::config_json();
    Json(body).into_response()
}

/// `POST /api/v2/push/outbox/flush`：只补发本次请求选定的那一个地区。
async fn push_outbox_flush(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<DatabaseQuery>,
) -> Response {
    let principal = match require_v2(&state, &headers, "notifications.write").await {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    let store = match scoped_business(&state, &headers, query.database_id.as_deref()).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    let result = push_outbox::flush_once(&store, &state.email, &state.gateways).await;
    let sent = result["sent"].as_u64().unwrap_or(0);
    let failed = result["failed"].as_u64().unwrap_or(0);
    if sent > 0 || failed > 0 {
        let _ = state
            .store
            .append_audit(
                &principal.subject,
                &principal.subject,
                "push.flush",
                "notification",
                "outbox",
                "success",
                &format!("推送补发：成功 {sent} 条，失败 {failed} 条"),
            )
            .await;
    }
    Json(result).into_response()
}

/// `POST /api/v2/push/outbox/{id}/rearm`：死信重新入队。
async fn push_outbox_rearm(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    let store = match scoped_business(&state, &headers, None).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    let principal = match require_v2(&state, &headers, "notifications.write").await {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    match store.rearm_notification(id).await {
        Ok(true) => {
            let _ = state
                .store
                .append_audit(
                    &principal.subject,
                    &principal.subject,
                    "push.rearm",
                    "notification",
                    &id.to_string(),
                    "success",
                    &format!("死信重新入队：{id}"),
                )
                .await;
            Json(json!({"id": id, "status": "pending"})).into_response()
        }
        Ok(false) => v2(
            StatusCode::NOT_FOUND,
            "notification_not_pending",
            "该推送不存在或未处于死信状态",
        ),
        Err(error) => store_response(error, false),
    }
}

#[derive(Deserialize)]
struct NoticeBody {
    target: String,
    payload: String,
}

async fn enqueue_notification(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<NoticeBody>,
) -> Response {
    let store = match scoped_business(&state, &headers, None).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    if let Err(response) = require_v1(&state, &headers, "faults.review").await {
        return response;
    }
    if body.target.starts_with("prod:") {
        return v1(StatusCode::UNPROCESSABLE_ENTITY, "拒绝生产通知目标");
    }
    match store
        .enqueue_notification(&body.target, &body.payload, push_outbox::CHANNEL_HTTP)
        .await
    {
        Ok(id) => (
            StatusCode::CREATED,
            Json(json!({"id": id, "status": "pending", "channel": push_outbox::CHANNEL_HTTP})),
        )
            .into_response(),
        Err(error) => store_response(error, false),
    }
}

async fn list_notifications(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let _store = match scoped_business(&state, &headers, None).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    if let Err(response) = require_v1(&state, &headers, "faults.read").await {
        return response;
    }
    Json(json!({"records": [], "note": "队列写入后可在数据库对账；列表接口保持有界"}))
        .into_response()
}

async fn create_backup(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(response) = require_v1(&state, &headers, "admin.backups.write").await {
        return response;
    }
    let dir = state.platform_log.logs_dir().parent().expect("数据目录").join("backups");
    match state.store.backup_to(&dir).await {
        Ok((id, digest)) => (
            StatusCode::CREATED,
            Json(json!({"id": id, "digest": digest, "confirmation": "确认创建数据库备份"})),
        )
            .into_response(),
        Err(error) => store_response(error, false),
    }
}

#[derive(Deserialize, Serialize)]
struct RegisterWaveBody {
    device_id: String,
    packet_type: u8,
    encoding: String,
    samples: Vec<i32>,
    sample_rate_hz: Option<f64>,
    ratio_u32: Option<u32>,
    gps_valid: bool,
    clock_text: Option<String>,
    raw_digest: Option<String>,
    idempotency_key: String,
    profile: Option<String>,
    /// docx 段 237：采集端发送时刻（RFC3339）；缺省时平台只能统计自身处理耗时。
    sent_at: Option<String>,
}

/// docx 段 234：批量入库单批上限；一次故障的多条装置波形可以合并成一批提交。
const WAVE_BATCH_MAX: usize = 20;

#[derive(Deserialize)]
struct RegisterWaveBatchBody {
    records: Vec<RegisterWaveBody>,
}

/// docx 段 231：单条与批量入库共用同一个过载闸门（批量整批只占一个并发槽位）。
async fn acquire_ingest_slot(state: &AppState) -> Result<overload::Slot, Response> {
    // 突发上报先过载保护，拿不到并发槽位就直接 429，让采集端退避重传。
    match overload::acquire().await {
        Ok(slot) => Ok(slot),
        Err(reason) => {
            if overload::should_audit_rejection() {
                let _ = state
                    .store
                    .append_audit(
                        "system",
                        "system",
                        "overload.reject",
                        "ingest",
                        "waves",
                        "failure",
                        &format!(
                            "过载拒绝：{}（并发上限 {}，排队上限 {}，等待上限 {} ms）",
                            reason.code(),
                            overload::max_concurrent(),
                            overload::max_queued(),
                            overload::wait_ms()
                        ),
                    )
                    .await;
            }
            Err(overload::rejected_response(reason))
        }
    }
}

/// docx 段 228：入库失败但可重试时统一回 503 + `Retry-After`，采集端按退避重传。
fn retryable_ingest_response(message: impl Into<String>) -> Response {
    let mut response = v1(
        StatusCode::SERVICE_UNAVAILABLE,
        format!("数据库暂时不可用，请稍后重试：{}", message.into()),
    );
    response
        .headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
    response
}

/// docx 段 234：单条波形的入库结局；批量入口按同一套语义逐条汇总。
enum WaveIngestOutcome {
    Created(Box<domain::WaveMetadata>),
    Quarantined(serde_json::Value),
    Pending(serde_json::Value),
    /// 数据库不可用等可重试故障：整批 503，靠 `idempotency_key` 安全重传。
    Retryable(String),
    Failed(StoreError),
}

async fn register_wave(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<RegisterWaveBody>,
) -> Response {
    // docx 段 237：从收到请求（含过载排队）到可查询的耗时都要算进处理延迟。
    let started = std::time::Instant::now();
    let _slot = match acquire_ingest_slot(&state).await {
        Ok(slot) => slot,
        Err(response) => return response,
    };
    let session = database_context::ingress_session(&headers);
    match ingest_one_wave(&state, &session, body, started).await {
        WaveIngestOutcome::Created(saved) => (StatusCode::CREATED, Json(*saved)).into_response(),
        WaveIngestOutcome::Quarantined(payload) => {
            (StatusCode::ACCEPTED, Json(payload)).into_response()
        }
        WaveIngestOutcome::Pending(payload) => (StatusCode::ACCEPTED, Json(payload)).into_response(),
        WaveIngestOutcome::Retryable(message) => retryable_ingest_response(message),
        WaveIngestOutcome::Failed(error) => store_response(error, false),
    }
}

/// docx 段 234：批量入库，逐条复用单条入库逻辑。
async fn register_wave_batch(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<RegisterWaveBatchBody>,
) -> Response {
    let started = std::time::Instant::now();
    if body.records.is_empty() {
        return v1(StatusCode::UNPROCESSABLE_ENTITY, "批量入库请求为空：records 至少一条");
    }
    if body.records.len() > WAVE_BATCH_MAX {
        return v1(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!(
                "单批最多 {WAVE_BATCH_MAX} 条波形（本次 {} 条）",
                body.records.len()
            ),
        );
    }
    let _slot = match acquire_ingest_slot(&state).await {
        Ok(slot) => slot,
        Err(response) => return response,
    };
    let session = database_context::ingress_session(&headers);
    let mut created = 0_u32;
    let mut quarantined = 0_u32;
    let mut pending = 0_u32;
    let mut rejected = 0_u32;
    let mut results = Vec::with_capacity(body.records.len());
    for (index, record) in body.records.into_iter().enumerate() {
        match ingest_one_wave(&state, &session, record, started).await {
            WaveIngestOutcome::Created(saved) => {
                created += 1;
                let saved = *saved;
                results.push(json!({
                    "index": index,
                    "outcome": "created",
                    "wave_id": saved.wave_id,
                    "received_at": saved.received_at,
                }));
            }
            WaveIngestOutcome::Quarantined(payload) => {
                quarantined += 1;
                results.push(json!({
                    "index": index,
                    "outcome": "quarantined",
                    "quarantine_id": payload.get("quarantine_id").cloned().unwrap_or(Value::Null),
                    "reason": payload.get("reason").cloned().unwrap_or(Value::Null),
                    "detail": payload.get("detail").cloned().unwrap_or(Value::Null),
                }));
            }
            WaveIngestOutcome::Pending(payload) => {
                pending += 1;
                results.push(json!({
                    "index": index,
                    "outcome": "pending",
                    "route_id": payload.get("route_id").cloned().unwrap_or(Value::Null),
                    "reason": payload.get("reason").cloned().unwrap_or(Value::Null),
                }));
            }
            // 可重试故障立即整批 503：已写入的那几条靠 idempotency_key 重传不会重复。
            WaveIngestOutcome::Retryable(message) => return retryable_ingest_response(message),
            WaveIngestOutcome::Failed(error) => {
                rejected += 1;
                results.push(json!({
                    "index": index,
                    "outcome": "rejected",
                    "code": "store",
                    "detail": error.to_string(),
                }));
            }
        }
    }
    Json(json!({
        "accepted": created,
        "created": created,
        "quarantined": quarantined,
        "pending": pending,
        "rejected": rejected,
        "total": results.len(),
        "results": results,
        "caliber": "批量入库逐条处理：正常写入正式波形表（created）；明显异常留存标记（quarantined）不写正式表；其它错误逐条返回 rejected；数据库不可用时整批 503 + Retry-After，采集端按 idempotency_key 安全重传。",
        "recorded_at": Utc::now().to_rfc3339(),
    }))
    .into_response()
}

/// docx 段 228/237：单条波形的入库流程（异常留存、正式落库、延迟记账）。
async fn ingest_one_wave(
    state: &AppState,
    ingress_session: &str,
    body: RegisterWaveBody,
    started: std::time::Instant,
) -> WaveIngestOutcome {
    // 留存量判定要读整个 body，这里用 clone 避免 partial move 影响后面的异常判定。
    let digest = body.raw_digest.clone().unwrap_or_else(|| {
        sha256_hex(
            &body
                .samples
                .iter()
                .flat_map(|v| v.to_be_bytes())
                .collect::<Vec<_>>(),
        )
    });
    // docx 段 228：明显异常的报文不写正式波形表，单独留存标记后返回 202，让同批其它数据照常入库。
    if let Some((reason, detail)) = wave_quarantine_reason(&body, &state.wave_quality) {
        return match state
            .store
            .quarantine_wave(
                &body.device_id,
                i32::from(body.packet_type),
                reason,
                &detail,
                &body.samples,
                body.sample_rate_hz,
                &body.idempotency_key,
            )
            .await
        {
            Ok(quarantine_id) => {
                let _ = state
                    .store
                    .publish_entity_event(
                        "wave.quarantined",
                        &quarantine_id,
                        &json!({
                            "quarantine_id": quarantine_id,
                            "device_id": &body.device_id,
                            "packet_type": body.packet_type,
                            "reason": reason,
                            "detail": detail,
                        }),
                    )
                    .await;
                record_ingest_latency(started, body.sent_at.as_deref());
                WaveIngestOutcome::Quarantined(json!({
                    "accepted": false,
                    "quarantined": true,
                    "quarantine_id": quarantine_id,
                    "reason": reason,
                    "detail": detail,
                    "caliber": "异常报文已单独留存标记，未写入正式波形表；人工核查后可决定补录或丢弃。",
                }))
            }
            Err(error) => WaveIngestOutcome::Failed(error),
        };
    }
    let payload_json = serde_json::to_string(&body).unwrap_or_else(|_| "{}".into());
    let decision = match persistence::ingest_routing::admit(
        &state.store,
        persistence::ingest_routing::AdmitRequest {
            device_identity: &body.device_id,
            ingress_session,
            payload_identity: &body.idempotency_key,
            payload_json: &payload_json,
        },
    )
    .await
    {
        Ok(decision) => decision,
        Err(error) => return WaveIngestOutcome::Failed(error),
    };
    if decision.pending_reason.is_some() {
        return WaveIngestOutcome::Pending(json!({
            "accepted": true,
            "pending": true,
            "route_id": decision.route_id,
            "state": "pending_assignment",
            "reason": decision.pending_reason,
            "database_id": Value::Null,
        }));
    }
    let route_id = decision.route_id.clone();
    let target = if decision.legacy_management {
        state.pools.management_lease()
    } else if let Some(database_id) = decision.database_id.as_deref() {
        match persistence::regional_pools::read_region(&state.store, database_id).await {
            Ok(Some(region)) if region.state == "ready" => {
                match state.pools.checkout(region.target).await {
                    Ok(lease) => lease,
                    Err(message) => {
                        let _ = persistence::ingest_routing::mark_pending_retry(&state.store, &route_id, &message).await;
                        return WaveIngestOutcome::Retryable(message);
                    }
                }
            }
            _ => {
                let _ = persistence::ingest_routing::mark_pending_retry(&state.store, &route_id, "target_unavailable").await;
                return WaveIngestOutcome::Retryable("目标地区不可用，未写入其他库".into());
            }
        }
    } else {
        return WaveIngestOutcome::Pending(json!({
            "accepted": true,
            "pending": true,
            "route_id": route_id,
            "state": "pending_assignment",
            "reason": "unbound_device",
            "database_id": Value::Null,
        }));
    };
    // docx 段 45：初步数据预处理。极值超限的点按满量程钳位（保留索引，保证时间轴不错位），
    // 真正「剔除」的只有空样点与样点数不足两种，且已在上面转异常留存；其余情形只打标记不影响入库。
    let quality = domain::wave_quality::assess(&body.samples, &state.wave_quality);
    let wave = WaveMetadata {
        wave_id: uuid::Uuid::new_v4().to_string(),
        device_id: body.device_id,
        packet_type: body.packet_type,
        wave_kind: wave_kind(body.packet_type).to_string(),
        profile: body
            .profile
            .unwrap_or_else(|| "flutter_ceju_current_v1".into()),
        encoding: body.encoding,
        channel_count: 1,
        sample_count: quality.filtered.len() as u64,
        sample_rate_hz: body.sample_rate_hz,
        sample_rate_source: if body.sample_rate_hz.is_some() {
            "frame".into()
        } else {
            "unknown".into()
        },
        ratio_u32: body.ratio_u32,
        gps_valid: body.gps_valid,
        clock_text: body.clock_text,
        integrity: if body.samples.is_empty() {
            "incomplete".into()
        } else {
            "complete".into()
        },
        pack_status: Some("not_requested".into()),
        raw_digest: digest,
        received_at: Utc::now().to_rfc3339(),
    };
    match target
        .register_wave(&wave, &quality.filtered, &body.idempotency_key)
        .await
    {
        Ok(saved) => {
            let _ = persistence::ingest_routing::mark_committed(&state.store, &route_id).await;
            // 质量报告是标记而不是波形内容，写失败不影响这次入库结论，但要留痕便于排查。
            if let Err(error) = target
                .upsert_wave_quality(&saved.wave_id, &quality, &state.wave_quality)
                .await
            {
                tracing::warn!(%error, wave_id = %saved.wave_id, "波形预处理标记写入失败");
            }
            // 需求④：波形入库同样证明装置在线；失败只留日志，不影响入库结论。
            let seen_at = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
            if let Err(error) = target
                .touch_device_presence(
                    std::slice::from_ref(&saved.device_id),
                    "wave",
                    Some("gbt-frame"),
                    &seen_at,
                )
                .await
            {
                tracing::warn!(%error, device_id = %saved.device_id, "装置在线状态落库失败（波形入库）");
            }
            if let Some(database_id) = decision.database_id.clone() {
                if !decision.legacy_management {
                    let follow_state = state.clone();
                    let follow_wave = saved.wave_id.clone();
                    tokio::spawn(async move {
                        if let Err(error) = field_pipeline::follow_regional_wave(&follow_state, &database_id, &follow_wave).await {
                            tracing::warn!(%error, %database_id, %follow_wave, "现场后续处理没有完成");
                        }
                    });
                }
            }
            record_ingest_latency(started, body.sent_at.as_deref());
            WaveIngestOutcome::Created(Box::new(saved))
        }
        Err(error) => {
            let message = error.to_string();
            let _ = persistence::ingest_routing::mark_pending_retry(&state.store, &route_id, &message).await;
            if let Err(publish_error) = target
                .publish_entity_event(
                    "wave.failed",
                    &wave.wave_id,
                    &json!({"wave_id": wave.wave_id, "device_id": wave.device_id, "message": message}),
                )
                .await
            {
                tracing::warn!(%publish_error, "wave.failed 事件发布失败");
            }
            if matches!(error, StoreError::Sql(_)) {
                return WaveIngestOutcome::Retryable(message);
            }
            WaveIngestOutcome::Failed(error)
        }
    }
}

/// docx 段 237：把一次入库的处理耗时与上报延迟记进滑动窗口。
fn record_ingest_latency(started: std::time::Instant, sent_at: Option<&str>) {
    latency::record_process(started.elapsed().as_millis() as u64);
    if let Some(ms) = latency::upload_ms(sent_at) {
        latency::record_upload(ms);
    }
}

/// docx 段 228：入库前的异常判定，返回 `(原因码, 中文说明)`；命中即留存而不入库。
///
/// docx 段 45 的「空值剔除」落在这里：空样点与样点数不足都算不可用数据，转异常留存
/// 而不是写进正式波形表；极值超限不属于剔除，只在入库后打标记。
fn wave_quarantine_reason(
    body: &RegisterWaveBody,
    policy: &domain::wave_quality::WaveQualityPolicy,
) -> Option<(&'static str, String)> {
    if body.samples.is_empty() {
        return Some((
            "empty_samples",
            "样点为空：可能是断帧或解码失败，已留存待核查。".into(),
        ));
    }
    if let Some(rate) = body.sample_rate_hz {
        if !rate.is_finite() || rate <= 0.0 || rate > 1_000_000_000.0 {
            return Some((
                "invalid_sample_rate",
                format!("采样率非法（{rate} Hz），已留存待核查。"),
            ));
        }
    }
    if body.samples.len() < policy.min_samples {
        return Some((
            "too_few_samples",
            format!(
                "样点数 {} 少于最小可用样点数 {}：疑似断帧或采样配置错误，已留存待核查。",
                body.samples.len(),
                policy.min_samples
            ),
        ));
    }
    // 变比 0 与 packet_type 0 在现网都是「未知」而非「异常」，不进留存，避免误伤正常上报。
    None
}

#[derive(Deserialize)]
struct LoginBody {
    username: String,
    password: String,
}

async fn login(State(state): State<AppState>, Json(body): Json<LoginBody>) -> Response {
    // 需求①：同一来源连续登录失败达阈值后先 429，避免在线爆破把账号库压满。
    if let Some(retry_after_ms) = http_guard::login_blocked_ms() {
        return http_guard::login_rate_limited(retry_after_ms);
    }
    match state.store.authenticate(&body.username, &body.password).await {
        Ok(Some(principal)) => {
            http_guard::clear_login_failure();
            match state.sessions.issue_session(principal.clone()) {
                Ok(token) => Json(json!({"token": token, "principal": principal})).into_response(),
                Err(error) => store_response(error, true),
            }
        }
        Ok(None) => {
            http_guard::record_login_failure();
            v2(
                StatusCode::UNAUTHORIZED,
                "invalid_credentials",
                "用户名或密码错误",
            )
        }
        Err(error) => store_response(error, true),
    }
}

async fn logout(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(token) = auth::bearer(&headers) {
        state.sessions.logout(&token);
    }
    StatusCode::NO_CONTENT.into_response()
}

#[derive(Deserialize)]
struct ChangePasswordBody {
    old_password: String,
    new_password: String,
}

fn change_password_error_response(err: persistence::ChangePasswordError) -> Response {
    match err {
        persistence::ChangePasswordError::InvalidOldPassword => v2(
            StatusCode::BAD_REQUEST,
            "invalid_old_password",
            "旧密码错误",
        ),
        persistence::ChangePasswordError::EmptyNewPassword => v2(
            StatusCode::BAD_REQUEST,
            "empty_new_password",
            "新密码不能为空",
        ),
        persistence::ChangePasswordError::UserMissing => {
            v2(StatusCode::UNAUTHORIZED, "unauthorized", "会话失效")
        }
        persistence::ChangePasswordError::Store => v2(
            StatusCode::SERVICE_UNAVAILABLE,
            "store",
            "改密持久化失败",
        ),
    }
}

async fn change_password(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<ChangePasswordBody>,
) -> Response {
    let Some(token) = auth::bearer(&headers) else {
        return v2(StatusCode::UNAUTHORIZED, "unauthorized", "会话失效");
    };
    let principal = match auth::session_principal_v2(&state, &headers).await {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    let user_id = match principal.user_id {
        Some(id) => id,
        None => {
            return v2(StatusCode::UNAUTHORIZED, "unauthorized", "会话失效");
        }
    };
    if body.new_password.is_empty() {
        return v2(
            StatusCode::BAD_REQUEST,
            "empty_new_password",
            "新密码不能为空",
        );
    }
    match state
        .store
        .change_password(user_id, &body.old_password, &body.new_password)
        .await
    {
        Ok(()) => {
            let client = headers
                .get("x-forwarded-for")
                .or_else(|| headers.get("x-real-ip"))
                .and_then(|value| value.to_str().ok())
                .unwrap_or("unknown");
            state.platform_log.log_password_change(
                &principal.subject,
                "POST /api/v2/auth/password",
                &body.new_password,
                client,
            );
            let _ = state
                .store
                .append_audit(
                    &principal.subject,
                    &principal.subject,
                    "auth.password.change",
                    "user",
                    &principal.subject,
                    "success",
                    "用户自助改密",
                )
                .await;
            state
                .sessions
                .revoke_user_except(user_id, Some(&token));
            StatusCode::NO_CONTENT.into_response()
        }
        Err(error) => change_password_error_response(error),
    }
}

async fn me(State(state): State<AppState>, headers: HeaderMap) -> Response {
    match session_principal_v2(&state, &headers).await {
        Ok(principal) => Json(principal).into_response(),
        Err(response) => response,
    }
}

async fn list_waves(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<PageQuery>,
) -> Response {
    if let Err(response) = require_v2(&state, &headers, "waves.read").await {
        return response;
    }
    let store = match scoped_business(&state, &headers, query.database_id.as_deref()).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    let (offset, limit) = page_bounds(&query);
    // 只支持库里真实存在的列；线路/杆塔不在 waves 表上，筛选参数缺失时不做“假装支持”。
    let normalize = |value: &Option<String>, field: &str| -> Result<Option<String>, Response> {
        match value.as_deref().map(str::trim).filter(|text| !text.is_empty()) {
            None => Ok(None),
            Some(text) => normalize_filter_time(text)
                .map(Some)
                .ok_or_else(|| v2(StatusCode::UNPROCESSABLE_ENTITY, "invalid_time_format", field)),
        }
    };
    let start_at = match normalize(&query.start_at, "start_at 需要 UTC ISO 8601 时间") {
        Ok(value) => value,
        Err(response) => return response,
    };
    let end_at = match normalize(&query.end_at, "end_at 需要 UTC ISO 8601 时间") {
        Ok(value) => value,
        Err(response) => return response,
    };
    if let (Some(start), Some(end)) = (&start_at, &end_at) {
        if start > end {
            return v2(StatusCode::UNPROCESSABLE_ENTITY, "invalid_time_range", "入库时间窗起点晚于终点");
        }
    }
    // 契约里存在但库里没有对应列的筛选：拒绝比静默忽略更安全，否则用户会以为筛过。
    for (name, value) in [("trunk_id", &query.trunk_id), ("file_integrity", &query.file_integrity)] {
        if value.as_deref().is_some_and(|text| !text.trim().is_empty()) {
            return v2(
                StatusCode::UNPROCESSABLE_ENTITY,
                "unsupported_filter",
                &format!("{name} 暂不支持：waves 表没有对应列，需先建立线路/文件关联"),
            );
        }
    }
    let ascending = match query.sort.as_deref().map(str::trim).filter(|text| !text.is_empty()) {
        None | Some("received_at_desc") => false,
        Some("received_at_asc") => true,
        Some(_) => {
            return v2(
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_sort",
                "sort 只支持 received_at_desc 或 received_at_asc",
            )
        }
    };
    let filter = persistence::WaveQuery {
        device_id: query.device_id.clone().filter(|value| !value.trim().is_empty()),
        wave_kind: query.wave_kind.clone().filter(|value| !value.trim().is_empty()),
        profile: query.profile.clone().filter(|value| !value.trim().is_empty()),
        integrity: query.integrity.clone().filter(|value| !value.trim().is_empty()),
        start_at,
        end_at,
        ascending,
        offset,
        limit,
    };
    match store.list_waves_filtered(&filter).await {
        Ok(page) => {
            let devices = match store.all_generic("device_communications").await {
                Ok(devices) => devices,
                Err(error) => return store_response(error, true),
            };
            let records: Vec<_> = page.records.iter().map(|wave| wave_presentation::present(wave, &devices)).collect();
            Json(json!({"records": records, "total": page.total, "offset": page.offset, "limit": page.limit})).into_response()
        },
        Err(error) => store_response(error, true),
    }
}

/// 把时间过滤参数归一化成 `YYYY-MM-DDTHH:MM:SS`（UTC，秒精度）。
///
/// 接受 `2026-10-19T01:30:00Z`、`2026-10-19T01:30:00.123+00:00`、`2026-10-19T01:30`；
/// 只接受 UTC（`Z`/`+00:00`/无偏移，无偏移按 UTC 解释），带其它偏移会算错窗口，直接拒绝。
fn normalize_filter_time(text: &str) -> Option<String> {
    let trimmed = text.trim().replace(' ', "T");
    if trimmed.len() < 16 {
        return None;
    }
    let bytes = trimmed.as_bytes();
    let digits = |range: std::ops::Range<usize>| bytes.get(range).is_some_and(|part| part.iter().all(u8::is_ascii_digit));
    if !(digits(0..4) && bytes.get(4) == Some(&b'-') && digits(5..7) && bytes.get(7) == Some(&b'-') && digits(8..10)) {
        return None;
    }
    if bytes.get(10) != Some(&b'T') || !digits(11..13) || bytes.get(13) != Some(&b':') || !digits(14..16) {
        return None;
    }
    // 秒可以省略，且时区后缀可以紧跟分钟：`14:09`、`14:09Z`、`14:09:30`、`14:09:30Z` 都要接受。
    let tail = &trimmed[16..];
    let (seconds, tail) = match tail.strip_prefix(':') {
        Some(after) if after.len() >= 2 && after.as_bytes()[..2].iter().all(u8::is_ascii_digit) => {
            (&after[..2], &after[2..])
        }
        // `14:09` 之后直接是时区后缀或结尾。
        _ => ("00", tail),
    };
    // 位数合法不代表日期合法：`2026-13-19` 这类必须在进 SQL 前拒绝。
    let number = |range: std::ops::Range<usize>| trimmed.get(range).and_then(|part| part.parse::<u32>().ok());
    let (Some(month), Some(day), Some(hour), Some(minute), Some(second)) = (
        number(5..7),
        number(8..10),
        number(11..13),
        number(14..16),
        seconds.parse::<u32>().ok(),
    ) else {
        return None;
    };
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 59
    {
        return None;
    }
    let rest = tail;
    if !rest.is_empty() {
        let rest = rest.trim_start_matches('.');
        let offset_start = rest.find(['Z', 'z', '+', '-']);
        let Some(offset_start) = offset_start else {
            // 形如 `2026-10-19T01:30:00.123`：无偏移，按 UTC。
            let fraction = &rest[..rest.len().min(9)];
            if !fraction.is_empty() && !fraction.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            return Some(format!("{}:{}", &trimmed[..16], seconds));
        };
        let (fraction, offset) = rest.split_at(offset_start);
        if !fraction.is_empty() && !fraction.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        let offset = offset.trim();
        if !(offset == "Z" || offset == "z" || offset == "+00:00" || offset == "+0000" || offset == "-00:00" || offset == "-0000") {
            return None;
        }
    }
    Some(format!("{}:{}", &trimmed[..16], seconds))
}

async fn get_wave(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<DatabaseQuery>,
) -> Response {
    if let Err(response) = require_v2(&state, &headers, "waves.read").await {
        return response;
    }
    let store = match scoped_business(&state, &headers, query.database_id.as_deref()).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    match store.get_wave(&id).await {
        Ok(Some(wave)) => {
            let devices = match store.all_generic("device_communications").await {
                Ok(devices) => devices,
                Err(error) => return store_response(error, true),
            };
            let mut detail = wave_presentation::present(&wave, &devices);
            let saved_cal = store
                .get_generic("wave_calibrations", &id)
                .await
                .ok()
                .flatten()
                .map(|(cal, _)| cal);
            if let Some(cal_idx) = saved_cal
                .as_ref()
                .and_then(|cal| cal["fault_sample_index"].as_u64())
                .filter(|idx| *idx < wave.sample_count)
            {
                detail["fault_sample_index"] = json!(cal_idx);
                if let Some(refl_idx) = saved_cal
                    .as_ref()
                    .and_then(|cal| cal["reflection_sample_index"].as_u64())
                    .filter(|idx| *idx < wave.sample_count)
                {
                    detail["reflection_sample_index"] = json!(refl_idx);
                }
                if let Some(actor) = saved_cal
                    .as_ref()
                    .and_then(|cal| cal["calibrated_by"].as_str())
                {
                    detail["calibrated_by"] = json!(actor);
                }
            } else if wave.integrity == "complete"
                && wave.wave_kind == "traveling_wave_current"
                && wave.channel_count == 1
                && wave.sample_count <= 524_288
            {
                if let Ok(Some(samples)) = store.wave_samples(&id).await {
                    if samples.len() == wave.sample_count as usize {
                        let signal: Vec<f32> =
                            samples.into_iter().map(|value| value as f32).collect();
                        detail["fault_sample_index"] = json!(algorithms::wavehead_index(&signal));
                    }
                }
            }
            Json(detail).into_response()
        },
        Ok(None) => v2(StatusCode::NOT_FOUND, "not_found", "波形不存在"),
        Err(error) => store_response(error, true),
    }
}

/// docx 段 45：查一帧波形的预处理标记（极值钳位、饱和、长零段、低信号）。
///
/// 只读；旧数据（本轮之前入库）没有报告，返回 404 `wave_quality_not_found` 并说明「未留标记」，
/// 不用默认值伪造一份「一切正常」。
async fn wave_quality(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<DatabaseQuery>,
) -> Response {
    if let Err(response) = require_v2(&state, &headers, "waves.read").await {
        return response;
    }
    let store = match scoped_business(&state, &headers, query.database_id.as_deref()).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    match store.get_wave(&id).await {
        Ok(None) => v2(StatusCode::NOT_FOUND, "wave_not_found", "波形不存在"),
        Ok(Some(meta)) => match store.wave_quality(&id).await {
            Ok(Some(report)) => Json(json!({
                "wave_id": id,
                "wave_kind": meta.wave_kind,
                "integration": "docx 段 45",
                "verdict": report["verdict"],
                "flags": report["flags"],
                "checked": report["checked"],
                "clamped": report["clamped"],
                "saturated": report["saturated"],
                "zero_run_max": report["zero_run_max"],
                "nonzero_ratio": report["nonzero_ratio"],
                "policy": report["policy"],
                "created_at": report["created_at"],
                "caliber": domain::wave_quality::WAVE_QUALITY_CALIBER,
            }))
            .into_response(),
            Ok(None) => v2(
                StatusCode::NOT_FOUND,
                "wave_quality_not_found",
                "该波形没有预处理标记：多为本轮之前入库的旧数据，重新入库后才有",
            ),
            Err(error) => store_response(error, true),
        },
        Err(error) => store_response(error, true),
    }
}

async fn wave_sample(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<PageQuery>,
) -> Response {    if let Err(response) = require_v2(&state, &headers, "waves.read").await {
        return response;
    }
    let store = match scoped_business(&state, &headers, query.database_id.as_deref()).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    let index = query.index.unwrap_or(0);
    match store.wave_samples(&id).await {
        Ok(Some(samples)) => match samples.get(index).copied() {
            Some(value) => {
                let meta = store.get_wave(&id).await.ok().flatten();
                let physical = None::<f64>;
                Json(json!({"index": index, "raw_value": value, "physical_value": physical, "sample_rate_hz": meta.and_then(|item| item.sample_rate_hz)})).into_response()
            }
            None => v2(
                StatusCode::UNPROCESSABLE_ENTITY,
                "range",
                "样点索引超出范围",
            ),
        },
        Ok(None) => v2(StatusCode::NOT_FOUND, "not_found", "波形不存在"),
        Err(error) => store_response(error, true),
    }
}

/// 等间隔抽取真实采样点（单相），让前端能在几百点内画出「解码后的真实波形」。
async fn wave_decimated(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<PageQuery>,
) -> Response {
    if let Err(response) = require_v2(&state, &headers, "waves.read").await {
        return response;
    }
    let store = match scoped_business(&state, &headers, query.database_id.as_deref()).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    let target = query.max_bins.unwrap_or(800).clamp(32, 8192);
    match store.wave_samples(&id).await {
        Ok(Some(samples)) => {
            let total = samples.len();
            let step = ((total.max(1) as f64) / (target as f64)).ceil().max(1.0) as usize;
            let points: Vec<i32> = samples.iter().step_by(step).copied().collect();
            let meta = store.get_wave(&id).await.ok().flatten();
            Json(json!({
                "sample_count": total,
                "step": step,
                "points": points,
                "sample_rate_hz": meta.and_then(|item| item.sample_rate_hz),
                "unit": "code"
            }))
            .into_response()
        }
        Ok(None) => v2(StatusCode::NOT_FOUND, "not_found", "波形不存在"),
        Err(error) => store_response(error, true),
    }
}

#[derive(Deserialize)]
struct WaveCalibrationBody {
    fault_sample_index: usize,
    #[serde(default)]
    reflection_sample_index: Option<usize>,
}

/// 保存人工校验后的单条录波新波头样点索引（不点保存时原波头保持不变）。
async fn save_wave_calibration(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<DatabaseQuery>,
    Json(body): Json<WaveCalibrationBody>,
) -> Response {
    let reviewer = match require_v2(&state, &headers, "faults.review").await {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    let store = match scoped_business(&state, &headers, query.database_id.as_deref()).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    let wave = match store.get_wave(&id).await {
        Ok(Some(wave)) => wave,
        Ok(None) => return v2(StatusCode::NOT_FOUND, "not_found", "波形不存在"),
        Err(error) => return store_response(error, true),
    };
    let total = wave.sample_count as usize;
    if total == 0 || body.fault_sample_index >= total {
        return v2(
            StatusCode::UNPROCESSABLE_ENTITY,
            "range",
            "人工标定波头样点超出录波长度范围",
        );
    }
    if let Some(refl) = body.reflection_sample_index {
        if refl >= total {
            return v2(
                StatusCode::UNPROCESSABLE_ENTITY,
                "range",
                "人工标定反射波头样点超出录波长度范围",
            );
        }
    }
    let payload = json!({
        "wave_id": id,
        "fault_sample_index": body.fault_sample_index,
        "reflection_sample_index": body.reflection_sample_index,
        "calibrated_by": reviewer.subject,
        "calibrated_at": Utc::now().to_rfc3339(),
    });
    if let Err(error) = store
        .upsert_generic("wave_calibrations", &id, &payload)
        .await
    {
        return store_response(error, true);
    }
    let _ = store
        .publish_entity_event("wave.ready", &id, &json!({ "wave_id": id }))
        .await;
    Json(payload).into_response()
}

/// 单次查库完成去直流偏置与峰值归一化 `[-1, 1]`，直接输出小端 `f32` 原始字节流（零 JSON 开销）。
async fn wave_f32(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<PageQuery>,
) -> Response {
    if let Err(response) = require_v2(&state, &headers, "waves.read").await {
        return response;
    }
    let store = match scoped_business(&state, &headers, query.database_id.as_deref()).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    match store.wave_samples(&id).await {
        Ok(Some(samples)) => {
            let meta = store.get_wave(&id).await.ok().flatten();
            let saved_cal = store
                .get_generic("wave_calibrations", &id)
                .await
                .ok()
                .flatten()
                .map(|(cal, _)| cal);
            let total = samples.len();
            let mut dc_mean = 0.0_f64;
            if total > 0 {
                let sum: i64 = samples.iter().map(|&v| i64::from(v)).sum();
                dc_mean = (sum as f64) / (total as f64);
            }
            let mut peak_abs = 0.0_f64;
            for &v in &samples {
                let dev = (f64::from(v) - dc_mean).abs();
                if dev > peak_abs {
                    peak_abs = dev;
                }
            }
            let scale = if peak_abs > 1e-9 { peak_abs } else { 1.0 };
            let mut norm_vec = Vec::with_capacity(total);
            let mut bytes = Vec::with_capacity(total * 4);
            let mut tkeo_peak_idx = 0usize;
            let mut max_tkeo = -1.0_f32;

            for &v in &samples {
                let norm = (((f64::from(v) - dc_mean) / scale).clamp(-1.0, 1.0)) as f32;
                norm_vec.push(norm);
                bytes.extend_from_slice(&norm.to_le_bytes());
            }
            if total >= 5 {
                for i in 2..(total - 2) {
                    let x = norm_vec[i];
                    let e = (x * x - norm_vec[i - 1] * norm_vec[i + 1]).abs();
                    if e > max_tkeo {
                        max_tkeo = e;
                        tkeo_peak_idx = i;
                    }
                }
            }

            let fault_idx = saved_cal
                .as_ref()
                .and_then(|cal| cal["fault_sample_index"].as_u64())
                .map(|idx| idx as usize)
                .filter(|&idx| idx < total)
                .or_else(|| {
                    if total > 0 && total <= 524_288 {
                        let raw_f32: Vec<f32> = samples.iter().map(|&v| v as f32).collect();
                        algorithms::wavehead_index(&raw_f32)
                    } else {
                        None
                    }
                });
            let refl_idx = saved_cal
                .as_ref()
                .and_then(|cal| cal["reflection_sample_index"].as_u64())
                .map(|idx| idx as usize)
                .filter(|&idx| idx < total);

            let mut resp_headers = HeaderMap::new();
            resp_headers.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/octet-stream"),
            );
            resp_headers.insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, no-cache"),
            );
            let insert_hdr = |map: &mut HeaderMap, name: &'static str, val: String| {
                if let Ok(hv) = HeaderValue::from_str(&val) {
                    map.insert(name, hv);
                }
            };
            insert_hdr(&mut resp_headers, "x-wave-sample-count", total.to_string());
            insert_hdr(&mut resp_headers, "x-wave-dc-mean", format!("{dc_mean:.6}"));
            insert_hdr(&mut resp_headers, "x-wave-peak-abs", format!("{peak_abs:.6}"));
            insert_hdr(
                &mut resp_headers,
                "x-wave-tkeo-peak-index",
                tkeo_peak_idx.to_string(),
            );
            if let Some(sr) = meta.as_ref().and_then(|m| m.sample_rate_hz) {
                insert_hdr(&mut resp_headers, "x-wave-sample-rate-hz", format!("{sr:.3}"));
            }
            if let Some(ratio) = meta.as_ref().and_then(|m| m.ratio_u32) {
                insert_hdr(&mut resp_headers, "x-wave-ratio-u32", ratio.to_string());
            }
            if let Some(f_idx) = fault_idx {
                insert_hdr(
                    &mut resp_headers,
                    "x-wave-fault-sample-index",
                    f_idx.to_string(),
                );
            }
            if let Some(r_idx) = refl_idx {
                insert_hdr(
                    &mut resp_headers,
                    "x-wave-reflection-sample-index",
                    r_idx.to_string(),
                );
            }
            (StatusCode::OK, resp_headers, bytes).into_response()
        }
        Ok(None) => v2(StatusCode::NOT_FOUND, "not_found", "波形不存在"),
        Err(error) => store_response(error, true),
    }
}

async fn wave_window(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<PageQuery>,
) -> Response {
    if let Err(response) = require_v2(&state, &headers, "waves.read").await {
        return response;
    }
    let store = match scoped_business(&state, &headers, query.database_id.as_deref()).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    match store.wave_samples(&id).await {
        Ok(Some(samples)) => {
            let start = query.start_sample.unwrap_or(0);
            let end = query.end_sample_exclusive.unwrap_or(samples.len());
            let bins = query.max_bins.unwrap_or(2048).clamp(32, 8192);
            let meta = store.get_wave(&id).await.ok().flatten();
            let rate = meta.as_ref().and_then(|item| item.sample_rate_hz);
            let rendered: Vec<Value> = waveform::envelope(&samples, start, end, bins)
                .into_iter()
                .map(|bin| {
                    json!({
                        "start_index": bin.start_index,
                        "end_index_exclusive": bin.end_index_exclusive,
                        "min": bin.min,
                        "max": bin.max,
                        "min_index": bin.min_index,
                        "max_index": bin.max_index,
                    })
                })
                .collect();
            Json(json!({
                "start_sample": start,
                "end_sample_exclusive": end.min(samples.len()),
                "sample_rate_hz": rate,
                "unit": "code",
                "mode": "envelope",
                "bins": rendered,
            }))
            .into_response()
        }
        Ok(None) => v2(StatusCode::NOT_FOUND, "not_found", "波形不存在"),
        Err(error) => store_response(error, true),
    }
}

#[derive(Deserialize)]
struct ComtradeQuery {
    /// `cfg` / `dat` 直接返回单个文件；缺省返回两份文件与元信息的 JSON。
    #[serde(default)]
    part: Option<String>,
    #[serde(default)]
    database_id: Option<String>,
}

/// docx 段 47：把入库波形封装成 COMTRADE 标准文件对（只导出，不改库）。
/// 取装置所属线路名；只影响 COMTRADE 的厂站名，查不到返回 `None`，不影响文件合法性。
pub(crate) async fn line_name_for_device(store: &Store, device_id: &str) -> Option<String> {
    store
        .all_generic("device_communications")
        .await
        .ok()
        .and_then(|records| {
            records
                .iter()
                .find(|record| record.get("device_id").and_then(Value::as_str) == Some(device_id))
                .and_then(|record| record.get("line_name").and_then(Value::as_str))
                .map(str::to_string)
        })
}

async fn wave_comtrade(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<ComtradeQuery>,
) -> Response {
    if let Err(response) = require_v2(&state, &headers, "waves.read").await {
        return response;
    }
    let store = match scoped_business(&state, &headers, query.database_id.as_deref()).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    let wave = match store.get_wave(&id).await {
        Ok(Some(wave)) => wave,
        Ok(None) => return v2(StatusCode::NOT_FOUND, "not_found", "波形不存在"),
        Err(error) => return store_response(error, true),
    };
    let samples = match store.wave_samples(&id).await {
        Ok(Some(samples)) => samples,
        Ok(None) => Vec::new(),
        Err(error) => return store_response(error, true),
    };
    let line_name = line_name_for_device(&store, &wave.device_id).await;
    let files = match comtrade::build(&wave, &samples, line_name.as_deref()) {
        Ok(files) => files,
        Err(error) => {
            return v2(StatusCode::UNPROCESSABLE_ENTITY, error.code(), &error.message());
        }
    };

    match query.part.as_deref() {
        None | Some("") => Json(json!({
            "wave_id": wave.wave_id,
            "device_id": wave.device_id,
            "station": files.station,
            "channel_id": files.channel_id,
            "channel_ids": files.channel_ids,
            "channel_count": files.channel_count(),
            "file_base": files.file_base,
            "format": "COMTRADE 1999 ASCII",
            "sample_count": files.sample_count,
            "sample_rate_hz": files.sample_rate_hz,
            "start_at": files.start_at,
            "cfg": files.cfg,
            "dat": files.dat,
            "cfg_digest": files.cfg_digest,
            "dat_digest": files.dat_digest,
            "caliber": comtrade::COMTRADE_CALIBER,
        }))
        .into_response(),
        Some(part @ ("cfg" | "dat")) => {
            let (body, digest) = if part == "cfg" {
                (&files.cfg, &files.cfg_digest)
            } else {
                (&files.dat, &files.dat_digest)
            };
            (
                [
                    (
                        header::CONTENT_TYPE,
                        HeaderValue::from_static("text/plain; charset=utf-8"),
                    ),
                    (
                        header::CONTENT_DISPOSITION,
                        HeaderValue::from_str(&format!(
                            "attachment; filename=\"{}.{part}\"",
                            files.file_base
                        ))
                        .unwrap_or_else(|_| HeaderValue::from_static("attachment")),
                    ),
                    (
                        header::HeaderName::from_static("x-content-digest"),
                        HeaderValue::from_str(digest).unwrap_or_else(|_| HeaderValue::from_static("")),
                    ),
                ],
                body.clone(),
            )
                .into_response()
        }
        Some(_) => v2(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_part",
            "part 只支持 cfg 或 dat",
        ),
    }
}

#[derive(Deserialize)]
struct TopologyBody {
    expected_version: Option<i64>,
    body: Value,
    #[serde(default)]
    database_id: Option<String>,
}

async fn get_topology(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<DatabaseQuery>,
) -> Response {
    if let Err(response) = require_v2(&state, &headers, "topology.read").await {
        return response;
    }
    let store = match scoped_business(&state, &headers, query.database_id.as_deref()).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    match store.latest_topology().await {
        Ok(Some((version, body))) => {
            Json(json!({"version": version, "body": body})).into_response()
        }
        Ok(None) => Json(json!({"version": 0, "body": {"nodes": [], "edges": []}})).into_response(),
        Err(error) => store_response(error, true),
    }
}

async fn put_topology(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<TopologyBody>,
) -> Response {
    let store = match scoped_business_parts(&state, &headers, None, body.database_id.as_deref(), None).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    if let Err(response) = require_v2(&state, &headers, "topology.write").await {
        return response;
    }
    if let Err(message) = validate_topology(&body.body) {
        return v2(StatusCode::UNPROCESSABLE_ENTITY, "topology", &message);
    }
    match store
        .put_topology(body.expected_version, &body.body)
        .await
    {
        Ok(version) => Json(json!({"version": version})).into_response(),
        Err(error) => store_response(error, true),
    }
}

fn validate_topology(body: &Value) -> Result<(), String> {
    let edges = body
        .get("edges")
        .and_then(|value| value.as_array())
        .cloned()
        .unwrap_or_default();
    for edge in edges {
        if let Some(length) = edge.get("length_km").and_then(|value| value.as_f64()) {
            if length < 0.0 {
                return Err("线路长度不能为负".into());
            }
        }
    }
    Ok(())
}

#[derive(Deserialize, serde::Serialize)]
struct LocationBody {
    #[serde(default)]
    database_id: Option<String>,
    mode: String,
    line_length_km: f64,
    wave_speed_km_per_ms: f64,
    t_a_ms: Option<f64>,
    t_b_ms: Option<f64>,
    t1_ms: Option<f64>,
    t2_ms: Option<f64>,
    endpoint_a: Option<String>,
    endpoint_b: Option<String>,
}

async fn location_job(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<LocationBody>,
) -> Response {
    let store = match scoped_business_parts(&state, &headers, None, body.database_id.as_deref(), None).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    if let Err(response) = require_v2(&state, &headers, "location.write").await {
        return response;
    }
    let request = serde_json::to_value(&body).unwrap_or(json!({}));
    // 缺省时刻不能当成 0 ms：那会把双端结果算成线路中点，或把单端结果算成 0 km。
    let result = match body.mode.as_str() {
        "double" => match (body.t_a_ms, body.t_b_ms) {
            (Some(t_a_ms), Some(t_b_ms)) => algorithms::double_end_by_times(
                body.line_length_km,
                body.wave_speed_km_per_ms,
                t_a_ms,
                t_b_ms,
            )
            .map(|value| {
                json!({
                    "distance_from_a_km": value.distance_from_a_km,
                    "distance_from_b_km": value.distance_from_b_km,
                    "endpoint_a": body.endpoint_a,
                    "endpoint_b": body.endpoint_b,
                    "unit": "km"
                })
            }),
            _ => Err("双端测距缺少 A/B 端到达时刻".to_string()),
        },
        "single" => match (body.t1_ms, body.t2_ms) {
            (Some(t1_ms), Some(t2_ms)) => algorithms::single_end_candidates(
                body.line_length_km,
                body.wave_speed_km_per_ms,
                t1_ms,
                t2_ms,
            )
            .map(|value| {
                json!({
                    "direct_km": value.direct_km,
                    "remote_km": value.remote_km,
                    "unit": "km"
                })
            }),
            _ => Err("单端测距缺少两次波头时刻".to_string()),
        },
        _ => Err("未知测距模式".to_string()),
    };
    let (status, payload) = match result {
        Ok(value) => ("succeeded", value),
        Err(error) => ("failed", json!({"error": error, "distance_km": null})),
    };
    match store
        .create_job("location", &request, None, Some(&payload), status)
        .await
    {
        Ok(job_id) => (
            StatusCode::ACCEPTED,
            Json(json!({"job_id": job_id, "status": status, "result": payload})),
        )
            .into_response(),
        Err(error) => store_response(error, true),
    }
}

#[derive(Debug, Deserialize)]
struct TowerBody {
    tower_no: i64,
    #[serde(default)]
    name: Option<String>,
    distance_km: f64,
}

#[derive(Debug, Deserialize)]
struct TowersPutBody {
    #[serde(default)]
    line_length_km: Option<f64>,
    towers: Vec<TowerBody>,
    #[serde(default)]
    database_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SpanQuery {
    distance_km: Option<f64>,
    #[serde(default)]
    database_id: Option<String>,
}

const TOWER_CALIBER: &str = "杆塔台账按线路维护，每基塔记录距 A 端公里数并严格递增；诊断给出距 A 端后换算为「上一基塔—下一基塔」区间与区间内偏移，台账缺失时不做插值猜测。";

fn tower_points(towers: Vec<TowerBody>) -> Vec<application::TowerPoint> {
    towers
        .into_iter()
        .map(|tower| application::TowerPoint {
            tower_no: tower.tower_no,
            name: tower.name.unwrap_or_default(),
            distance_km: tower.distance_km,
        })
        .collect()
}

/// 按台账把「距 A 端」换算成区间；台账为空返回 `None`。
async fn locate_span_for(
    store: &persistence::Store,
    line_id: &str,
    distance_km: f64,
) -> Option<serde_json::Value> {
    let records = store.list_towers(line_id).await.ok()?;
    if records.is_empty() {
        return None;
    }
    let towers: Vec<application::TowerPoint> = records
        .iter()
        .filter_map(|record| {
            Some(application::TowerPoint {
                tower_no: record.get("tower_no")?.as_i64()?,
                name: record
                    .get("name")
                    .and_then(|value| value.as_str())
                    .unwrap_or_default()
                    .to_string(),
                distance_km: record.get("distance_km")?.as_f64()?,
            })
        })
        .collect();
    let span = application::locate_span(line_id, distance_km, &towers)?;
    serde_json::to_value(span).ok()
}

/// `GET /api/v2/lines/:line_id/towers`：读取整线杆塔台账。
async fn list_line_towers(
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::extract::Path(line_id): axum::extract::Path<String>,
    Query(query): Query<DatabaseQuery>,
) -> Response {
    if let Err(response) = require_v2(&state, &headers, "parameters.read").await {
        return response;
    }
    let store = match scoped_business(&state, &headers, query.database_id.as_deref()).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    match store.list_towers(&line_id).await {
        Ok(towers) => Json(json!({
            "line_id": line_id,
            "towers": towers,
            "total": towers.len(),
            "caliber": TOWER_CALIBER,
        }))
        .into_response(),
        Err(error) => store_response(error, true),
    }
}

/// `PUT /api/v2/lines/:line_id/towers`：整线覆盖写入杆塔台账。
async fn put_line_towers(
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::extract::Path(line_id): axum::extract::Path<String>,
    Json(body): Json<TowersPutBody>,
) -> Response {
    let store = match scoped_business_parts(&state, &headers, None, body.database_id.as_deref(), None).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    let principal = match require_v2(&state, &headers, "parameters.write").await {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    let points = tower_points(body.towers);
    let issues = application::validate_towers(&points, body.line_length_km);
    if !issues.is_empty() {
        let message = issues
            .iter()
            .take(3)
            .map(|issue| {
                format!(
                    "第 {} 条 {}：{}",
                    issue.index + 1,
                    issue.field,
                    issue.message
                )
            })
            .collect::<Vec<_>>()
            .join("；");
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({
                "code": "tower_ledger_invalid",
                "message": message,
                "issues": issues,
            })),
        )
            .into_response();
    }
    let inputs: Vec<persistence::TowerInput> = points
        .iter()
        .map(|point| persistence::TowerInput {
            tower_no: point.tower_no,
            name: point.name.clone(),
            distance_km: point.distance_km,
        })
        .collect();
    match store.replace_towers(&line_id, &inputs).await {
        Ok(total) => {
            let _ = state
                .store
                .append_audit(
                    &principal.subject,
                    &principal.subject,
                    "tower.replace",
                    "line",
                    &line_id,
                    "success",
                    &format!("覆盖杆塔台账：{total} 基"),
                )
                .await;
            let towers = store.list_towers(&line_id).await.unwrap_or_default();
            Json(json!({
                "line_id": line_id,
                "total": total,
                "towers": towers,
                "caliber": TOWER_CALIBER,
            }))
            .into_response()
        }
        Err(error) => store_response(error, true),
    }
}

/// `DELETE /api/v2/lines/:line_id/towers/:tower_no`：删除单基杆塔。
async fn delete_line_tower(
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::extract::Path((line_id, tower_no)): axum::extract::Path<(String, i64)>,
) -> Response {
    let store = match scoped_business(&state, &headers, None).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    let principal = match require_v2(&state, &headers, "parameters.write").await {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    match store.delete_tower(&line_id, tower_no).await {
        Ok(true) => {
            let _ = state
                .store
                .append_audit(
                    &principal.subject,
                    &principal.subject,
                    "tower.delete",
                    "line",
                    &line_id,
                    "success",
                    &format!("删除杆塔 {tower_no}"),
                )
                .await;
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(false) => v2(
            StatusCode::NOT_FOUND,
            "tower_not_found",
            &format!("线路 {line_id} 没有 {tower_no} 号杆塔"),
        ),
        Err(error) => store_response(error, true),
    }
}

/// `GET /api/v2/lines/:line_id/span?distance_km=12.3`：按台账换算故障区间。
async fn line_span_lookup(
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::extract::Path(line_id): axum::extract::Path<String>,
    Query(query): Query<SpanQuery>,
) -> Response {
    let store = match scoped_business(&state, &headers, query.database_id.as_deref()).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    if let Err(response) = require_v2(&state, &headers, "parameters.read").await {
        return response;
    }
    let Some(distance_km) = query.distance_km else {
        return v2(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "缺少 distance_km",
        );
    };
    if !distance_km.is_finite() || distance_km < 0.0 {
        return v2(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "distance_km 必须为非负有限数值",
        );
    }
    match store.list_towers(&line_id).await {
        Ok(towers) if towers.is_empty() => v2(
            StatusCode::NOT_FOUND,
            "no_tower_ledger",
            &format!("线路 {line_id} 尚未维护杆塔台账"),
        ),
        Ok(_) => match locate_span_for(&store, &line_id, distance_km).await {
            Some(span) => Json(json!({"line_id": line_id, "distance_km": distance_km, "span": span, "caliber": TOWER_CALIBER})).into_response(),
            None => v2(
                StatusCode::NOT_FOUND,
                "no_tower_ledger",
                &format!("线路 {line_id} 尚未维护杆塔台账"),
            ),
        },
        Err(error) => store_response(error, true),
    }
}

/// 段 65/88 类型判定口径。
const TYPE_CALIBER: &str = "类型由波形规则判定：峰值/底噪、波头数、脉宽占比、尾部偏移；置信度是规则强度提示，\
不等于物理真值，需人工复核。AI 类型通道预留，当前版本未接入模型。";

fn features_json(features: &application::WaveFeatures) -> serde_json::Value {
    serde_json::json!({
        "sample_count": features.sample_count,
        "baseline": features.baseline,
        "peak": features.peak,
        "noise": features.noise,
        "peak_to_noise": features.peak_to_noise,
        "head_index": features.head_index,
        "pulse_width": features.pulse_width,
        "pulse_width_pct": features.pulse_width_pct,
        "tail_offset_ratio": features.tail_offset_ratio,
        "heads": features.heads,
        "mean_to_rated": features.mean_to_rated,
    })
}

fn classification_json(classification: &application::Classification) -> serde_json::Value {
    serde_json::json!({
        "code": classification.code,
        "label": classification.label,
        "confidence": classification.confidence,
        "source": classification.source,
        "evidence": classification.evidence,
        "ai": {
            "available": classification.ai_available,
            "message": classification.ai_message,
        },
    })
}

/// 调用方没给类型时，按 A 端波形做规则判定（失败不影响诊断主流程）。
async fn infer_fault_type(
    store: &persistence::Store,
    wave_id: &str,
) -> Option<application::Classification> {
    let samples = store.wave_samples(wave_id).await.ok().flatten()?;
    if samples.is_empty() {
        return None;
    }
    Some(application::classify_samples(&samples, None))
}

#[derive(Deserialize)]
struct ClassifyBody {
    #[serde(default)]
    database_id: Option<String>,
    wave_id: String,
    /// 额定电流（安），给了才判「过载」。
    #[serde(default)]
    rated_current_a: Option<f64>,
}

/// docx 817 §4.3 段 65：单份波形做故障类型识别（规则 + AI 预留占位）。
#[derive(Deserialize)]
struct ComputeBatchBody {
    #[serde(default)]
    database_id: Option<String>,
    window_ms: Option<i64>,
    limit: Option<i64>,
    /// docx 段 234：可计算线路是否顺带执行双端诊断（默认执行）。
    #[serde(default)]
    diagnose: Option<bool>,
}

const COMPUTE_REASON_LABELS: &[(&str, &str)] = &[
    ("no_packet", "无可用组包"),
    ("insufficient_waves", "波形不足"),
    ("missing_line_params", "线路参数缺失"),
    ("missing_line_length", "缺少线路长度"),
    ("missing_wave_speed", "缺少波速"),
];

fn compute_reason_label(reason: &str) -> &'static str {
    COMPUTE_REASON_LABELS
        .iter()
        .find(|(code, _)| *code == reason)
        .map(|(_, label)| *label)
        .unwrap_or("参数缺失")
}

fn number_from(value: &serde_json::Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str().and_then(|text| text.trim().parse::<f64>().ok()))
        .filter(|item| item.is_finite())
}

/// 支路参数索引：分支 ID 与名称都作为键，值取 `(length_km, wave_speed)`。
fn branch_index(
    records: &[serde_json::Value],
) -> std::collections::HashMap<String, (Option<f64>, Option<f64>)> {
    let mut index = std::collections::HashMap::new();
    for record in records {
        let Some(object) = record.as_object() else {
            continue;
        };
        let length = object.get("length_km").and_then(number_from);
        let speed = object.get("wave_speed_km_per_ms").and_then(number_from);
        for key in ["branch_id", "id", "name", "trunk_name", "line_id"] {
            if let Some(value) = object.get(key).and_then(|item| item.as_str()) {
                if !value.trim().is_empty() {
                    index.insert(value.trim().to_string(), (length, speed));
                }
            }
        }
    }
    index
}

/// 可计算线路的组包信息：批次判定为「可计算」后用它跑双端诊断。
struct ReadyPacket {
    line_id: String,
    line_name: Option<String>,
    packet_id: String,
    length_km: f64,
    wave_speed_km_per_ms: f64,
    wave_ids: Vec<String>,
    occurred_at: Option<String>,
}

/// 组包里按时间排序的波形 ID 列表。
fn packet_wave_ids(record: &serde_json::Value) -> Vec<String> {
    record
        .get("wave_ids")
        .and_then(|item| item.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// 执行计算批次：按线路判定可计算/暂停，暂停线路隔离但不影响其他线路。
async fn compute_batch_run(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<ComputeBatchBody>,
) -> Response {
    let store = match scoped_business_parts(&state, &headers, None, body.database_id.as_deref(), None).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    let principal = match require_v2(&state, &headers, "analysis.run").await {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    let window_ms = body.window_ms.unwrap_or(60_000).clamp(1_000, 86_400_000);
    let limit = body.limit.unwrap_or(50).clamp(1, 200);
    let packets = match store.list_packets(0, limit).await {
        Ok(page) => page,
        Err(error) => return store_response(error, true),
    };
    let branches = store.all_generic("branches").await.unwrap_or_default();
    let index = branch_index(&branches);
    let mut seen: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut decisions: Vec<application::LineDecision> = Vec::new();
    let mut ready_packets: Vec<ReadyPacket> = Vec::new();
    for record in &packets.records {
        let line_id = record
            .get("line_id")
            .and_then(|item| item.as_str())
            .map(str::trim)
            .filter(|item| !item.is_empty())
            .unwrap_or("未分配线路")
            .to_string();
        if !seen.insert(line_id.clone()) {
            continue;
        }
        let line_name = record
            .get("line_name")
            .and_then(|item| item.as_str())
            .map(str::to_string);
        let packet_id = record.get("packet_id").and_then(|item| item.as_str());
        let wave_count = record
            .get("wave_count")
            .and_then(|item| item.as_i64())
            .unwrap_or(0);
        let params = index.get(&line_id).copied();
        let input = application::LineInput {
            line_id: &line_id,
            line_name: line_name.as_deref(),
            packet_id,
            wave_count,
            length_km: params.and_then(|(length, _)| length),
            wave_speed_km_per_ms: params.and_then(|(_, speed)| speed),
        };
        decisions.push(application::decide_compute_line(&input));
        // docx 段 234：可计算线路顺带进入双端诊断（参数、组包、波形都齐了才登记）。
        if let (Some(decision), Some(packet_id), Some(length), Some(speed)) = (
            decisions.last(),
            packet_id,
            input.length_km,
            input.wave_speed_km_per_ms,
        ) {
            if decision.status == application::COMPUTE_READY {
                ready_packets.push(ReadyPacket {
                    line_id: line_id.clone(),
                    line_name: line_name.clone(),
                    packet_id: packet_id.to_string(),
                    length_km: length,
                    wave_speed_km_per_ms: speed,
                    wave_ids: packet_wave_ids(record),
                    occurred_at: record
                        .get("window_start")
                        .and_then(|item| item.as_str())
                        .map(str::to_string),
                });
            }
        }
    }
    let (ready, paused, isolated) = application::summarize_compute_batch(&decisions);
    let status = if paused == 0 {
        "succeeded"
    } else if ready == 0 {
        "paused"
    } else {
        "partial"
    };
    let batch_id = uuid::Uuid::new_v4().to_string();
    let created_at = Utc::now().to_rfc3339();
    let actor = principal.subject.clone();
    if let Err(error) = store
        .insert_compute_batch(
            &batch_id,
            window_ms,
            status,
            decisions.len() as i64,
            ready,
            paused,
            &actor,
            &created_at,
        )
        .await
    {
        return store_response(error, true);
    }
    for decision in &decisions {
        let item_status = if decision.status == application::COMPUTE_READY {
            "ready"
        } else {
            "paused"
        };
        if let Err(error) = store
            .insert_compute_batch_item(
                &batch_id,
                &decision.line_id,
                decision.line_name.as_deref(),
                decision.packet_id.as_deref(),
                decision.wave_count,
                item_status,
                decision.reason,
                Some(decision.message.as_str()),
            )
            .await
        {
            return store_response(error, true);
        }
    }
    let _ = store
        .finish_compute_batch(&batch_id, status, ready, paused, &created_at)
        .await;
    // docx 段 234：可计算线路真正落双端诊断，而不是只统计「可计算」。
    let run_diagnosis = body.diagnose.unwrap_or(true);
    let mut diagnoses: std::collections::BTreeMap<String, serde_json::Value> =
        std::collections::BTreeMap::new();
    let mut diagnosed = 0i64;
    let mut diagnosis_failed = 0i64;
    if run_diagnosis {
        for packet in &ready_packets {
            if packet.wave_ids.len() < 2 {
                diagnoses.insert(
                    packet.line_id.clone(),
                    json!({
                        "attempted": false,
                        "status": "skipped",
                        "reason": "packet_not_diagnosable",
                        "message": format!(
                            "组包 {} 只有 {} 条波形，双端诊断至少要 2 条",
                            packet.packet_id,
                            packet.wave_ids.len()
                        ),
                    }),
                );
                continue;
            }
            let request = application::DoubleEndRequest {
                line_id: packet.line_id.clone(),
                line_name: packet
                    .line_name
                    .clone()
                    .unwrap_or_else(|| packet.line_id.clone()),
                line_length_km: packet.length_km,
                wave_speed_km_per_ms: packet.wave_speed_km_per_ms,
                endpoint_a_wave: packet.wave_ids[0].clone(),
                endpoint_b_wave: packet.wave_ids[1].clone(),
                fault_type: None,
                occurred_at: packet.occurred_at.clone(),
                requested_by: actor.clone(),
            };
            match application::run_double_end(&store, request).await {
                Ok(outcome) => {
                    let diagnosis_status = outcome.status.as_str().to_string();
                    let packet_status = if outcome.status == application::DiagnosisStatus::Succeeded
                    {
                        "diagnosed"
                    } else {
                        "diagnosis_failed"
                    };
                    let _ = store
                        .set_packet_diagnosis(
                            &packet.packet_id,
                            packet_status,
                            Some(&outcome.job_id),
                        )
                        .await;
                    let span = match outcome.distance_from_a_km {
                        Some(distance) => {
                            locate_span_for(&store, &packet.line_id, distance).await
                        }
                        None => None,
                    };
                    if let (Some(mut span_value), Some(record_id)) =
                        (span.clone(), outcome.record_id.clone())
                    {
                        if let Some(object) = span_value.as_object_mut() {
                            object.insert("record_id".into(), json!(record_id));
                        }
                        let _ = store.save_fault_span(&span_value).await;
                    }
                    if outcome.status == application::DiagnosisStatus::Succeeded {
                        diagnosed += 1;
                    } else {
                        diagnosis_failed += 1;
                    }
                    diagnoses.insert(
                        packet.line_id.clone(),
                        json!({
                            "attempted": true,
                            "status": diagnosis_status,
                            "job_id": outcome.job_id,
                            "record_id": outcome.record_id,
                            "distance_from_a_km": outcome.distance_from_a_km,
                            "confidence": outcome.confidence,
                            "reason": outcome.reason,
                            "span": span,
                            "packet_id": packet.packet_id,
                            "endpoint_a_wave": packet.wave_ids[0],
                            "endpoint_b_wave": packet.wave_ids[1],
                        }),
                    );
                }
                Err(application::DiagnosisError::Invalid(message)) => {
                    diagnosis_failed += 1;
                    diagnoses.insert(
                        packet.line_id.clone(),
                        json!({
                            "attempted": true,
                            "status": "failed",
                            "reason": "invalid_request",
                            "message": message,
                            "packet_id": packet.packet_id,
                        }),
                    );
                }
                Err(application::DiagnosisError::Store(error)) => {
                    diagnosis_failed += 1;
                    diagnoses.insert(
                        packet.line_id.clone(),
                        json!({
                            "attempted": true,
                            "status": "failed",
                            "reason": "store_error",
                            "message": error.to_string(),
                            "packet_id": packet.packet_id,
                        }),
                    );
                }
            }
        }
    }
    // docx 段 234：诊断结果落库，刷新页面后列表/明细仍能看到「诊断成功 · 距 A …」。
    let _ = store
        .update_compute_batch_diagnosis(&batch_id, run_diagnosis, diagnosed, diagnosis_failed)
        .await;
    for (line_id, diagnosis) in &diagnoses {
        let _ = store
            .set_compute_batch_item_diagnosis(&batch_id, line_id, diagnosis)
            .await;
    }
    let detail = match store.get_compute_batch(&batch_id).await {
        Ok(Some(value)) => value,
        Ok(None) => serde_json::json!({"batch_id": batch_id}),
        Err(error) => return store_response(error, true),
    };
    let mut payload = detail.clone();
    if let Some(object) = payload.as_object_mut() {
        object.insert("window_ms".to_string(), serde_json::json!(window_ms));
        object.insert("isolated_lines".to_string(), serde_json::json!(isolated));
        object.insert("diagnose".to_string(), serde_json::json!(run_diagnosis));
        object.insert("diagnosed".to_string(), serde_json::json!(diagnosed));
        object.insert(
            "diagnosis_failed".to_string(),
            serde_json::json!(diagnosis_failed),
        );
        object.insert(
            "diagnosis_skipped".to_string(),
            serde_json::json!(ready - diagnosed - diagnosis_failed),
        );
        object.insert(
            "items".to_string(),
            serde_json::Value::Array(
                decisions
                    .iter()
                    .map(|decision| {
                        serde_json::json!({
                            "line_id": decision.line_id,
                            "line_name": decision.line_name,
                            "packet_id": decision.packet_id,
                            "wave_count": decision.wave_count,
                            "status": if decision.status == application::COMPUTE_READY { "ready" } else { "paused" },
                            "reason": decision.reason,
                            "reason_label": decision.reason.map(compute_reason_label),
                            "message": decision.message,
                            "diagnosis": diagnoses.get(decision.line_id.as_str()).cloned().unwrap_or(serde_json::Value::Null),
                        })
                    })
                    .collect(),
            ),
        );
    }
    let _ = state
        .store
        .append_audit(
            &actor,
            &actor,
            "compute.batch",
            "compute_batch",
            &batch_id,
            "success",
            &format!(
                "计算批次：{} 条线路，可计算 {}，暂停 {}，诊断成功 {}，诊断失败 {}",
                decisions.len(),
                ready,
                paused,
                diagnosed,
                diagnosis_failed
            ),
        )
        .await;
    (StatusCode::CREATED, Json(payload)).into_response()
}

async fn compute_batch_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<PageQuery>,
) -> Response {
    if let Err(response) = require_v2(&state, &headers, "analysis.read").await {
        return response;
    }
    let store = match scoped_business(&state, &headers, query.database_id.as_deref()).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    let limit = query.limit.unwrap_or(20).clamp(1, 100);
    let offset = query.offset.unwrap_or(0).max(0);
    match store.list_compute_batches(limit, offset).await {
        Ok(page) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "records": page.records,
                "total": page.total,
                "caliber": "批次按线路判定：参数缺失或波形不足的线路暂停并隔离，其余线路照常计算。",
            })),
        )
            .into_response(),
        Err(error) => store_response(error, true),
    }
}

async fn compute_batch_detail(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(batch_id): Path<String>,
) -> Response {
    let store = match scoped_business(&state, &headers, None).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    if let Err(response) = require_v2(&state, &headers, "analysis.read").await {
        return response;
    }
    match store.get_compute_batch(&batch_id).await {
        Ok(Some(value)) => (StatusCode::OK, Json(value)).into_response(),
        Ok(None) => v2(StatusCode::NOT_FOUND, "batch_not_found", "计算批次不存在"),
        Err(error) => store_response(error, true),
    }
}

async fn compute_isolated_lines(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let store = match scoped_business(&state, &headers, None).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    if let Err(response) = require_v2(&state, &headers, "analysis.read").await {
        return response;
    }
    match store.isolated_lines().await {
        Ok(records) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "records": records,
                "caliber": "隔离线路取自最近一次暂停判定；参数补齐后重新执行批次即可恢复。",
            })),
        )
            .into_response(),
        Err(error) => store_response(error, true),
    }
}

async fn diagnosis_classify(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<ClassifyBody>,
) -> Response {
    let store = match scoped_business_parts(&state, &headers, None, body.database_id.as_deref(), None).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    if let Err(response) = require_v2(&state, &headers, "analysis.run").await {
        return response;
    }
    if body.wave_id.trim().is_empty() {
        return v2(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "wave_id 不能为空",
        );
    }
    let samples = match store.wave_samples(&body.wave_id).await {
        Ok(Some(samples)) => samples,
        Ok(None) => return v2(StatusCode::NOT_FOUND, "wave_not_found", "波形不存在"),
        Err(error) => return store_response(error, true),
    };
    if samples.is_empty() {
        return v2(
            StatusCode::UNPROCESSABLE_ENTITY,
            "empty_wave",
            "该波形没有样点，无法判定故障类型",
        );
    }
    let features = application::with_rated_current(
        application::extract_features(&samples),
        &samples,
        body.rated_current_a,
    );
    let classification = application::classify_by_rules(&features);
    Json(json!({
        "wave_id": body.wave_id,
        "code": classification.code,
        "label": classification.label,
        "confidence": classification.confidence,
        "source": classification.source,
        "evidence": classification.evidence,
        "ai": {
            "available": classification.ai_available,
            "message": classification.ai_message,
        },
        "features": features_json(&features),
        "sample_count": samples.len(),
        "rated_current_a": body.rated_current_a,
        "caliber": TYPE_CALIBER,
    }))
    .into_response()
}

#[derive(Deserialize)]
struct DiagnosisBody {
    #[serde(default)]
    database_id: Option<String>,
    line_id: String,
    #[serde(default)]
    line_name: Option<String>,
    line_length_km: f64,
    wave_speed_km_per_ms: f64,
    /// 诊断模式：`double`（默认）或 `single`。
    #[serde(default)]
    mode: Option<String>,
    endpoint_a_wave: String,
    /// 双端必填；单端必须留空。
    #[serde(default)]
    endpoint_b_wave: Option<String>,
    #[serde(default)]
    fault_type: Option<String>,
    #[serde(default)]
    occurred_at: Option<String>,
    /// 单端专用：第二个波头的相对能量门限（0~1）。
    #[serde(default)]
    second_head_ratio: Option<f32>,
    /// 单端专用：两个波头的最小间隔（毫秒）。
    #[serde(default)]
    min_separation_ms: Option<f64>,
}

/// docx 817 §3.3：双端定位诊断执行体。
///
/// 参数或数据问题（缺 GPS 时标、越界、波形不全）返回 202 + `status=failed` 的任务记录，
/// 由任务表与审计表留痕，便于复核与复盘；只有数据库故障才是 4xx/5xx。
async fn diagnosis_job(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<DiagnosisBody>,
) -> Response {
    let store = match scoped_business_parts(&state, &headers, None, body.database_id.as_deref(), None).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    let principal = match require_v2(&state, &headers, "analysis.run").await {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    // 段 65/88：调用方显式给类型时以调用方为准，否则按 A 端波形做规则判定并落库判定依据。
    let caller_type = body
        .fault_type
        .clone()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let inferred = if caller_type.is_none() {
        infer_fault_type(&store, &body.endpoint_a_wave).await
    } else {
        None
    };
    let effective_fault_type = match (&caller_type, &inferred) {
        (Some(value), _) => Some(value.clone()),
        (None, Some(classification)) if classification.source == application::SOURCE_RULES => {
            Some(classification.label.clone())
        }
        _ => None,
    };
    let type_judgement = inferred.as_ref().map(classification_json);
    let mode = body.mode.as_deref().unwrap_or("double").trim().to_string();
    let endpoint_b = body
        .endpoint_b_wave
        .clone()
        .filter(|value| !value.trim().is_empty());
    match mode.as_str() {
        "single" => {
            if endpoint_b.is_some() {
                return v2(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "invalid_request",
                    "单端诊断只能给一份波形：请留空 endpoint_b_wave",
                );
            }
            let request = application::SingleEndRequest {
                line_id: body.line_id.clone(),
                line_name: body.line_name.clone(),
                line_length_km: body.line_length_km,
                wave_speed_km_per_ms: body.wave_speed_km_per_ms,
                wave: body.endpoint_a_wave.clone(),
                fault_type: effective_fault_type.clone(),
                occurred_at: body.occurred_at.clone(),
                requested_by: principal.subject.clone(),
                second_head_ratio: body.second_head_ratio,
                min_separation_ms: body.min_separation_ms,
            };
            return match application::run_single_end(&store, request).await {
                Ok(outcome) => {
                    // 单端候选各带一份区间定位：同一份录波两个候选落在不同杆塔区间是正常现象。
                    let mut candidates = Vec::with_capacity(outcome.candidates.len());
                    for candidate in &outcome.candidates {
                        let span = locate_span_for(
                            &store,
                            &body.line_id,
                            candidate.distance_from_a_km,
                        )
                        .await;
                        candidates.push(json!({
                            "model": candidate.model,
                            "distance_from_a_km": candidate.distance_from_a_km,
                            "distance_from_b_km": candidate.distance_from_b_km,
                            "span": span,
                        }));
                    }
                    (
                        StatusCode::ACCEPTED,
                        Json(json!({
                            "job_id": outcome.job_id,
                            "mode": "single",
                            "status": outcome.status,
                            "candidates": candidates,
                            "ambiguous": true,
                            "review_required": outcome.status == "succeeded",
                            "reason": outcome.reason,
                            "evidence": outcome.evidence,
                            "fault_type": effective_fault_type.clone(),
                            "type_judgement": type_judgement.clone(),
                        })),
                    )
                        .into_response()
                }
                Err(application::DiagnosisError::Invalid(message)) => {
                    v2(StatusCode::UNPROCESSABLE_ENTITY, "invalid_request", &message)
                }
                Err(application::DiagnosisError::Store(error)) => store_response(error, true),
            };
        }
        "double" => {}
        other => {
            return v2(
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_request",
                &format!("mode 只支持 double 或 single，收到 {other}"),
            )
        }
    }
    let Some(endpoint_b_wave) = endpoint_b else {
        return v2(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "双端诊断需要 endpoint_b_wave",
        );
    };
    let request = application::DoubleEndRequest {
        line_id: body.line_id.clone(),
        line_name: body.line_name.clone().unwrap_or_else(|| body.line_id.clone()),
        line_length_km: body.line_length_km,
        wave_speed_km_per_ms: body.wave_speed_km_per_ms,
        endpoint_a_wave: body.endpoint_a_wave.clone(),
        endpoint_b_wave,
        fault_type: effective_fault_type.clone(),
        occurred_at: body.occurred_at.clone(),
        requested_by: principal.subject.clone(),
    };
    match application::run_double_end(&store, request).await {
        Ok(outcome) => {
            let span = match outcome.distance_from_a_km {
                Some(distance) if !body.line_id.is_empty() => {
                    locate_span_for(&store, &body.line_id, distance).await
                }
                _ => None,
            };
            if let (Some(mut span), Some(record_id)) = (span.clone(), outcome.record_id.clone()) {
                if let Some(object) = span.as_object_mut() {
                    object.insert("record_id".into(), json!(record_id));
                }
                let _ = store.save_fault_span(&span).await;
            }
            if let (Some(classification), Some(record_id)) =
                (inferred.as_ref(), outcome.record_id.as_deref())
            {
                let _ = store
                    .save_fault_type_judgement(
                        record_id,
                        &classification.code,
                        &classification.label,
                        &classification.source,
                        classification.confidence,
                        &classification.evidence,
                    )
                    .await;
            }
            (
                StatusCode::ACCEPTED,
                Json(json!({
                    "job_id": outcome.job_id,
                    "status": outcome.status.as_str(),
                    "record_id": outcome.record_id,
                    "distance_from_a_km": outcome.distance_from_a_km,
                    "distance_from_b_km": outcome.distance_from_b_km,
                    "confidence": outcome.confidence,
                    "reason": outcome.reason,
                    "evidence": outcome.evidence,
                    "span": span,
                    "fault_type": effective_fault_type,
                    "type_judgement": type_judgement,
                })),
            )
                .into_response()
        }
        Err(application::DiagnosisError::Invalid(message)) => {
            v2(StatusCode::UNPROCESSABLE_ENTITY, "invalid_request", &message)
        }
        Err(application::DiagnosisError::Store(error)) => store_response(error, true),
    }
}

#[derive(Deserialize)]
struct ConfirmCandidateBody {
    #[serde(default)]
    database_id: Option<String>,
    /// 候选模型：`direct_fault_reflection` 或 `remote_end_reflection`。
    candidate: String,
    #[serde(default)]
    fault_type: Option<String>,
    #[serde(default)]
    occurred_at: Option<String>,
    #[serde(default)]
    note: Option<String>,
}

/// 单端候选复核：把人工选定的候选写成 `status=confirmed` 的故障记录。
///
/// 单端执行体刻意不写故障记录（一份录波两个候选），只有人明确选模型才转正。
async fn confirm_diagnosis_candidate(
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::extract::Path(job_id): axum::extract::Path<String>,
    Json(body): Json<ConfirmCandidateBody>,
) -> Response {
    let store = match scoped_business_parts(&state, &headers, None, body.database_id.as_deref(), None).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    let principal = match require_v2(&state, &headers, "faults.review").await {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    let request = application::ConfirmSingleEndRequest {
        job_id: job_id.clone(),
        candidate: body.candidate.clone(),
        fault_type: body.fault_type.clone(),
        occurred_at: body.occurred_at.clone(),
        note: body.note.clone(),
        requested_by: principal.subject.clone(),
    };
    match application::confirm_single_end(&store, request).await {
        Ok(confirmation) => (
            StatusCode::CREATED,
            Json(json!({
                "record_id": confirmation.record_id,
                "job_id": confirmation.job_id,
                "candidate": confirmation.candidate,
                "line_id": confirmation.line_id,
                "distance_from_a_km": confirmation.distance_from_a_km,
                "distance_from_b_km": confirmation.distance_from_b_km,
                "occurred_at": confirmation.occurred_at,
                "status": "confirmed",
            })),
        )
            .into_response(),
        Err(application::ConfirmError::NotFound(message)) => {
            v2(StatusCode::NOT_FOUND, "not_found", &message)
        }
        Err(application::ConfirmError::Invalid(message)) => {
            v2(StatusCode::UNPROCESSABLE_ENTITY, "invalid_request", &message)
        }
        Err(application::ConfirmError::Store(error)) => store_response(error, true),
    }
}

#[derive(Deserialize)]
struct FilterBody {
    wave_id: String,
    algorithm_id: String,
    request_generation: i64,
    #[serde(default)]
    database_id: Option<String>,
}

async fn filter_job(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<DatabaseQuery>,
    Json(body): Json<FilterBody>,
) -> Response {
    if let Err(response) = require_v2(&state, &headers, "analysis.run").await {
        return response;
    }
    let store = match scoped_business_parts(
        &state,
        &headers,
        query.database_id.as_deref(),
        body.database_id.as_deref(),
        None,
    )
    .await
    {
        Ok(store) => store,
        Err(response) => return response,
    };
    let samples = match store.wave_samples(&body.wave_id).await {
        Ok(Some(samples)) => samples,
        Ok(None) => return v2(StatusCode::NOT_FOUND, "not_found", "波形不存在"),
        Err(error) => return store_response(error, true),
    };
    let float_samples: Vec<f32> = samples.iter().map(|value| *value as f32).collect();
    let filtered = match body.algorithm_id.as_str() {
        "mean_detrend_legacy" => algorithms::mean_detrend(&float_samples),
        "teager_energy" => algorithms::teager_energy(&float_samples),
        "morphology_open_close" => algorithms::morphology_open_close(&float_samples, 1),
        "gaussian_wavelet_detail" => algorithms::gaussian_detail(&float_samples),
        _ => {
            return v2(
                StatusCode::UNPROCESSABLE_ENTITY,
                "algorithm",
                "未知滤波算法",
            )
        }
    };
    let result = json!({"generation": body.request_generation, "samples": filtered, "algorithm_id": body.algorithm_id});
    match store
        .create_job(
            "filter",
            &json!({"wave_id": body.wave_id, "algorithm_id": body.algorithm_id}),
            None,
            Some(&result),
            "succeeded",
        )
        .await
    {
        Ok(job_id) => (
            StatusCode::ACCEPTED,
            Json(json!({"job_id": job_id, "status": "succeeded", "result": result})),
        )
            .into_response(),
        Err(error) => store_response(error, true),
    }
}

async fn get_job(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    let store = match scoped_business(&state, &headers, None).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    if let Err(response) = require_v2(&state, &headers, "jobs.read").await {
        return response;
    }
    match store.get_job(&id).await {
        Ok(Some(job)) => Json(job).into_response(),
        Ok(None) => v2(StatusCode::NOT_FOUND, "not_found", "任务不存在"),
        Err(error) => store_response(error, true),
    }
}

/// 取消通用任务：`cancelled` 是逻辑终态，不表示执行器已经停止，也不补造结果。
///
/// 契约用响应头 `X-Job-Cancel` 区分「这次接受」与「早就取消过」，成功或失败后取消是 409。
async fn cancel_job(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    let store = match scoped_business(&state, &headers, None).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    if let Err(response) = require_v2(&state, &headers, "jobs.cancel").await {
        return response;
    }
    let principal = match crate::auth::session_principal_v2(&state, &headers).await {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    let outcome = store.cancel_job(&id, "用户取消").await;
    let header = match outcome {
        Ok(persistence::JobCancelOutcome::Accepted) => "accepted",
        Ok(persistence::JobCancelOutcome::AlreadyCancelled) => "already_cancelled",
        Ok(persistence::JobCancelOutcome::Rejected) => {
            return v2(
                StatusCode::CONFLICT,
                "job_cancel_rejected",
                "任务已经成功或失败，不能取消",
            )
        }
        Ok(persistence::JobCancelOutcome::NotFound) => {
            return v2(StatusCode::NOT_FOUND, "not_found", "任务不存在")
        }
        Err(error) => return store_response(error, true),
    };
    let snapshot = match store.get_job(&id).await {
        Ok(Some(snapshot)) => snapshot,
        Ok(None) => {
            return v2(StatusCode::NOT_FOUND, "not_found", "任务不存在");
        }
        Err(error) => return store_response(error, true),
    };
    let _ = state
        .store
        .append_audit(
            &principal.subject,
            &principal.subject,
            "job.cancel",
            "job",
            &id,
            "success",
            if header == "accepted" { "取消已持久化" } else { "重复取消，状态未变" },
        )
        .await;
    let mut response = Json(snapshot).into_response();
    if let Ok(value) = axum::http::HeaderValue::from_str(header) {
        response.headers_mut().insert("X-Job-Cancel", value);
    }
    response
}

async fn export_faults(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<PageQuery>,
) -> Response {
    if let Err(response) = require_v2(&state, &headers, "exports.create").await {
        return response;
    }
    // 列表接口单页上限 1000。导出必须按页读完，否则超过 1000 条的故障会被静默丢掉。
    const PAGE: i64 = 1000;
    let mut offset = 0_i64;
    let mut csv = String::from("记录编号,时间,线路,类型,距A端公里,状态\n");
    loop {
        match state
            .store
            .list_faults(
                query.line_id.as_deref(),
                query.line.as_deref(),
                query.fault_type.as_deref(),
                query.status.as_deref(),
                query.start_at.as_deref(),
                query.end_at.as_deref(),
                offset,
                PAGE,
            )
            .await
        {
            Ok(page) => {
                if page.records.is_empty() {
                    break;
                }
                for record in &page.records {
                    csv.push_str(&format!(
                        "{},{},{},{},{},{}\n",
                        record.record_id,
                        record.occurred_at,
                        record.line,
                        record.fault_type,
                        record
                            .distance_a_km
                            .map(|v| v.to_string())
                            .unwrap_or_else(|| "—".into()),
                        record.status
                    ));
                }
                offset += page.records.len() as i64;
                if offset >= page.total {
                    break;
                }
            }
            Err(error) => return store_response(error, true),
        }
    }
    (
        [(axum::http::header::CONTENT_TYPE, "text/csv; charset=utf-8")],
        csv,
    )
        .into_response()
}

async fn events(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<PageQuery>,
) -> Response {
    if let Err(response) = require_v2(&state, &headers, "events.read").await {
        return response;
    }
    let store = match scoped_business(&state, &headers, query.database_id.as_deref()).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    // 契约 events（openapi-v2.yaml:2288）：缺省位点只推订阅之后的新事件；格式不合法 422；
    // 位点过期先发 resync_required(cursor_expired) 再按最新位点续推。
    let mut cursor: Option<String> = None;
    let mut resync: Option<&'static str> = None;
    if let Some(after) = query.after.as_deref() {
        if uuid::Uuid::parse_str(after).is_err() {
            return v2(
                StatusCode::UNPROCESSABLE_ENTITY,
                "cursor_invalid",
                "cursor 格式不合法",
            );
        }
        match store.event_cursor_exists(after).await {
            Ok(true) => cursor = Some(after.to_string()),
            Ok(false) => resync = Some("cursor_expired"),
            Err(error) => return store_response(error, true),
        }
    }
    if resync.is_some() || cursor.is_none() {
        match store.latest_event_cursor().await {
            Ok(latest) => cursor = latest,
            Err(error) => return store_response(error, true),
        }
    }
    let stream = event_stream(store, cursor, resync);
    Sse::new(stream)
        .keep_alive(
            KeepAlive::new()
                .interval(EVENT_KEEPALIVE_INTERVAL)
                .text("keep-alive"),
        )
        .into_response()
}

/// 事件流轮询间隔。契约要求秒级推送，未规定帧间隔。
const EVENT_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(1_000);
/// 心跳间隔；客户端断线判断依赖它。
const EVENT_KEEPALIVE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(15);

struct EventStreamState {
    store: persistence::StoreLease,
    cursor: Option<String>,
    pending: std::collections::VecDeque<String>,
    resync: Option<&'static str>,
}

/// 契约 `progress_coalescing`：进度类事件可合并，只保留同实体最后一条。
/// `final_events_guaranteed`（wave.ready/wave.failed/review.changed/job.changed）不合并。
fn coalesce_progress(records: Vec<Value>) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::with_capacity(records.len());
    for record in records {
        let event_type = record
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if event_type != "wave.receiving" {
            out.push(record);
            continue;
        }
        let entity_id = record
            .get("entity_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if let Some(position) = out.iter().position(|existing| {
            existing.get("type").and_then(Value::as_str) == Some("wave.receiving")
                && existing.get("entity_id").and_then(Value::as_str)
                    == Some(entity_id.as_str())
        }) {
            out.remove(position);
        }
        out.push(record);
    }
    out
}

fn event_stream(
    store: persistence::StoreLease,
    cursor: Option<String>,
    resync: Option<&'static str>,
) -> impl futures_util::Stream<Item = Result<Event, std::convert::Infallible>> {
    let initial = EventStreamState {
        store,
        cursor,
        pending: std::collections::VecDeque::new(),
        resync,
    };
    futures_util::stream::unfold(initial, |mut streaming| async move {
        loop {
            if let Some(reason) = streaming.resync.take() {
                let item = json!({
                    "type": "resync_required",
                    "cursor": streaming.cursor.clone().unwrap_or_default(),
                    "occurred_at": Utc::now().to_rfc3339(),
                    "reason": reason,
                });
                return Some((Ok(Event::default().data(item.to_string())), streaming));
            }
            if let Some(payload) = streaming.pending.pop_front() {
                return Some((Ok(Event::default().data(payload)), streaming));
            }
            tokio::time::sleep(EVENT_POLL_INTERVAL).await;
            match streaming
                .store
                .list_events_after(streaming.cursor.as_deref())
                .await
            {
                Ok(records) => {
                    if records.is_empty() {
                        continue;
                    }
                    let batch = coalesce_progress(records);
                    if let Some(last_cursor) = batch
                        .last()
                        .and_then(|record| record.get("cursor"))
                        .and_then(Value::as_str)
                    {
                        streaming.cursor = Some(last_cursor.to_string());
                    }
                    for record in batch {
                        streaming.pending.push_back(record.to_string());
                    }
                }
                // 数据库暂时不可用时不终止流：客户端按契约靠心跳存活并重连。
                Err(_) => continue,
            }
        }
    })
}

#[derive(Deserialize)]
struct PreviewBody {
    hex: String,
    now_ms: Option<i64>,
}

async fn protocol_preview(
    State(_state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<PreviewBody>,
) -> Response {
    if let Err(response) = require_v2(&_state, &headers, "waves.read").await {
        return response;
    }
    let bytes = match decode_hex(&body.hex) {
        Ok(bytes) => bytes,
        Err(message) => return v2(StatusCode::UNPROCESSABLE_ENTITY, "hex", &message),
    };
    let mut parser = protocol_core::FrameParser::new();
    let frames = match parser.feed(&bytes) {
        Ok(frames) => frames,
        Err(error) => {
            return v2(
                StatusCode::UNPROCESSABLE_ENTITY,
                "buffer",
                &format!("接收缓冲超限 {}", error.limit_bytes),
            )
        }
    };
    let mut sequence = protocol_core::MonitorSequenceContext::new();
    let mut out = Vec::new();
    for frame in frames {
        let (validation, decision) =
            protocol_core::decide_ack(frame, Some(&mut sequence), body.now_ms.unwrap_or(0));
        out.push(json!({
            "frame_type": validation.frame.frame_type,
            "packet_type": validation.frame.packet_type,
            "device_id": validation.frame.device_id,
            "device_raw_hex": hex_encode(&validation.frame.device_raw),
            "ack_hex": decision.bytes.as_ref().map(|bytes| hex_encode(bytes)),
            "error_code": validation.error_code,
            "samples": validation.monitor.as_ref().map(|item| &item.samples),
            "encoding": validation.monitor.as_ref().map(|item| format!("{:?}", item.encoding)),
            "sample_rate_hz": validation.monitor.as_ref().map(|item| item.sample_rate_hz),
            "ratio_u32": validation.monitor.as_ref().map(|item| item.ratio_u32),
            "channel_count": validation.monitor.as_ref().map(|item| item.channel_count),
        }));
    }
    Json(json!({"frames": out, "buffered": parser.buffered_byte_count()})).into_response()
}

// ---- docx 段 79：自定义报文解析规则（不同型号采集终端的私有报文抽字段） ----

/// 规则台账：GET /api/v2/parse-rules（只读，复用参数读权限）。
async fn list_parse_rules(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let store = match scoped_business(&state, &headers, None).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    if let Err(response) = require_v2(&state, &headers, "parameters.read").await {
        return response;
    }
    match store.list_parse_rules().await {
        Ok(rules) => {
            let total = rules.len();
            let enabled = rules
                .iter()
                .filter(|rule| rule["enabled"].as_bool().unwrap_or(false))
                .count();
            Json(json!({
                "rules": rules,
                "total": total,
                "enabled": enabled,
                "caliber": domain::parse_rules::PARSE_RULE_CALIBER,
            }))
            .into_response()
        }
        Err(error) => store_response(error, true),
    }
}

/// 写入规则：PUT /api/v2/parse-rules/:name（同规则名即覆盖，规则名以路径为准）。
async fn upsert_parse_rule(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(name): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let store = match scoped_business(&state, &headers, None).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    let principal = match require_v2(&state, &headers, "parameters.write").await {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    let rule = match parse_rule_body(&name, body) {
        Ok(rule) => rule,
        Err(error) => return invalid_rule_response(&error),
    };
    // 单条自校验：字段名重复、越界、比例系数等。跨规则重名由库主键保证，不会出现。
    if let Err(error) = RuleSet::new(vec![rule.clone()]).validate() {
        return invalid_rule_response(&error);
    }
    let summary = format!(
        "写入解析规则：规则名={} 优先级={} 启用={} 字段数={}",
        rule.name,
        rule.priority,
        rule.enabled,
        rule.fields.len()
    );
    match store.upsert_parse_rule(&rule, &principal.subject).await {
        Ok(created) => {
            let _ = state
                .store
                .append_audit(
                    &principal.subject,
                    &principal.subject,
                    "parse_rule.update",
                    "parse_rule",
                    &rule.name,
                    "success",
                    &summary,
                )
                .await;
            Json(json!({
                "created": created,
                "rule": rule.to_json(),
                "caliber": domain::parse_rules::PARSE_RULE_CALIBER,
            }))
            .into_response()
        }
        Err(error) => store_response(error, true),
    }
}

/// 删除规则：DELETE /api/v2/parse-rules/:name（不存在返回 404，不静默成功）。
async fn delete_parse_rule(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Response {
    let store = match scoped_business(&state, &headers, None).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    let principal = match require_v2(&state, &headers, "parameters.write").await {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    match store.delete_parse_rule(&name).await {
        Ok(true) => {
            let _ = state
                .store
                .append_audit(
                    &principal.subject,
                    &principal.subject,
                    "parse_rule.delete",
                    "parse_rule",
                    &name,
                    "success",
                    "删除解析规则",
                )
                .await;
            Json(json!({"deleted": true, "name": name})).into_response()
        }
        Ok(false) => v2(
            StatusCode::NOT_FOUND,
            "parse_rule_not_found",
            &format!("解析规则「{name}」不存在，可能已被删除"),
        ),
        Err(error) => store_response(error, true),
    }
}

#[derive(Deserialize)]
struct ParsePreviewBody {
    /// 待抽取的一帧报文（HEX，可带空格与 `0x` 前缀）。
    hex: String,
    /// 已知的帧类型 / 报文类型（来自分帧结果）；不填则只能按帧头与长度匹配。
    frame_type: Option<u8>,
    packet_type: Option<u8>,
    /// 是否把这次抽取结果写进留档（现场核对后留证据）；需要写权限。
    record: Option<bool>,
}

/// 抽取预览：POST /api/v2/parse-rules/preview。
///
/// 只按当前启用规则对给定报文试抽取，不改报文、不写波形；`record=true` 时把结果与
/// 原始帧 HEX 一起写进 `parse_rule_hits`，供事后逐字节复核。
async fn preview_parse_rules(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<ParsePreviewBody>,
) -> Response {
    let store = match scoped_business(&state, &headers, None).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    let principal = match require_v2(&state, &headers, "waves.read").await {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    let record = body.record.unwrap_or(false);
    if record {
        // 留档属于写操作：只读账号可以试算，但不能留下记录。
        if require_v2(&state, &headers, "parameters.write").await.is_err() {
            return v2(
                StatusCode::FORBIDDEN,
                "record_requires_write",
                "留档需要 parameters.write 权限：当前令牌可以试算，但不能写抽取记录",
            );
        }
    }
    let bytes = match domain::parse_rules::parse_hex(&body.hex) {
        Ok(bytes) => bytes,
        Err(message) => return v2(StatusCode::UNPROCESSABLE_ENTITY, "hex", &message),
    };
    let frame = domain::parse_rules::FrameView::with_hints(&bytes, body.frame_type, body.packet_type);
    let set = match store.load_parse_rule_set().await {
        Ok(set) => set,
        Err(error) => return store_response(error, true),
    };
    let mut out = domain::parse_rules::preview_json(&set, &frame);
    out["total"] = json!(set.rules.len());
    out["enabled"] = json!(set.effective().len());
    out["caliber"] = json!(domain::parse_rules::PARSE_RULE_CALIBER);
    out["recorded"] = json!(Value::Null);
    if record {
        if out["matched"].as_bool() != Some(true) {
            out["recorded"] = json!(Value::Null);
            out["record_skipped"] =
                json!("没有规则命中这一帧，未写留档（留档只记真实抽取结果）");
            return Json(out).into_response();
        }
        let hit = ParseHit {
            rule_name: out["rule"].as_str().unwrap_or_default().to_string(),
            device_id: None,
            frame_type: body.frame_type.map(i64::from),
            packet_type: body.packet_type.map(i64::from),
            frame_len: bytes.len() as i64,
            raw_hex: out["raw_hex"].as_str().unwrap_or_default().to_string(),
            values: out["fields"].clone(),
            warnings: out["warnings"]
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| item.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default(),
        };
        let rule_name = hit.rule_name.clone();
        match store.record_parse_hits(&[hit]).await {
            Ok(1) => {
                let _ = state
                    .store
                    .append_audit(
                        &principal.subject,
                        &principal.subject,
                        "parse_rule.extract",
                        "parse_rule",
                        &rule_name,
                        "success",
                        "抽取预览并留档",
                    )
                    .await;
                out["recorded"] = json!(1);
            }
            Ok(count) => out["recorded"] = json!(count),
            Err(error) => return store_response(error, true),
        }
    }
    Json(out).into_response()
}

#[derive(Deserialize)]
struct ParseHitQuery {
    limit: Option<i64>,
}

/// 抽取留档：GET /api/v2/parse-rules/hits（按观察时刻倒序）。
async fn list_parse_rule_hits(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<ParseHitQuery>,
) -> Response {
    let store = match scoped_business(&state, &headers, None).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    if let Err(response) = require_v2(&state, &headers, "realtime.read").await {
        return response;
    }
    match store
        .list_parse_rule_hits(query.limit.unwrap_or(50))
        .await
    {
        Ok(hits) => {
            let total = hits.len();
            Json(json!({
                "hits": hits,
                "total": total,
                "caliber": domain::parse_rules::PARSE_RULE_CALIBER,
            }))
            .into_response()
        }
        Err(error) => store_response(error, true),
    }
}

/// 规则请求体解析：规则名以路径为准，其余字段按领域结构反序列化。
fn parse_rule_body(name: &str, body: Value) -> Result<ParseRule, domain::parse_rules::RuleError> {
    let mut value = body;
    let Some(object) = value.as_object_mut() else {
        return Err(domain::parse_rules::RuleError::BadJson(
            "规则请求体必须是 JSON 对象".to_string(),
        ));
    };
    object.insert("name".to_string(), json!(name.trim()));
    let rule: ParseRule = serde_json::from_value(value)
        .map_err(|error| domain::parse_rules::RuleError::BadJson(error.to_string()))?;
    Ok(rule)
}

fn invalid_rule_response(error: &domain::parse_rules::RuleError) -> Response {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({
            "code": "invalid_rule",
            "message": error.message(),
            "request_id": uuid::Uuid::new_v4().to_string(),
            "details": {"reason": error.code()},
        })),
    )
        .into_response()
}

fn decode_hex(input: &str) -> Result<Vec<u8>, String> {
    let cleaned: String = input.chars().filter(|ch| ch.is_ascii_hexdigit()).collect();
    if cleaned.len() % 2 != 0 {
        return Err("HEX 长度必须为偶数".into());
    }
    (0..cleaned.len())
        .step_by(2)
        .map(|index| {
            u8::from_str_radix(&cleaned[index..index + 2], 16).map_err(|error| error.to_string())
        })
        .collect()
}

fn hex_encode(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|byte| format!("{byte:02X}"))
        .collect::<Vec<_>>()
        .join("")
}

pub fn writable_tables() -> &'static [&'static str] {
    WRITABLE
}
pub fn readonly_tables() -> &'static [&'static str] {
    READONLY
}

pub fn legacy_table_names() -> BTreeMap<&'static str, &'static str> {
    LEGACY
        .iter()
        .map(|name| (*name, primary_key(name)))
        .collect()
}

#[cfg(test)]
mod change_password_response_tests {
    use axum::http::StatusCode;
    use http_body_util::BodyExt;
    use persistence::ChangePasswordError;

    use super::change_password_error_response;

    #[tokio::test]
    async fn store_error_returns_service_unavailable_with_store_code() {
        let response = change_password_error_response(ChangePasswordError::Store);
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes();
        let json: serde_json::Value =
            serde_json::from_slice(&bytes).expect("v2 json");
        assert_eq!(json.get("code").and_then(|v| v.as_str()), Some("store"));
        assert_eq!(
            json.get("message").and_then(|v| v.as_str()),
            Some("改密持久化失败")
        );
    }
}

#[cfg(test)]
mod filter_time_tests {
    use super::normalize_filter_time;

    #[test]
    fn accepts_utc_iso_variants() {
        let expected = Some("2026-10-19T01:30:00".to_string());
        assert_eq!(normalize_filter_time("2026-10-19T01:30:00Z"), expected);
        assert_eq!(normalize_filter_time("2026-10-19T01:30:00.123+00:00"), expected);
        assert_eq!(normalize_filter_time("2026-10-19T01:30:00.604500400+00:00"), expected);
        assert_eq!(normalize_filter_time("2026-10-19 01:30:00"), expected);
        assert_eq!(normalize_filter_time("2026-10-19T01:30"), expected);
        assert_eq!(normalize_filter_time("2026-10-19T01:30:00+0000"), expected);
        assert_eq!(normalize_filter_time("2026-10-19T01:30:00.5"), expected);
        // 前端 `datetime-local` 常给到分钟，再补 `Z`：`01:30Z`、`01:30:00Z` 必须等价。
        assert_eq!(normalize_filter_time("2026-10-19T01:30Z"), expected);
        assert_eq!(normalize_filter_time("2026-10-19T01:30z"), expected);
        assert_eq!(normalize_filter_time("2026-10-19T01:30+00:00"), expected);
        assert_eq!(normalize_filter_time("2026-10-19T01:30:00.5Z"), expected);
    }

    #[test]
    fn rejects_non_utc_or_malformed() {
        assert_eq!(normalize_filter_time("2026-10-19"), None);
        assert_eq!(normalize_filter_time("2026-13-19T01:30:00"), None);
        assert_eq!(normalize_filter_time("2026-10-19T01:30:00+08:00"), None);
        assert_eq!(normalize_filter_time("2026-10-19T01:30:00-05:00"), None);
        assert_eq!(normalize_filter_time("2026-10-19T01:30:0"), None);
        assert_eq!(normalize_filter_time("2026/10/19 01:30:00"), None);
        assert_eq!(normalize_filter_time("昨天"), None);
    }
}
