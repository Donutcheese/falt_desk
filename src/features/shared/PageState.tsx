import type { ReactNode } from "react";
import { CircleAlert, FolderOpen, LoaderCircle, LockKeyhole, WifiOff, CircleSlash } from "lucide-react";

export type UiState =
  | "real"
  | "empty"
  | "loading"
  | "error"
  | "offline"
  | "denied"
  | "cancelled"
  | "failed";

type Props = {
  region: string;
  state: UiState;
  reason?: string;
  refreshing?: boolean;
  stale?: boolean;
  requestId?: string;
  title?: string;
  detail?: ReactNode;
  actions?: ReactNode;
  children?: ReactNode;
};

/** 状态语义与展示分离，保留所有数据区域和错误追踪锚点。 */
export function PageState({
  region,
  state,
  reason,
  refreshing,
  stale,
  requestId,
  title,
  detail,
  actions,
  children,
}: Props) {
  const attrs: Record<string, string | undefined> = {
    "data-region": region,
    "data-state": state,
  };
  if (reason) attrs["data-state-reason"] = reason;
  if (refreshing) attrs["data-refreshing"] = "true";
  if (stale) attrs["data-stale"] = "true";
  if (requestId) attrs["data-request-id"] = requestId;

  if (state === "real" && children) {
    return (
      <div {...attrs}>
        {refreshing ? <p className="small-label">正在刷新…</p> : null}
        {children}
      </div>
    );
  }

  const Icon = state === "loading" ? LoaderCircle : state === "offline" ? WifiOff : state === "denied" ? LockKeyhole : state === "empty" ? FolderOpen : state === "cancelled" ? CircleSlash : CircleAlert;
  const defaults: Partial<Record<UiState, string>> = {
    empty: "暂无数据", loading: "正在加载数据…", error: "暂时无法加载", offline: "服务未连接",
    denied: "需要访问权限", cancelled: "操作已取消", failed: "当前操作不可用",
  };
  const showState = Boolean(title || detail || !children);

  return (
    <div {...attrs} className={state === "real" ? undefined : "state-card"} aria-busy={state === "loading" || refreshing || undefined}>
      {showState && state !== "real" ? <div className="state-icon"><Icon size={22} strokeWidth={1.6} aria-hidden="true" /></div> : null}
      {title || (showState && defaults[state]) ? <strong>{title ?? defaults[state]}</strong> : null}
      {detail ? <p>{detail}</p> : null}
      {requestId ? <p className="mono small-label">请求号 {requestId}</p> : null}
      {actions}
      {children}
    </div>
  );
}
