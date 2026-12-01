import type { HealthSnapshot } from "../../state/session";
import type { OperationalCheck, Tone } from "../../state/operational";
import type { OverviewData, Slot } from "./useOverview";
import type { DeviceOverviewPage } from "../../api/deviceOverview.ts";
import { overloadCheck } from "../../api/overload.ts";
import { quarantineCheck } from "../../api/quarantine.ts";
import { retentionCheck } from "../../api/retention.ts";
import { latencyCheck } from "../../api/latency.ts";
import { haCheck } from "../../api/ha.ts";
import { ingestQualityCheck } from "../../api/ingestQuality.ts";

export type DeviceCheck = { tone: Tone; detail: string };

/**
 * 「装置在线」这一项的真实口径：读 `GET /api/v2/devices/overview` 的计数。
 *
 * - `total = 0`（台账与上报里都没有装置）→ unknown，并说明去登记，不假装正常；
 * - 全部在线 → normal；
 * - 有离线或从未上报 → warning，把在线/离线/未知三个数写出来；
 * - 读不到台账 → unknown，自带失败原因。
 *
 * 边界：在线只表示最近一次上报在阈值内，**不代表授时质量**——授时校验不在这一项里。
 */
export function deviceRuntimeCheck(slot: Slot<DeviceOverviewPage>): DeviceCheck {
  const page = slot.value;
  const counts = page?.counts;
  if (slot.status !== "ready" || !page || !counts) {
    return { tone: "unknown", detail: slot.message ?? "登录后读取装置台账" };
  }
  if (counts.total <= 0) {
    return { tone: "unknown", detail: "台账里还没有装置：去「设备配置 → 参数定值」登记，或让装置上报一次工况/波形" };
  }
  const unhealthy = counts.offline + counts.unknown;
  const detail = `在线 ${counts.online} / 共 ${counts.total}（离线 ${counts.offline}、从未上报 ${counts.unknown}）；最近 ${page.timeout_seconds} 秒内有过上报就算在线，只能证明装置有回传；授时质量不在此项判定`;
  return { tone: unhealthy === 0 ? "normal" : "warning", detail };
}

export function runtimeChecks(health: HealthSnapshot, data: OverviewData, now: number): OperationalCheck[] {
  const expiresAt = (health.shell.observedAt ?? 0) + 30000;
  const fresh = expiresAt >= now;
  const links = data.links;
  const controlFailure = links.httpStatus === 503 && (links.observedAt ?? 0) >= (links.checkedAt ?? 0);
  const overload = overloadCheck(health.shell.overload);
  const quarantine = quarantineCheck(health.shell.quarantine);
  const retention = retentionCheck(health.shell.retention);
  const latency = latencyCheck(health.shell.latency);
  const ha = haCheck(health.shell.ha);
  const device = deviceRuntimeCheck(data.devices);
  // 需求①「采集数据质量」：窗口内入库波形与被隔离报文数；样本不足按未知，不冒充正常。
  const stream = ingestQualityCheck(health.shell.ingest);
  const controlFresh = Boolean(links.value) && links.status !== "error" && !controlFailure && (links.checkedAt ?? 0) + 45000 >= now;
  return [
    { id: "api", label: "平台服务", required: true, tone: fresh ? health.shell.tone ?? "unknown" : "unknown", expiresAt, detail: fresh ? health.message : health.shell.observedAt ? "检查结果已过期，等待刷新" : "尚未完成首次检查" },
    { id: "database", label: "数据存储", required: true, tone: fresh ? health.shell.databaseTone ?? "unknown" : "unknown", expiresAt, detail: "只表示基础连通检查通过；积压数量本身不算健康证据" },
    { id: "control", label: "采集通道", required: true, tone: controlFresh ? "normal" : controlFailure ? "error" : "unknown", detail: controlFresh ? "已读到链路状态" : links.message ?? "登录后检查采集通道", expiresAt: links.observedAt ? links.observedAt + 45000 : undefined },
    { id: "overload", label: "过载保护", required: false, tone: overload.tone, detail: `采集入库限流：${overload.detail}` },
    { id: "quarantine", label: "异常数据留存", required: false, tone: quarantine.tone, detail: quarantine.detail },
    { id: "retention", label: "历史数据归档", required: false, tone: retention.tone, detail: retention.detail },
    { id: "latency", label: "入库延迟", required: false, tone: latency.tone, detail: latency.detail },
    { id: "ha", label: "主备切换", required: false, tone: ha.tone, detail: ha.detail },
    { id: "device", label: "装置在线", required: true, tone: device.tone, detail: device.detail, expiresAt: data.devices.observedAt ? data.devices.observedAt + 60000 : undefined },
    { id: "stream", label: "采集数据质量", required: true, tone: stream.tone, detail: stream.detail },
  ];
}
