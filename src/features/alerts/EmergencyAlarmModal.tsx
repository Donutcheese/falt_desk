import {
  BellRing,
  CheckCircle2,
  Clock,
  FileWarning,
  MapPin,
  Radio,
  ShieldAlert,
  Users,
  Volume2,
  VolumeX,
  X,
} from "lucide-react";
import type { CriticalAlarm } from "./criticalAlerts.ts";

export interface EmergencyAlarmModalProps {
  alarm: CriticalAlarm | null;
  soundEnabled: boolean;
  archiving?: boolean;
  onToggleSound: () => void;
  onConfirmAndArchive: (alarm: CriticalAlarm) => void;
  onLocateOnMap?: (alarm: CriticalAlarm) => void;
  onViewFaultRecords?: (alarm: CriticalAlarm) => void;
  onSnooze: (alarm: CriticalAlarm) => void;
}

function formatAlarmTime(value: string): string {
  if (!value) return "—";
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return value;
  return date.toLocaleString("zh-CN", { hour12: false });
}

/**
 * 零布局挤压 · 顶部悬浮钴蓝玻璃指挥卡（对齐最新 Studio 设计）：
 * 优雅悬浮于工作区正上方，绝不挤压页面布局，也不阻挡下方 3D 沙盘与数据表交互。
 */
export function EmergencyAlarmModal({
  alarm,
  soundEnabled,
  archiving = false,
  onToggleSound,
  onConfirmAndArchive,
  onLocateOnMap,
  onViewFaultRecords,
  onSnooze,
}: EmergencyAlarmModalProps) {
  if (!alarm) return null;

  return (
    <div
      role="alertdialog"
      aria-live="assertive"
      aria-labelledby="l1-emergency-modal-title"
      className="cepri-studio-scope fixed top-[64px] inset-x-0 z-[80] flex justify-center px-4 pointer-events-none"
    >
      <div className="pointer-events-auto w-full max-w-[650px] rounded-2xl cepri-blue-alert-shell">
        <div className="h-[3px] w-full cepri-blue-alert-beam" />

        <div className="cepri-blue-alert-header px-5 py-3 text-white flex items-center justify-between gap-3">
          <div className="flex items-center gap-3 min-w-0">
            <div className="relative w-9 h-9 rounded-xl bg-white/15 border border-sky-200/35 flex items-center justify-center shrink-0">
              <span className="absolute -top-0.5 -right-0.5 w-2.5 h-2.5 rounded-full bg-[#38BDF8] ring-2 ring-[#1448C7] animate-ping" />
              <span className="absolute -top-0.5 -right-0.5 w-2.5 h-2.5 rounded-full bg-[#7DD3FC] ring-2 ring-[#1448C7]" />
              <ShieldAlert className="w-5 h-5 text-white" />
            </div>

            <div className="min-w-0">
              <div className="flex items-center gap-2 flex-wrap">
                <span className="inline-flex items-center gap-1 px-2 py-0.5 rounded-md bg-white/20 border border-white/25 text-[10.5px] font-bold tracking-wider uppercase text-white">
                  <BellRing className="w-3 h-3 text-[#7DD3FC]" />
                  L1 一级紧急告警
                </span>
                <span className="font-mono-num text-[11px] text-sky-100/90 truncate">
                  ALM-{alarm.id}
                </span>
                <span className="hidden sm:inline-flex items-center gap-1 text-[10.5px] text-sky-100/85 font-mono-num">
                  <Clock className="w-3 h-3" />
                  {formatAlarmTime(alarm.occurredAt)}
                </span>
              </div>
              <h2
                id="l1-emergency-modal-title"
                className="text-[15px] font-bold tracking-tight text-white mt-0.5 truncate"
              >
                {alarm.lineName || "输电线路"} · {alarm.title}
              </h2>
            </div>
          </div>

          <div className="flex items-center gap-1.5 shrink-0">
            <button
              type="button"
              onClick={onToggleSound}
              className="inline-flex items-center gap-1.5 px-2.5 py-1.5 rounded-lg bg-white/15 hover:bg-white/25 border border-white/25 text-[11.5px] font-semibold text-white transition-colors cursor-pointer"
            >
              {!soundEnabled ? (
                <VolumeX className="w-3.5 h-3.5 text-sky-200" />
              ) : (
                <span className="inline-flex items-end gap-[2px] h-3.5 w-3.5 justify-center pb-0.5">
                  <span className="w-[2.5px] h-2.5 rounded-full bg-[#7DD3FC] cepri-eq-bar" />
                  <span className="w-[2.5px] h-3.5 rounded-full bg-white cepri-eq-bar" style={{ animationDelay: "0.18s" }} />
                  <span className="w-[2.5px] h-2 rounded-full bg-[#38BDF8] cepri-eq-bar" style={{ animationDelay: "0.36s" }} />
                </span>
              )}
              <span>{soundEnabled ? "声光提醒" : "已静音"}</span>
            </button>

            <button
              type="button"
              onClick={() => onSnooze(alarm)}
              className="p-1.5 rounded-lg bg-white/10 hover:bg-white/22 text-sky-100 hover:text-white transition-colors cursor-pointer"
              title="暂时收起浮窗（不删除故障与告警记录）"
              aria-label="暂时收起浮窗"
            >
              <X className="w-4 h-4" />
            </button>
          </div>
        </div>

        <div className="px-5 py-3.5 space-y-3">
          <div className="rounded-xl bg-gradient-to-r from-[#EEF5FF] via-[#F4F9FF] to-[#ECFEFF] dark:from-[#102347] dark:via-[#0E2042] dark:to-[#0C2642] border border-[#BFDBFE] dark:border-[#1E407A] px-4 py-2.5 flex flex-wrap items-center justify-between gap-3">
            <div className="min-w-0 flex-1">
              <div className="text-xs font-bold text-[#0F2C6B] dark:text-[#93C5FD] flex items-center gap-1.5">
                <Volume2 className="w-3.5 h-3.5 text-[#165DFF] dark:text-[#38BDF8] shrink-0" />
                <span className="truncate">{alarm.title}</span>
              </div>
              <p className="text-[11.5px] text-[#3B557E] dark:text-[#B5CBE8] mt-0.5 leading-relaxed">
                实时库触发一级紧急告警 · 线路 {alarm.lineName || "未关联"} · 终端 {alarm.deviceId || "—"}
              </p>
            </div>
            <div className="shrink-0 text-right pl-3 border-l border-[#C7DCFA] dark:border-[#1F3C6E]">
              <div className="text-[10px] font-semibold uppercase tracking-wider text-[#5473A3] dark:text-[#7FA5D8]">
                实时告警状态
              </div>
              <div className="font-mono-num text-[14px] font-extrabold text-[#165DFF] dark:text-[#38BDF8] leading-tight mt-0.5">
                待处置
              </div>
              <div className="text-[10px] text-[#0891B2] dark:text-[#67E8F9] font-medium mt-0.5">
                已完整写入告警库
              </div>
            </div>
          </div>

          <div className="grid grid-cols-1 sm:grid-cols-3 gap-2 text-xs">
            <div className="rounded-lg bg-white/85 dark:bg-[#0D1C38]/85 border border-[#D4E4FA] dark:border-[#1B345E] px-3 py-1.5">
              <div className="text-[10px] text-[#5E789E] dark:text-[#84A1C9] flex items-center gap-1">
                <Radio className="w-3 h-3 text-[#165DFF] dark:text-[#38BDF8]" />
                <span>上报线路 / 终端</span>
              </div>
              <div className="font-semibold text-[#0B192E] dark:text-[#EDF4FF] mt-0.5 truncate">
                {alarm.lineName || "未关联"} · <span className="font-mono-num">{alarm.deviceId || "—"}</span>
              </div>
            </div>
            <div className="rounded-lg bg-white/85 dark:bg-[#0D1C38]/85 border border-[#D4E4FA] dark:border-[#1B345E] px-3 py-1.5">
              <div className="text-[10px] text-[#5E789E] dark:text-[#84A1C9] flex items-center gap-1">
                <Users className="w-3 h-3 text-[#0284C7] dark:text-[#38BDF8]" />
                <span>实时推送运维组</span>
              </div>
              <div className="font-semibold text-[#0B192E] dark:text-[#EDF4FF] mt-0.5 truncate">
                宁夏省调行波运维一班
              </div>
            </div>
            <div className="rounded-lg bg-white/85 dark:bg-[#0D1C38]/85 border border-[#D4E4FA] dark:border-[#1B345E] px-3 py-1.5">
              <div className="text-[10px] text-[#5E789E] dark:text-[#84A1C9]">告警触发规则</div>
              <div className="font-semibold text-[#165DFF] dark:text-[#60A5FA] mt-0.5 truncate">
                L1 一级紧急 · 悬浮声光
              </div>
            </div>
          </div>

          <div className="flex flex-wrap items-center justify-between gap-2 pt-2 border-t border-[#DCE9FA] dark:border-[#193058]">
            <span className="text-[11px] text-[#587299] dark:text-[#88A5CE]">
              悬浮置顶显示 · 不挤压主界面布局 · 归档后同步更新告警与地图状态
            </span>

            <div className="flex items-center gap-2 ml-auto">
              {onViewFaultRecords && (
                <button
                  type="button"
                  onClick={() => onViewFaultRecords(alarm)}
                  className="inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg border border-[#C4D9F8] dark:border-[#244374] bg-white/90 dark:bg-[#102344] hover:border-[#165DFF] text-xs font-semibold text-[#1E3A63] dark:text-[#CBD5E1] cursor-pointer"
                >
                  <FileWarning className="w-3.5 h-3.5" />
                  <span>查看故障记录</span>
                </button>
              )}
              {onLocateOnMap && (
                <button
                  type="button"
                  onClick={() => onLocateOnMap(alarm)}
                  className="inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg border border-[#93C5FD] dark:border-[#255294] bg-[#EFF6FF] dark:bg-[#122B56] hover:bg-[#DBEAFE] text-xs font-semibold text-[#165DFF] dark:text-[#7DD3FC] cursor-pointer"
                >
                  <MapPin className="w-3.5 h-3.5" />
                  <span>定位 3D 线路</span>
                </button>
              )}
              <button
                type="button"
                disabled={archiving}
                onClick={() => onConfirmAndArchive(alarm)}
                className="inline-flex items-center gap-1.5 px-4 py-1.5 rounded-lg bg-gradient-to-r from-[#165DFF] via-[#2563EB] to-[#0284C7] hover:from-[#124DE0] hover:to-[#0369A1] disabled:opacity-50 text-white text-xs font-bold shadow-[0_6px_20px_-4px_rgba(22,93,255,0.55)] cursor-pointer"
              >
                <CheckCircle2 className="w-4 h-4" />
                <span>{archiving ? "归档中…" : "确认归档关闭"}</span>
              </button>
            </div>
          </div>
        </div>
      </div>
    </div>
  );
}
