export type TopoBody = {
  version: number;
  nodes: { id: string; name?: string }[];
  edges: { from: string; to: string; length_km: number }[];
};

/** 当前本机 API 返回 {version, body}；同时兼容已展开的旧前端草稿。 */
export function readTopologyDocument(value: unknown): TopoBody | null {
  if (!value || typeof value !== "object") return null;
  const record = value as Record<string, unknown>;
  const body = (record.body ?? record) as Record<string, unknown>;
  if (!body || typeof body !== "object" || !Number.isInteger(record.version) || !Array.isArray(body.nodes) || !Array.isArray(body.edges)) return null;
  if (!body.nodes.every(node => node && typeof node.id === "string" && (node.name === undefined || typeof node.name === "string"))) return null;
  if (!body.edges.every(edge => edge && typeof edge.from === "string" && typeof edge.to === "string" && typeof edge.length_km === "number" && Number.isFinite(edge.length_km))) return null;
  return { version: record.version as number, nodes: body.nodes, edges: body.edges };
}
