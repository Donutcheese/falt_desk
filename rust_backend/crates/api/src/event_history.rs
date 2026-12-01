//! 轮 55：事件历史回放（补 `capability.events.replay` 缺口）。
//!
//! SSE `/api/v2/events` 只推「订阅之后」的增量，界面刷新或断线重连后看不到之前发生了什么；
//! 事件本身是落库的（`events` 表），所以补一条只读历史列表：
//!
//! - `GET /api/v2/events/history`：按 id 倒序分页读已落库事件，可按 `type` 过滤；
//! - 翻页用事件游标（`before`），不暴露自增主键；
//! - 只读，不写库、不产生新事件；权限仍复用 `events.read`。
//!
//! 口径：历史列表与实时流是同一张表的两条读路径，游标与 `EventStreamItem.cursor` 同源，
//! 因此「历史里看到的事件」和「实时流里收到的事件」可以按游标对齐。事件依然不能当提交证据。

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::Utc;
use serde::Deserialize;
use serde_json::json;

use crate::{auth, v2, AppState};

pub const EVENT_HISTORY_CALIBER: &str = "事件历史与实时流读的是同一张 events 表，游标同源；\
历史按 id 倒序分页，翻页游标取上一页最后一条，不暴露自增主键。可读范围受事件保留策略约束\
（至少最近 10000 条或 24 小时，先到者为准），被清理的游标会返回 422 cursor_expired，\
此时从最新一页重新加载即可。事件是通知，不是数据库提交证据。";

/// 单页默认条数与上限。上限压住 200，避免一次拖全表。
pub const HISTORY_DEFAULT_LIMIT: i64 = 50;
pub const HISTORY_MAX_LIMIT: i64 = 200;

#[derive(Debug, Deserialize)]
pub struct EventHistoryQuery {
    pub before: Option<String>,
    #[serde(rename = "type")]
    pub event_type: Option<String>,
    pub limit: Option<i64>,
    pub database_id: Option<String>,
}

/// 分页条数归一：缺省 50，越界夹到 1..=200。
pub fn resolve_limit(raw: Option<i64>) -> i64 {
    raw.unwrap_or(HISTORY_DEFAULT_LIMIT)
        .clamp(1, HISTORY_MAX_LIMIT)
}

/// 类型过滤归一：去空白；空串视为不过滤；只允许 `[A-Za-z0-9_.-]` 且不超 64 字符。
/// 返回 `None` 表示不过滤，`Some(Err(()))` 表示类型写法不合法。
pub fn normalize_event_type(raw: Option<&str>) -> Option<Result<String, ()>> {
    let raw = raw?.trim();
    if raw.is_empty() {
        return None;
    }
    let valid = raw.len() <= 64
        && raw
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'));
    Some(if valid { Ok(raw.to_string()) } else { Err(()) })
}

/// GET /api/v2/events/history
pub async fn events_history(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<EventHistoryQuery>,
) -> Response {
    if let Err(response) = auth::require_v2(&state, &headers, "events.read").await {
        return response;
    }
    let database_id = query.database_id.clone();
    let store = match crate::scoped_business(&state, &headers, database_id.as_deref()).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    let limit = resolve_limit(query.limit);

    // 翻页游标必须是合法 uuid 且仍在表内，否则明确告诉客户端「从最新一页重来」。
    let before = match query.before.as_deref() {
        Some(before) if !before.trim().is_empty() => {
            if uuid::Uuid::parse_str(before).is_err() {
                return v2(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "cursor_invalid",
                    "before 游标格式不合法",
                );
            }
            match store.event_cursor_exists(before).await {
                Ok(true) => Some(before.to_string()),
                Ok(false) => {
                    return v2(
                        StatusCode::UNPROCESSABLE_ENTITY,
                        "cursor_expired",
                        "游标已过期或被清理，请从最新一页重新加载",
                    )
                }
                Err(error) => return crate::store_response(error, true),
            }
        }
        _ => None,
    };

    let event_type = match normalize_event_type(query.event_type.as_deref()) {
        Some(Ok(event_type)) => Some(event_type),
        Some(Err(())) => {
            return v2(
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_type",
                "type 只允许字母、数字、下划线、点与短横线，且不超过 64 字符",
            )
        }
        None => None,
    };

    let items = match store
        .list_event_history(limit, before.as_deref(), event_type.as_deref())
        .await
    {
        Ok(items) => items,
        Err(error) => return crate::store_response(error, true),
    };
    let total = match store.count_event_history(event_type.as_deref()).await {
        Ok(total) => total,
        Err(error) => return crate::store_response(error, true),
    };
    let types = match store.list_event_types().await {
        Ok(types) => types
            .into_iter()
            .map(|(event_type, count)| json!({ "type": event_type, "count": count }))
            .collect::<Vec<_>>(),
        Err(error) => return crate::store_response(error, true),
    };
    // 只有「这一页取满了」才给下一页游标；不满说明已经到底，前端不用再兜空请求。
    let next_cursor = if items.len() as i64 == limit {
        items
            .last()
            .and_then(|item| item.get("cursor"))
            .and_then(|cursor| cursor.as_str())
            .map(str::to_string)
    } else {
        None
    };

    Json(json!({
        "items": items,
        "total": total,
        "limit": limit,
        "types": types,
        "next_cursor": next_cursor,
        "caliber": EVENT_HISTORY_CALIBER,
        "generated_at": Utc::now().to_rfc3339(),
    }))
    .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limit_defaults_and_clamps() {
        assert_eq!(resolve_limit(None), HISTORY_DEFAULT_LIMIT);
        assert_eq!(resolve_limit(Some(0)), 1);
        assert_eq!(resolve_limit(Some(-5)), 1);
        assert_eq!(resolve_limit(Some(20)), 20);
        assert_eq!(resolve_limit(Some(10_000)), HISTORY_MAX_LIMIT);
    }

    #[test]
    fn event_type_is_trimmed_and_validated() {
        assert_eq!(normalize_event_type(None), None);
        assert_eq!(normalize_event_type(Some("   ")), None);
        assert_eq!(
            normalize_event_type(Some(" wave.ready ")),
            Some(Ok("wave.ready".to_string()))
        );
        assert_eq!(
            normalize_event_type(Some("wave.failed")),
            Some(Ok("wave.failed".to_string()))
        );
        assert_eq!(normalize_event_type(Some("bad type")), Some(Err(())));
        assert_eq!(normalize_event_type(Some("bad;drop")), Some(Err(())));
        let long = "a".repeat(65);
        assert_eq!(normalize_event_type(Some(&long)), Some(Err(())));
    }
}
