/** 一级告警的纯逻辑：筛未结案的 critical、去重「本次会话已提示过」、拼横幅文案。
 *  只做数据判断，不碰 DOM/音频，便于 node 单测；副作用在 useCriticalAlerts 里。 */

/** 未结案状态：resolved（已处置）与 recovered（已恢复）不再提示。 */
const CLOSED_STATUS = new Set(["resolved", "recovered"]);

export type AlarmLike = {
  id: number;
  level: string;
  status: string;
  title: string;
  line_name?: string | null;
  device_id?: string | null;
  occurred_at?: string | null;
  recovered?: boolean;
};

export type CriticalAlarm = {
  id: number;
  title: string;
  lineName: string | null;
  deviceId: string | null;
  occurredAt: string;
};

export function isOpenCritical(record: AlarmLike): boolean {
  if (record.level !== "critical") return false;
  if (CLOSED_STATUS.has(record.status)) return false;
  return !record.recovered;
}

function toCritical(record: AlarmLike): CriticalAlarm {
  return {
    id: record.id,
    title: record.title.trim(),
    lineName: record.line_name?.trim() || null,
    deviceId: record.device_id?.trim() || null,
    occurredAt: record.occurred_at ?? "",
  };
}

/** 未结案一级告警，按发生时间倒序（时间相同按 id 倒序），保证横幅总是显示最新一条。 */
export function pickOpenCritical(records: readonly AlarmLike[]): CriticalAlarm[] {
  return records
    .filter(isOpenCritical)
    .map(toCritical)
    .sort((left, right) => {
      if (left.occurredAt !== right.occurredAt) return left.occurredAt < right.occurredAt ? 1 : -1;
      return right.id - left.id;
    });
}

/** 本轮新出现的告警 id（不在 seen 里），用于决定是否再响一次提示音。 */
export function unseenAlarmIds(seen: ReadonlySet<number>, alarms: readonly CriticalAlarm[]): number[] {
  return alarms.map((alarm) => alarm.id).filter((id) => !seen.has(id));
}

/** 横幅主文案：一级紧急 · 线路 · 标题；线路缺失时退到装置或「未关联线路」。 */
export function alertSummary(alarm: Pick<CriticalAlarm, "title" | "lineName" | "deviceId">): string {
  const scope = alarm.lineName ?? alarm.deviceId ?? "未关联线路";
  return `一级紧急告警 · ${scope} · ${alarm.title}`;
}

/** 横幅副文案：条数与最近发生时间，避免多张横幅堆叠。 */
export function alertDigest(alarms: readonly CriticalAlarm[]): string {
  if (alarms.length === 0) return "无未结案一级告警";
  const extra = alarms.length > 1 ? `，另有 ${alarms.length - 1} 条待处置` : "";
  return `共 ${alarms.length} 条未结案一级告警${extra}`;
}

/** 声音开关按钮文案。 */
export function soundToggleLabel(enabled: boolean): string {
  return enabled ? "提示音已开启" : "提示音已静音";
}
