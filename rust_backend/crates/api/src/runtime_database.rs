//! 运维切换：先验证并打开目标连接，最后原子发布采集运行库。
use axum::{extract::State, http::{HeaderMap, StatusCode}, response::{IntoResponse, Response}, Json};
use serde::Deserialize;
use serde_json::json;
use crate::AppState;

#[derive(Deserialize)]
pub struct SwitchBody { pub database_id: String, pub expected_generation: i64 }

pub async fn reject_active(state: &AppState, id: &str) -> Option<Response> {
    match persistence::runtime_database::selected(&state.store).await {
        Ok(Some(active)) if active["database_id"] == id => Some(crate::v2(StatusCode::CONFLICT,"active_database","请先切换当前运行库")),
        Err(e) => Some(crate::store_response(e,true)), _ => None,
    }
}

pub async fn status(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(response) = crate::auth::require_v2(&state, &headers, "databases.read").await { return response; }
    match persistence::runtime_database::selected(&state.store).await {
        Ok(Some(active)) => Json(active).into_response(),
        Ok(None) => {
            let bindings = match persistence::device_database_bindings::list_bindings(&state.store).await { Ok(items) => items, Err(e) => return crate::store_response(e,true) };
            let ids: std::collections::BTreeSet<_> = bindings.iter().filter(|item| item.state == "active").map(|item| item.database_id.clone()).collect();
            let id = if ids.len() == 1 { ids.into_iter().next() } else { None };
            Json(json!({"database_id":id,"generation":0,"mode":"device_bindings"})).into_response()
        }
        Err(e) => crate::store_response(e,true),
    }
}

pub async fn switch(State(state): State<AppState>, headers: HeaderMap, Json(body): Json<SwitchBody>) -> Response {
    let principal = match crate::auth::require_v2(&state,&headers,"databases.manage").await { Ok(p) => p, Err(r) => return r };
    let region = match persistence::regional_pools::read_region(&state.store,&body.database_id).await {
        Ok(Some(region)) => region, Ok(None) => return crate::v2(StatusCode::NOT_FOUND,"unknown_database","数据库不存在"), Err(e) => return crate::store_response(e,true),
    };
    if region.state != "ready" { return crate::v2(StatusCode::CONFLICT,"database_unavailable","数据库未就绪"); }
    let revision = region.target.config_revision;
    let store = match state.pools.checkout(region.target).await { Ok(s) => s, Err(e) => return crate::v2(StatusCode::SERVICE_UNAVAILABLE,"database_unreachable",&e) };
    // 验证实际业务查询与计算参数读取，不以登记状态冒充连接成功。
    if let Err(e) = store.list_generic("field_line_calc",0,1).await { return crate::store_response(e,true); }
    if let Err(e) = persistence::runtime_database::verify_runtime(&store).await { return crate::store_response(e,true); }
    match persistence::runtime_database::activate(&state.store,&body.database_id,body.expected_generation,revision,&principal.subject).await {
        Ok(active) => Json(json!({"state":"succeeded","active":active,"connection_reloaded":true,"channel_restarted":false})).into_response(),
        Err(e) => crate::v2(StatusCode::CONFLICT,"switch_conflict",&e.to_string()),
    }
}
