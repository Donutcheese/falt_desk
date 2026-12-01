//! 需求⑤「把数据库搬进 UI」的只读接口：docx 第 6 章 12 张兼容视图的目录 + 分页/筛选/排序/导出。
//!
//! 边界（硬口径）：
//! - **只读**：没有任何写方法，`read_only: true` 写进每个响应；写数据仍旧只走各自的业务接口。
//! - **不是 SQL 控制台**：不接受任意 SQL，`order_by` / `filter_column` 只能是该表 `columns` 里的列名。
//! - **不伪造**：列、值都来自 `tb_*` 兼容视图；平台没有的数据源在 `columns[].source` 里写明，值为空。
//!
//! 权限沿用兼容视图那套：审计日志要 `audit.read`，其余 `waves.read`。列表接口只需要 `waves.read`
//! （列目录不含数据），但审计表的分页查询仍然单独要求 `audit.read`。

use axum::{
    extract::{Path, Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use persistence::docx_views::{columns_of, table_by_key, table_json, DocxPageQuery};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{require_v2, v2, AppState};

const DEFAULT_LIMIT: i64 = 50;
const MAX_LIMIT: i64 = 500;

/// 目录接口的口径：说清「这是看数据的窗口，不是 SQL 控制台」。
pub const DB_TABLES_CALIBER: &str = "只读浏览：12 张表都是 docx 第 6 章的兼容视图（tb_ 前缀），列名按 docx 原文；平台没有的数据源给 NULL 并在 columns[].source 写明，不伪造。行数来自视图 COUNT(*)；这里不提供任意 SQL。";

/// 分页查询的口径：写清筛选/排序的作用范围与导出上限。
pub const DB_ROWS_CALIBER: &str = "只读分页：total 是筛选后的总行数，不是全表行数；order_by 与 filter_column 只接受该表列清单里的列名；export=1 时最多导出 5000 行（超出请缩小筛选范围），CSV 用 UTF-8 带 BOM 便于 Excel 打开。";

fn table_kind(section: &str) -> &'static str {
    if section.starts_with("5.2") {
        "realtime"
    } else if section.starts_with("5.3") {
        "history"
    } else {
        "params"
    }
}

fn permission_for(key: &str) -> &'static str {
    if key == "audit_log" {
        "audit.read"
    } else {
        "waves.read"
    }
}

fn now_seconds() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

#[derive(Deserialize)]
pub struct TablesQuery {
    /// `realtime` / `history` / `params`；省略表示全部。
    kind: Option<String>,
    database_id: Option<String>,
}

/// `GET /api/v2/db/tables`：12 张只读表的目录（含章节、行数、列数）。
pub async fn list_db_tables(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<TablesQuery>,
) -> Response {
    if let Err(response) = require_v2(&state, &headers, "waves.read").await {
        return response;
    }
    let store = match crate::scoped_business(&state, &headers, query.database_id.as_deref()).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    let kind = query
        .kind
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if let Some(kind) = kind {
        if !matches!(kind, "realtime" | "history" | "params") {
            return v2(
                StatusCode::BAD_REQUEST,
                "invalid_kind",
                &format!("kind 只能是 realtime / history / params，收到「{kind}」"),
            );
        }
    }
    let catalog = match store.docx_view_catalog().await {
        Ok(catalog) => catalog,
        Err(error) => {
            return v2(
                StatusCode::INTERNAL_SERVER_ERROR,
                "docx_views_unavailable",
                &format!("读取兼容视图目录失败：{error}"),
            )
        }
    };
    let counts = catalog
        .get("row_counts")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut tables = Vec::new();
    for table in catalog.get("tables").and_then(Value::as_array).into_iter().flatten() {
        let section = table.get("section").and_then(Value::as_str).unwrap_or("");
        let table_kind = table_kind(section);
        if let Some(kind) = kind {
            if kind != table_kind {
                continue;
            }
        }
        let key = table.get("key").and_then(Value::as_str).unwrap_or("");
        tables.push(json!({
            "key": key,
            "view": table.get("view"),
            "section": section,
            "title": table.get("title"),
            "kind": table_kind,
            "row_count": counts.get(key).cloned().unwrap_or_else(|| json!(0)),
            "column_count": table.get("columns").and_then(Value::as_array).map(Vec::len).unwrap_or(0),
            "read_only": true,
        }));
    }
    Json(json!({
        "tables": tables,
        "total": tables.len(),
        "read_only": true,
        "generated_at": now_seconds(),
        "caliber": DB_TABLES_CALIBER,
    }))
    .into_response()
}

#[derive(Deserialize)]
pub struct RowsQuery {
    offset: Option<i64>,
    limit: Option<i64>,
    order_by: Option<String>,
    /// `asc` / `desc`，默认升序。
    direction: Option<String>,
    filter_column: Option<String>,
    filter_value: Option<String>,
    /// `contains` / `equals`，默认 contains（模糊）。
    filter_mode: Option<String>,
    /// `1` / `true` 时返回 CSV 文件而不是 JSON。
    export: Option<String>,
    database_id: Option<String>,
}

fn wants_export(value: Option<&str>) -> bool {
    matches!(value.map(str::trim), Some("1") | Some("true") | Some("csv"))
}

fn csv_field(value: Option<&str>) -> String {
    let text = value.unwrap_or("");
    if text.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text.to_string()
    }
}

fn rows_to_csv(table: &persistence::docx_views::DocxTable, rows: &[Value]) -> String {
    let mut out = String::from("\u{feff}");
    let header = columns_of(table)
        .iter()
        .map(|column| csv_field(Some(column.name)))
        .collect::<Vec<_>>()
        .join(",");
    out.push_str(&header);
    out.push('\n');
    for row in rows {
        let line = columns_of(table)
            .iter()
            .map(|column| csv_field(row.get(column.name).and_then(Value::as_str)))
            .collect::<Vec<_>>()
            .join(",");
        out.push_str(&line);
        out.push('\n');
    }
    out
}

fn column_names(table: &persistence::docx_views::DocxTable) -> Vec<String> {
    columns_of(table).iter().map(|column| column.name.to_string()).collect()
}

/// `GET /api/v2/db/tables/{key}/rows`：某张只读表的分页数据（可筛选、排序、导出 CSV）。
pub async fn db_table_rows(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(key): Path<String>,
    Query(query): Query<RowsQuery>,
) -> Response {
    let Some(table) = table_by_key(&key) else {
        return v2(
            StatusCode::NOT_FOUND,
            "unknown_db_table",
            &format!("未知的只读表「{key}」；可选值见 GET /api/v2/db/tables"),
        );
    };
    if let Err(response) = require_v2(&state, &headers, permission_for(table.key)).await {
        return response;
    }
    let store = match crate::scoped_business(&state, &headers, query.database_id.as_deref()).await {
        Ok(store) => store,
        Err(response) => return response,
    };

    let names = column_names(table);
    let order_by = query
        .order_by
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    if let Some(column) = order_by.as_deref() {
        if !names.iter().any(|name| name == column) {
            return v2(
                StatusCode::BAD_REQUEST,
                "unknown_column",
                &format!("排序列「{column}」不在 {} 的列清单里", table.view),
            );
        }
    }
    let filter_column = query
        .filter_column
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    if let Some(column) = filter_column.as_deref() {
        if !names.iter().any(|name| name == column) {
            return v2(
                StatusCode::BAD_REQUEST,
                "unknown_column",
                &format!("筛选列「{column}」不在 {} 的列清单里", table.view),
            );
        }
    }
    let filter_value = query
        .filter_value
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    if filter_column.is_some() && filter_value.is_none() {
        return v2(
            StatusCode::BAD_REQUEST,
            "empty_filter_value",
            "给了筛选列就必须给筛选值（清空条件请两个参数都不传）",
        );
    }
    let filter_contains = !matches!(query.filter_mode.as_deref().map(str::trim), Some("equals") | Some("exact"));
    let descending = matches!(query.direction.as_deref().map(str::trim), Some("desc") | Some("DESC"));
    let export = wants_export(query.export.as_deref());
    let limit = if export {
        MAX_LIMIT * 10
    } else {
        query.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT)
    };
    let offset = if export { 0 } else { query.offset.unwrap_or(0).max(0) };

    let page = DocxPageQuery {
        offset,
        limit,
        order_by,
        descending,
        filter_column,
        filter_value,
        filter_contains,
    };
    match store.docx_view_page(table, &page).await {
        Ok((total, rows)) => {
            if export {
                let body = rows_to_csv(table, &rows);
                let filename = format!("{}.csv", table.view);
                (
                    StatusCode::OK,
                    [
                        (header::CONTENT_TYPE, "text/csv; charset=utf-8".to_string()),
                        (
                            header::CONTENT_DISPOSITION,
                            format!("attachment; filename=\"{filename}\""),
                        ),
                    ],
                    body,
                )
                    .into_response()
            } else {
                let mut body = table_json(table);
                body["kind"] = json!(table_kind(table.section));
                body["total"] = json!(total);
                body["offset"] = json!(offset);
                body["limit"] = json!(limit);
                body["returned"] = json!(rows.len());
                body["rows"] = json!(rows);
                body["generated_at"] = json!(now_seconds());
                body["caliber"] = json!(DB_ROWS_CALIBER);
                Json(body).into_response()
            }
        }
        Err(error) => v2(
            StatusCode::INTERNAL_SERVER_ERROR,
            "db_table_unavailable",
            &format!("读取只读表 {} 失败：{error}", table.view),
        ),
    }
}
