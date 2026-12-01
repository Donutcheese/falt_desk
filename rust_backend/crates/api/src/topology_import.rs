//! 拓扑整版校验与替换导入（迁移 parity：`capability.topo.import`）。
//!
//! 路径刻意不复用契约里既有的 `/api/v2/topology/validate`（规划校验，返回 TopologyValidateResult）
//! 与 `/api/v2/topology/imports`（net_faultlocation 输入格式导入、站代码映射）：那两条语义不同，
//! Rust 侧也未实现。这里用 `validations` / `replacements`，避免同一路径两套语义。
//!
//! 目标：把「本地预检」升级成服务端校验 + 可预览的导入闭环。
//! 口径：校验只看结构与数值，不猜现场接线；导入是一个新版本，写入 `topology_versions` 并记审计。
//! 没有表结构变更：复用既有 `topology_versions`。

use axum::extract::rejection::JsonRejection;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::Utc;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::auth::require_v2;
use crate::{store_response, v2, AppState};

pub const TOPOLOGY_IMPORT_CALIBER: &str = "导入是对拓扑的一次整版替换：先做服务端结构校验，通过后写入新版本（topology_versions），并记审计 topology.import。校验只判断结构问题（节点缺失、引用不存在的节点、重复边、自环、负长度、孤立节点），不推断现场接线，也不代替现场核对；dry_run 只做校验与差异预览，不落库。";

pub const MAX_NODES: usize = 5000;
pub const MAX_EDGES: usize = 20000;
pub const MAX_ID_LEN: usize = 64;

/// 一条校验问题。`severity=error` 时导入会被拒绝。
#[derive(Debug, Clone, PartialEq)]
pub struct TopologyIssue {
    pub code: String,
    pub severity: String,
    pub path: String,
    pub message: String,
}

impl TopologyIssue {
    fn error(code: &str, path: String, message: String) -> Self {
        Self {
            code: code.to_string(),
            severity: "error".to_string(),
            path,
            message,
        }
    }

    fn warning(code: &str, path: String, message: String) -> Self {
        Self {
            code: code.to_string(),
            severity: "warning".to_string(),
            path,
            message,
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "code": self.code,
            "severity": self.severity,
            "path": self.path,
            "message": self.message,
        })
    }
}

/// 校验后的统计。`total_length_km` 只累加合法的正长度。
#[derive(Debug, Clone, PartialEq)]
pub struct TopologyStats {
    pub nodes: usize,
    pub edges: usize,
    pub total_length_km: f64,
    pub isolated_nodes: Vec<String>,
}

impl TopologyStats {
    pub fn to_json(&self) -> Value {
        json!({
            "nodes": self.nodes,
            "edges": self.edges,
            "total_length_km": self.total_length_km,
            "isolated_nodes": self.isolated_nodes,
        })
    }
}

/// 返回 `(issues, stats)`；结构不是对象/数组时整份文档无效，nodes/edges 记 0。
pub fn validate_document(document: &Value) -> (Vec<TopologyIssue>, TopologyStats) {
    let mut issues = Vec::new();
    if !document.is_object() {
        issues.push(TopologyIssue::error(
            "invalid_document",
            "body".into(),
            "拓扑文档必须是 JSON 对象，形如 {\"nodes\":[…],\"edges\":[…]}".into(),
        ));
        return (
            issues,
            TopologyStats {
                nodes: 0,
                edges: 0,
                total_length_km: 0.0,
                isolated_nodes: Vec::new(),
            },
        );
    }
    let nodes = match document.get("nodes").and_then(|value| value.as_array()) {
        Some(nodes) => nodes.clone(),
        None => {
            issues.push(TopologyIssue::error(
                "missing_nodes",
                "body.nodes".into(),
                "缺少 nodes 数组（拓扑节点）。".into(),
            ));
            Vec::new()
        }
    };
    let edges = match document.get("edges").and_then(|value| value.as_array()) {
        Some(edges) => edges.clone(),
        None => {
            issues.push(TopologyIssue::error(
                "missing_edges",
                "body.edges".into(),
                "缺少 edges 数组（线路区段）。".into(),
            ));
            Vec::new()
        }
    };

    if nodes.len() > MAX_NODES {
        issues.push(TopologyIssue::error(
            "too_many_nodes",
            "body.nodes".into(),
            format!("节点数量 {} 超过上限 {MAX_NODES}。", nodes.len()),
        ));
    }
    if edges.len() > MAX_EDGES {
        issues.push(TopologyIssue::error(
            "too_many_edges",
            "body.edges".into(),
            format!("区段数量 {} 超过上限 {MAX_EDGES}。", edges.len()),
        ));
    }

    let mut node_ids: Vec<String> = Vec::new();
    for (index, node) in nodes.iter().enumerate() {
        let path = format!("body.nodes[{index}]");
        let object = match node.as_object() {
            Some(object) => object,
            None => {
                issues.push(TopologyIssue::error(
                    "invalid_node",
                    path,
                    "节点必须是对象，至少含 id 字段。".into(),
                ));
                continue;
            }
        };
        let id = match object.get("id").and_then(|value| value.as_str()) {
            Some(id) => id.trim().to_string(),
            None => {
                issues.push(TopologyIssue::error(
                    "missing_node_id",
                    format!("{path}.id"),
                    "节点缺少字符串 id。".into(),
                ));
                continue;
            }
        };
        if id.is_empty() {
            issues.push(TopologyIssue::error(
                "empty_node_id",
                format!("{path}.id"),
                "节点 id 不能为空。".into(),
            ));
            continue;
        }
        if id.chars().count() > MAX_ID_LEN || id.chars().any(|c| c.is_whitespace()) {
            issues.push(TopologyIssue::error(
                "invalid_node_id",
                format!("{path}.id"),
                format!("节点 id「{id}」不合法：不能含空白字符，且不超过 {MAX_ID_LEN} 个字符。"),
            ));
            continue;
        }
        if let Some(name) = object.get("name") {
            if !name.is_null() && !name.is_string() {
                issues.push(TopologyIssue::warning(
                    "invalid_node_name",
                    format!("{path}.name"),
                    "节点 name 不是字符串，导入时会原样保留但界面不展示。".into(),
                ));
            }
        }
        if node_ids.contains(&id) {
            issues.push(TopologyIssue::error(
                "duplicate_node_id",
                format!("{path}.id"),
                format!("节点 id「{id}」重复。"),
            ));
            continue;
        }
        node_ids.push(id);
    }

    let mut edge_pairs: Vec<(String, String)> = Vec::new();
    let mut total_length_km = 0.0_f64;
    let mut connected: Vec<String> = Vec::new();
    for (index, edge) in edges.iter().enumerate() {
        let path = format!("body.edges[{index}]");
        let object = match edge.as_object() {
            Some(object) => object,
            None => {
                issues.push(TopologyIssue::error(
                    "invalid_edge",
                    path,
                    "区段必须是对象，至少含 from、to、length_km。".into(),
                ));
                continue;
            }
        };
        let from = object.get("from").and_then(|value| value.as_str()).unwrap_or("");
        let to = object.get("to").and_then(|value| value.as_str()).unwrap_or("");
        if from.is_empty() || to.is_empty() {
            issues.push(TopologyIssue::error(
                "missing_edge_endpoint",
                path,
                "区段缺少 from 或 to 节点 id。".into(),
            ));
            continue;
        }
        let mut endpoints_ok = true;
        for endpoint in [from, to] {
            if !node_ids.iter().any(|id| id == endpoint) {
                issues.push(TopologyIssue::error(
                    "unknown_node",
                    path.clone(),
                    format!("区段引用了不存在的节点「{endpoint}」。"),
                ));
                endpoints_ok = false;
            }
        }
        if from == to {
            issues.push(TopologyIssue::error(
                "self_loop",
                path.clone(),
                format!("区段的 from 与 to 相同（「{from}」），不能自环。"),
            ));
            endpoints_ok = false;
        }
        let pair = (from.to_string(), to.to_string());
        let reverse = (to.to_string(), from.to_string());
        if edge_pairs.contains(&pair) || edge_pairs.contains(&reverse) {
            issues.push(TopologyIssue::error(
                "duplicate_edge",
                path.clone(),
                format!("区段「{from}—{to}」重复（顺序不同也算同一条）。"),
            ));
        } else {
            edge_pairs.push(pair);
        }
        match object.get("length_km").and_then(|value| value.as_f64()) {
            Some(length) if length < 0.0 => issues.push(TopologyIssue::error(
                "negative_length",
                format!("{path}.length_km"),
                format!("区段「{from}—{to}」长度为负：{length}。"),
            )),
            Some(0.0) => issues.push(TopologyIssue::warning(
                "zero_length",
                format!("{path}.length_km"),
                format!("区段「{from}—{to}」长度为 0，定位换算会退化成单点。"),
            )),
            Some(length) if !length.is_finite() => issues.push(TopologyIssue::error(
                "invalid_length",
                format!("{path}.length_km"),
                format!("区段「{from}—{to}」长度不是有限数值。"),
            )),
            Some(length) => {
                total_length_km += length;
            }
            None => issues.push(TopologyIssue::error(
                "missing_length",
                format!("{path}.length_km"),
                format!("区段「{from}—{to}」缺少数值 length_km。"),
            )),
        }
        if endpoints_ok {
            for endpoint in [from, to] {
                if !connected.iter().any(|id| id == endpoint) {
                    connected.push(endpoint.to_string());
                }
            }
        }
    }

    let isolated_nodes: Vec<String> = node_ids
        .iter()
        .filter(|id| !connected.contains(id))
        .cloned()
        .collect();
    for id in &isolated_nodes {
        issues.push(TopologyIssue::warning(
            "isolated_node",
            format!("body.nodes[{id}]"),
            format!("节点「{id}」没有任何区段连接，测距不会用到它。"),
        ));
    }
    if nodes.is_empty() {
        issues.push(TopologyIssue::warning(
            "empty_nodes",
            "body.nodes".into(),
            "拓扑里没有任何节点，导入后会得到空拓扑。".into(),
        ));
    }

    (
        issues,
        TopologyStats {
            nodes: node_ids.len(),
            edges: edge_pairs.len(),
            total_length_km: (total_length_km * 1000.0).round() / 1000.0,
            isolated_nodes,
        },
    )
}

pub fn has_errors(issues: &[TopologyIssue]) -> bool {
    issues.iter().any(|issue| issue.severity == "error")
}

fn issue_list(issues: &[TopologyIssue]) -> Vec<Value> {
    issues.iter().map(TopologyIssue::to_json).collect()
}

/// 导入前后差异：节点与区段的新增/移除/长度变化。
pub fn diff_documents(previous: Option<&Value>, next: &Value) -> Value {
    let previous = previous.cloned().unwrap_or_else(|| json!({"nodes": [], "edges": []}));
    let collect = |document: &Value| -> (Vec<String>, Vec<(String, String, f64)>) {
        let nodes = document
            .get("nodes")
            .and_then(|value| value.as_array())
            .map(|nodes| {
                nodes
                    .iter()
                    .filter_map(|node| node.get("id").and_then(|id| id.as_str()).map(str::to_string))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let edges = document
            .get("edges")
            .and_then(|value| value.as_array())
            .map(|edges| {
                edges
                    .iter()
                    .filter_map(|edge| {
                        let from = edge.get("from")?.as_str()?.to_string();
                        let to = edge.get("to")?.as_str()?.to_string();
                        let length = edge.get("length_km").and_then(|value| value.as_f64()).unwrap_or(0.0);
                        Some((from, to, length))
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        (nodes, edges)
    };
    let (old_nodes, old_edges) = collect(&previous);
    let (new_nodes, new_edges) = collect(next);

    let added_nodes: Vec<&String> = new_nodes.iter().filter(|id| !old_nodes.contains(id)).collect();
    let removed_nodes: Vec<&String> = old_nodes.iter().filter(|id| !new_nodes.contains(id)).collect();
    let added_edges: Vec<String> = new_edges
        .iter()
        .filter(|(from, to, _)| {
            !old_edges
                .iter()
                .any(|(of, ot, _)| (of == from && ot == to) || (of == to && ot == from))
        })
        .map(|(from, to, _)| format!("{from}—{to}"))
        .collect();
    let removed_edges: Vec<String> = old_edges
        .iter()
        .filter(|(from, to, _)| {
            !new_edges
                .iter()
                .any(|(nf, nt, _)| (nf == from && nt == to) || (nf == to && nt == from))
        })
        .map(|(from, to, _)| format!("{from}—{to}"))
        .collect();
    let mut changed_edges: Vec<Value> = Vec::new();
    for (from, to, length) in &new_edges {
        if let Some((_, _, old_length)) = old_edges
            .iter()
            .find(|(of, ot, _)| (of == from && ot == to) || (of == to && ot == from))
        {
            if (old_length - length).abs() > 1e-9 {
                changed_edges.push(json!({
                    "edge": format!("{from}—{to}"),
                    "from_length_km": old_length,
                    "to_length_km": length,
                }));
            }
        }
    }

    json!({
        "added_nodes": added_nodes,
        "removed_nodes": removed_nodes,
        "added_edges": added_edges,
        "removed_edges": removed_edges,
        "changed_edges": changed_edges,
        "has_changes": !(added_nodes.is_empty()
            && removed_nodes.is_empty()
            && added_edges.is_empty()
            && removed_edges.is_empty()
            && changed_edges.is_empty()),
    })
}

#[derive(Debug, Deserialize)]
pub struct TopologyDocumentBody {
    /// 与 `PUT /api/v2/topology` 保持一致：拓扑正文放在 `body` 字段里。
    pub body: Value,
}

#[derive(Debug, Deserialize)]
pub struct TopologyImportBody {
    pub body: Value,
    #[serde(default)]
    pub expected_version: Option<i64>,
    #[serde(default)]
    pub dry_run: bool,
}

/// `POST /api/v2/topology/validations`：只校验不落库，结果当作数据返回（200）。
pub async fn validate_topology_document(
    State(state): State<AppState>,
    headers: HeaderMap,
    payload: Result<Json<Value>, JsonRejection>,
) -> Response {
    // 先鉴权再解析请求体：未登录请求不能从 422/400 里推断字段结构（轮 54 的教训）。
    if let Err(response) = require_v2(&state, &headers, "topology.read").await {
        return response;
    }
    let Json(raw) = match payload {
        Ok(payload) => payload,
        Err(rejection) => return bad_json_response(rejection),
    };
    let document = match extract_document(raw) {
        Ok(document) => document,
        Err(response) => return response,
    };
    let (issues, stats) = validate_document(&document);
    Json(json!({
        "valid": !has_errors(&issues),
        "issues": issue_list(&issues),
        "stats": stats.to_json(),
        "caliber": TOPOLOGY_IMPORT_CALIBER,
        "generated_at": Utc::now().to_rfc3339(),
    }))
    .into_response()
}

/// `POST /api/v2/topology/replacements`：校验通过后写新版本；`dry_run=true` 只返回差异预览。
pub async fn import_topology(
    State(state): State<AppState>,
    headers: HeaderMap,
    payload: Result<Json<Value>, JsonRejection>,
) -> Response {
    let principal = match require_v2(&state, &headers, "topology.write").await {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    let Json(raw) = match payload {
        Ok(payload) => payload,
        Err(rejection) => return bad_json_response(rejection),
    };
    let import: TopologyImportBody = match serde_json::from_value(raw.clone()) {
        Ok(import) => import,
        Err(error) => {
            return v2(
                StatusCode::UNPROCESSABLE_ENTITY,
                "bad_json",
                &format!("导入请求体不合法：{error}"),
            )
        }
    };
    let (issues, stats) = validate_document(&import.body);
    let current = state.store.latest_topology().await.ok().flatten();
    let previous_version = current.as_ref().map(|(version, _)| *version);
    let changes = diff_documents(current.as_ref().map(|(_, body)| body), &import.body);

    if has_errors(&issues) {
        let errors = issues.iter().filter(|issue| issue.severity == "error").count();
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({
                "code": "topology_invalid",
                "message": format!("导入的拓扑未通过校验：{errors} 处错误、{} 处提醒。", issues.len() - errors),
                "request_id": uuid::Uuid::new_v4().to_string(),
                "details": {
                    "issues": issue_list(&issues),
                    "stats": stats.to_json(),
                },
            })),
        )
            .into_response();
    }

    if import.dry_run {
        return Json(json!({
            "imported": false,
            "dry_run": true,
            "version": previous_version,
            "previous_version": previous_version,
            "changes": changes,
            "issues": issue_list(&issues),
            "stats": stats.to_json(),
            "caliber": TOPOLOGY_IMPORT_CALIBER,
            "generated_at": Utc::now().to_rfc3339(),
        }))
        .into_response();
    }

    match state
        .store
        .put_topology(import.expected_version, &import.body)
        .await
    {
        Ok(version) => {
            let _ = state
                .store
                .append_audit(
                    &principal.subject,
                    &principal.subject,
                    "topology.import",
                    "topology",
                    &version.to_string(),
                    "success",
                    &format!(
                        "导入拓扑：{} 个节点、{} 个区段、总长 {} km（版本 {version}）",
                        stats.nodes, stats.edges, stats.total_length_km
                    ),
                )
                .await;
            (
                StatusCode::CREATED,
                Json(json!({
                    "imported": true,
                    "dry_run": false,
                    "version": version,
                    "previous_version": previous_version,
                    "changes": changes,
                    "issues": issue_list(&issues),
                    "stats": stats.to_json(),
                    "caliber": TOPOLOGY_IMPORT_CALIBER,
                    "generated_at": Utc::now().to_rfc3339(),
                })),
            )
                .into_response()
        }
        Err(error) => store_response(error, true),
    }
}

/// 鉴权通过后请求体仍不是合法 JSON：给机器码 + 人话，不提前泄露字段结构。
fn bad_json_response(rejection: JsonRejection) -> Response {
    v2(
        StatusCode::UNPROCESSABLE_ENTITY,
        "bad_json",
        &format!("请求体不是合法 JSON：{}", rejection.body_text()),
    )
}

/// 同时接受 `{"body":{…}}` 与直接 `{"nodes":…,"edges":…}`，前者与 PUT 一致。
fn extract_document(raw: Value) -> Result<Value, Response> {
    if raw.get("body").is_some() {
        return match serde_json::from_value::<TopologyDocumentBody>(raw) {
            Ok(document) => Ok(document.body),
            Err(error) => Err(v2(
                StatusCode::UNPROCESSABLE_ENTITY,
                "bad_json",
                &format!("请求体不合法：{error}"),
            )),
        };
    }
    if raw.get("nodes").is_some() || raw.get("edges").is_some() {
        return Ok(raw);
    }
    Err(v2(
        StatusCode::UNPROCESSABLE_ENTITY,
        "bad_json",
        "请求体要写成 {\"body\":{\"nodes\":[…],\"edges\":[…]}}，或直接给 nodes/edges。",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn document(nodes: &[&str], edges: &[(&str, &str, f64)]) -> Value {
        json!({
            "nodes": nodes.iter().map(|id| json!({"id": id, "name": id})).collect::<Vec<_>>(),
            "edges": edges
                .iter()
                .map(|(from, to, length)| json!({"from": from, "to": to, "length_km": length}))
                .collect::<Vec<_>>(),
        })
    }

    #[test]
    fn valid_document_has_no_errors() {
        let (issues, stats) = validate_document(&document(&["A", "B"], &[("A", "B", 12.5)]));
        assert!(!has_errors(&issues), "{issues:?}");
        assert_eq!(stats.nodes, 2);
        assert_eq!(stats.edges, 1);
        assert!((stats.total_length_km - 12.5).abs() < 1e-9);
        assert!(stats.isolated_nodes.is_empty());
    }

    #[test]
    fn structural_problems_are_errors() {
        let bad = json!({
            "nodes": [{"id": "A"}, {"id": "A"}, {"id": ""}, {"id": "B C"}],
            "edges": [
                {"from": "A", "to": "Z", "length_km": 1.0},
                {"from": "A", "to": "A", "length_km": 1.0},
                {"from": "A", "to": "B", "length_km": -1.0},
                {"from": "A", "to": "B", "length_km": 2.0},
                {"from": "A", "to": "B", "length_km": 3.0},
                {"from": "A", "to": "B"},
            ],
        });
        let (issues, _) = validate_document(&bad);
        let codes: Vec<&str> = issues.iter().map(|issue| issue.code.as_str()).collect();
        for expected in [
            "duplicate_node_id",
            "empty_node_id",
            "invalid_node_id",
            "unknown_node",
            "self_loop",
            "negative_length",
            "duplicate_edge",
            "missing_length",
        ] {
            assert!(codes.contains(&expected), "缺少 {expected}：{codes:?}");
        }
    }

    #[test]
    fn warnings_do_not_block_import() {
        let warn = json!({
            "nodes": [{"id": "A"}, {"id": "B"}],
            "edges": [{"from": "A", "to": "B", "length_km": 0.0}],
        });
        let (issues, stats) = validate_document(&warn);
        assert!(!has_errors(&issues));
        assert!(issues.iter().any(|issue| issue.code == "zero_length"));
        let (empty_issues, empty_stats) = validate_document(&json!({"nodes": [], "edges": []}));
        assert!(!has_errors(&empty_issues));
        assert!(empty_issues.iter().any(|issue| issue.code == "empty_nodes"));
        assert_eq!(empty_stats.nodes, 0);
        assert_eq!(stats.nodes, 2);
    }

    #[test]
    fn diff_reports_changes() {
        let previous = document(&["A", "B"], &[("A", "B", 10.0)]);
        let next = document(&["A", "B", "C"], &[("A", "B", 11.5), ("B", "C", 4.0)]);
        let changes = diff_documents(Some(&previous), &next);
        assert_eq!(changes["added_nodes"], json!(["C"]));
        assert_eq!(changes["removed_nodes"], json!([]));
        assert_eq!(changes["added_edges"], json!(["B—C"]));
        assert_eq!(changes["changed_edges"][0]["edge"], json!("A—B"));
        assert_eq!(changes["has_changes"], json!(true));
        let same = diff_documents(Some(&next), &next);
        assert_eq!(same["has_changes"], json!(false));
    }

    #[test]
    fn extract_document_accepts_both_shapes() {
        let wrapped = json!({"body": {"nodes": [], "edges": []}});
        assert_eq!(
            extract_document(wrapped).unwrap(),
            json!({"nodes": [], "edges": []})
        );
        let flat = json!({"nodes": [], "edges": []});
        assert_eq!(extract_document(flat).unwrap()["nodes"], json!([]));
        assert!(extract_document(json!({"hello": 1})).is_err());
    }
}
