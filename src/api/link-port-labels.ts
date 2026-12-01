import type { SupplementLinkPort } from "./supplement-contract.ts";

/** D-09（CTO 已定）：ingest 占用态文案；禁止使用「端口空闲」等措辞。 */
export const LINK_PORT_HELD_BY_INGEST_LABEL = "本服务已占用";
export const LINK_PORT_NOT_HELD_BY_INGEST_LABEL = "本服务未占用";

/** `available` 仍表示 openapi 名称来源语义，不参与占用文案（D-09）。 */
export function linkPortIngestHoldLabel(port: Pick<SupplementLinkPort, "held_by_ingest">): string {
  return port.held_by_ingest ? LINK_PORT_HELD_BY_INGEST_LABEL : LINK_PORT_NOT_HELD_BY_INGEST_LABEL;
}
