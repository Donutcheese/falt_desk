import { useEffect, useRef, useState } from "react";
import { ChevronDown, KeyRound, LogIn, LogOut, ShieldCheck, UserRound } from "lucide-react";

type Props = {
  subject: string;
  roles: string[];
  onPassword: () => void;
  onAccount: () => void;
  onSwitchAccount?: () => void;
  onLogout?: () => void;
};

export function AccountMenu({ subject, roles, onPassword, onAccount, onSwitchAccount, onLogout }: Props) {
  const [open, setOpen] = useState(false);
  const root = useRef<HTMLDivElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    if (!open) return;
    root.current?.querySelector<HTMLButtonElement>('[role="menuitem"]')?.focus();
    const outside = (event: MouseEvent) => {
      if (!root.current?.contains(event.target as Node)) setOpen(false);
    };
    document.addEventListener("mousedown", outside);
    return () => document.removeEventListener("mousedown", outside);
  }, [open]);

  return <div className="user-menu" ref={root} onBlur={(event) => {
    if (!event.currentTarget.contains(event.relatedTarget)) setOpen(false);
  }} onKeyDown={(event) => {
    if (event.key === "Escape") { setOpen(false); trigger.current?.focus(); }
    if (open && ["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)) {
      event.preventDefault();
      const items = Array.from(root.current!.querySelectorAll<HTMLButtonElement>('[role="menuitem"]'));
      const index = items.indexOf(document.activeElement as HTMLButtonElement);
      const next = event.key === "Home" ? 0 : event.key === "End" ? items.length - 1 : (index + (event.key === "ArrowUp" ? -1 : 1) + items.length) % items.length;
      items[next]?.focus();
    }
  }}>
    <button ref={trigger} type="button" className="user-menu-trigger" aria-label={`账户：${subject}`} aria-expanded={open} aria-haspopup="menu" aria-controls="account-menu" onClick={() => setOpen(!open)}>
      <span className="account-avatar"><ShieldCheck aria-hidden="true" size={19} /></span>
      <span className="account-identity"><strong>{subject}</strong><small>{roles.includes("admin") ? "管理员" : roles.join(" · ") || "已登录"}</small></span>
      <ChevronDown aria-hidden="true" size={14} />
    </button>
    {open && <div id="account-menu" className="user-menu-panel" role="menu" aria-label="账户操作">
      <p className="menu-caption">账户与安全</p>
      {onSwitchAccount ? (
        <button type="button" role="menuitem" data-action="user.login.open" onClick={() => { setOpen(false); onSwitchAccount(); }}>
          <LogIn size={16} aria-hidden="true" />切换账号
        </button>
      ) : null}
      <button type="button" role="menuitem" data-action="user.password.open" onClick={() => { setOpen(false); onPassword(); }}><KeyRound size={16} aria-hidden="true" />修改密码</button>
      <button type="button" role="menuitem" onClick={() => { setOpen(false); onAccount(); }}><UserRound size={16} aria-hidden="true" />账号与会话</button>
      {onLogout ? (
        <button type="button" role="menuitem" data-action="user.logout" onClick={() => { setOpen(false); onLogout(); }}>
          <LogOut size={16} aria-hidden="true" />退出登录
        </button>
      ) : null}
    </div>}
  </div>;
}
