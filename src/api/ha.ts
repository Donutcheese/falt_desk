import type { Tone } from "../state/operational";

/**
 * docx 817 段 238「后期支持主备切换」/ 段 13「双机的主从备份」的主备摘要。
 *
 * 轮 59 起后端用数据库单行租约实现主从：默认 `single`（不读写租约，行为与以前一致），
 * 设 `FAULT_PLATFORM_HA_MODE=lease` 后多实例共用同一数据库、靠心跳抢租约决定谁是主。
 * 租约只决定「谁是主」，不做数据库复制，也没有 VIP 漂移；这里如实显示本节点角色与租约状态。
 */
export type HaStatus = {
  /** `single` 单机部署 / `lease` 主备租约模式 */
  mode: string;
  /** 本节点角色；单机模式恒为 primary */
  role: string;
  /** 本节点标识 */
  node_id: string;
  /** 租约围栏令牌，每次换主加一 */
  epoch: number;
  /** 当前租约持有者；无人持有时为 null */
  holder_node: string | null;
  switchover_supported: boolean;
  deferred: boolean;
  heartbeat_age_ms?: number | null;
  lease_ttl_ms?: number | null;
  lease_detail?: string;
  last_error?: string | null;
  checked_ms?: number;
  heartbeat_interval_ms?: number;
  caliber?: string;
};

export const HA_PATH = "/api/v2/ops/ha-status";
export const HA_SWITCHOVER_PATH = "/api/v2/ops/ha/switchover";
export const HA_PERMISSION = "ops.ha.switchover";

/** 口径：租约解决「谁是主」，不解决复制与入口漂移。 */
export const HA_CALIBER =
  "主备模式只决定「谁是主」：两台机器连同一个台账，靠心跳抢同一条主备记录，"
  + "每次换主序号（epoch）加一，旧主续不上就自动让位，因此不会出现两台同时写。"
  + "台账复制、VIP/域名自动切换、登录会话保持本版都不做，需要网络与台账层面各自解决；"
  + "备机只读，写操作会被拒绝（503 standby_read_only），看数据照常。";

export const HA_ROLE_TEXT: Record<string, string> = { primary: "主机（可写）", standby: "备机（只读）" };
export const HA_MODE_TEXT: Record<string, string> = { single: "单机部署", lease: "主备租约模式" };

export function haModeText(mode: string): string {
  return HA_MODE_TEXT[mode] ?? `部署模式 ${mode}`;
}

export function haRoleText(role: string): string {
  return HA_ROLE_TEXT[role] ?? `角色 ${role}`;
}

/** 心跳年龄：毫秒转「x.x 秒前」；null 表示无人持有租约。 */
export function heartbeatAgeText(ageMs: number | null | undefined): string {
  if (typeof ageMs !== "number" || !Number.isFinite(ageMs)) return "—";
  if (ageMs < 0) return "—";
  if (ageMs < 1000) return `${Math.round(ageMs)} 毫秒前`;
  return `${(ageMs / 1000).toFixed(1)} 秒前`;
}

export function readHa(body: unknown): HaStatus | undefined {
  if (!body || typeof body !== "object" || Array.isArray(body)) return undefined;
  const raw = (body as { ha?: unknown }).ha ?? body;
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return undefined;
  const ha = raw as Record<string, unknown>;
  if (typeof ha.mode !== "string" || typeof ha.switchover_supported !== "boolean") return undefined;
  const optionalNumber = (value: unknown): number | null | undefined => {
    if (value === null) return null;
    return typeof value === "number" && Number.isFinite(value) ? value : undefined;
  };
  return {
    mode: ha.mode,
    role: typeof ha.role === "string" && ha.role ? ha.role : "primary",
    node_id: typeof ha.node_id === "string" ? ha.node_id : "—",
    epoch: typeof ha.epoch === "number" && Number.isFinite(ha.epoch) ? ha.epoch : 0,
    holder_node: typeof ha.holder_node === "string" && ha.holder_node ? ha.holder_node : null,
    switchover_supported: ha.switchover_supported,
    deferred: ha.deferred === true,
    heartbeat_age_ms: optionalNumber(ha.heartbeat_age_ms),
    lease_ttl_ms: optionalNumber(ha.lease_ttl_ms),
    lease_detail: typeof ha.lease_detail === "string" ? ha.lease_detail : undefined,
    last_error: typeof ha.last_error === "string" && ha.last_error ? ha.last_error : null,
    checked_ms: typeof ha.checked_ms === "number" && Number.isFinite(ha.checked_ms) ? ha.checked_ms : undefined,
    heartbeat_interval_ms:
      typeof ha.heartbeat_interval_ms === "number" && Number.isFinite(ha.heartbeat_interval_ms)
        ? ha.heartbeat_interval_ms
        : undefined,
    caliber: typeof ha.caliber === "string" ? ha.caliber : undefined,
  };
}

/**
 * 主备切换的运行时检查项。
 *
 * 单机模式明确写「未启用」，不给假绿色；租约模式下备机是 warning（写请求被拒），
 * 只有本节点是主且租约在自己手里才 normal。
 */
export function haCheck(status: HaStatus | undefined | null): { tone: Tone; detail: string } {
  if (!status) return { tone: "unknown", detail: "尚无主备切换信息（平台没有返回主备摘要）" };
  const mode = haModeText(status.mode);
  if (!status.switchover_supported) {
    const suffix = status.deferred ? "，属 docx 段 238 标注的后期项" : "";
    return {
      tone: "unknown",
      detail: `${mode}：未启用主备切换${suffix}；前置条件与缺口见运维手册的就绪检查`,
    };
  }
  if (status.role === "standby") {
    const holder = status.holder_node ?? "未知节点";
    return {
      tone: "warning",
      detail: `${mode}：本节点是备机（只读），租约持有者 ${holder}（纪元 ${status.epoch}）；接管前写请求会被拒绝`,
    };
  }
  const holder = status.holder_node ?? status.node_id;
  return {
    tone: "normal",
    detail: `${mode}：本节点是主机，租约持有者 ${holder}（纪元 ${status.epoch}；心跳 ${heartbeatAgeText(status.heartbeat_age_ms)}）`,
  };
}

/** 切换按钮是否可用：需要权限 + 租约模式；单机模式如实禁用。 */
export function switchoverAvailability(
  status: HaStatus | undefined | null,
  canSwitch: boolean,
): { enabled: boolean; reason: string | null } {
  if (!canSwitch) return { enabled: false, reason: "当前账号没有「主备切换」权限（ops.ha.switchover），只能查看" };
  if (!status) return { enabled: false, reason: "还没读到主备状态，暂时不能切换" };
  if (status.mode !== "lease") {
    return { enabled: false, reason: "当前是单机部署，没有主备可切：把平台配置里的主备模式设成 lease（FAULT_PLATFORM_HA_MODE=lease）后才会出现切换" };
  }
  return { enabled: true, reason: null };
}

export const HA_ERROR_TEXT: Record<string, string> = {
  ha_single_mode: "单机部署未启用主备租约，无法切换",
  ha_already_primary: "本节点已经是主机，无需接管",
  ha_lease_held: "租约仍被其他节点持有且心跳未过期；确认对方已停机后再用强制接管",
  ha_not_primary: "本节点不是主机，无法交棒",
  ha_invalid_target: "目标节点非法：不能交棒给自己",
  standby_read_only: "本节点是备机，写请求已被拒绝",
  unauthorized: "登录已过期，请重新登录",
  forbidden: "当前账号缺少主备切换权限",
};

/** 把机器码翻成中文；未登记的码保留原文，避免编造。 */
export function haErrorText(code: string | undefined, message: string): string {
  if (code && HA_ERROR_TEXT[code]) return `${HA_ERROR_TEXT[code]}（${code}）`;
  if (code) return `${message}（${code}）`;
  return message;
}
