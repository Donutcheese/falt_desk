import type { PermissionCode } from "../../../contracts/types/v2.ts";
import type { RolePermissionPoint } from "./role-permissions.ts";

/** 前端权限表展示名（denied 文案来源；T07-0 D2：403 仍只按状态码分支，不重试）。 */
export const PERMISSION_LABELS: Partial<Record<PermissionCode, string>> = {
  "topology.read": "拓扑读取",
  "topology.write": "拓扑写入",
  "waves.read": "录波读取",
  "waves.import": "录波导入",
  "links.read": "链路读取",
  "links.manage": "链路管理",
  "links.commands.submit": "链路命令下发",
  "analysis.read": "分析结果读取",
  "analysis.run": "分析任务执行",
  "faults.read": "故障读取",
  "faults.review": "故障复核",
  "jobs.read": "任务读取",
  "jobs.cancel": "任务取消",
  "exports.create": "数据导出",
  "reports.create": "报告生成",
  "events.read": "事件流读取",
  "parameters.read": "参数读取",
  "parameters.write": "参数写入",
  "ingestion.write": "接入写入",
  "admin.users.manage": "用户管理",
  "admin.backups.read": "备份读取",
  "admin.backups.write": "备份写入",
  "admin.migrations.manage": "迁移管理",
  "audit.read": "审计读取",
  "diagnostics.read": "诊断读取",
  "diagnostics.write": "诊断执行",
  "notifications.read": "通知读取",
  "notifications.write": "通知推送",
  "devices.read": "设备读取",
  "devices.reset": "设备复位",
  "monitor.read": "运行监控读取",
  "alarms.read": "告警读取",
  "alarms.write": "告警写入",
  "realtime.read": "实时库读取",
  "links.commands.debug_frame": "调试帧发送",
};

/** 补充契约扩展权限点（§1 @ b22bca2 + CTO 12:17 `location.write`）。 */
export const SUPPLEMENT_PERMISSION_LABELS: Record<"location.write", string> = {
  "location.write": "测距写入",
};

/** 角色表 / UI 展示用中文名（含 openapi 未枚举扩展点）。 */
export function permissionDisplayLabel(code: RolePermissionPoint): string {
  if (code in SUPPLEMENT_PERMISSION_LABELS) {
    return SUPPLEMENT_PERMISSION_LABELS[code as keyof typeof SUPPLEMENT_PERMISSION_LABELS];
  }
  return PERMISSION_LABELS[code as PermissionCode] ?? code;
}

/** denied 态说明：取权限表中文名，不触发自动重试。 */
export function deniedMessage(required: PermissionCode): string {
  const label = PERMISSION_LABELS[required] ?? required;
  return `当前账号缺少权限「${label}」（${required}）`;
}

export function deniedMessageFromOperation(permission: PermissionCode | null): string {
  if (!permission) return "当前操作需要登录或更高权限";
  return deniedMessage(permission);
}
