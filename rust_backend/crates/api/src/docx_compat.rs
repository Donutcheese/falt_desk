//! docx 段 117–225「数据表结构」的只读兼容接口。
//!
//! 甲方按 docx 的表名/列名验收时，直接查这两个接口即可拿到 12 张表的列清单与样例行；
//! 底层物理表结构不动（参数库仍是 `generic_records` 的 JSON body），视图只做投影。
//!
//! 只读是硬口径：这两个接口没有任何写方法，`read_only: true` 写进响应里。

use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use persistence::docx_views::{table_by_key, table_json};
use serde::Deserialize;
use serde_json::json;

use crate::{require_v2, v2, AppState};

#[derive(Deserialize)]
pub struct RowsQuery {
    /// 取样行数，默认 50，上限 200（只做核对，不做导出）。
    limit: Option<i64>,
    database_id: Option<String>,
}

/// `GET /api/v2/compat/docx-tables`：12 张兼容视图的目录 + 行数。
pub async fn list_docx_tables(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(response) = require_v2(&state, &headers, "waves.read").await {
        return response;
    }
    let store = match crate::scoped_business(&state, &headers, None).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    match store.docx_view_catalog().await {
        Ok(mut catalog) => {
            catalog["read_only"] = json!(true);
            catalog["docx"] = json!("段 117–225 第 6 章：参数库 5.1、实时库 5.2、历史库 5.3");
            catalog["api"] = json!({
                "tables": "GET /api/v2/compat/docx-tables",
                "rows": "GET /api/v2/compat/docx-tables/{key}/rows?limit=N",
                "note": "只读；视图名与 docx 表名同形（tb_ 前缀），列名按 docx 原文",
            });
            Json(catalog).into_response()
        }
        Err(error) => v2(
            StatusCode::INTERNAL_SERVER_ERROR,
            "docx_views_unavailable",
            &format!("docx 兼容视图不可用：{error}"),
        ),
    }
}

/// `GET /api/v2/compat/docx-tables/{key}/rows`：某张兼容视图的样例行。
///
/// 审计日志表单独要求 `audit.read`：别人能看波形行，不等于能看谁在什么时候改了什么。
pub async fn docx_table_rows(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(key): Path<String>,
    Query(query): Query<RowsQuery>,
) -> Response {
    let Some(table) = table_by_key(&key) else {
        return v2(
            StatusCode::NOT_FOUND,
            "unknown_docx_table",
            &format!("未知的 docx 兼容表「{key}」；可选值见 GET /api/v2/compat/docx-tables"),
        );
    };
    let permission = if table.key == "audit_log" {
        "audit.read"
    } else {
        "waves.read"
    };
    if let Err(response) = require_v2(&state, &headers, permission).await {
        return response;
    }
    let store = match crate::scoped_business(&state, &headers, query.database_id.as_deref()).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    let limit = query.limit.unwrap_or(50).clamp(1, 200);
    match store.docx_view_rows(table, limit).await {
        Ok(rows) => {
            let mut body = table_json(table);
            body["limit"] = json!(limit);
            body["returned"] = json!(rows.len());
            body["rows"] = json!(rows);
            Json(body).into_response()
        }
        Err(error) => v2(
            StatusCode::INTERNAL_SERVER_ERROR,
            "docx_views_unavailable",
            &format!("读取兼容视图 {} 失败：{error}", table.view),
        ),
    }
}
