/**
 * 用户与角色维护（V2 账号管理）：docx 817 段 92「用户管理：支持用户新增、删除、
 * 权限分配与密码修改」。
 *
 * 只做「管理员维护账号」这一面：登录/退出/本人改密仍在「登录与会话」里。
 * 口令只上行、不下行——后端不回传哈希，前端也不缓存口令。
 */

import type {
  UserAccount,
  UserCreateRequest,
  UserListResponse,
  UserRoleCatalogEntry,
  UserUpdateRequest,
} from "../../../contracts/types/v2.ts";

export type { UserAccount, UserCreateRequest, UserListResponse, UserRoleCatalogEntry, UserUpdateRequest };

export const USERS_PATH = "/api/v2/users";

export function userPath(id: number): string {
  return `${USERS_PATH}/${id}`;
}

export function userPasswordPath(id: number): string {
  return `${USERS_PATH}/${id}/password`;
}

export const ROLE_LABEL: Record<string, string> = {
  admin: "管理员",
  operator: "运维员",
  viewer: "只读员",
};

/** 422/409/404 的机器码 → 中文；未知码原样带出，避免后端新增原因时界面丢信息。 */
const REASON_TEXT: Record<string, string> = {
  invalid_username: "用户名要不短于 3 位、不长于 32 位，只用字母、数字、下划线、点和短横",
  username_taken: "这个用户名已经存在，换一个",
  weak_password: "口令太短：至少 8 位",
  bad_json: "请求内容不完整：请检查账号、口令与角色是否都填了",
  invalid_role: "角色只能是管理员、运维员或只读员",
  user_not_found: "账号不存在，可能已被删除",
  empty_update: "没有要改的内容：角色和启用状态至少给一个",
  self_update: "不能停用当前登录的账号，请换一个管理员操作",
  last_admin: "这是最后一个启用中的管理员，先给别的账号管理员角色再改它",
};

export function userErrorText(reason: string | null | undefined, fallback?: string): string {
  if (!reason) return fallback && fallback.trim() ? fallback : "账号操作未通过";
  return REASON_TEXT[reason] ?? `${fallback ?? "账号操作未通过"}（${reason}）`;
}

/** 角色中文名；未知角色原样显示，不吞信息。 */
export function roleText(role: string | null | undefined): string {
  if (!role) return "角色未知";
  return ROLE_LABEL[role] ?? role;
}

/** 一行账号摘要：用户名 · 角色（内部标识）。 */
export function accountLine(account: UserAccount | null | undefined): string {
  if (!account) return "没有账号";
  return `${account.username} · ${roleText(account.role)}（${account.role}）`;
}

/** 启用状态：停用要明说，不能只靠按钮文案反推。 */
export function stateText(account: UserAccount | null | undefined): string {
  if (!account) return "状态未知";
  return account.disabled ? "已停用" : "启用中";
}

/** 角色目录一行：中文名 + 服务端实际下发的权限条数。 */
export function rolesSummary(roles: UserRoleCatalogEntry[] | null | undefined): string {
  if (!roles || roles.length === 0) return "没有角色目录";
  return roles.map((role) => `${role.label} ${role.permissions} 项`).join(" · ");
}

/** 变更项：后端给中文说明，多条用顿号并列；没有变更要说清，不能显示空白。 */
export function changesText(changes: string[] | null | undefined): string {
  if (!changes || changes.length === 0) return "没有变更";
  return changes.join("；");
}

export type NewUserProblem = { field: "username" | "password"; text: string };

/** 提交前的本地预检：与后端同一套边界，省一次往返；真判据仍在服务端。 */
export function validateNewUser(username: string, password: string): NewUserProblem | null {
  const name = username.trim();
  if (name.length < 3 || name.length > 32) {
    return { field: "username", text: "用户名长度要在 3~32 位之间" };
  }
  if (!/^[A-Za-z0-9_.-]+$/.test(name)) {
    return { field: "username", text: "用户名只用字母、数字、下划线、点和短横" };
  }
  if (password.length < 8) {
    return { field: "password", text: "口令至少 8 位" };
  }
  return null;
}

/** 台账口径说明：写在面板折叠区，现场能自己核对管理边界。 */
export const USERS_PANEL_CALIBER =
  "账号口令以 Argon2 哈希存储，界面与接口都不回传哈希；停用账号会立刻吊销它的全部会话，"
  + "被停用的账号再用原口令登录会被拒绝；重置口令同样吊销旧会话，但账号重新启用后原口令仍可用。"
  + "服务端始终至少保留一个启用中的管理员，最后一个管理员不能被降级或停用。";
