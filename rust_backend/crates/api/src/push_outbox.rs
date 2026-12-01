//! 结果推送外发与离线补发（docx §4.7 段 110「实时推送」/ 段 111「离线缓存」）。
//!
//! 推送数据先落 `notifications` 表（本地缓存），由本模块的后台任务按间隔投递到
//! 目标 HTTP 端点；目标不可达时保留在队列里只累加尝试次数，网络恢复后自动补发，
//! 达到上限转死信，可在界面人工重新入队。

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use chrono::Utc;
use persistence::Store;

use crate::push_email::{self, EmailStatus};
use crate::push_gateway::{self, Gateways};

/// 默认投递间隔（秒）。
const DEFAULT_INTERVAL_SECONDS: u64 = 15;
/// 单批最多投递条数，避免一次卡太久。
const BATCH_LIMIT: i64 = 50;
/// 默认单条最大尝试次数，超过即转死信。
const DEFAULT_MAX_ATTEMPTS: i64 = 10;
/// 默认连接/读写超时。
const DEFAULT_TIMEOUT_MS: u64 = 3000;

#[derive(Debug, Clone, Default)]
struct DispatcherStatus {
    last_run_at: Option<String>,
    last_sent: u64,
    last_failed: u64,
    runs: u64,
}

static STATUS: OnceLock<Mutex<DispatcherStatus>> = OnceLock::new();

fn status_cell() -> &'static Mutex<DispatcherStatus> {
    STATUS.get_or_init(|| Mutex::new(DispatcherStatus::default()))
}

fn env_u64(name: &str) -> Option<u64> {
    std::env::var(name)
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
}

/// 后台投递间隔（秒）；`0` 关闭自动补发，仅保留人工触发。
pub fn interval_seconds() -> u64 {
    env_u64("FAULT_PLATFORM_PUSH_INTERVAL_SECONDS").unwrap_or(DEFAULT_INTERVAL_SECONDS)
}

/// 单条推送的最大尝试次数。
pub fn max_attempts() -> i64 {
    env_u64("FAULT_PLATFORM_PUSH_MAX_ATTEMPTS").map_or(DEFAULT_MAX_ATTEMPTS, |value| {
        value.clamp(1, 100) as i64
    })
}

fn timeout() -> Duration {
    Duration::from_millis(
        env_u64("FAULT_PLATFORM_PUSH_TIMEOUT_MS").map_or(DEFAULT_TIMEOUT_MS, |value| value.max(100)),
    )
}

/// 已接入的投递渠道；其余渠道只登记能力与缺口，不接受入队。
pub const CHANNEL_HTTP: &str = "web_http";
/// docx 段 72「邮件通知」：配好 SMTP 即可真实投递，见 `push_email`。
pub const CHANNEL_EMAIL: &str = "email";
/// docx 段 73「短信通知」：配好短信平台 HTTP 网关即可真实投递，见 `push_gateway`。
pub const CHANNEL_SMS: &str = "sms";
/// docx 段 73「APP 推送」：配好推送网关即可真实投递，见 `push_gateway`。
pub const CHANNEL_APP: &str = "app";
pub const CHANNEL_FTP: &str = "ftp";

/// 渠道能力台账（docx 段 71「FTP/61850 第三方对接」、段 72「短信/邮件/APP 推送拓展」）。
///
/// `web_http` 始终可投递；`email`/`sms`/`app` 由各自网关配置决定（配好即 ready，
/// 没配就是 unconfigured 并列出缺哪几个环境变量）；其余渠道如实标注「未接入 + 缺什么」，
/// 不做「界面上有开关、后台没实现」的假能力。
pub fn channels_json(email: &EmailStatus, gateways: &Gateways) -> serde_json::Value {
    let email_available = email.configured();
    let email_missing: Vec<String> = email
        .missing_config()
        .iter()
        .map(|item| format!("环境变量 {item}"))
        .collect();
    // 台账口径：未接入渠道的 deferred_reason 统一以「未接入」开头，紧接缺什么配置。
    let email_deferred_reason = match email.reason() {
        Some(reason) => serde_json::Value::String(format!("未接入邮件渠道：{reason}")),
        None => serde_json::Value::Null,
    };
    let sms_available = gateways.sms.configured();
    let sms_missing: Vec<String> = gateways
        .sms
        .missing_config()
        .iter()
        .map(|item| format!("环境变量 {item}"))
        .collect();
    let sms_deferred_reason = match gateways.sms.reason() {
        Some(reason) => serde_json::Value::String(format!("未接入短信渠道：{reason}")),
        None => serde_json::Value::Null,
    };
    let app_available = gateways.app.configured();
    let ftp_available = gateways.ftp.configured();
    let ftp_missing: Vec<String> = gateways.ftp.missing_config().to_vec();
    let ftp_deferred_reason = match gateways.ftp.reason() {
        Some(reason) => format!("未接入FTP通道：{reason}"),
        None => String::new(),
    };
    let app_missing: Vec<String> = gateways
        .app
        .missing_config()
        .iter()
        .map(|item| format!("环境变量 {item}"))
        .collect();
    let app_deferred_reason = match gateways.app.reason() {
        Some(reason) => serde_json::Value::String(format!("未接入APP渠道：{reason}")),
        None => serde_json::Value::Null,
    };
    let channels = serde_json::json!([
        {
            "channel": CHANNEL_HTTP,
            "kind": "http",
            "label": "HTTP 外发",
            "available": true,
            "state": "ready",
            "docx": "段 71 接口对外推送：HTTP 标准接口对接运维/调度平台",
            "delivery": "POST JSON 到目标地址；失败累加尝试次数并自动补发，超上限转死信后可人工重新入队",
            "required_config": ["http:// 开头的目标地址（含端口与路径）"],
            "deferred_reason": serde_json::Value::Null,
            "payload_contract": {"payload": "任意 JSON 或文本，原样作为请求体发送"}
        },
        {
            "channel": CHANNEL_SMS,
            "kind": "sms",
            "label": "短信通知",
            "available": sms_available,
            "state": if sms_available { "ready" } else { "unconfigured" },
            "docx": "段 73 告警推送拓展：短信通知运维人员",
            "delivery": if sms_available {
                "POST 表单到短信平台网关（字段按 FAULT_PLATFORM_SMS_BODY 模板拼）；失败累加尝试次数并自动补发，超上限转死信"
            } else {
                "不可投递：未配置短信网关，不伪造发送结果"
            },
            "required_config": if sms_available {
                vec!["短信网关（已配置）".to_string()]
            } else {
                sms_missing
            },
            // 台账口径：未接入渠道的 deferred_reason 统一以「未接入」开头，紧接缺什么配置。
            "deferred_reason": sms_deferred_reason,
            "payload_contract": {
                "to": "手机号（target，; 或 , 分隔；留空则用 FAULT_PLATFORM_SMS_TO）",
                "payload": "{\"to\":\"13800138000\",\"content\":\"告警正文\"} 或纯文本正文",
                "default_targets": "FAULT_PLATFORM_SMS_TO"
            },
            "transport": gateways.sms.config().map(push_gateway::SmsConfig::detail_json),
            "caliber": push_gateway::SMS_CALIBER
        },
        {
            "channel": CHANNEL_EMAIL,
            "kind": "email",
            "label": "邮件通知",
            "available": email_available,
            "state": if email_available { "ready" } else { "unconfigured" },
            "docx": "段 72 告警推送拓展：邮件通知运维人员",
            "delivery": if email_available {
                "SMTP 会话投递（EHLO → 认证 → MAIL FROM → RCPT TO → DATA）；失败累加尝试次数并自动补发，超上限转死信"
            } else {
                "不可投递：未配置 SMTP 中继，不伪造发送结果"
            },
            "required_config": if email_available {
                vec!["SMTP 中继（已配置）".to_string()]
            } else {
                email_missing
            },
            // 台账口径：未接入渠道的 deferred_reason 统一以「未接入」开头，紧接缺什么配置。
            "deferred_reason": email_deferred_reason.clone(),
            "payload_contract": {
                "to": "收件人（target，; 或 , 分隔；留空则用默认收件人）",
                "payload": "{\"subject\":\"主题\",\"body\":\"正文\"} 或纯文本正文",
                "default_recipients": "FAULT_PLATFORM_SMTP_TO"
            },
            "transport": email.transport_json(),
            "caliber": push_email::EMAIL_CALIBER
        },
        {
            "channel": CHANNEL_APP,
            "kind": "app",
            "label": "APP 推送",
            "available": app_available,
            "state": if app_available { "ready" } else { "unconfigured" },
            "docx": "段 73 告警推送拓展：APP 推送",
            "delivery": if app_available {
                "POST JSON 到推送网关（title/body/targets），带 Bearer 令牌；失败累加尝试次数并自动补发，超上限转死信"
            } else {
                "不可投递：未配置推送网关，不伪造发送结果"
            },
            "required_config": if app_available {
                vec!["推送网关（已配置）".to_string()]
            } else {
                app_missing
            },
            "deferred_reason": app_deferred_reason,
            "payload_contract": {
                "to": "目标设备/用户标识（target，; 或 , 分隔）",
                "payload": "{\"title\":\"标题\",\"body\":\"正文\",\"targets\":[\"设备令牌\"]} 或纯文本正文（用默认标题）",
                "default_title": push_gateway::DEFAULT_APP_TITLE
            },
            "transport": gateways.app.config().map(push_gateway::AppConfig::detail_json),
            "caliber": push_gateway::APP_CALIBER
        },
        {
            "channel": CHANNEL_FTP,
            "kind": "ftp",
            "label": "FTP 文件投递",
            "available": ftp_available,
            "state": if ftp_available { "ready" } else { "unconfigured" },
            "docx": "段 71 接口对外推送：FTP 与第三方平台交换数据",
            "delivery": if ftp_available {
                "登录 → TYPE I → 可选 CWD → PASV → STOR 上传文件 → 以 226/250 为成功；失败累加尝试次数并自动补发，超上限转死信"
            } else {
                "不可投递：未配置 FTP 服务器，不伪造上传结果"
            },
            "required_config": if ftp_available {
                vec!["FTP 服务器（已配置）".to_string()]
            } else {
                ftp_missing
            },
            "deferred_reason": ftp_deferred_reason,
            "payload_contract": {
                "file_name": "文件名（留空用 FAULT_PLATFORM_FTP_FILE_NAME 模板）",
                "content": "报文内容（纯文本或 JSON 原样落盘）",
                "remote_dir": "目标目录（留空用 FAULT_PLATFORM_FTP_DIR）"
            },
            "transport": gateways.ftp.config().map(crate::push_ftp::FtpConfig::detail_json),
            "caliber": crate::push_ftp::FTP_CALIBER
        },
        {
            "channel": "iec61850",
            "kind": "iec61850",
            "label": "IEC 61850 对接",
            "available": false,
            "state": "unconfigured",
            "docx": "段 71 接口对外推送：61850 与调度/运维平台互联",
            "delivery": "未实现：缺 IEC 61850 MMS 客户端与现场点表，不伪造上送结果",
            "required_config": ["站控层 IP 与端口", "IED 点表（数据集/报告控制块）", "联调窗口"],
            "deferred_reason": "未接入 IEC 61850：需现场点表、MMS 客户端实现与调度侧联调窗口",
            "payload_contract": {"ied": "目标 IED", "dataset": "数据集引用", "values": {"点号": "值"}}
        }
    ]);
    let items = channels.as_array().cloned().unwrap_or_default();
    let available = items.iter().filter(|item| item["available"] == true).count();
    let deferred = items.len().saturating_sub(available);
    let gateway_detail = gateways.detail_json();
    let sms_detail = gateway_detail
        .get("sms")
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    let app_detail = gateway_detail
        .get("app")
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    let ftp_detail = gateway_detail
        .get("ftp")
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    serde_json::json!({
        "channels": channels,
        "total": items.len(),
        "available": available,
        "deferred": deferred,
        "email": {
            "channel": CHANNEL_EMAIL,
            "configured": email_available,
            "transport": email.transport_json(),
            "missing_config": email.missing_config(),
            "reason": email.reason(),
            "caliber": push_email::EMAIL_CALIBER,
        },
        "sms": sms_detail,
        "app": app_detail,
        "ftp": ftp_detail,
        "caliber": "台账只登记能力：available=true 才是真正可投递的渠道；未接入渠道入队会被拒绝，并给出缺什么配置",
    })
}

/// 投递配置与运行状态，挂在队列查询接口里返回。
pub fn config_json() -> serde_json::Value {
    let interval = interval_seconds();
    let status = {
        let guard = status_cell()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.clone()
    };
    serde_json::json!({
        "enabled": interval > 0,
        "interval_s": interval,
        "max_attempts": max_attempts(),
        "timeout_ms": timeout().as_millis() as u64,
        "batch_limit": BATCH_LIMIT,
        "last_run_at": status.last_run_at,
        "last_sent": status.last_sent,
        "last_failed": status.last_failed,
        "runs": status.runs,
    })
}

fn record(sent: u64, failed: u64) {
    let mut guard = status_cell()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    guard.last_run_at = Some(Utc::now().to_rfc3339());
    guard.last_sent = sent;
    guard.last_failed = failed;
    guard.runs += 1;
}

/// 解析 `http://host[:port][/path]` 目标。当前只用标准库 TCP，不支持 https。
fn parse_target(target: &str) -> Result<(String, u16, String), String> {
    if let Some(rest) = target.strip_prefix("https://") {
        return Err(format!("暂不支持 https 目标（无 TLS 依赖）: {rest}"));
    }
    let rest = target
        .strip_prefix("http://")
        .ok_or_else(|| format!("目标必须形如 http://host:port/path: {target}"))?;
    let (authority, path) = match rest.find('/') {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, "/"),
    };
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) => (
            host.to_string(),
            port.parse::<u16>()
                .map_err(|_| format!("目标端口无法解析: {authority}"))?,
        ),
        None => (authority.to_string(), 80),
    };
    if host.is_empty() {
        return Err(format!("目标缺少主机: {target}"));
    }
    Ok((host, port, path.to_string()))
}

/// 阻塞投递一次；成功返回状态码，失败返回可读原因（写入 `last_error`）。
pub fn deliver_blocking(target: &str, payload: &str) -> Result<u16, String> {
    let (host, port, path) = parse_target(target)?;
    let address = (host.as_str(), port)
        .to_socket_addrs()
        .map_err(|error| format!("解析 {host}:{port} 失败: {error}"))?
        .next()
        .ok_or_else(|| format!("{host}:{port} 无可用地址"))?;
    let timeout = timeout();
    let mut stream = TcpStream::connect_timeout(&address, timeout)
        .map_err(|error| format!("连接 {address} 失败: {error}"))?;
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|error| format!("设置读超时失败: {error}"))?;
    stream
        .set_write_timeout(Some(timeout))
        .map_err(|error| format!("设置写超时失败: {error}"))?;
    let head = format!(
        "POST {path} HTTP/1.1\r\nHost: {host}:{port}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        payload.len()
    );
    stream
        .write_all(head.as_bytes())
        .and_then(|()| stream.write_all(payload.as_bytes()))
        .and_then(|()| stream.flush())
        .map_err(|error| format!("请求写入失败: {error}"))?;
    let mut raw = Vec::new();
    stream
        .read_to_end(&mut raw)
        .map_err(|error| format!("响应读取失败: {error}"))?;
    let head_end = raw
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .ok_or_else(|| "响应缺少头部结束符".to_string())?;
    let status_line = String::from_utf8_lossy(&raw[..head_end])
        .lines()
        .next()
        .unwrap_or("")
        .to_string();
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|value| value.parse::<u16>().ok())
        .ok_or_else(|| format!("状态行无法解析: {status_line}"))?;
    if (200..300).contains(&status) {
        Ok(status)
    } else {
        Err(format!("目标返回 HTTP {status}"))
    }
}

/// 异步投递：把阻塞网络操作放到 blocking 线程池。
pub async fn deliver(target: String, payload: String) -> Result<u16, String> {
    match tokio::task::spawn_blocking(move || deliver_blocking(&target, &payload)).await {
        Ok(result) => result,
        Err(error) => Err(format!("投递任务失败: {error}")),
    }
}

/// 按渠道投递一条队列记录。
///
/// 渠道在入队时已经定死（`notifications.channel`），这里不再猜测：HTTP 走 `deliver`，
/// 邮件走 SMTP，短信与 APP 走 HTTP 网关，FTP 走文件上传；渠道配置在途中被撤掉时直接报错转重试。
pub async fn deliver_record(
    record: &persistence::NotificationRecord,
    email: &EmailStatus,
    gateways: &Gateways,
) -> Result<String, String> {
    match record.channel.as_str() {
        push_gateway::CHANNEL_SMS | push_gateway::CHANNEL_APP | CHANNEL_FTP => {
            gateways
                .deliver(&record.channel, record.target.clone(), record.payload.clone())
                .await
        }
        CHANNEL_EMAIL => match email.config() {
            Some(config) => {
                push_email::deliver(config.clone(), record.target.clone(), record.payload.clone()).await
            }
            None => Err(format!(
                "邮件渠道未配置：{}",
                email.reason().unwrap_or("缺少 SMTP 配置")
            )),
        },
        CHANNEL_HTTP => deliver(record.target.clone(), record.payload.clone())
            .await
            .map(|status| format!("HTTP {status}")),
        other => Err(format!("未知通知渠道 {other}，未投递")),
    }
}

/// 补发一批待发送推送（离线缓存 → 网络恢复后补发）。
pub async fn flush_once(
    store: &Store,
    email: &EmailStatus,
    gateways: &Gateways,
) -> serde_json::Value {
    let started_at = Utc::now().to_rfc3339();
    let max = max_attempts();
    let pending = match store.pending_notifications(BATCH_LIMIT).await {
        Ok(records) => records,
        Err(error) => {
            return serde_json::json!({
                "started_at": started_at,
                "finished_at": Utc::now().to_rfc3339(),
                "error": error.to_string(),
            });
        }
    };
    let attempted = pending.len();
    let mut sent = 0_u64;
    let mut failed = 0_u64;
    let mut dead = 0_u64;
    for item in &pending {
        match deliver_record(item, email, gateways).await {
            Ok(_) => {
                if store.mark_notification_sent(item.id).await.unwrap_or(false) {
                    sent += 1;
                }
            }
            Err(error) => {
                let will_die = item.attempt + 1 >= max;
                if store
                    .mark_notification_failed(item.id, &error, max)
                    .await
                    .unwrap_or(false)
                {
                    failed += 1;
                    if will_die {
                        dead += 1;
                    }
                } else {
                    tracing::warn!(id = item.id, %error, "推送失败状态写入失败");
                }
            }
        }
    }
    record(sent, failed);
    let queue = match store.notification_backpressure().await {
        Ok((pending, dead)) => serde_json::json!({"pending": pending, "failed": dead}),
        Err(_) => serde_json::Value::Null,
    };
    serde_json::json!({
        "started_at": started_at,
        "finished_at": Utc::now().to_rfc3339(),
        "attempted": attempted,
        "sent": sent,
        "failed": failed,
        "dead": dead,
        "max_attempts": max,
        "queue": queue,
    })
}

/// 启动后台补发任务；间隔配成 `0` 时只记日志，不自动投递。
pub fn spawn_push_outbox(state: crate::AppState, email: EmailStatus, gateways: Gateways) {
    let interval = interval_seconds();
    if interval == 0 {
        tracing::info!("推送自动补发已关闭（FAULT_PLATFORM_PUSH_INTERVAL_SECONDS=0）");
        return;
    }
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(interval));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            ticker.tick().await;
            let Ok(targets) = crate::database_context::list_ready_business(&state).await else {
                tracing::warn!("推送补发无法读取就绪地区");
                continue;
            };
            for target in targets {
            let Ok(lease) = crate::database_context::checkout_business(&state, &target).await else {
                tracing::warn!(database_id = %target.database_id, "推送补发借出地区失败，继续其他地区");
                continue;
            };
            let result = flush_once(&lease, &email, &gateways).await;
            let sent = result["sent"].as_u64().unwrap_or(0);
            let failed = result["failed"].as_u64().unwrap_or(0);
            if sent > 0 || failed > 0 {
                tracing::info!(sent, failed, "推送队列补发完成");
            }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_parsing_rejects_https_and_keeps_path() {
        assert!(parse_target("https://example.com/x").is_err());
        assert!(parse_target("ftp://example.com/x").is_err());
        let (host, port, path) = parse_target("http://127.0.0.1:9527/hook").expect("应解析成功");
        assert_eq!(host, "127.0.0.1");
        assert_eq!(port, 9527);
        assert_eq!(path, "/hook");
        let (host, port, path) = parse_target("http://localhost").expect("应解析成功");
        assert_eq!(host, "localhost");
        assert_eq!(port, 80);
        assert_eq!(path, "/");
    }

    fn unconfigured_email() -> EmailStatus {
        EmailStatus::from_lookup(|_| None)
    }

    fn unconfigured_gateways() -> Gateways {
        Gateways::from_lookup(|_| None)
    }

    fn configured_sms_gateways() -> Gateways {
        Gateways::from_lookup(|name| match name {
            "FAULT_PLATFORM_SMS_URL" => Some("http://127.0.0.1:9527/sms".to_string()),
            "FAULT_PLATFORM_SMS_TO" => Some("13800138000".to_string()),
            _ => None,
        })
    }

    fn configured_app_gateways() -> Gateways {
        Gateways::from_lookup(|name| match name {
            "FAULT_PLATFORM_APP_PUSH_URL" => Some("http://127.0.0.1:9527/app".to_string()),
            _ => None,
        })
    }

    #[test]
    fn channel_catalog_marks_email_unavailable_without_smtp_config() {
        let ledger = channels_json(&unconfigured_email(), &unconfigured_gateways());
        assert_eq!(ledger["total"], 6);
        assert_eq!(ledger["available"], 1, "未配置 SMTP 时只有 HTTP 可投递");
        assert_eq!(ledger["email"]["configured"], false);
        let email = ledger["channels"]
            .as_array()
            .expect("渠道数组")
            .iter()
            .find(|item| item["channel"] == CHANNEL_EMAIL)
            .expect("台账里必须有邮件渠道");
        assert_eq!(email["available"], false);
        assert_eq!(email["state"], "unconfigured");
        let required = email["required_config"].to_string();
        assert!(required.contains("FAULT_PLATFORM_SMTP_HOST"), "要写明缺哪个变量: {required}");
        assert!(email["deferred_reason"].as_str().is_some_and(|text| !text.is_empty()));
        // 台账不暴露传输细节（未配置时 transport 为空），口令字段永远不进 JSON。
        assert!(ledger["sms"]["transport"].is_null());
        assert!(ledger["app"]["transport"].is_null());
    }

    #[test]
    fn channel_catalog_marks_email_ready_when_smtp_configured() {
        let status = EmailStatus::from_lookup(|name| match name {
            "FAULT_PLATFORM_SMTP_HOST" => Some("smtp.cepri.local".to_string()),
            "FAULT_PLATFORM_SMTP_FROM" => Some("fault@cepri.local".to_string()),
            "FAULT_PLATFORM_SMTP_TO" => Some("ops@cepri.local".to_string()),
            _ => None,
        });
        let ledger = channels_json(&status, &unconfigured_gateways());
        assert_eq!(ledger["available"], 2, "配好 SMTP 后 HTTP + 邮件都可投递");
        assert_eq!(ledger["email"]["configured"], true);
        let email = ledger["channels"]
            .as_array()
            .expect("渠道数组")
            .iter()
            .find(|item| item["channel"] == CHANNEL_EMAIL)
            .expect("台账里必须有邮件渠道");
        assert_eq!(email["state"], "ready");
        assert_eq!(email["transport"]["host"], "smtp.cepri.local");
        assert!(email["deferred_reason"].is_null());
    }

    #[test]
    fn channel_catalog_reports_sms_and_app_gaps_then_readiness() {
        let deferred = channels_json(&unconfigured_email(), &unconfigured_gateways());
        let channels = deferred["channels"].as_array().expect("渠道数组").clone();
        let pick = |channel: &str| {
            channels
                .iter()
                .find(|item| item["channel"] == channel)
                .cloned()
                .expect("台账里必须有该渠道")
        };
        let sms = pick(CHANNEL_SMS);
        assert_eq!(sms["available"], false);
        assert_eq!(sms["state"], "unconfigured");
        assert!(sms["deferred_reason"]
            .as_str()
            .is_some_and(|text| text.starts_with("未接入短信渠道：")));
        assert!(sms["required_config"]
            .to_string()
            .contains("FAULT_PLATFORM_SMS_URL"));
        assert_eq!(deferred["sms"]["configured"], false);
        let app = pick(CHANNEL_APP);
        assert!(app["deferred_reason"]
            .as_str()
            .is_some_and(|text| text.starts_with("未接入APP渠道：")));
        assert_eq!(deferred["app"]["configured"], false);

        let sms_ready = channels_json(&unconfigured_email(), &configured_sms_gateways());
        assert_eq!(sms_ready["available"], 2, "HTTP + 短信");
        assert_eq!(sms_ready["sms"]["configured"], true);
        assert_eq!(sms_ready["sms"]["transport"]["url"]["port"], 9527);
        assert!(
            sms_ready["sms"]["transport"].get("password").is_none(),
            "台账不泄露口令"
        );

        let app_ready = channels_json(&unconfigured_email(), &configured_app_gateways());
        assert_eq!(app_ready["available"], 2, "HTTP + APP");
        assert_eq!(app_ready["app"]["configured"], true);
        assert!(
            app_ready["app"]["transport"].get("token").is_none(),
            "台账不泄露令牌"
        );
    }

    #[tokio::test]
    async fn unknown_channel_is_reported_instead_of_silently_dropped() {
        let record = persistence::NotificationRecord {
            id: 1,
            target: "x@y.local".to_string(),
            payload: "{}".to_string(),
            status: "pending".to_string(),
            attempt: 0,
            last_error: None,
            channel: "telegram".to_string(),
        };
        let error = deliver_record(&record, &unconfigured_email(), &unconfigured_gateways())
            .await
            .expect_err("未知渠道必须报错");
        assert!(error.contains("telegram"), "错误要带渠道名: {error}");
    }

    #[tokio::test]
    async fn sms_and_app_records_fail_loudly_when_gateway_missing() {
        let base = persistence::NotificationRecord {
            id: 3,
            target: "13800138000".to_string(),
            payload: "{\"content\":\"线路跳闸\"}".to_string(),
            status: "pending".to_string(),
            attempt: 0,
            last_error: None,
            channel: CHANNEL_SMS.to_string(),
        };
        let error = deliver_record(&base, &unconfigured_email(), &unconfigured_gateways())
            .await
            .expect_err("未配置短信网关不能假装投递成功");
        assert!(error.contains("短信渠道未配置"), "{error}");
        let app = persistence::NotificationRecord {
            channel: CHANNEL_APP.to_string(),
            ..base
        };
        let error = deliver_record(&app, &unconfigured_email(), &unconfigured_gateways())
            .await
            .expect_err("未配置 APP 网关不能假装投递成功");
        assert!(error.contains("APP 渠道未配置"), "{error}");
    }

    #[tokio::test]
    async fn email_record_without_config_fails_with_actionable_reason() {
        let record = persistence::NotificationRecord {
            id: 2,
            target: "x@y.local".to_string(),
            payload: "正文".to_string(),
            status: "pending".to_string(),
            attempt: 0,
            last_error: None,
            channel: CHANNEL_EMAIL.to_string(),
        };
        let error = deliver_record(&record, &unconfigured_email(), &unconfigured_gateways())
            .await
            .expect_err("未配置 SMTP 不能假装投递成功");
        assert!(error.contains("邮件渠道未配置"), "{error}");
    }

    #[tokio::test]
    async fn configured_gateways_deliver_sms_and_app_to_fake_servers() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::Arc;

        fn fake_gateway(reply: &'static str) -> (u16, Arc<Mutex<Vec<String>>>) {
            let listener = TcpListener::bind("127.0.0.1:0").expect("绑定假网关");
            let port = listener.local_addr().expect("本地地址").port();
            let seen = Arc::new(Mutex::new(Vec::new()));
            let sink = Arc::clone(&seen);
            std::thread::spawn(move || {
                if let Ok((mut socket, _)) = listener.accept() {
                    let mut buffer = Vec::new();
                    let mut chunk = [0_u8; 1024];
                    // 先读到请求头结束，再按 content-length 补足正文
                    let mut want = None;
                    loop {
                        match socket.read(&mut chunk) {
                            Ok(0) => break,
                            Ok(read) => {
                                buffer.extend_from_slice(&chunk[..read]);
                                if want.is_none() {
                                    if let Some(head_end) = find_head_end(&buffer) {
                                        let head = String::from_utf8_lossy(&buffer[..head_end]).to_string();
                                        let length = head
                                            .lines()
                                            .find_map(|line| {
                                                line.to_ascii_lowercase()
                                                    .strip_prefix("content-length:")
                                                    .and_then(|value| value.trim().parse::<usize>().ok())
                                            })
                                            .unwrap_or(0);
                                        want = Some(head_end + 4 + length);
                                    }
                                }
                                if want.is_some_and(|total| buffer.len() >= total) {
                                    break;
                                }
                            }
                            Err(_) => break,
                        }
                    }
                    let text = String::from_utf8_lossy(&buffer).to_string();
                    sink.lock().expect("互斥").push(text);
                    let _ = socket.write_all(reply.as_bytes());
                }
            });
            (port, seen)
        }

        fn find_head_end(buffer: &[u8]) -> Option<usize> {
            buffer.windows(4).position(|window| window == b"\r\n\r\n")
        }

        let (sms_port, sms_seen) = fake_gateway(
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
        );
        let sms = Gateways::from_lookup(|name| match name {
            "FAULT_PLATFORM_SMS_URL" => Some(format!("http://127.0.0.1:{sms_port}/sms")),
            "FAULT_PLATFORM_SMS_TO" => Some("13800138000".to_string()),
            "FAULT_PLATFORM_SMS_USER" => Some("cepri".to_string()),
            "FAULT_PLATFORM_SMS_PASSWORD" => Some("secret".to_string()),
            _ => None,
        });
        let record = persistence::NotificationRecord {
            id: 9,
            target: String::new(),
            payload: "线路跳闸".to_string(),
            status: "pending".to_string(),
            attempt: 0,
            last_error: None,
            channel: CHANNEL_SMS.to_string(),
        };
        let summary = deliver_record(&record, &unconfigured_email(), &sms)
            .await
            .expect("配置齐全应真的投递成功");
        assert!(summary.contains("短信网关"), "{summary}");
        let request = sms_seen.lock().expect("互斥").first().cloned().unwrap_or_default();
        assert!(request.starts_with("POST /sms "), "{request}");
        assert!(request.contains("mobile=13800138000"), "{request}");
        assert!(request.contains("content=%E7%BA%BF%E8%B7%AF"), "正文要 URL 编码: {request}");

        let (app_port, app_seen) = fake_gateway(
            "HTTP/1.1 201 Created\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
        );
        let app = Gateways::from_lookup(|name| match name {
            "FAULT_PLATFORM_APP_PUSH_URL" => Some(format!("http://127.0.0.1:{app_port}/app")),
            "FAULT_PLATFORM_APP_PUSH_TOKEN" => Some("token-123".to_string()),
            _ => None,
        });
        let record = persistence::NotificationRecord {
            id: 10,
            target: "device-1".to_string(),
            payload: "{\"title\":\"告警\",\"body\":\"线路跳闸\"}".to_string(),
            channel: CHANNEL_APP.to_string(),
            ..record
        };
        let summary = deliver_record(&record, &unconfigured_email(), &app)
            .await
            .expect("配置齐全应真的投递成功");
        assert!(summary.contains("APP 网关"), "{summary}");
        let request = app_seen.lock().expect("互斥").first().cloned().unwrap_or_default();
        assert!(request.starts_with("POST /app "), "{request}");
        assert!(request.to_ascii_lowercase().contains("authorization: bearer token-123"), "{request}");
        assert!(request.contains("\"body\":\"线路跳闸\""), "{request}");
    }
}
