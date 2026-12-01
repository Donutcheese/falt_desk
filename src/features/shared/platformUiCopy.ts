/** features 侧统一文案：首个管理员 CLI、只读角色名（N-02 / G-08 / v1.0.3）。 */

export const BOOTSTRAP_ADMIN_CLI = "fault-platform-api bootstrap-admin";

export const VIEWER_ROLE = "viewer";
export const OPERATOR_ROLE = "operator";
export const ADMIN_ROLE = "admin";

/** N-02 / v1.0.3 §4.2：与 health 提示一致，命令用等宽展示。 */
export function adminNotInitializedLine(): string {
  return `尚未初始化管理员，请在本机执行 ${BOOTSTRAP_ADMIN_CLI}`;
}

