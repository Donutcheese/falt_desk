//! 显式请求地区优先；未指定时使用已确认的采集运行库。

use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;

use persistence::regional_pools::{self, RegionRef, StoreLease};

use crate::{v2, AppState};

pub fn reject_context_conflict(
    headers: &HeaderMap,
    query_database_id: Option<&str>,
    body_database_id: Option<&str>,
) -> Result<(), Response> {
    let _ = selected_database(headers, query_database_id, body_database_id, None)?;
    Ok(())
}

/// 本次请求对应的稳定地区标识。没有登记地区时用 `management`，与后台扫描的单库键一致。
pub async fn business_database_id(
    state: &AppState,
    headers: &HeaderMap,
    query_database_id: Option<&str>,
    body_database_id: Option<&str>,
    path_database_id: Option<&str>,
) -> Result<String, Response> {
    let selected = selected_or_runtime(state, headers, query_database_id, body_database_id, path_database_id).await?;
    if let Some(database_id) = selected {
        let region = match regional_pools::read_region(&state.store, &database_id).await {
            Ok(region) => region,
            Err(error) => return Err(crate::store_response(error, true)),
        };
        let Some(region) = region else {
            return Err(v2(
                StatusCode::NOT_FOUND,
                "unknown_database",
                "地区不存在，不会改用默认库",
            ));
        };
        if region.state != "ready" {
            return Err(v2(
                StatusCode::CONFLICT,
                "database_unavailable",
                "目标地区不可用，不会回落到其他库",
            ));
        }
        return Ok(region.target.database_id);
    }
    match regional_pools::read_default_region(&state.store).await {
        Ok(None) => Ok("management".into()),
        Ok(Some(region)) if region.state == "ready" => Ok(region.target.database_id),
        Ok(Some(_)) => Err(v2(
            StatusCode::CONFLICT,
            "database_unavailable",
            "目标地区不可用，不会回落到其他库",
        )),
        Err(error) => Err(crate::store_response(error, true)),
    }
}

pub async fn business_store(
    state: &AppState,
    headers: &HeaderMap,
    query_database_id: Option<&str>,
    body_database_id: Option<&str>,
    path_database_id: Option<&str>,
) -> Result<StoreLease, Response> {
    let selected = selected_or_runtime(state, headers, query_database_id, body_database_id, path_database_id).await?;
    if let Some(database_id) = selected {
        let region = match regional_pools::read_region(&state.store, &database_id).await {
            Ok(region) => region,
            Err(error) => return Err(crate::store_response(error, true)),
        };
        let Some(region) = region else {
            return Err(v2(
                StatusCode::NOT_FOUND,
                "unknown_database",
                "地区不存在，不会改用默认库",
            ));
        };
        return checkout_ready(state, region).await;
    }
    match regional_pools::read_default_region(&state.store).await {
        Ok(None) => Ok(state.pools.management_lease()),
        Ok(Some(region)) => checkout_ready(state, region).await,
        Err(error) => Err(crate::store_response(error, true)),
    }
}

async fn selected_or_runtime(state: &AppState, headers: &HeaderMap, query: Option<&str>, body: Option<&str>, path: Option<&str>) -> Result<Option<String>, Response> {
    let selected = selected_database(headers, query, body, path)?;
    if selected.is_some() { return Ok(selected); }
    match persistence::runtime_database::selected(&state.store).await {
        Ok(Some(active)) => active["database_id"].as_str().map(|id| Some(id.to_owned())).ok_or_else(|| v2(StatusCode::CONFLICT,"runtime_state_invalid","运行库状态无效")),
        Ok(None) => Ok(None), Err(e) => Err(crate::store_response(e,true)),
    }
}

fn selected_database(
    headers: &HeaderMap,
    query_database_id: Option<&str>,
    body_database_id: Option<&str>,
    path_database_id: Option<&str>,
) -> Result<Option<String>, Response> {
    let header = header_value(headers, "x-database-id");
    let query = trimmed(query_database_id);
    let body = trimmed(body_database_id);
    let path = trimmed(path_database_id);
    let mut selected: Option<String> = None;
    for candidate in [header, query, body, path].into_iter().flatten() {
        if let Some(current) = &selected {
            if current != &candidate {
                return Err(v2(
                    StatusCode::CONFLICT,
                    "context_conflict",
                    "请求头、查询参数和正文里的地区标识不一致",
                ));
            }
        } else {
            selected = Some(candidate);
        }
    }
    Ok(selected)
}

async fn checkout_ready(state: &AppState, region: RegionRef) -> Result<StoreLease, Response> {
    if region.state != "ready" {
        return Err(v2(
            StatusCode::CONFLICT,
            "database_unavailable",
            "目标地区不可用，不会回落到其他库",
        ));
    }
    state
        .pools
        .checkout(region.target)
        .await
        .map_err(|message: String| v2(StatusCode::SERVICE_UNAVAILABLE, "database_unreachable", &message))
}

fn header_value(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn trimmed(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

pub fn ingress_session(headers: &HeaderMap) -> String {
    header_value(headers, "x-ingress-session").unwrap_or_default()
}

/// 一轮后台扫描要处理的地区。这里只返回描述，不借出连接。
pub struct ReadyBusiness {
    pub database_id: String,
    pub target: persistence::regional_pools::PoolTarget,
}

/// 列出就绪地区。没有登记时只包含管理库，保持旧单库进程的清理行为。
pub async fn list_ready_business(state: &AppState) -> Result<Vec<ReadyBusiness>, String> {
    let regions = regional_pools::list_ready_regions(&state.store)
        .await
        .map_err(|error| error.to_string())?;
    if regions.is_empty() {
        return Ok(vec![ReadyBusiness {
            database_id: "management".into(),
            target: persistence::regional_pools::PoolTarget {
                database_id: "management".into(),
                config_revision: 0,
                database_name: String::new(),
                use_management: true,
            },
        }]);
    }
    let mut listed = Vec::new();
    let mut saw_management = false;
    for region in regions {
        if region.target.use_management {
            if saw_management {
                continue;
            }
            saw_management = true;
        }
        listed.push(ReadyBusiness {
            database_id: region.target.database_id.clone(),
            target: region.target,
        });
    }
    if listed.is_empty() {
        return Ok(vec![ReadyBusiness {
            database_id: "management".into(),
            target: persistence::regional_pools::PoolTarget {
                database_id: "management".into(),
                config_revision: 0,
                database_name: String::new(),
                use_management: true,
            },
        }]);
    }
    Ok(listed)
}

/// 借出一个地区。调用方用完必须丢掉租约，再处理下一个地区。
pub async fn checkout_business(state: &AppState, item: &ReadyBusiness) -> Result<StoreLease, String> {
    state.pools.checkout(item.target.clone()).await
}
