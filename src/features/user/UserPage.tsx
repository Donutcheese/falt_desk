import { useEffect, useRef, useState } from "react";
import { useSessionActiveTab } from "../shell/pageSessionHelpers.ts";
import { PageState } from "../shared/PageState";
import { useAppSession } from "../../state/index.ts";
import { MaintenancePanel } from "./MaintenancePanel";
import { DesktopUsagePanel } from "../desktop/DesktopUsagePanel";
import { Ui31AuditBanner } from "../desktop/Ui31AuditBanner";
import { AdminBootstrapHint } from "../desktop/AdminBootstrapHint.tsx";
import { ChangePasswordPanel } from "./ChangePasswordPanel";
import { UserAdminPanel } from "./UserAdminPanel";
import {
  BUILTIN_ROLES_CAPABILITIES,
  BUILTIN_ROLES_LINE,
  SESSION_PERMISSION_CHECKLIST,
  sessionHasPermission,
} from "../shared/permissionUi.ts";

type Tab = "session" | "admin" | "maintenance" | "desktop";

type UserPageProps = {
  onOpenFirstRun?: () => void;
  focusPasswordForm?: boolean;
  onPasswordFormFocused?: () => void;
};

export function UserPage({ onOpenFirstRun, focusPasswordForm, onPasswordFormFocused }: UserPageProps) {
  const { token, setToken, principal, refreshPrincipal, health, can, pushToast, fetchJson } = useAppSession();
  const authToken = token ?? "";
  const [tabRaw, setTabRaw] = useSessionActiveTab("user", "session");
  const tab = (["session", "admin", "maintenance", "desktop"].includes(tabRaw) ? tabRaw : "session") as Tab;
  const setTab = (next: Tab) => setTabRaw(next);
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");
  const [busy, setBusy] = useState(false);
  const passwordSectionRef = useRef<HTMLDivElement>(null);
  const [scrollPasswordPending, setScrollPasswordPending] = useState(false);

  useEffect(() => {
    if (!focusPasswordForm) return;
    setTab("session");
    setScrollPasswordPending(true);
  }, [focusPasswordForm]);

  useEffect(() => {
    if (!scrollPasswordPending || tab !== "session") return;
    passwordSectionRef.current?.scrollIntoView({ behavior: "smooth", block: "start" });
    setScrollPasswordPending(false);
    onPasswordFormFocused?.();
  }, [scrollPasswordPending, tab, onPasswordFormFocused]);

  async function login(event: React.FormEvent) {
    event.preventDefault();
    setBusy(true);
    const result = await fetchJson<{ token: string }>("/api/v2/auth/login", "", {
      method: "POST",
      body: JSON.stringify({ username, password }),
    });
    setBusy(false);
    setPassword("");
    if (result.ok) {
      setToken(result.data.token);
      pushToast("success", "已登录。");
      void refreshPrincipal();
      return;
    }
    pushToast("danger", result.failure.status === 401 ? "用户名或密码错误。" : result.failure.message);
  }

  async function logout() {
    await fetchJson("/api/v2/auth/logout", authToken, { method: "POST" });
    setToken(null);
    pushToast("info", "已退出。");
  }

  return (
    <div>
      <div className="page-tabs">
        <button type="button" className={tab === "session" ? "selected" : ""} onClick={() => setTab("session")}>
          登录与会话
        </button>
        <button type="button" className={tab === "admin" ? "selected" : ""} onClick={() => setTab("admin")}>
          用户与角色
        </button>
        <button type="button" className={tab === "maintenance" ? "selected" : ""} onClick={() => setTab("maintenance")}>
          备份与迁移
        </button>
        <button type="button" className={tab === "desktop" ? "selected" : ""} onClick={() => setTab("desktop")}>
          桌面使用
        </button>
      </div>

      {tab === "session" ? (
        <PageState region="fault.review" state={token ? "real" : "empty"} reason={!token ? "no_selection" : undefined}>
          <AdminBootstrapHint active={health.shell.adminInitialized === false} />
          <form className="filters" onSubmit={(e) => void login(e)}>
            <label>
              用户名
              <input value={username} autoComplete="username" onChange={(e) => setUsername(e.target.value)} />
            </label>
            <label>
              密码
              <input type="password" value={password} autoComplete="current-password" onChange={(e) => setPassword(e.target.value)} />
            </label>
            <button className="primary" type="submit" disabled={busy || !health.online}>
              登录
            </button>
            <button type="button" onClick={() => void logout()} disabled={!token}>
              退出
            </button>
          </form>
          {principal ? (
            <div className="parameter-grid">
              <p>
                当前登录账号：<span className="mono">{principal.subject}</span>
              </p>
              <p>
                角色：<span className="mono">{principal.roles.join(", ") || "—"}</span>
              </p>
              <table>
                <thead>
                  <tr>
                    <th>权限项</th>
                    <th>本账号</th>
                  </tr>
                </thead>
                <tbody>
                  {SESSION_PERMISSION_CHECKLIST.map((code) => (
                    <tr key={code}>
                      <td className="mono">{code}</td>
                      <td>
                        {sessionHasPermission(principal.permissions, can, code) ? "允许" : "拒绝"}
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
              <p className="small-label">
                下表说明当前账号能做什么。真正放不放行由平台判定，界面里藏起一个按钮不等于平台会放行。{BUILTIN_ROLES_LINE}
              </p>
              <p className="small-label long-zh">{BUILTIN_ROLES_CAPABILITIES}</p>
            </div>
          ) : (
            <p className="small-label">当前没有登录。请在上面填用户名和密码登录，登录后这里会列出你的角色和权限。</p>
          )}
          <div ref={passwordSectionRef}>
            <ChangePasswordPanel />
          </div>
        </PageState>
      ) : null}

      {tab === "admin" ? <UserAdminPanel /> : null}

      {tab === "maintenance" ? <MaintenancePanel /> : null}

      {tab === "desktop" ? (
        <>
          <DesktopUsagePanel onOpenFirstRun={() => onOpenFirstRun?.()} />
          <Ui31AuditBanner />
        </>
      ) : null}
    </div>
  );
}
