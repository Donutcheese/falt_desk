import type { PermissionCode } from "../../../contracts/types/v2.ts";

/**
 * §1 内置角色权限 — **已签 @ f51add5**（0.8 §1）；CTO 2026-10-17 12:16 / 12:17 裁定。
 * admin 非 `*`，不含 `links.commands.debug_frame`；operator 链路仅 `links.commands.submit`。
 *
 * **`location.write`**：openapi `PermissionCode`（`oas:4604-4640`）**无**此项；补充契约 **0.8 §1** 登记为**新增权限码**，
 * 出处 V1 **`location_job`**（测距任务）。linker 以 `RolePermissionPoint` 扩展；**本轮不改** `contracts/**`，
 * **需要修订 oas** 后进枚举（同 **`held_by_ingest`** / D-09 写法，见 `API-GAP-MAP.md`）。
 */
export const SUPPLEMENT_ONLY_PERMISSION_POINTS = ["location.write"] as const;

export type SupplementOnlyPermissionPoint = (typeof SUPPLEMENT_ONLY_PERMISSION_POINTS)[number];

/** openapi `PermissionCode` + 补充契约 0.8 §1 扩展点（`location.write`，待 oas 修订）。 */
export type RolePermissionPoint = PermissionCode | SupplementOnlyPermissionPoint;

const P = <T extends RolePermissionPoint>(xs: readonly T[]) => xs;

/** operator：日常操作（无 `topology.write` / `devices.reset` / `diagnostics.write` / `links.manage`）。 */
export const OPERATOR_PERMISSIONS = P([
  "parameters.read",
  "parameters.write",
  "faults.read",
  "faults.review",
  "waves.read",
  "waves.import",
  "audit.read",
  "devices.read",
  "links.commands.submit",
  "links.read",
  "analysis.read",
  "analysis.run",
  "jobs.read",
  "jobs.cancel",
  "events.read",
  "exports.create",
  "reports.create",
  "alarms.read",
  "alarms.write",
  "diagnostics.read",
  "monitor.read",
  "notifications.read",
  "notifications.write",
  "realtime.read",
  "topology.read",
  "location.write",
] as const);

/** admin：operator 全部 + 管理扩展（仍不含 `ingestion.write`、`links.commands.debug_frame`）。 */
export const ADMIN_EXTRA_PERMISSIONS = P([
  "topology.write",
  "links.manage",
  "devices.reset",
  "diagnostics.write",
  "admin.users.manage",
  "admin.backups.read",
  "admin.backups.write",
  "admin.migrations.manage",
] as const);

export const ADMIN_PERMISSIONS = P([...OPERATOR_PERMISSIONS, ...ADMIN_EXTRA_PERMISSIONS] as const);

/** viewer：全部非 admin 的 `*.read`，不含 `audit.read`。 */
export const VIEWER_PERMISSIONS = P([
  "alarms.read",
  "analysis.read",
  "devices.read",
  "diagnostics.read",
  "events.read",
  "faults.read",
  "jobs.read",
  "links.read",
  "monitor.read",
  "notifications.read",
  "parameters.read",
  "realtime.read",
  "topology.read",
  "waves.read",
] as const);

export const GATEWAY_PERMISSIONS = P(["ingestion.write"] as const);

export const BUILTIN_ROLE_DEFINITIONS = [
  { role: "viewer", permissions: VIEWER_PERMISSIONS },
  { role: "operator", permissions: OPERATOR_PERMISSIONS },
  { role: "admin", permissions: ADMIN_PERMISSIONS },
  { role: "gateway", permissions: GATEWAY_PERMISSIONS },
] as const;

export type BuiltinRole = (typeof BUILTIN_ROLE_DEFINITIONS)[number]["role"];

export function permissionsForBuiltinRole(role: string): readonly RolePermissionPoint[] | undefined {
  const hit = BUILTIN_ROLE_DEFINITIONS.find((r) => r.role === role);
  return hit?.permissions;
}

/** §1：仅 admin 角色表内持有的敏感写权限（UI 门控与文案对齐用）。 */
export const ADMIN_ONLY_PERMISSION_GATES = P(["devices.reset", "diagnostics.write"] as const);
