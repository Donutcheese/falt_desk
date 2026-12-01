/**
 * 补充契约本地类型 — 依赖 `git show origin/grok-ui/backend-p0gap:b22bca2:database_gui/docs/handover/grok-ui-WIP/CONTRACT-SUPPLEMENT.md`
 *（963 行，sha256 **11b6c6dd…a83fd**，0.7 @ **b22bca2**；CTO 12:16 / 12:17 签字意见由 linker P1f 对齐）。
 * 未进 `contracts/**` 前仅在此维护；不 merge backend 分支。
 */

import type { LinkPort as OpenApiLinkPort, PermissionCode } from "../../../contracts/types/v2.ts";
import type { DeviceSettingParamKey, DeviceSettingParamWireValue } from "./device-param-dictionary.ts";
import type { RolePermissionPoint } from "./role-permissions.ts";

/** §1 — **已签 @ f51add5**（0.8）。内置角色权限快照见 `role-permissions.ts`。 */
export type UserSummary = {
  id: number;
  username: string;
  role: string;
  disabled: boolean;
  version: number;
};

export type UserList = {
  records: UserSummary[];
  total: number;
  offset: number;
  limit: number;
};

/** §2 — 已签 @ b22bca2：前端不得内置 token；运行时仅 backend 识别 `FL_DEV_STATIC_TOKENS=1`（配合 `dev-static-tokens` feature）。 */
export type DevStaticTokensPolicy = {
  clientEmbedsTokens: false;
};

/**
 * §14 N-02 — `GET /api/v1/health` 响应扩展（在 V1 health JSON 之上）。
 * **已签 @ b22bca2**（会话 TTL、登录锁定、密码规则仍 **待 Jinniu 定**）。
 * 字段缺失时前端不展示「未初始化管理员」提示。
 */
export type SupplementHealthBody = {
  admin_initialized?: boolean;
};

/** §3 — 已签 @ b22bca2：desired/applied/sync_state；PUT `changes[]` 逐参 expected_version。 */
export type DeviceParameterSyncState =
  | "pending"
  | "sent"
  | "awaiting_ack"
  | "applied"
  | "mismatch"
  | "failed"
  | "cancelled"
  | "timed_out";

export type DeviceParameterDesired = {
  value: DeviceSettingParamWireValue;
  version: number;
  set_by: string;
  set_at: string;
  command_id: string | null;
};

export type DeviceParameterApplied = {
  value: DeviceSettingParamWireValue;
  version: number;
  source: "ack" | "readback";
  applied_at: string;
};

export type DeviceParameterTriple = {
  desired: DeviceParameterDesired;
  applied: DeviceParameterApplied | null;
  sync_state: DeviceParameterSyncState;
};

export type DeviceSettingsDocument = {
  device_id: string;
  table_version: number;
  parameters: Record<string, DeviceParameterTriple>;
};

export type DeviceSettingsDesiredChange = {
  key: DeviceSettingParamKey | string;
  value: DeviceSettingParamWireValue;
  expected_version: number;
};

export type DeviceSettingsDesiredPutRequest = {
  changes: DeviceSettingsDesiredChange[];
  idempotency_key?: string;
};

export type DeviceSettingsDesiredPutResponse = {
  command_id: string;
  link_id: string;
  device_id: string;
  parameters: Record<string, { desired: { version: number }; sync_state: DeviceParameterSyncState }>;
};

/** §4 — 已签 @ b22bca2 */
export type FaultListSort = "occurred_at_desc" | "occurred_at_asc" | "record_id_asc";

/** §5 — 已签 @ b22bca2 */
export type AuditRecord = {
  id: number;
  occurred_at: string;
  subject: string;
  display_actor: string | null;
  action: string;
  resource_type: string | null;
  resource_id: string | null;
  outcome: string;
  detail: string | null;
};

/**
 * §7 — **已签 @ cb4f334**（CTO 群内签字，CONTRACT-SUPPLEMENT 0.8 §7 @ cb4f334）。
 * 422 `migration_invalid`（target 六 rule）；job/审计仅记目标摘要，不回显 target 原值。
 * 预览字段名已定，不再标「拟定」。§1–§15 已全部签齐。
 */
export type MigrationPreviewRequest = {
  dry_run: true;
};

export type MigrationPreviewTableRowCount = {
  table_name: string;
  row_count: number;
};

export type MigrationPreviewConflict = {
  code: string;
  message: string;
  resource?: string;
};

export type MigrationPreviewResult = {
  preview_id: string;
  source_catalog: string;
  schema_revision: string;
  table_row_counts: MigrationPreviewTableRowCount[];
  snapshot_token: string;
  conflicts: MigrationPreviewConflict[];
  requires_backup: true;
};

export type MigrationExecuteRequest = {
  preview_id: string;
  backup_id: string;
  snapshot_token: string;
  /**
   * 只接受数据目录下的路径或不透明 id；不得传带凭据的连接串。
   * 服务端校验；前端不要在日志或 toast 里回显 target 原值。
   */
  target: string;
  confirmation?: string;
};

/** §10 — 已签 @ b22bca2：Preview 对齐 `api:1195-1238`；诊断路径仍无源 */
export type ProtocolPreviewRequest = {
  hex: string;
  now_ms?: number;
};

export type ProtocolPreviewFrame = {
  frame_type: number;
  packet_type: number;
  device_id: string;
  device_raw_hex: string;
  ack_hex: string | null;
  error_code: string | null;
  samples: unknown;
  encoding: string | null;
  sample_rate_hz: number | null;
  ratio_u32: number | null;
  channel_count: number | null;
};

export type ProtocolPreviewResponse = {
  frames: ProtocolPreviewFrame[];
  buffered: number;
};

/**
 * §11 ListLinkPorts — **D-09（CTO 已定）**：`available` 保持 openapi 原意（名称是否来自该来源，非占用态）；
 * ingest 本服务是否占用该端口由 **`held_by_ingest: boolean`**（**新增字段**）表示（仅 ingest 自己打开时为 true）。
 * OpenAPI `LinkPort` 为 **`additionalProperties: false`**，该字段**需要修订 oas** 后方可进 `contracts/**`；
 * **已签 @ f51add5**（0.8 §11）。
 */
export type SupplementLinkPort = OpenApiLinkPort & {
  held_by_ingest: boolean;
};

/** @deprecated 别名；请用 `SupplementLinkPort`。 */
export type LinkPort = SupplementLinkPort;

/**
 * §11 — 18444 控制口仅 api↔ingest；**前端不接**。
 * 协议调试 UI：经 HTTP API 读 ingest 已持久化调试帧（具体 list 路由待 backend 登记 openapi）。
 */
export type PersistedDebugFrameRecord = {
  occurred_at: string;
  link_id: string;
  direction: "rx" | "tx";
  frame_hex: string;
};

/** §1 `GET /api/v2/roles` 快照；权限枚举以 `role-permissions.ts` 为准。 */
export type RoleDefinition = {
  role: string;
  permissions: readonly RolePermissionPoint[];
};

/** §2.1 / §2.2 — 已签 @ b22bca2（类型落点见 `codes.ts` / `auth.ts`）。 */
export type SupplementAuthMarkers = never;

/** §6 备份 — 已签 @ b22bca2（异步 job 类型待 backend openapi；linker 暂无独立 DTO）。 */
export type SupplementBackupMarkers = never;

/** §8 health/outbox — 已签 @ b22bca2（`SupplementHealthBody` 见 §14）。 */
export type SupplementRuntimeOverviewMarkers = never;

/** §9 审计导出 — 已签 @ b22bca2（filter 同 §5 列表）。 */
export type SupplementAuditExportMarkers = never;

/** §12 导入磁盘满 — 已签 @ b22bca2（job `storage_full` 见 `codes.ts` KNOWN）。 */
export type SupplementImportMarkers = never;

/** §13 G-05 — 已签 @ b22bca2。 */
export type SupplementStorageFullMarkers = never;

/** §15 — 已签 @ b22bca2。 */
export type SupplementMiscMarkers = never;

/** §2.3 网关 — **已签 @ f51add5**（0.8；`X-Gateway-Token` / `ingestion.write`）。 */
export type SupplementGatewayMarkers = never;

/** openapi 响应体仍可能只返回 `PermissionCode[]`；角色表含 `location.write` 扩展点。 */
export type RoleDefinitionWire = {
  role: string;
  permissions: PermissionCode[];
};
