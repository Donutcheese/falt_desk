//! 请求级来源 IP（审计日志「操作 IP」，docx 段 101）。
//!
//! 审计写入点分布在 api 层几十处，如果逐处把 `HeaderMap` 传进去，会污染所有
//! `append_audit` 调用签名；这里改用 tokio task-local：中间件在进入 handler 前把
//! 来源 IP 挂到当前任务上下文，`Store::append_audit` / `append_audit_tx` 写日志时
//! 直接读取即可；后台任务（定时备份、归档、推送投递）没有作用域，读到 `None`。
//!
//! 注意：来源 IP **不进固化链的规范化串**。原因有二——① 已有的日志行没有该列，
//! 若把 IP 算进哈希，老库校验会全部变成不匹配；② IP 只是取证辅助信息，链要证明
//! 的是「这 9 个业务字段没被改过」。口径写进 `AUDIT_CLIENT_IP_CALIBER`。

use std::future::Future;

tokio::task_local! {
    static CLIENT_IP: String;
}

/// 来源 IP 字段的口径说明（对外接口回读，避免调用方以为是「客户端上报」的值）。
pub const AUDIT_CLIENT_IP_CALIBER: &str =
    "来源 IP 取自反向代理头 X-Forwarded-For（取第一跳）或 X-Real-IP，均缺失时为空；\
     不参与固化链哈希，仅作取证参考；后台任务（定时备份/归档/推送投递）没有来源 IP。";

/// 在作用域内执行 future。作用域外读取一律返回 `None`。
pub async fn scope<F, T>(ip: String, future: F) -> T
where
    F: Future<Output = T>,
{
    CLIENT_IP.scope(ip, future).await
}

/// 当前任务上下文的来源 IP；未设置（或不在作用域内）返回 `None`。
pub fn current() -> Option<String> {
    CLIENT_IP.try_with(|value| value.clone()).ok()
}

/// 归一化代理头：`X-Forwarded-For` 可能是 `client, proxy1, proxy2`，只取第一跳。
///
/// 返回 `None` 表示「没有可用 IP」：空串、全空白、含控制字符、超过 64 字符都丢弃，
/// 避免把注入内容原样写进审计表。
pub fn normalize(raw: &str) -> Option<String> {
    let first = raw.split(',').next().unwrap_or("").trim();
    if first.is_empty() || first.chars().any(|ch| ch.is_control()) {
        return None;
    }
    let candidate: String = first.chars().take(64).collect();
    if candidate.is_empty() {
        None
    } else {
        Some(candidate)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_takes_first_hop_and_trims() {
        assert_eq!(
            normalize(" 203.0.113.7 , 10.0.0.1, 10.0.0.2").as_deref(),
            Some("203.0.113.7")
        );
        assert_eq!(normalize("10.1.2.3").as_deref(), Some("10.1.2.3"));
        assert_eq!(normalize("2001:db8::1, 10.0.0.1").as_deref(), Some("2001:db8::1"));
    }

    #[test]
    fn normalize_rejects_empty_and_control_characters() {
        assert_eq!(normalize(""), None);
        assert_eq!(normalize("   "), None);
        assert_eq!(normalize(",10.0.0.1"), None);
        assert_eq!(normalize("10.0.0.1\ninjected"), None);
        let long = "1".repeat(80);
        assert_eq!(normalize(&long).map(|value| value.len()), Some(64));
    }

    #[tokio::test]
    async fn scope_exposes_ip_only_inside_the_task() {
        assert_eq!(current(), None);
        let inside = scope("203.0.113.7".to_string(), async { current() }).await;
        assert_eq!(inside.as_deref(), Some("203.0.113.7"));
        assert_eq!(current(), None);
    }
}
