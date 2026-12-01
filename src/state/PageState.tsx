import type { ReactNode } from "react";
import { stateAttrs, type DataState, type Region, type StateReason } from "./anchors.ts";

type Props = {
  region: Region;
  state: DataState;
  reasons?: readonly StateReason[];
  refreshing?: boolean;
  stale?: boolean;
  requestId?: string | null;
  title?: string;
  detail?: ReactNode;
  actions?: ReactNode;
  children?: ReactNode;
};

/** T07-0 状态块：组合现有 shell class，锚点走 stateAttrs。 */
export function PageState({
  region,
  state,
  reasons,
  refreshing,
  stale,
  requestId,
  title,
  detail,
  actions,
  children,
}: Props) {
  const attrs = stateAttrs({ region, state, reasons, refreshing, stale, requestId });

  if (state === "real" && children) {
    return (
      <div {...attrs}>
        {refreshing ? <p className="small-label">正在刷新…</p> : null}
        {children}
      </div>
    );
  }

  const blockClass =
    state === "empty" || state === "loading"
      ? "wave-empty"
      : state === "denied"
        ? "placeholder"
        : "wave-empty";

  return (
    <div {...attrs} className={blockClass}>
      {title ? <strong>{title}</strong> : null}
      {detail ? <p>{detail}</p> : null}
      {requestId ? <p className="mono small-label">请求号 {requestId}</p> : null}
      {actions}
      {children}
    </div>
  );
}
