/** 一级告警的应用内横幅（docx §4.5「弹窗 + 声光提示」的弹窗与「光」）。
 *  不是浏览器 alert：不抢焦点、不阻塞操作；处置入口跳「故障记录 → 告警中心」。 */
import { AlertTriangle, ArrowUpRight, Volume2, VolumeX } from "lucide-react";
import { alertSummary, soundToggleLabel, type CriticalAlarm } from "./criticalAlerts.ts";
import "./critical-alert.css";

export type CriticalAlertBannerProps = {
  alarm: CriticalAlarm;
  digest: string;
  soundEnabled: boolean;
  flashing: boolean;
  onOpen: () => void;
  onToggleSound: () => void;
  onDismiss: () => void;
};

function formatTime(value: string): string {
  if (!value) return "—";
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return value;
  return date.toLocaleString("zh-CN", { hour12: false });
}

export function CriticalAlertBanner({ alarm, digest, soundEnabled, flashing, onOpen, onToggleSound, onDismiss }: CriticalAlertBannerProps) {
  return (
    <section
      className="critical-alert"
      role="alert"
      aria-live="assertive"
      data-region="shell.critical-alarm"
      data-flashing={flashing ? "true" : undefined}
    >
      <span className="critical-alert-icon" aria-hidden="true"><AlertTriangle size={18} /></span>
      <div className="critical-alert-body">
        <strong>{alertSummary(alarm)}</strong>
        <small>{digest} · 发生时间 {formatTime(alarm.occurredAt)}</small>
      </div>
      <div className="critical-alert-actions">
        <button type="button" className="critical-alert-primary" onClick={onOpen}>
          查看告警<ArrowUpRight size={14} aria-hidden="true" />
        </button>
        <button type="button" onClick={onToggleSound} aria-pressed={soundEnabled} title={soundToggleLabel(soundEnabled)}>
          {soundEnabled ? <Volume2 size={14} aria-hidden="true" /> : <VolumeX size={14} aria-hidden="true" />}
          {soundEnabled ? "静音" : "开启提示音"}
        </button>
        <button type="button" onClick={onDismiss} title="本次会话不再提示这条告警">
          不再提示
        </button>
      </div>
    </section>
  );
}
