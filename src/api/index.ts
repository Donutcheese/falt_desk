export { apiBase } from "../api.ts";
export { createClient, DEFAULT_REQUEST_TIMEOUT_MS, type Client, type CallArgs } from "./client.ts";
export { createCallV1, fetchV1Health } from "./client-v1.ts";
export { ApiError, isV2ErrorBody, v1DetailMessage, type ApiErrorKind } from "./errors.ts";
export {
  classifyError,
  KNOWN_ERROR_CODES,
  PENDING_07_ERROR_CODES,
  SUPPLEMENT_S1_ERROR_CODES,
  SUPPLEMENT_S7_ERROR_CODES,
  AUTH_ERROR_CODES,
  LOGIN_INVALID_CREDENTIALS_MESSAGE,
  TERMINAL_CODES,
  type ErrorOutcome,
} from "./codes.ts";
export { createAuthStore, normalizeLoginApiError, PERMISSION_OF, isWritePermission, type AuthState } from "./auth.ts";
export {
  CHANGE_PASSWORD_OPERATION,
  createChangePassword,
  EmptyNewPasswordError,
  InvalidOldPasswordError,
  isEmptyNewPasswordError,
  isInvalidOldPasswordError,
  type ChangePasswordInput,
} from "./change-password.ts";
export {
  createHealthMonitor,
  formatLastOk,
  isLegal503Body,
  formatDegradedMessage,
  readAdminInitialized,
  ADMIN_NOT_INITIALIZED_MESSAGE,
  HEALTH_INTERVAL_MS,
  HEALTH_TIMEOUT_MS,
} from "./health.ts";
export { createEventStream, parseSseChunks, parseSseEvent, EVENTS_BACKOFF_INITIAL_MS, EVENTS_BACKOFF_MAX_MS } from "./events.ts";
export { createLegacyFetch, downloadBlob, type FetchResult, type ApiFailure } from "./legacy-fetch.ts";
export { createOperations, type Operations } from "./operations.ts";
export { createSupplementApi, type SupplementApi } from "./supplement-api.ts";
export {
  executeLegacyMigration,
  LEGACY_MIGRATION_EXECUTE_OPERATION,
  type ExecuteLegacyMigrationCall,
  type LegacyMigrationExecuteResult,
} from "./migration-api.ts";
export * from "./supplement-contract.ts";
export {
  DEVICE_SETTING_PARAM_DEFINITIONS,
  assertDeviceParamWireValue,
  type DeviceSettingParamKey,
} from "./device-param-dictionary.ts";
export {
  PERMISSION_LABELS,
  SUPPLEMENT_PERMISSION_LABELS,
  permissionDisplayLabel,
  deniedMessage,
  deniedMessageFromOperation,
} from "./permission-labels.ts";
export {
  ADMIN_EXTRA_PERMISSIONS,
  ADMIN_ONLY_PERMISSION_GATES,
  ADMIN_PERMISSIONS,
  BUILTIN_ROLE_DEFINITIONS,
  GATEWAY_PERMISSIONS,
  OPERATOR_PERMISSIONS,
  SUPPLEMENT_ONLY_PERMISSION_POINTS,
  VIEWER_PERMISSIONS,
  permissionsForBuiltinRole,
  type BuiltinRole,
  type RolePermissionPoint,
  type SupplementOnlyPermissionPoint,
} from "./role-permissions.ts";
export {
  LINK_PORT_HELD_BY_INGEST_LABEL,
  LINK_PORT_NOT_HELD_BY_INGEST_LABEL,
  linkPortIngestHoldLabel,
} from "./link-port-labels.ts";
