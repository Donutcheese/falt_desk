import { useCallback, useEffect, useState } from "react";
import type { ApiFailure } from "../../api/legacy-fetch.ts";
import {
  USERS_PANEL_CALIBER,
  accountLine,
  changesText,
  roleText,
  rolesSummary,
  stateText,
  userErrorText,
  userPasswordPath,
  userPath,
  validateNewUser,
} from "../../api/users.ts";
import type { UserAccount, UserListResponse, UserRoleCatalogEntry } from "../../api/users.ts";
import { useAppSession } from "../../state/index.ts";
import { PageState } from "../shared/PageState";

type ResetTarget = { id: number; username: string };

function failureReason(failure: ApiFailure): string | null {
  const reason = failure.details?.reason;
  return typeof reason === "string" ? reason : null;
}

/** 角色下拉：选项来自服务端目录，不在前端另抄一份角色表。 */
function RoleSelect({
  value,
  roles,
  disabled,
  onChange,
  region,
}: {
  value: string;
  roles: UserRoleCatalogEntry[];
  disabled: boolean;
  onChange: (role: string) => void;
  region: string;
}) {
  return (
    <select data-region={region} value={value} disabled={disabled} onChange={(event) => onChange(event.target.value)}>
      {roles.map((role) => (
        <option key={role.id} value={role.id}>
          {role.label}（{role.id}）
        </option>
      ))}
    </select>
  );
}

/**
 * 用户与角色维护面板：docx 817 段 92。
 *
 * 只对 `admin.users.manage` 开放；台账、新增、改角色、启停、重置口令都在这里，
 * 登录/退出/本人改密仍在「登录与会话」。
 */
export function UserAdminPanel() {
  const { token, can, pushToast, fetchJson } = useAppSession();
  const authToken = token ?? "";
  const allowed = can("admin.users.manage");

  const [ledger, setLedger] = useState<UserListResponse | null>(null);
  const [loading, setLoading] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const [newName, setNewName] = useState("");
  const [newPassword, setNewPassword] = useState("");
  const [newRole, setNewRole] = useState("operator");

  const [resetTarget, setResetTarget] = useState<ResetTarget | null>(null);
  const [resetPassword, setResetPassword] = useState("");

  const refresh = useCallback(async () => {
    if (!allowed || !authToken) return;
    setLoading(true);
    const result = await fetchJson<UserListResponse>("/api/v2/users", authToken);
    setLoading(false);
    if (result.ok) {
      setLedger(result.data);
      setLoadError(null);
      setNewRole((current) =>
        result.data.roles.some((role) => role.id === current) ? current : (result.data.roles[0]?.id ?? "viewer"),
      );
      return;
    }
    setLoadError(userErrorText(failureReason(result.failure), result.failure.message));
  }, [allowed, authToken, fetchJson]);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  async function patchAccount(account: UserAccount, body: { role?: string; disabled?: boolean }, hint: string) {
    setBusy(true);
    const result = await fetchJson<{ user: UserAccount; changes: string[] }>(userPath(account.id), authToken, {
      method: "PATCH",
      body: JSON.stringify(body),
    });
    setBusy(false);
    if (result.ok) {
      pushToast("success", `${account.username}：${changesText(result.data.changes)}；${hint}`);
      if (result.data.user.disabled !== account.disabled) setResetTarget(null);
      await refresh();
      return;
    }
    pushToast("danger", userErrorText(failureReason(result.failure), result.failure.message));
  }

  async function createAccount(event: React.FormEvent) {
    event.preventDefault();
    const problem = validateNewUser(newName, newPassword);
    if (problem) {
      pushToast("danger", problem.text);
      return;
    }
    setBusy(true);
    const result = await fetchJson<{ user: UserAccount }>("/api/v2/users", authToken, {
      method: "POST",
      body: JSON.stringify({ username: newName.trim(), password: newPassword, role: newRole }),
    });
    setBusy(false);
    if (result.ok) {
      pushToast("success", `已新建账号 ${accountLine(result.data.user)}`);
      setNewName("");
      setNewPassword("");
      await refresh();
      return;
    }
    pushToast("danger", userErrorText(failureReason(result.failure), result.failure.message));
  }

  async function resetPasswordFor(event: React.FormEvent) {
    event.preventDefault();
    if (!resetTarget) return;
    if (resetPassword.length < 8) {
      pushToast("danger", "口令太短：至少要 8 位。");
      return;
    }
    setBusy(true);
    const result = await fetchJson<{ id: number; username: string; reset: boolean; sessions_revoked: boolean }>(
      userPasswordPath(resetTarget.id),
      authToken,
      { method: "POST", body: JSON.stringify({ password: resetPassword }) },
    );
    setBusy(false);
    if (result.ok) {
      pushToast(
        "success",
        `${result.data.username} 的口令已重置${result.data.sessions_revoked ? "，这个账号原来的登录已失效，需要用新口令重新登录" : ""}。`,
      );
      setResetTarget(null);
      setResetPassword("");
      await refresh();
      return;
    }
    pushToast("danger", userErrorText(failureReason(result.failure), result.failure.message));
  }

  const roles = ledger?.roles ?? [];
  const items = ledger?.items ?? [];
  const state = !allowed ? "denied" : loadError ? "error" : loading && !ledger ? "loading" : "real";

  return (
    <section className="panel" data-region="user.admin">
      <div className="panel-heading">
        <div>
          <h2>账号台账</h2>
          <details className="operator-help"><summary>操作说明</summary><p className="small-label">
            维护本平台的登录账号：新增账号、改角色、启用停用、重置口令都在这里。有人入职、调岗、离职时用；日常只想看台账，点「刷新台账」。界面里看不到某个按钮，平台同样会拦住，不会因为界面没显示就能绕过。
          </p></details>
        </div>
        <button type="button" onClick={() => void refresh()} disabled={!allowed || loading || busy}>
          刷新台账
        </button>
      </div>

      <PageState
        region="user.admin.list"
        state={state}
        reason={state === "denied" ? "forbidden" : state === "error" ? "users_unavailable" : undefined}
        title={state === "denied" ? "需要账号管理权限" : state === "error" ? "账号台账读取失败" : undefined}
        detail={
          state === "denied"
            ? "当前账号没有「账号管理」权限，维护不了账号。请用管理员账号登录后再来。"
            : state === "error"
              ? loadError ?? undefined
              : undefined
        }
      >
        <p className="small-label" data-region="user.admin.roles">
          可选角色：{rolesSummary(roles)} · 现有账号 {ledger?.total ?? 0} 个
        </p>
        <table data-region="user.admin.table">
          <thead>
            <tr>
              <th>账号</th>
              <th>角色</th>
              <th>状态</th>
              <th>操作</th>
            </tr>
          </thead>
          <tbody>
            {items.length === 0 ? (
              <tr>
                <td colSpan={4}>还没有账号记录。</td>
              </tr>
            ) : (
              items.map((account) => (
                <tr
                  key={account.id}
                  data-region="user.admin.row"
                  data-username={account.username}
                  data-role={account.role}
                  data-disabled={account.disabled ? "true" : "false"}
                >
                  <td className="mono">{accountLine(account)}</td>
                  <td>
                    <RoleSelect
                      region="user.admin.role"
                      value={account.role}
                      roles={roles.length > 0 ? roles : [{ id: account.role, label: roleText(account.role), description: "", permissions: 0 }]}
                      disabled={busy || !allowed}
                      onChange={(role) => {
                        if (role === account.role) return;
                        void patchAccount(account, { role }, `角色改为 ${roleText(role)}`);
                      }}
                    />
                  </td>
                  <td data-region="user.admin.state">{stateText(account)}</td>
                  <td>
                    <button
                      type="button"
                      data-region="user.admin.toggle"
                      disabled={busy || !allowed}
                      onClick={() =>
                        void patchAccount(
                          account,
                          { disabled: !account.disabled },
                          account.disabled ? "已重新启用" : "已停用，这个账号现在的登录已失效",
                        )
                      }
                    >
                      {account.disabled ? "启用" : "停用"}
                    </button>
                    <button
                      type="button"
                      data-region="user.admin.reset"
                      disabled={busy || !allowed}
                      onClick={() => {
                        setResetTarget({ id: account.id, username: account.username });
                        setResetPassword("");
                      }}
                    >
                      重置口令
                    </button>
                  </td>
                </tr>
              ))
            )}
          </tbody>
        </table>

        <form className="filters" data-region="user.admin.form" onSubmit={(event) => void createAccount(event)}>
          <label>
            用户名
            <input
              data-region="user.admin.new-username"
              value={newName}
              autoComplete="off"
              onChange={(event) => setNewName(event.target.value)}
              placeholder="字母数字，3~32 位"
            />
          </label>
          <label>
            初始口令
            <input
              data-region="user.admin.new-password"
              type="password"
              value={newPassword}
              autoComplete="new-password"
              onChange={(event) => setNewPassword(event.target.value)}
              placeholder="至少 8 位"
            />
          </label>
          <label>
            角色
            <RoleSelect
              region="user.admin.new-role"
              value={newRole}
              roles={roles}
              disabled={busy || !allowed || roles.length === 0}
              onChange={setNewRole}
            />
          </label>
          <button className="primary" type="submit" disabled={busy || !allowed}>
            新建账号
          </button>
        </form>

        {resetTarget ? (
          <form className="filters" data-region="user.admin.reset-form" onSubmit={(event) => void resetPasswordFor(event)}>
            <label>
              {resetTarget.username} 的新口令
              <input
                data-region="user.admin.reset-password"
                type="password"
                value={resetPassword}
                autoComplete="new-password"
                onChange={(event) => setResetPassword(event.target.value)}
                placeholder="至少 8 位"
              />
            </label>
            <button className="primary" type="submit" disabled={busy}>
              重置
            </button>
            <button type="button" onClick={() => setResetTarget(null)} disabled={busy}>
              取消
            </button>
          </form>
        ) : null}

        <details data-region="user.admin.caliber">
          <summary>这个页面能做什么、不能做什么</summary>
          <p className="small-label long-zh">{USERS_PANEL_CALIBER}</p>
          {ledger?.caliber ? <p className="small-label long-zh">{ledger.caliber}</p> : null}
        </details>
      </PageState>
    </section>
  );
}
