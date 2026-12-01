//! 18444 控制错误到 HTTP V2 的映射（客户端见 `control_client` crate）。

use control_client::ControlError;

pub use control_client::ControlClient as IngestControlClient;
pub type IngestControlError = ControlError;

pub fn map_control_error(error: ControlError) -> (axum::http::StatusCode, &'static str, String) {
    match error {
        ControlError::Remote { code, message } => {
            let status = match code.as_str() {
                "duplicate_endpoint" | "idempotency_conflict" => axum::http::StatusCode::CONFLICT,
                // docx 段 78：终端数上限是可配置容量，超限是资源状态冲突，不是服务不可用。
                "link_capacity_exhausted" => axum::http::StatusCode::CONFLICT,
                "link_busy" => axum::http::StatusCode::CONFLICT,
                "link_not_found" | "not_found" | "command_finished" => axum::http::StatusCode::NOT_FOUND,
                "invalid_request" | "invalid_command" | "device_mismatch" => {
                    axum::http::StatusCode::UNPROCESSABLE_ENTITY
                }
                "link_unavailable" => axum::http::StatusCode::SERVICE_UNAVAILABLE,
                _ => axum::http::StatusCode::SERVICE_UNAVAILABLE,
            };
            let api_code = match code.as_str() {
                "duplicate_endpoint" => "link_duplicate",
                "link_capacity_exhausted" => "link_capacity_exhausted",
                "link_busy" => "link_busy",
                "idempotency_conflict" => "idempotency_conflict",
                "link_unavailable" => "link_unavailable",
                "device_mismatch" => "device_mismatch",
                "command_finished" => "command_finished",
                "not_found" | "link_not_found" => "not_found",
                _ => "ingest_control",
            };
            (status, api_code, message)
        }
        ControlError::Config(message) => (
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "ingest_unconfigured",
            message,
        ),
        ControlError::Transport(message) => (
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "link_unavailable",
            message,
        ),
        ControlError::Protocol(message) => (
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "ingest_control",
            message,
        ),
    }
}
