import type { StateReason } from "./anchors.ts";

/**
 * 设计稿 §4.7 `user.migration` 409 文案（DESIGN-NEXT-six-pages v1.0.3 @ fd26bfe），一字不差。
 * HTTP code 登记见 `api/codes.ts`（§7 **已签 @ cb4f334**，`SUPPLEMENT_S7_ERROR_CODES`）。
 */
export const MIGRATION_PREVIEW_STALE_MESSAGE = "源数据在预览后有变化，请重新预览。";

export const MIGRATION_TARGET_NOT_EMPTY_MESSAGE =
  "目标库不是空库，已拒绝。不会覆盖或清空已有数据。";

/**
 * N-19 / front-designer 12:35 定稿（v1.0.5 将写入 §4.7、§1.12，`user.migration`）。
 * 422 `migration_invalid` 主文案；仅在迁移表单**顶部**展示，**不**标红字段、**不回显**目标、**无**操作按钮（展示归 `features/**`）。
 */
export const MIGRATION_INVALID_MESSAGE = "迁移目标无效，未执行迁移。";

/** §7 `details.rule` 辅助提示（同上 N-19；认不出的 rule 由 `migrationInvalidHint` 返回 undefined）。 */
export const MIGRATION_INVALID_RULE_HINTS: Readonly<Record<string, string>> = {
  required: "请填写迁移目标。",
  outside_data_dir: "目标必须在数据目录内。",
  path_traversal: "目标路径不能包含 ..",
  symlink: "目标路径不能是符号链接。",
  credentials_in_target: "目标不能包含账号或密码。",
  target_not_found: "找不到该目标。",
};

export function migrationInvalidHint(rule: unknown): string | undefined {
  if (typeof rule !== "string") return undefined;
  return MIGRATION_INVALID_RULE_HINTS[rule];
}

/**
 * DESIGN-NEXT-six-pages **§4.2a** 改密文案（设计 PR **#120**，分支 **`grok-ui/designer-p1ds-6`**；文案已由 front-designer 与 CTO 核对一致）。
 * reason 见 `STATE_REASONS`；错误类见 `api/change-password.ts`。
 */
export const INVALID_OLD_PASSWORD_MESSAGE = "旧密码不正确。";

export const EMPTY_NEW_PASSWORD_MESSAGE = "请输入新密码。";

/** 改密 **204** 成功 toast（非 `StateReason`；展示归 `features/**`）。 */
export const CHANGE_PASSWORD_SUCCESS_MESSAGE =
  "密码已修改。其他地方的登录已失效，本次登录保留。";

export const REASON_UI_MESSAGES: Partial<Record<StateReason, string>> = {
  migration_preview_stale: MIGRATION_PREVIEW_STALE_MESSAGE,
  migration_target_not_empty: MIGRATION_TARGET_NOT_EMPTY_MESSAGE,
  migration_invalid: MIGRATION_INVALID_MESSAGE,
  invalid_old_password: INVALID_OLD_PASSWORD_MESSAGE,
  empty_new_password: EMPTY_NEW_PASSWORD_MESSAGE,
};

export function reasonUiMessage(reason: StateReason): string | undefined {
  return REASON_UI_MESSAGES[reason];
}
