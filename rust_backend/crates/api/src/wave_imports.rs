//! docx 段 76「本地录波文件导入」：契约路径 `POST /api/v2/waves/imports`。
//!
//! 与采集入库、COMTRADE 导入的区别：
//!
//! - 这里的四种格式（`.all` / `.csv` / `.txt` / `.npy`）是契约里早就声明过的**上传字节**
//!   入口（`content_base64`，不是服务器路径），所以按契约走 202 排队任务 + `JobSnapshot`；
//! - 请求必须带 `Idempotency-Key`（契约里 202 就是这么定的），缺了回 422；
//! - `byte_length` 与 `content_sha256` 是调用方对上传字节的自证，服务端逐项对账，
//!   对不上就不排队（避免排了一个注定失败的活）；
//! - 解析规则全在 `domain::wave_all` 与 `domain::wave_table`，这里只负责鉴权、校验、
//!   起任务、落库与审计；
//! - 导入波形的 `wave_kind` 是 `{格式}-import`，`integrity = imported`，`packet_type = 0`，
//!   `raw_digest` 就是上传字节的 SHA-256，便于与站端文件逐字节对账。

use axum::{
    extract::{rejection::JsonRejection, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use chrono::Utc;
use domain::{wave_all, wave_table, WaveMetadata};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{require_v2, v2, AppState};

/// 契约里 `.all` 的字节上限，来自参考实现的 `MAX_DATA_LENGTH`。
const ALL_MAX_FILE_BYTES: usize = 512 * 1024;
/// 单个文件最多接受的通道数：站端录波常见的三相/六相，给到 64 足够，避免异常文件把内存打满。
const MAX_CHANNELS: usize = 64;

/// 一次导入请求。字段是契约里四种格式的并集，按 `format` 只看对应的那几项。
#[derive(Debug, Deserialize)]
pub struct WaveImportBody {
    /// `all` / `csv` / `txt` / `npy`。
    pub format: String,
    /// 原始文件名，扩展名必须与 `format` 一致。
    pub filename: String,
    /// 上传字节的 SHA-256（小写十六进制，64 位）。
    pub content_sha256: String,
    /// 上传字节长度。
    pub byte_length: u64,
    /// 上传字节的 base64 编码。
    pub content_base64: String,
    /// csv/txt 的分隔方式。
    pub delimiter: Option<String>,
    /// csv/txt 是否带表头。
    pub has_header: Option<bool>,
    /// 采样率（Hz）；未知时不填。
    pub sample_rate_hz: Option<f64>,
    /// csv/txt 的数值单位：A / V / code。
    pub unit: Option<String>,
    /// csv/txt 的时间列（下标或列名），只参与解析。
    pub time_column: Option<Value>,
    /// csv/txt 的通道列。
    pub channels: Option<Vec<ChannelDecl>>,
    /// npy 的通道标识。
    pub channel_ids: Option<Vec<String>>,
    /// npy 的通道轴（0 或 1）。
    pub channel_axis: Option<usize>,
    /// 覆盖波形归属的装置标识。
    pub device_id: Option<String>,
}

/// csv/txt 的一列声明：`column` 是 0 起的下标或表头名字。
#[derive(Debug, Deserialize)]
pub struct ChannelDecl {
    pub column: Value,
    pub channel_id: String,
}

fn column_ref(value: &Value) -> Result<wave_table::ColumnRef, String> {
    if let Some(text) = value.as_str() {
        let text = text.trim();
        if text.is_empty() {
            return Err("列名不能为空".to_string());
        }
        return Ok(wave_table::ColumnRef::Name(text.to_string()));
    }
    if let Some(index) = value.as_u64() {
        return Ok(wave_table::ColumnRef::Index(index as usize));
    }
    Err("列必须是非负整数下标或表头名字".to_string())
}

fn decode_base64(text: &str) -> Result<Vec<u8>, String> {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut table = [255u8; 256];
    for (index, byte) in ALPHABET.iter().enumerate() {
        table[*byte as usize] = index as u8;
    }
    let mut out = Vec::with_capacity(text.len() / 4 * 3 + 3);
    let mut buffer: u32 = 0;
    let mut bits = 0u32;
    let mut padding = 0usize;
    for byte in text.bytes() {
        if byte == b'\n' || byte == b'\r' {
            continue;
        }
        if byte == b'=' {
            padding += 1;
            continue;
        }
        if padding > 0 {
            return Err("base64 的填充符只能出现在末尾".to_string());
        }
        let value = table[byte as usize];
        if value == 255 {
            return Err(format!("base64 里出现非法字符 0x{byte:02X}"));
        }
        buffer = (buffer << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
        }
    }
    Ok(out)
}

/// `POST /api/v2/waves/imports`：校验上传字节并排一个导入任务。
pub async fn import_wave(
    State(state): State<AppState>,
    headers: HeaderMap,
    payload: Result<Json<WaveImportBody>, JsonRejection>,
) -> Response {
    // 与其它 V2 写接口一致：先鉴权，再解析请求体，避免未登录请求拿到参数错误。
    let principal = match require_v2(&state, &headers, "waves.import").await {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    let idempotency_key = headers
        .get("idempotency-key")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let Some(idempotency_key) = idempotency_key else {
        return v2(
            StatusCode::UNPROCESSABLE_ENTITY,
            "idempotency_required",
            "导出入库是幂等请求，必须带 Idempotency-Key 头",
        );
    };
    let body = match payload {
        Ok(Json(body)) => body,
        Err(rejection) => {
            return v2(
                StatusCode::UNPROCESSABLE_ENTITY,
                "bad_json",
                &format!("请求体不是合法 JSON：{}", rejection.body_text()),
            )
        }
    };

    let format = body.format.trim().to_ascii_lowercase();
    if !matches!(format.as_str(), "all" | "csv" | "txt" | "npy") {
        return v2(
            StatusCode::UNPROCESSABLE_ENTITY,
            "unsupported_format",
            "format 只支持 all / csv / txt / npy",
        );
    }
    let expected_extension = format.clone();
    let extension_ok = body
        .filename
        .rsplit('.')
        .next()
        .map(|extension| extension.eq_ignore_ascii_case(&expected_extension))
        .unwrap_or(false);
    if !extension_ok || body.filename.contains(['/', '\\']) {
        return v2(
            StatusCode::UNPROCESSABLE_ENTITY,
            "filename_mismatch",
            &format!("文件名 {0:?} 与 format={format} 不匹配（扩展名必须是 .{format}，且不能含路径）", body.filename),
        );
    }
    let digest = body.content_sha256.trim().to_ascii_lowercase();
    if digest.len() != 64 || !digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return v2(
            StatusCode::UNPROCESSABLE_ENTITY,
            "content_sha256_invalid",
            "content_sha256 必须是 64 位十六进制字符串",
        );
    }
    let bytes = match decode_base64(&body.content_base64) {
        Ok(bytes) => bytes,
        Err(message) => {
            return v2(
                StatusCode::UNPROCESSABLE_ENTITY,
                "content_base64_invalid",
                &message,
            )
        }
    };
    if bytes.len() as u64 != body.byte_length {
        return v2(
            StatusCode::UNPROCESSABLE_ENTITY,
            "byte_length_mismatch",
            &format!(
                "byte_length 声明 {} 字节，实际解出 {} 字节",
                body.byte_length,
                bytes.len()
            ),
        );
    }
    let actual_digest = persistence::sha256_hex(&bytes);
    if actual_digest != digest {
        return v2(
            StatusCode::UNPROCESSABLE_ENTITY,
            "content_digest_mismatch",
            &format!("content_sha256 与上传字节不符（实际 {actual_digest}）"),
        );
    }
    if format == "all" && bytes.len() > ALL_MAX_FILE_BYTES {
        return v2(
            StatusCode::UNPROCESSABLE_ENTITY,
            "wave_file_too_large",
            &format!(
                ".all 文件上限 {ALL_MAX_FILE_BYTES} 字节，收到 {} 字节",
                bytes.len()
            ),
        );
    }
    if let Some(rate) = body.sample_rate_hz {
        if !rate.is_finite() || rate <= 0.0 {
            return v2(
                StatusCode::UNPROCESSABLE_ENTITY,
                "sample_rate_invalid",
                "sample_rate_hz 必须是大于 0 的数值",
            );
        }
    }

    // 先把「这份文件要按什么规则解析」固化成任务请求，后台照单执行；
    // 契约要求 import 任务的 `request` 在快照里为 null，所以这份内容只落库给运维排查用。
    let request = json!({
        "format": format,
        "filename": body.filename,
        "content_sha256": digest,
        "byte_length": bytes.len(),
        "delimiter": body.delimiter,
        "has_header": body.has_header,
        "sample_rate_hz": body.sample_rate_hz,
        "unit": body.unit,
        "time_column": body.time_column,
        "channels": body.channels.as_ref().map(|channels| channels.iter().map(|channel| json!({
            "column": channel.column,
            "channel_id": channel.channel_id,
        })).collect::<Vec<_>>()),
        "channel_ids": body.channel_ids,
        "channel_axis": body.channel_axis,
        "device_id": body.device_id,
    });
    let job_id = match state
        .store
        .create_job("import", &request, Some(&idempotency_key), None, "queued")
        .await
    {
        Ok(job_id) => job_id,
        Err(persistence::StoreError::Message(message)) if message == "idempotency_conflict" => {
            return v2(
                StatusCode::CONFLICT,
                "idempotency_conflict",
                "同一个 Idempotency-Key 之前提交过内容不同的导入",
            )
        }
        Err(error) => return crate::store_response(error, true),
    };

    let job_state = state.clone();
    let task_job_id = job_id.clone();
    let subject = principal.subject.clone();
    // 波形的幂等键只由内容摘要决定：同一份文件重复导入命中同一条波形。
    let wave_idempotency = format!("import-{}", body.content_sha256.trim().to_ascii_lowercase());
    tokio::spawn(async move {
        let outcome = run_import(&job_state, &task_job_id, body, &bytes, &format).await;
        match outcome {
            Ok(prepared) => {
                // 任务收尾与波形入库是同一条事务：取消抢在前面时这里整体回滚，
                // 不写波形、不发 wave.ready、不发布成功（契约 accepted_cancel_blocks_success）。
                let mut result = prepared.result.clone();
                let committed = job_state
                    .store
                    .commit_import_job(
                        &task_job_id,
                        &prepared.metadata,
                        &prepared.samples,
                        &wave_idempotency,
                        &result,
                    )
                    .await;
                match committed {
                    Ok(persistence::ImportCommitOutcome::Committed { wave_id, created }) => {
                        if !created {
                            result["wave_id"] = json!(wave_id);
                            if let Err(error) = job_state
                                .store
                                .set_job_result(&task_job_id, &result)
                            .await
                            {
                                tracing::warn!(%error, job_id = %task_job_id, "幂等导入回填波形号失败");
                            }
                        } else if let Err(error) = job_state
                            .store
                            .upsert_wave_quality(&wave_id, &prepared.quality, &job_state.wave_quality)
                            .await
                        {
                            tracing::warn!(%error, wave_id = %wave_id, "导入波形的预处理标记写入失败");
                        }
                        let _ = job_state
                            .store
                            .append_audit(
                                &subject,
                                &subject,
                                "wave.import",
                                "wave",
                                &wave_id,
                                "success",
                                &prepared.summary.detail,
                            )
                            .await;
                    }
                    Ok(persistence::ImportCommitOutcome::Cancelled) => {
                        // 取消已生效：任务停在 cancelled，本次不发布成功，也不留半截波形。
                        let _ = job_state
                            .store
                            .append_audit(
                                &subject,
                                &subject,
                                "wave.import",
                                "job",
                                &task_job_id,
                                "cancelled",
                                "导入在收尾前被取消，波形未入库",
                            )
                            .await;
                    }
                    Ok(persistence::ImportCommitOutcome::NotFound) => {
                        tracing::warn!(job_id = %task_job_id, "导入收尾时任务行已不存在");
                    }
                    Err(error) => {
                        tracing::warn!(%error, job_id = %task_job_id, "导入收尾写库失败");
                        let _ = job_state
                            .store
                            .finish_job(
                                &task_job_id,
                                "failed",
                                None,
                                Some("导入收尾写库失败"),
                            )
                            .await;
                    }
                }
            }
            Err(failure) => {
                let _ = job_state
                    .store
                    .append_audit(
                        &subject,
                        &subject,
                        "wave.import",
                        "job",
                        &task_job_id,
                        "failed",
                        &failure.message,
                    )
                    .await;
                if let Err(error) = job_state
                    .store
                    .finish_job(&task_job_id, "failed", None, Some(&failure.message))
                    .await
                {
                    tracing::warn!(%error, job_id = %task_job_id, "导入任务失败收尾时写库失败");
                }
            }
        }
    });

    let snapshot = match state.store.get_job(&job_id).await {
        Ok(Some(snapshot)) => snapshot,
        Ok(None) => json!({"job_id": job_id, "status": "queued"}),
        Err(error) => return crate::store_response(error, true),
    };
    (StatusCode::ACCEPTED, Json(snapshot)).into_response()
}

/// 导入结果里要回给界面的摘要。
struct ImportSummary {
    detail: String,
}
/// 解析完成、等待收尾事务落库的导入内容。
struct PreparedImport {
    metadata: domain::WaveMetadata,
    samples: Vec<i32>,
    quality: domain::wave_quality::WaveQuality,
    result: Value,
    summary: ImportSummary,
}

/// 后台任务：按格式解析 -> 落库 -> 返回波形与摘要。
async fn run_import(
    state: &AppState,
    job_id: &str,
    body: WaveImportBody,
    bytes: &[u8],
    format: &str,
) -> Result<PreparedImport, ImportFailure> {
    if let Err(error) = state.store.mark_job_running(job_id).await {
        tracing::warn!(%error, job_id, "导入任务状态切换失败");
    }
    let parsed = match format {
        "all" => parse_all(bytes, &body)?,
        "csv" | "txt" => parse_table(bytes, &body, format)?,
        "npy" => parse_npy(bytes, &body)?,
        other => {
            return Err(ImportFailure {
                message: format!("不支持的格式 {other}"),
            })
        }
    };
    if parsed.channel_ids.len() > MAX_CHANNELS {
        return Err(ImportFailure {
            message: format!(
                "通道数 {} 超过上限 {MAX_CHANNELS}",
                parsed.channel_ids.len()
            ),
        });
    }
    let device_id = body
        .device_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| parsed.default_device_id.clone());
    let wave_id = uuid::Uuid::new_v4().to_string();
    let metadata = WaveMetadata {
        wave_id: wave_id.clone(),
        device_id: device_id.clone(),
        packet_type: 0,
        wave_kind: format!("{format}-import"),
        profile: format!("wave-import-{format}"),
        encoding: parsed.encoding.clone(),
        channel_count: parsed.channel_ids.len() as u8,
        sample_count: parsed.sample_count as u64,
        sample_rate_hz: parsed.sample_rate_hz.map(f64::from),
        sample_rate_source: parsed.sample_rate_source.clone(),
        ratio_u32: None,
        gps_valid: parsed.gps_valid,
        clock_text: parsed.clock_text.clone(),
        integrity: "imported".to_string(),
        pack_status: None,
        raw_digest: body.content_sha256.trim().to_ascii_lowercase(),
        received_at: Utc::now().to_rfc3339(),
    };
    // 预处理标记先算出来，落库交给收尾事务，避免「波形在库但任务被取消」的半成品。
    let quality = domain::wave_quality::assess(&parsed.samples, &state.wave_quality);
    let result = json!({
        "wave_id": metadata.wave_id,
        "device_id": metadata.device_id,
        "format": format,
        "filename": body.filename,
        "encoding": metadata.encoding,
        "channel_ids": parsed.channel_ids,
        "component": parsed.component,
        "sample_count": metadata.sample_count,
        "sample_rate_hz": metadata.sample_rate_hz,
        "sample_rate_source": metadata.sample_rate_source,
        "values_were_integral": parsed.values_were_integral,
        "padding_points": parsed.padding_points,
        "clock_text": metadata.clock_text,
        "caliber": parsed.caliber,
    });
    let detail = format!(
        "导入 {format} 录波：文件={} 通道={} 样点={} 采样率={}",
        body.filename,
        parsed.channel_ids.join(","),
        metadata.sample_count,
        metadata
            .sample_rate_hz
            .map(|rate| format!("{rate} Hz"))
            .unwrap_or_else(|| "未知".to_string())
    );
    Ok(PreparedImport {
        metadata,
        samples: parsed.samples,
        quality,
        result,
        summary: ImportSummary { detail },
    })
}

/// 解析失败的统一形状。
struct ImportFailure {
    message: String,
}

/// 解析出来、准备落库的波形内容。
struct ParsedWave {
    channel_ids: Vec<String>,
    samples: Vec<i32>,
    sample_count: usize,
    sample_rate_hz: Option<u32>,
    sample_rate_source: String,
    encoding: String,
    component: String,
    clock_text: Option<String>,
    gps_valid: bool,
    values_were_integral: bool,
    padding_points: usize,
    default_device_id: String,
    caliber: String,
}

fn parse_all(bytes: &[u8], body: &WaveImportBody) -> Result<ParsedWave, ImportFailure> {
    let decoded = wave_all::decode_all(bytes).map_err(|error| ImportFailure {
        message: format!("{}（{}）", error.message(), error.code()),
    })?;
    let samples = decoded.interleaved();
    Ok(ParsedWave {
        channel_ids: vec!["A".to_string(), "B".to_string(), "C".to_string()],
        sample_count: decoded.channels[0].len(),
        samples,
        sample_rate_hz: decoded.sample_rate_hz(),
        sample_rate_source: "all-header-gps-frequency".to_string(),
        encoding: decoded.encoding().to_string(),
        component: body.unit.clone().unwrap_or_else(|| "code".to_string()),
        clock_text: Some(decoded.header.clock_text()),
        gps_valid: decoded.header.gps_flag != 0,
        values_were_integral: true,
        padding_points: wave_all::ALL_PADDING_POINTS,
        default_device_id: format!(
            "站{}线{}",
            decoded.header.station, decoded.header.line
        ),
        caliber: "按站端 .all 头部 16 个字段解出起止时刻与三相样点；12 位打包在样点数小于 32769 时启用，"
            .to_string()
            + "三通道尾部各补 150 个零点（与参考实现一致）；采样率取头部 GPS 频率字段，"
            + "字段为空或为 0 时如实记未知。",
    })
}

fn parse_table(
    bytes: &[u8],
    body: &WaveImportBody,
    format: &str,
) -> Result<ParsedWave, ImportFailure> {
    let decls = body.channels.as_ref().ok_or_else(|| ImportFailure {
        message: format!("{format} 导入必须给出 channels"),
    })?;
    if decls.is_empty() {
        return Err(ImportFailure {
            message: "channels 不能为空".to_string(),
        });
    }
    let delimiter = match (&body.delimiter, format) {
        (Some(text), _) => wave_table::Delimiter::parse(text).ok_or_else(|| ImportFailure {
            message: format!("delimiter 只支持 comma / tab / semicolon / whitespace，收到 {text}"),
        })?,
        (None, "txt") => wave_table::Delimiter::Whitespace,
        (None, _) => wave_table::Delimiter::Comma,
    };
    let mut channels = Vec::with_capacity(decls.len());
    for decl in decls {
        let column = column_ref(&decl.column).map_err(|message| ImportFailure { message })?;
        channels.push(wave_table::TableChannel {
            column,
            channel_id: decl.channel_id.trim().to_string(),
        });
    }
    let time_column = match &body.time_column {
        Some(value) if !value.is_null() => Some(
            column_ref(value).map_err(|message| ImportFailure { message })?,
        ),
        _ => None,
    };
    let spec = wave_table::TableSpec {
        delimiter,
        has_header: body.has_header.unwrap_or(false),
        time_column,
        channels,
    };
    let wave = wave_table::decode_table(bytes, &spec).map_err(|error| ImportFailure {
        message: format!("{}（{}）", error.message(), error.code()),
    })?;
    let unit = body.unit.clone().unwrap_or_else(|| "code".to_string());
    Ok(ParsedWave {
        channel_ids: wave.channel_ids.clone(),
        samples: wave.samples,
        sample_count: wave.sample_count,
        sample_rate_hz: body.sample_rate_hz.map(|rate| rate.round() as u32),
        sample_rate_source: if body.sample_rate_hz.is_some() {
            "request".to_string()
        } else {
            "unknown".to_string()
        },
        encoding: format!("{format}-{unit}"),
        component: unit,
        clock_text: None,
        gps_valid: false,
        values_were_integral: wave.values_were_integral,
        padding_points: 0,
        default_device_id: body
            .filename
            .rsplit_once('.')
            .map(|(stem, _)| stem.to_string())
            .unwrap_or_else(|| body.filename.clone()),
        caliber: "文本表格按声明列取通道，样点数等于数据行数；不加 .all 的 150 点补零；"
            .to_string()
            + "时间列只参与解析、不生成时间轴；平台波形表按整数存样点，非整数样点四舍五入并回显精度损失；"
            + "采样率只看请求里的 sample_rate_hz，不反推。",
    })
}

fn parse_npy(bytes: &[u8], body: &WaveImportBody) -> Result<ParsedWave, ImportFailure> {
    let channel_ids = body.channel_ids.clone().ok_or_else(|| ImportFailure {
        message: "npy 导入必须给出 channel_ids".to_string(),
    })?;
    let wave = wave_table::decode_npy(bytes, &channel_ids, body.channel_axis).map_err(|error| {
        ImportFailure {
            message: format!("{}（{}）", error.message(), error.code()),
        }
    })?;
    let unit = body.unit.clone().unwrap_or_else(|| "code".to_string());
    Ok(ParsedWave {
        channel_ids: wave.channel_ids.clone(),
        samples: wave.samples,
        sample_count: wave.sample_count,
        sample_rate_hz: body.sample_rate_hz.map(|rate| rate.round() as u32),
        sample_rate_source: if body.sample_rate_hz.is_some() {
            "request".to_string()
        } else {
            "unknown".to_string()
        },
        encoding: format!("npy-{unit}"),
        component: unit,
        clock_text: None,
        gps_valid: false,
        values_were_integral: wave.values_were_integral,
        padding_points: 0,
        default_device_id: body
            .filename
            .rsplit_once('.')
            .map(|(stem, _)| stem.to_string())
            .unwrap_or_else(|| body.filename.clone()),
        caliber: "只接受单个 .npy 数值数组（不读 pickle）；一维即单通道，二维按 channel_axis 取通道；"
            .to_string()
            + "不加 .all 的 150 点补零；平台波形表按整数存样点，浮点数组四舍五入并回显精度损失；"
            + "采样率只看请求里的 sample_rate_hz，不反推。",
    })
}
