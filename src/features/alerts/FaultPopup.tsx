import { useEffect, useState } from "react";
import { BellRing, CheckCircle2, Clock, FileWarning, MapPin, Radio, ShieldAlert, X } from "lucide-react";
import { subscribeStreamItems } from "../../state/events-bus.ts";
import { viewDatabaseId } from "../../runtime/databaseContext.ts";
import { markFaultViewed } from "../fault/viewedFaults.ts";
import { acceptFaultNotice, type FaultNotice } from "./faultNotice.ts";
import { readableDeviceName, readableEnum, readableLineName } from "../shared/displayNames";

const seen = new Set<string>();

/**
 * 实时故障测距结果悬浮提醒卡（对齐最新 Studio 钴蓝玻璃指挥卡设计）：
 * 使用 fixed 悬浮置顶，绝不插入页面文档流挤压下方工作区布局。
 */
export function FaultPopup({
  onOpen,
  onLocate,
}: {
  onOpen: (recordId: string) => void;
  onLocate?: () => void;
}) {
  const [notice, setNotice] = useState<FaultNotice | null>(null);

  useEffect(
    () =>
      subscribeStreamItems((item) => {
        if (!("type" in item)) return;
        const next = acceptFaultNotice(item, seen, viewDatabaseId());
        if (!next) return;
        seen.add(next.recordId);
        setNotice(next);
      }),
    [],
  );

  if (!notice) return null;

  const lineText = readableLineName(notice.lineName);
  const deviceText = readableDeviceName(notice.deviceId);
  const faultTypeText = readableEnum(notice.faultType, {}, "待判定故障");
  const distanceText =
    notice.distanceKm === null ? "待计算" : `${Number(notice.distanceKm).toFixed(3)} km`;

  return (
    <aside
      data-region="fault.popup"
      role="alert"
      aria-live="assertive"
      className="cepri-studio-scope fixed top-[64px] inset-x-0 z-[78] flex justify-center px-4 pointer-events-none"
    >
      <div className="pointer-events-auto w-full max-w-[640px] rounded-2xl cepri-blue-alert-shell">
        <div className="h-[3px] w-full cepri-blue-alert-beam" />

        <div className="cepri-blue-alert-header px-5 py-2.5 text-white flex items-center justify-between gap-3">
          <div className="flex items-center gap-2.5 min-w-0">
            <div className="relative w-8 h-8 rounded-xl bg-white/15 border border-sky-200/35 flex items-center justify-center shrink-0">
              <span className="absolute -top-0.5 -right-0.5 w-2.5 h-2.5 rounded-full bg-[#38BDF8] ring-2 ring-[#1448C7] animate-ping" />
              <span className="absolute -top-0.5 -right-0.5 w-2.5 h-2.5 rounded-full bg-[#7DD3FC] ring-2 ring-[#1448C7]" />
              <ShieldAlert className="w-4 h-4 text-white" />
            </div>
            <div className="min-w-0">
              <div className="flex items-center gap-2 flex-wrap">
                <span className="inline-flex items-center gap-1 px-2 py-0.5 rounded bg-white/20 border border-white/25 text-[10px] font-bold tracking-wider text-white">
                  <BellRing className="w-3 h-3 text-[#7DD3FC]" />
                  L1 实时故障测距触发
                </span>
                <span className="hidden sm:inline-flex items-center gap-1 text-[10.5px] text-sky-100/85 font-mono-num">
                  <Clock className="w-3 h-3" />
                  {notice.occurredAt || "刚刚"}
                </span>
              </div>
              <div className="text-[14px] font-bold text-white truncate mt-0.5">
                {lineText} · {faultTypeText}
              </div>
            </div>
          </div>

          <button
            type="button"
            onClick={() => setNotice(null)}
            className="p-1.5 rounded-lg bg-white/10 hover:bg-white/22 text-sky-100 hover:text-white cursor-pointer shrink-0"
            title="暂时收起浮窗（不删除故障记录）"
            aria-label="关闭"
          >
            <X className="w-4 h-4" />
          </button>
        </div>

        <div className="px-5 py-3 space-y-2.5">
          <div className="rounded-xl bg-gradient-to-r from-[#EEF5FF] via-[#F4F9FF] to-[#ECFEFF] dark:from-[#102347] dark:via-[#0E2042] dark:to-[#0C2642] border border-[#BFDBFE] dark:border-[#1E407A] px-3.5 py-2.5 flex flex-wrap items-center justify-between gap-3">
            <div className="min-w-0 flex-1 text-xs">
              <div className="font-semibold text-[#0F2C6B] dark:text-[#93C5FD] flex items-center gap-1.5">
                <Radio className="w-3.5 h-3.5 text-[#165DFF] dark:text-[#38BDF8] shrink-0" />
                <span className="truncate">
                  {lineText} · {deviceText}
                </span>
              </div>
              <div className="text-[11px] text-[#3B557E] dark:text-[#B5CBE8] mt-0.5">
                待复核实时测距结果 · 已同步入库并点亮 3D 线路告警
              </div>
            </div>
            <div className="shrink-0 text-right pl-3 border-l border-[#C7DCFA] dark:border-[#1F3C6E]">
              <div className="text-[10px] font-semibold text-[#5473A3] dark:text-[#7FA5D8]">距 M(A) 端</div>
              <div className="font-mono-num text-[16px] font-extrabold text-[#165DFF] dark:text-[#38BDF8] leading-tight">
                {distanceText}
              </div>
            </div>
          </div>

          <div className="flex flex-wrap items-center justify-between gap-2 pt-1.5 border-t border-[#DCE9FA] dark:border-[#193058]">
            <span className="text-[11px] text-[#587299] dark:text-[#88A5CE]">
              悬浮置顶显示 · 不影响页面浏览 · 关闭不删除故障记录
            </span>
            <div className="flex items-center gap-2 ml-auto">
              <button
                type="button"
                onClick={() => {
                  onOpen(notice.recordId);
                  setNotice(null);
                }}
                className="inline-flex items-center gap-1 px-3 py-1.5 rounded-lg border border-[#C4D9F8] dark:border-[#244374] bg-white/90 dark:bg-[#102344] hover:border-[#165DFF] text-xs font-semibold text-[#1E3A63] dark:text-[#CBD5E1] cursor-pointer"
              >
                <FileWarning className="w-3.5 h-3.5" />
                查看故障记录
              </button>
              {onLocate && (
                <button
                  type="button"
                  onClick={() => {
                    onLocate();
                    setNotice(null);
                  }}
                  className="inline-flex items-center gap-1 px-3 py-1.5 rounded-lg border border-[#93C5FD] dark:border-[#255294] bg-[#EFF6FF] dark:bg-[#122B56] hover:bg-[#DBEAFE] text-xs font-semibold text-[#165DFF] dark:text-[#7DD3FC] cursor-pointer"
                >
                  <MapPin className="w-3.5 h-3.5" />
                  定位 3D 线路
                </button>
              )}
              <button
                type="button"
                onClick={() => {
                  markFaultViewed(notice.recordId);
                  setNotice(null);
                }}
                className="inline-flex items-center gap-1 px-3.5 py-1.5 rounded-lg bg-gradient-to-r from-[#165DFF] via-[#2563EB] to-[#0284C7] text-white text-xs font-bold shadow-[0_6px_18px_-4px_rgba(22,93,255,0.5)] cursor-pointer"
              >
                <CheckCircle2 className="w-3.5 h-3.5" />
                确认归档关闭
              </button>
            </div>
          </div>
        </div>
      </div>
    </aside>
  );
}
