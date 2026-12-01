import { Server, WifiOff } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import type { HealthSnapshot } from "../state/session";
import { aggregateChecks, TONE_LABELS, type OperationalCheck } from "../state/operational";
import { StatusDot } from "../features/home/HomePage";

export function ServiceStatus({ health, address, checks }: { health: HealthSnapshot; address: string; checks: OperationalCheck[] }) {
  const [position, setPosition] = useState<{ top: number; left: number; width: number } | null>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const panel = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!position) return;
    const close = () => setPosition(null);
    const key = (event: KeyboardEvent) => { if (event.key === "Escape") { close(); trigger.current?.focus(); } };
    const outside = (event: PointerEvent) => { if (!trigger.current?.contains(event.target as Node) && !panel.current?.contains(event.target as Node)) close(); };
    window.addEventListener("resize", close);
    document.addEventListener("keydown", key);
    document.addEventListener("pointerdown", outside);
    return () => { window.removeEventListener("resize", close); document.removeEventListener("keydown", key); document.removeEventListener("pointerdown", outside); };
  }, [position]);
  const Icon = health.online ? Server : WifiOff;
  const tone = aggregateChecks(checks);
  const label = tone === "normal" ? "核心运行正常" : tone === "warning" ? "运行需关注" : tone === "error" ? "核心运行异常" : "运行待确认";
  return <div className="service-status">
    <button ref={trigger} type="button" className={`connection signal-${tone}`} aria-expanded={Boolean(position)} aria-controls="service-health-panel" aria-label={`${label}，查看运行详情`} data-region="shell.health" data-state={health.online ? "real" : "offline"} onClick={() => {
      if (position) { setPosition(null); return; }
      const rect = trigger.current!.getBoundingClientRect();
      const width = Math.min(350, window.innerWidth - 24);
      setPosition({ top: Math.min(rect.bottom + 12, window.innerHeight - 80), left: Math.max(12, Math.min(rect.right - width, window.innerWidth - width - 12)), width });
    }}>
      <Icon size={16} aria-hidden="true" /><span>{label}</span><StatusDot tone={tone} />
    </button>
    {position && createPortal(<div ref={panel} id="service-health-panel" className="service-panel service-panel-floating" style={{ top: position.top, left: position.left, width: position.width, maxHeight: `calc(100dvh - ${position.top + 12}px)` }}>
      <strong>核心运行检查</strong>
      <div className="runtime-checks">{checks.map(check => <div className={`signal-${check.tone}`} key={check.id} title={check.detail}><span><StatusDot tone={check.tone} />{check.label}</span><span className="status-chip">{TONE_LABELS[check.tone]}</span></div>)}</div>
      <p>{health.message}</p><code>{address}</code>
      <p className="small-label">最近成功连接：{health.lastOkAt ? new Date(health.lastOkAt).toLocaleTimeString("zh-CN", { hour12: false }) : "尚未连接"}</p>
      <small>采集服务独立运行，关闭界面不停止采集。</small>
    </div>, document.body)}
  </div>;
}
