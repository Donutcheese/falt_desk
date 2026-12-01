/** §14：bootstrap 首管用户名固定，前端不得内置默认口令或 token。 */
export const BOOTSTRAP_ADMIN_USERNAME = "admin" as const;

/** §14：`session_expires_at === null` 表示无 TTL，UI 显示「—」。 */
export const SESSION_EXPIRES_AT_NULL_LABEL = "—" as const;

export function formatSessionExpiresAt(value: string | null | undefined): string {
  if (value === null || value === undefined || value === "") {
    return SESSION_EXPIRES_AT_NULL_LABEL;
  }
  return value;
}
