import { BOOTSTRAP_ADMIN_CLI } from "../shared/platformUiCopy.ts";

type Props = { active: boolean };

/** N-02 / v1.0.3 §4.2：无 HTTP 创建管理员；health.admin_initialized === false。 */
export function AdminBootstrapHint({ active }: Props) {
  if (!active) return null;
  return (
    <p className="badge warning long-zh" data-region="user.login" data-state="empty" data-state-reason="admin_not_initialized">
      尚未初始化管理员，请在本机执行 <span className="mono">{BOOTSTRAP_ADMIN_CLI}</span>
    </p>
  );
}
