/** 仅本地预检（不写入、不代替服务端 validate/import 结果）。 */
export function validateTopologyClient(body: {
  nodes: { id: string }[];
  edges: { from: string; to: string; length_km: number }[];
}): string | null {
  if (!body.nodes.length) return "至少需要一个节点。";
  const ids = new Set(body.nodes.map((n) => n.id));
  if (ids.size !== body.nodes.length) return "节点 ID 重复。";
  for (const edge of body.edges) {
    if (!ids.has(edge.from) || !ids.has(edge.to)) return "边引用了不存在的节点。";
    if (!Number.isFinite(edge.length_km) || edge.length_km < 0) return "区段长度不能为负。";
  }
  return null;
}
