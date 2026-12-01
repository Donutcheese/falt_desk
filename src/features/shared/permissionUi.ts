import type { PermissionCode } from "../../../../contracts/types/v2.ts";
import { deniedMessage, permissionDisplayLabel } from "../../api/permission-labels.ts";

/** 补充契约扩展点（CTO 12:17）；openapi 枚举补齐前仍可能出现在 /auth/me。 */
export type SupplementPermissionCode = "location.write";

export type SessionPermissionCode = PermissionCode | SupplementPermissionCode;

/** 缺写权限时的原位说明（权限以 `/auth/me` 下发的 PermissionCode 为准，不按角色名推断）。 */
export function writePermissionHint(permission: PermissionCode): string {
  return `当前账号没有「${permissionDisplayLabel(permission)}」权限，只能查看。`;
}

/** 含 location.write 等扩展点的 denied 文案（中文 label 待 linker 补全时可回退码名）。 */
export function writePermissionHintPoint(permission: SessionPermissionCode): string {
  if (permission === "location.write") {
    return `当前账号没有「${permissionDisplayLabel("location.write")}」权限，只能查看。`;
  }
  return deniedMessage(permission);
}

/** 缺读权限时的说明。 */
export function readPermissionHint(permission: PermissionCode): string {
  return deniedMessage(permission);
}

/** 登录页自检表：OpenAPI PermissionCode + location.write；不含 `*`。 */
export const SESSION_PERMISSION_CHECKLIST: SessionPermissionCode[] = [
  "admin.backups.read",
  "admin.backups.write",
  "admin.migrations.manage",
  "admin.users.manage",
  "alarms.read",
  "alarms.write",
  "analysis.read",
  "analysis.run",
  "audit.read",
  "devices.read",
  "devices.reset",
  "diagnostics.read",
  "diagnostics.write",
  "events.read",
  "exports.create",
  "faults.read",
  "faults.review",
  "ingestion.write",
  "jobs.cancel",
  "jobs.read",
  "links.commands.debug_frame",
  "links.commands.submit",
  "links.manage",
  "links.read",
  "location.write",
  "monitor.read",
  "notifications.read",
  "notifications.write",
  "parameters.read",
  "parameters.write",
  "realtime.read",
  "reports.create",
  "topology.read",
  "topology.write",
  "waves.import",
  "waves.read",
];

/** 仅按 auth/me 下发的权限码精确匹配。 */
export function sessionHasPermission(
  permissions: readonly string[],
  can: (code: PermissionCode) => boolean,
  point: SessionPermissionCode,
): boolean {
  if (point === "location.write") {
    return permissions.includes("location.write");
  }
  return can(point);
}

/** v1.0.5 角色说明（文案 only；运行时只看 /auth/me）。 */
export const BUILTIN_ROLES_LINE =
  "内置角色只有三种：viewer（只读）、operator（运行操作）、admin（管理员），本版不支持自定义角色。管理员也没有「万能权限」；界面按登录账号实际拿到的权限逐项判断，不按角色名猜。";

export const BUILTIN_ROLES_CAPABILITIES =
  "viewer：非 admin 的读权限，无 audit.read、无 admin.* 读。operator：含 location.write、alarms.write、audit.read、links.commands.submit 等，不含 topology.write、devices.reset、diagnostics.write、links.manage。admin：在 operator 基础上含 topology.write、links.manage、devices.reset、diagnostics.write 与 admin.*；不含 links.commands.debug_frame。";

/** v1.0.4 §6：仅 admin 持有 links.manage。 */
export const LINKS_MANAGE_READONLY_HINT =
  "只读：当前账号没有「链路管理」权限，不能新建、打开或关闭链路。";

/** 拓扑编辑仅 admin（topology.write）。 */
export const TOPOLOGY_WRITE_READONLY_HINT =
  "只读：当前账号没有「拓扑修改」权限，不能改或保存拓扑（本版只有管理员持有）。";

/** 测距任务创建（location.write，operator 与 admin）。 */
export const LOCATION_WRITE_READONLY_HINT =
  "只读：当前账号没有「测距写入」权限，不能创建测距任务。";
