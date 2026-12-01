import type {
  TopologyChangeSet,
  TopologyDocumentBody,
  TopologyIssue,
  TopologyReplacementResponse,
  TopologyStats,
  TopologyValidationResponse,
} from "../../../contracts/types/v2.ts";

export type {
  TopologyChangeSet,
  TopologyDocumentBody,
  TopologyIssue,
  TopologyReplacementResponse,
  TopologyStats,
  TopologyValidationResponse,
};

/** 只校验不落库；与契约里既有的 /topology/validate（规划校验）不是一条路径。 */
export const TOPOLOGY_VALIDATIONS_PATH = "/api/v2/topology/validations";
/** 整版替换导入；dry_run 只给差异预览。 */
export const TOPOLOGY_REPLACEMENTS_PATH = "/api/v2/topology/replacements";

export const TOPOLOGY_IMPORT_REASON_TEXT: Record<string, string> = {
  topology_invalid: "导入的拓扑没有通过平台校验，请按问题清单修正后再导入",
  bad_json: "内容不是合法的 JSON，请检查文件内容",
  forbidden: "当前账号没有「修改线路拓扑」权限（topology.write），只能查看",
  unauthorized: "登录已失效，请重新登录后再导入",
  store: "平台保存失败，请稍后重试或联系管理员",
};

export const TOPOLOGY_IMPORT_CALIBER =
  "导入是整版替换：平台先做结构校验（节点、引用、重复区段、自环、长度），通过后写入新版本并记审计；只点「预览」时只给差异、不写台账。校验只看结构对不对，不推断现场接线，也不代替现场核对。";

/** 从文本域或文件里读出拓扑正文：必须是含 nodes、edges 数组的 JSON 对象。 */
export function parseTopologyText(text: string): { ok: true; body: TopologyDocumentBody } | { ok: false; text: string } {
  const trimmed = text.trim();
  if (!trimmed) return { ok: false, text: "还没有内容：请先选择文件或粘贴拓扑 JSON。" };
  let parsed: unknown;
  try {
    parsed = JSON.parse(trimmed);
  } catch (error) {
    return { ok: false, text: `JSON 解析失败：${(error as Error).message}` };
  }
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
    return { ok: false, text: "顶层必须是 JSON 对象，含 nodes 与 edges 两个数组。" };
  }
  const record = parsed as Record<string, unknown>;
  const document = record.body && typeof record.body === "object" ? (record.body as Record<string, unknown>) : record;
  if (!Array.isArray(document.nodes) || !Array.isArray(document.edges)) {
    return { ok: false, text: "缺少 nodes 或 edges 数组：节点写 {\"id\":\"A\"}，区段写 {\"from\":\"A\",\"to\":\"B\",\"length_km\":1.2}。" };
  }
  return { ok: true, body: { nodes: document.nodes, edges: document.edges } as TopologyDocumentBody };
}

export function issueText(issue: TopologyIssue): string {
  const label = issue.severity === "error" ? "错误" : "提醒";
  return `${label}｜${issue.path}｜${issue.message}`;
}

export function statsText(stats: TopologyStats): string {
  const base = `${stats.nodes} 个节点 · ${stats.edges} 个区段 · 总长 ${stats.total_length_km} km`;
  if (stats.isolated_nodes.length === 0) return base;
  return `${base}；孤立节点 ${stats.isolated_nodes.join("、")}`;
}

export function validationSummary(response: TopologyValidationResponse): string {
  const errors = response.issues.filter((issue) => issue.severity === "error").length;
  const warnings = response.issues.length - errors;
  if (response.valid) {
    return warnings === 0 ? "校验通过：没有发现问题，可以导入。" : `校验通过：0 处错误、${warnings} 处提醒，可以导入。`;
  }
  return `未通过校验：${errors} 处错误、${warnings} 处提醒，按下面的清单改完再导入。`;
}

export function changeText(changes: TopologyChangeSet): string {
  if (!changes.has_changes) return "和当前版本一致，这次导入不会改动任何东西。";
  const parts: string[] = [];
  if (changes.added_nodes.length > 0) parts.push(`新增节点 ${changes.added_nodes.join("、")}`);
  if (changes.removed_nodes.length > 0) parts.push(`移除节点 ${changes.removed_nodes.join("、")}`);
  if (changes.added_edges.length > 0) parts.push(`新增区段 ${changes.added_edges.join("、")}`);
  if (changes.removed_edges.length > 0) parts.push(`移除区段 ${changes.removed_edges.join("、")}`);
  for (const edge of changes.changed_edges) {
    parts.push(`区段 ${edge.edge} 长度 ${edge.from_length_km} → ${edge.to_length_km} km`);
  }
  return parts.join("；");
}

export function replacementSummary(response: TopologyReplacementResponse): string {
  if (response.imported) {
    const from = response.previous_version === null ? "空拓扑" : `版本 ${response.previous_version}`;
    return `已导入：${from} → 版本 ${response.version ?? "—"}。`;
  }
  return "预览完成，没有写入台账。";
}

export function topologyErrorText(reason: string | undefined, fallback: string): string {
  if (!reason) return fallback;
  return TOPOLOGY_IMPORT_REASON_TEXT[reason] ?? fallback;
}
