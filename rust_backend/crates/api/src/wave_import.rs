//! docx 段 76「本地录波文件导入」：把站端导出的 COMTRADE 文件对从界面导进平台。
//!
//! 与采集入库的区别：这不是装置上送的报文，而是现场工程师拿到的 `.cfg` / `.dat` 文件。
//! 所以：
//!
//! - 权限走 `waves.import`（与采集端入库同一权限，能入库的人才能导入）；
//! - 波形按 `wave_kind = comtrade-import`、`packet_type = 0`、`integrity = imported`
//!   标记，`raw_digest` 是 `.cfg` + `.dat` 的 SHA-256，便于与站端文件逐字节对账；
//! - 解析规则与拒绝理由全在 `domain::comtrade_import`，这里只负责鉴权、落库与审计；
//! - 导入的样点**原样入库**（ASCII 已按 `a`、`b` 反算回码值），预处理标记照 docx 段 45
//!   的口径另存一份，不改波形内容。

use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use chrono::Utc;
use domain::comtrade_import::{self, DatPayload};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{require_v2, store_response, AppState};

/// 一次导入的请求体。
#[derive(Debug, Deserialize)]
pub struct ImportBody {
    /// `.cfg` 全文。
    pub cfg: String,
    /// ASCII `.dat` 全文（与 `dat_hex` 二选一）。
    pub dat: Option<String>,
    /// 二进制 `.dat` 的 HEX 串（与 `dat` 二选一）。
    pub dat_hex: Option<String>,
    /// 要导入的模拟量通道：名字或序号；文件只有一个模拟量通道时可省略。
    pub channel: Option<String>,
    /// 覆盖装置标识（缺省取 `.cfg` 的装置标识，再缺省取站名）。
    pub device_id: Option<String>,
}

fn invalid_response(error: &comtrade_import::ImportError) -> Response {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({
            "code": "invalid_wave_import",
            "message": error.message(),
            "request_id": uuid::Uuid::new_v4().to_string(),
            "details": {"reason": error.code()},
        })),
    )
        .into_response()
}

/// 与采集入库共用同一套 SHA-256 十六进制摘要实现。
fn sha256_hex(bytes: &[u8]) -> String {
    persistence::sha256_hex(bytes)
}

/// `POST /api/v2/waves/imports`：把一份 COMTRADE 文件对导入成一条波形。
pub async fn import_comtrade(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<ImportBody>,
) -> Response {
    let principal = match require_v2(&state, &headers, "waves.import").await {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    if body.cfg.trim().is_empty() {
        return invalid_response(&comtrade_import::ImportError::BadCfg(
            "请求里的 cfg 为空".to_string(),
        ));
    }
    let cfg = match comtrade_import::parse_cfg(&body.cfg) {
        Ok(cfg) => cfg,
        Err(error) => return invalid_response(&error),
    };

    let dat_bytes: Vec<u8> = match (&body.dat, &body.dat_hex) {
        (Some(text), _) => text.as_bytes().to_vec(),
        (None, Some(hex)) => match crate::decode_hex(hex) {
            Ok(bytes) => bytes,
            Err(message) => {
                return invalid_response(&comtrade_import::ImportError::BadDat(format!(
                    "dat_hex 不是合法 HEX：{message}"
                )))
            }
        },
        (None, None) => {
            return invalid_response(&comtrade_import::ImportError::BadDat(
                "请求里既没有 dat（ASCII 全文）也没有 dat_hex（二进制 HEX）".to_string(),
            ))
        }
    };

    // 先按 .cfg 声明的格式校验收到的 .dat 形态，避免把「用错了字段」报成泛泛的 bad_dat。
    match (&body.dat, &body.dat_hex, cfg.wants_ascii()) {
        (Some(_), _, false) => {
            return invalid_response(&comtrade_import::ImportError::DatFormatMismatch {
                declared: "二进制（B）".to_string(),
                given: "ASCII 文本（dat）".to_string(),
            })
        }
        (None, Some(_), true) => {
            return invalid_response(&comtrade_import::ImportError::DatFormatMismatch {
                declared: "ASCII（A）".to_string(),
                given: "二进制字节流（dat_hex）".to_string(),
            })
        }
        _ => {}
    }

    let selector = body.channel.as_deref().map(str::trim).filter(|value| !value.is_empty());
    let payload = if cfg.wants_ascii() {
        match std::str::from_utf8(&dat_bytes) {
            Ok(text) => DatPayload::Ascii(text),
            Err(_) => {
                return invalid_response(&comtrade_import::ImportError::DatFormatMismatch {
                    declared: "ASCII（A）".to_string(),
                    given: "非 UTF-8 字节流".to_string(),
                })
            }
        }
    } else {
        DatPayload::Binary(&dat_bytes)
    };

    let imported = match comtrade_import::build(&cfg, payload, selector) {
        Ok(imported) => imported,
        Err(error) => return invalid_response(&error),
    };

    // 摘要覆盖 .cfg 与 .dat 原文以及选中的通道，同一份文件重复导入得到同一个幂等键。
    let mut combined = Vec::with_capacity(body.cfg.len() + dat_bytes.len() + 64);
    combined.extend_from_slice(body.cfg.as_bytes());
    combined.extend_from_slice(b"\n--dat--\n");
    combined.extend_from_slice(&dat_bytes);
    combined.extend_from_slice(b"\n--channel--\n");
    combined.extend_from_slice(imported.channel.name.as_bytes());
    let digest = sha256_hex(&combined);

    let device_id = body
        .device_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            if cfg.device.trim().is_empty() {
                cfg.station.clone()
            } else {
                cfg.device.clone()
            }
        });
    let wave_id = uuid::Uuid::new_v4().to_string();
    let received_at = Utc::now().to_rfc3339();
    let wave = comtrade_import::metadata(
        &cfg,
        &imported,
        &wave_id,
        &device_id,
        &digest,
        &received_at,
    );
    let quality = domain::wave_quality::assess(&imported.samples, &state.wave_quality);

    match state
        .store
        .register_wave(&wave, &imported.samples, &format!("import-{digest}"))
        .await
    {
        Ok(saved) => {
            if let Err(error) = state
                .store
                .upsert_wave_quality(&saved.wave_id, &quality, &state.wave_quality)
                .await
            {
                tracing::warn!(%error, wave_id = %saved.wave_id, "导入波形的预处理标记写入失败");
            }
            let _ = state
                .store
                .append_audit(
                    &principal.subject,
                    &principal.subject,
                    "wave.import",
                    "wave",
                    &saved.wave_id,
                    "success",
                    &format!(
                        "导入 COMTRADE 波形：站点={} 通道={} 样点={} 采样率={}",
                        cfg.station,
                        imported.channel.name,
                        imported.samples.len(),
                        imported.sample_rate_hz
                    ),
                )
                .await;
            let preview: Vec<i32> = imported.samples.iter().copied().take(16).collect();
            (
                StatusCode::CREATED,
                Json(json!({
                    "imported": true,
                    "wave_id": saved.wave_id,
                    "device_id": saved.device_id,
                    "station": cfg.station,
                    "start_at": cfg.start_at,
                    "profile": saved.profile,
                    "encoding": saved.encoding,
                    "sample_count": saved.sample_count,
                    "sample_rate_hz": saved.sample_rate_hz,
                    "digest": digest,
                    "channel": {
                        "index": imported.channel.index,
                        "name": imported.channel.name,
                        "phase": imported.channel.phase,
                        "unit": imported.channel.unit,
                        "a": imported.channel.a,
                        "b": imported.channel.b,
                        "calibration": imported.channel.calibration(),
                    },
                    "samples_preview": preview,
                    "quality": quality.to_json(),
                    "warnings": imported.warnings,
                    "caliber": comtrade_import::COMTRADE_IMPORT_CALIBER,
                    "recorded_at": received_at,
                })),
            )
                .into_response()
        }
        Err(error) => store_response(error, true),
    }
}

/// 导入结果的简要摘要，供审计与事件使用（测试也用它校验字段完整性）。
pub fn summary_payload(response: &Value) -> Value {
    json!({
        "wave_id": response.get("wave_id").cloned().unwrap_or(Value::Null),
        "channel": response
            .get("channel")
            .and_then(|channel| channel.get("name"))
            .cloned()
            .unwrap_or(Value::Null),
        "sample_count": response.get("sample_count").cloned().unwrap_or(Value::Null),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digest_is_stable_for_the_same_bytes() {
        assert_eq!(sha256_hex(b"abc"), sha256_hex(b"abc"));
        assert_ne!(sha256_hex(b"abc"), sha256_hex(b"abd"));
        assert_eq!(sha256_hex(b"").len(), 64);
    }

    #[test]
    fn summary_keeps_three_fields() {
        let response = json!({"wave_id": "w1", "channel": {"name": "IA"}, "sample_count": 5});
        let summary = summary_payload(&response);
        assert_eq!(summary["wave_id"], json!("w1"));
        assert_eq!(summary["channel"], json!("IA"));
        assert_eq!(summary["sample_count"], json!(5));
    }
}
