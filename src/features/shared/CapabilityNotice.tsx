import type { ReactNode } from "react";
import { Info } from "lucide-react";

export function CapabilityNotice({ title, description, technical, actions, region }: { title: string; description: string; technical?: ReactNode; actions?: ReactNode; region?: string }) {
  // data-region 让页面巡检能点名是哪一块能力缺口，而不是只看到一条「无名 unavailable」。
  return <section className="state-card capability-notice" data-region={region ?? "capability.notice"} data-state="unavailable">
    <div className="state-icon"><Info size={22} aria-hidden="true" /></div>
    <strong>{title}</strong><details className="operator-help"><summary>查看原因</summary><p>{description}</p></details>
    {actions && <div className="capability-actions">{actions}</div>}
    {technical && <details><summary>查看技术详情</summary><div className="long-zh">{technical}</div></details>}
  </section>;
}
