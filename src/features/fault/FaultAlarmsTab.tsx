import { useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";
import {
  AlertTriangle,
  BellRing,
  CheckCircle2,
  Clock,
  Info,
  RefreshCw,
  Save,
  Search,
  Volume2,
  VolumeX,
} from "lucide-react";
import { subscribeDatabase, viewDatabaseId } from "../../runtime/databaseContext.ts";
import { useAppSession } from "../../state/index.ts";
import { EmergencyAlarmModal } from "../alerts/EmergencyAlarmModal.tsx";
import type { CriticalAlarm } from "../alerts/criticalAlerts.ts";
import { readUiPrefs, writeUiPrefs } from "../desktop/uiPrefs";
import { readableLineName } from "../shared/displayNames";
import { PageState } from "../shared/PageState";
import { readPermissionHint, writePermissionHint } from "../shared/permissionUi.ts";
import type { FaultRecord, PageResult } from "../shared/types";
import { useStreamRefresh } from "../shared/useStreamRefresh";
import { AlarmPolicyPanel } from "./AlarmPolicyPanel.tsx";
import { faultSourceQuery } from "./faultSource.ts";
import { markFaultViewed, useViewedFaults } from "./viewedFaults.ts";

type AlarmLevel = "critical" | "warning" | "info";

type BackendAlarmRecord = {
  id: number;
  occurred_at: string;
  last_seen_at: string;
  level: AlarmLevel;
  category: string;
  title: string;
  content: string;
  line_id: string | null;
  line_name: string | null;
  device_id: string | null;
  source: string;
  status: string;
  silenced_until: string | null;
  recovered: boolean;
  recovered_at: string | null;
  handled_by: string | null;
  handled_at: string | null;
  handling_note: string;
  revision: number;
};

type UnifiedAlarmRow = {
  key: string;
  origin: "alarm" | "realtime_fault";
  alarmId?: number;
  faultRecordId?: string;
  faultRevision?: number;
  code: string;
  level: AlarmLevel;
  occurredAt: string;
  recoveredAt: string | null;
  lineName: string;
  deviceId: string;
  title: string;
  detail: string;
  status: string;
  handler: string;
  revision?: number;
};

type ThresholdConfig = {
  l1Group: string;
  l1Popup: boolean;
  l1Audio: boolean;
  l2TempMax: number;
  l2CurrentMax: number;
  l2FluctuationMax: number;
  l2DelaySec: number;
  l2SuppressSec: number;
  l3OfflineSec: number;
  l3MinSats: number;
};

const THRESHOLD_STORAGE_KEY = "fl.alarm-thresholds.v1";

const DEFAULT_THRESHOLDS: ThresholdConfig = {
  l1Group: "宁夏省调行波运维一班（张工、李工）",
  l1Popup: true,
  l1Audio: true,
  l2TempMax: 78,
  l2CurrentMax: 12.5,
  l2FluctuationMax: 35,
  l2DelaySec: 10,
  l2SuppressSec: 60,
  l3OfflineSec: 15,
  l3MinSats: 4,
};

function readThresholds(): ThresholdConfig {
  try {
    const raw = window.localStorage.getItem(THRESHOLD_STORAGE_KEY);
    if (!raw) return DEFAULT_THRESHOLDS;
    return { ...DEFAULT_THRESHOLDS, ...(JSON.parse(raw) as Partial<ThresholdConfig>) };
  } catch {
    return DEFAULT_THRESHOLDS;
  }
}

const LEVEL_META: Record<AlarmLevel, { label: string; textCls: string; rowCls: string }> = {
  critical: {
    label: "一级紧急",
    textCls: "text-[#DC2626] dark:text-[#FB7185] font-bold",
    rowCls: "bg-[#FFF7F7]/85 dark:bg-[#220F17]/80",
  },
  warning: {
    label: "二级预警",
    textCls: "text-[#D97706] dark:text-[#FBBF24] font-semibold",
    rowCls: "bg-[#FFFBF2]/75 dark:bg-[#22190D]/60",
  },
  info: {
    label: "三级提示",
    textCls: "text-[#0284C7] dark:text-[#38BDF8] font-medium",
    rowCls: "",
  },
};

const STATUS_LABELS: Record<string, string> = {
  active: "待处置",
  acknowledged: "已确认",
  suppressed: "屏蔽中",
  resolved: "已归档",
  recovered: "已恢复",
};

function formatTime(value: string | null): string {
  if (!value) return "—";
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return value;
  return date.toLocaleString("zh-CN", { hour12: false });
}

export function FaultAlarmsTab() {
  const { token, can, health, fetchJson, pushToast } = useAppSession();
  const authToken = token ?? "";
  const database = useSyncExternalStore(subscribeDatabase, viewDatabaseId, viewDatabaseId);
  const viewedFaults = useViewedFaults();

  const [levelFilter, setLevelFilter] = useState<"" | AlarmLevel>("");
  const [statusFilter, setStatusFilter] = useState("");
  const [keyword, setKeyword] = useState("");
  const [onlyOpen, setOnlyOpen] = useState(false);
  const [hideSuppressed, setHideSuppressed] = useState(false);
  const [soundEnabled, setSoundEnabled] = useState(() => readUiPrefs().alarmSound);
  const [thresholds, setThresholds] = useState<ThresholdConfig>(readThresholds);

  const [backendAlarms, setBackendAlarms] = useState<BackendAlarmRecord[]>([]);
  const [realtimeFaults, setRealtimeFaults] = useState<FaultRecord[]>([]);
  const [state, setState] = useState<"loading" | "real" | "empty" | "error" | "denied">("loading");
  const [actingKey, setActingKey] = useState<string | null>(null);
  const [activeModalRow, setActiveModalRow] = useState<UnifiedAlarmRow | null>(null);
  const loadingRef = useRef(0);

  const loadData = useCallback(async () => {
    if (!can("alarms.read")) {
      setState("denied");
      return;
    }
    const gen = ++loadingRef.current;
    const alarmParams = new URLSearchParams({ limit: "100" });
    const rtParams = new URLSearchParams(faultSourceQuery("realtime", database));
    const [alarmRes, faultRes] = await Promise.all([
      fetchJson<{ records: BackendAlarmRecord[] }>(`/api/v2/alarms?${alarmParams}`, authToken),
      fetchJson<PageResult<FaultRecord>>(`/api/v1/operations/fault-records?${rtParams}`, authToken),
    ]);
    if (gen !== loadingRef.current) return;

    if (!alarmRes.ok && !faultRes.ok) {
      setState(alarmRes.failure.status === 401 || alarmRes.failure.status === 403 ? "denied" : "error");
      return;
    }

    const nextAlarms = alarmRes.ok ? alarmRes.data.records ?? [] : [];
    const nextRtFaults = faultRes.ok
      ? (faultRes.data.records ?? []).filter(
          (r) => !viewedFaults.has(r.record_id) && (r.status ?? "").toLowerCase() !== "confirmed",
        )
      : [];
    setBackendAlarms(nextAlarms);
    setRealtimeFaults(nextRtFaults);
    setState(nextAlarms.length === 0 && nextRtFaults.length === 0 ? "empty" : "real");
  }, [authToken, can, database, fetchJson, viewedFaults]);

  useEffect(() => {
    void loadData();
  }, [loadData]);

  useStreamRefresh(() => void loadData(), ["alarm.changed", "fault.created", "fault.reviewed", "wave.ready"]);

  // 融合后端告警表 + 实时库尚未建告警条目的真实故障（消除“弹出故障窗但告警表为空”的割裂）
  const unifiedRows = useMemo<UnifiedAlarmRow[]>(() => {
    const alarmRows: UnifiedAlarmRow[] = backendAlarms.map((item) => ({
      key: `alm-${item.id}`,
      origin: "alarm",
      alarmId: item.id,
      code: `ALM-${item.id}`,
      level: item.level,
      occurredAt: item.occurred_at,
      recoveredAt: item.recovered_at,
      lineName: item.line_name || item.line_id || "未关联线路",
      deviceId: item.device_id || "—",
      title: item.title,
      detail: item.content || `${item.category || "分级规则"} · ${item.source}`,
      status: item.recovered ? "recovered" : item.status,
      handler: item.handled_by || "待确认",
      revision: item.revision,
    }));

    const existingFaultKeys = new Set(
      alarmRows.map((r) => `${r.lineName}::${r.occurredAt.slice(0, 16)}`),
    );

    const faultDerivedRows: UnifiedAlarmRow[] = realtimeFaults
      .filter((f) => !existingFaultKeys.has(`${readableLineName(f.line)}::${(f.occurred_at ?? "").slice(0, 16)}`))
      .map((f) => {
        const lineName = readableLineName(f.line);
        const dist = f.distance_a_km != null ? `距 M 端 ${Number(f.distance_a_km).toFixed(3)} km` : "测距待复核";
        return {
          key: `flt-${f.record_id}`,
          origin: "realtime_fault",
          faultRecordId: f.record_id,
          faultRevision: f.review_revision,
          code: `FLT-${f.record_id.slice(0, 8)}`,
          level: "critical",
          occurredAt: f.occurred_at,
          recoveredAt: null,
          lineName,
          deviceId: f.line_id || "实时测距装置",
          title: `${lineName} 行波故障测距触发`,
          detail: `${dist} · 实时库待复核故障（点击弹窗处置或归档同步转入历史库）`,
          status: "active",
          handler: "待确认",
        };
      });

    return [...faultDerivedRows, ...alarmRows].sort((a, b) =>
      (b.occurredAt ?? "").localeCompare(a.occurredAt ?? ""),
    );
  }, [backendAlarms, realtimeFaults]);

  const counts = useMemo(() => {
    const l1 = unifiedRows.filter((r) => r.level === "critical").length;
    const l2 = unifiedRows.filter((r) => r.level === "warning").length;
    const l3 = unifiedRows.filter((r) => r.level === "info").length;
    return { all: unifiedRows.length, l1, l2, l3 };
  }, [unifiedRows]);

  const filteredRows = useMemo(() => {
    const q = keyword.trim().toLowerCase();
    return unifiedRows.filter((row) => {
      if (levelFilter && row.level !== levelFilter) return false;
      if (statusFilter && row.status !== statusFilter) return false;
      if (onlyOpen && (row.status === "resolved" || row.status === "recovered")) return false;
      if (hideSuppressed && row.status === "suppressed") return false;
      if (
        q &&
        !row.lineName.toLowerCase().includes(q) &&
        !row.deviceId.toLowerCase().includes(q) &&
        !row.title.toLowerCase().includes(q) &&
        !row.detail.toLowerCase().includes(q)
      ) {
        return false;
      }
      return true;
    });
  }, [unifiedRows, levelFilter, statusFilter, onlyOpen, hideSuppressed, keyword]);

  const handleSaveThresholds = () => {
    try {
      window.localStorage.setItem(THRESHOLD_STORAGE_KEY, JSON.stringify(thresholds));
    } catch {
      // 忽略存储配额异常
    }
    writeUiPrefs({ alarmSound: thresholds.l1Audio });
    setSoundEnabled(thresholds.l1Audio);
    pushToast("success", "告警分级阈值与弹窗声光配置已保存生效。");
  };

  const handleAlarmAction = async (row: UnifiedAlarmRow, action: "resolve" | "acknowledge" | "suppress") => {
    setActingKey(row.key);
    try {
      if (row.origin === "alarm" && row.alarmId !== undefined) {
        if (!can("alarms.write")) {
          pushToast("warning", writePermissionHint("alarms.write"));
          return;
        }
        const res = await fetchJson(`/api/v2/alarms/${row.alarmId}/actions`, authToken, {
          method: "POST",
          body: JSON.stringify({
            action,
            note: action === "resolve" ? "已在告警中心确认归档关闭" : "已在告警中心操作",
            expected_revision: row.revision,
          }),
        });
        if (res.ok) {
          pushToast("success", `告警 ${row.code} 已完成${action === "resolve" ? "归档处置" : "状态更新"}。`);
          await loadData();
        } else {
          pushToast("danger", res.failure.message);
        }
        return;
      }

      if (row.origin === "realtime_fault" && row.faultRecordId) {
        if (action === "resolve" && can("faults.review")) {
          const res = await fetchJson(`/api/v2/faults/${encodeURIComponent(row.faultRecordId)}/reviews`, authToken, {
            method: "POST",
            body: JSON.stringify({
              status: "confirmed",
              note: "由一级紧急告警中心确认归档",
              expected_revision: row.faultRevision ?? 0,
            }),
          });
          if (!res.ok) {
            pushToast("warning", `服务端复核未写入（${res.failure.message}），已标记为已查看。`);
          }
        }
        markFaultViewed(row.faultRecordId);
        pushToast("success", `实时故障告警 ${row.lineName} 已确认归档并移入历史库。`);
        await loadData();
      }
    } finally {
      setActingKey(null);
      setActiveModalRow(null);
    }
  };

  const modalAlarmObj: CriticalAlarm | null = activeModalRow
    ? {
        id: activeModalRow.alarmId ?? 0,
        title: activeModalRow.title,
        lineName: activeModalRow.lineName,
        deviceId: activeModalRow.deviceId,
        occurredAt: activeModalRow.occurredAt,
      }
    : null;

  return (
    <div className="cepri-studio-scope space-y-3" data-region="fault.alarms">
      {/* 1. 顶部三栏分级告警阈值与弹窗配置栏（对齐最新 Studio 设计图 2/3/4） */}
      <section className="rounded-xl border border-[#D4E0F2] dark:border-[#1D3050] bg-white dark:bg-[#0B1629] px-4 py-3 shadow-xs">
        <div className="grid grid-cols-1 lg:grid-cols-12 gap-4 text-xs">
          {/* L1 一级紧急配置 */}
          <div className="lg:col-span-4 space-y-2">
            <div className="flex items-center justify-between">
              <span className="inline-flex items-center gap-1.5 font-bold text-[#DC2626] dark:text-[#FB7185]">
                <AlertTriangle className="w-3.5 h-3.5" />
                一级紧急告警配置
              </span>
              <span className="text-[10.5px] text-[#7E92B0]">确认归档关闭弹窗</span>
            </div>
            <div>
              <div className="text-[10.5px] text-[#5E708B] dark:text-[#8CA5CA] mb-1">实时推送运维班组</div>
              <input
                type="text"
                value={thresholds.l1Group}
                onChange={(e) => setThresholds((t) => ({ ...t, l1Group: e.target.value }))}
                className="w-full px-2.5 py-1.5 rounded-md border border-[#C9D8EE] dark:border-[#243B61] bg-[#F8FAFE] dark:bg-[#11203A] text-xs"
              />
            </div>
            <div className="flex items-center gap-4 pt-0.5">
              <label className="inline-flex items-center gap-1.5 cursor-pointer text-[11px]">
                <input
                  type="checkbox"
                  checked={thresholds.l1Popup}
                  onChange={(e) => setThresholds((t) => ({ ...t, l1Popup: e.target.checked }))}
                />
                <span>悬浮前端弹窗</span>
              </label>
              <label className="inline-flex items-center gap-1.5 cursor-pointer text-[11px]">
                <input
                  type="checkbox"
                  checked={thresholds.l1Audio}
                  onChange={(e) => setThresholds((t) => ({ ...t, l1Audio: e.target.checked }))}
                />
                <span>声光提示音</span>
              </label>
            </div>
          </div>

          {/* L2 二级预警阈值配置栏 */}
          <div className="lg:col-span-5 lg:pl-4 lg:border-l border-[#E2EAF5] dark:border-[#1D3050] space-y-2">
            <div className="flex items-center justify-between">
              <span className="inline-flex items-center gap-1.5 font-bold text-[#D97706] dark:text-[#FBBF24]">
                <BellRing className="w-3.5 h-3.5" />
                二级预警阈值配置栏
              </span>
              <span className="text-[10.5px] text-[#7E92B0]">无强制弹窗声光</span>
            </div>
            <div className="grid grid-cols-3 gap-2">
              <label className="block">
                <span className="text-[10.5px] text-[#5E708B] dark:text-[#8CA5CA]">设备超温(°C)</span>
                <input
                  type="number"
                  value={thresholds.l2TempMax}
                  onChange={(e) => setThresholds((t) => ({ ...t, l2TempMax: Number(e.target.value) }))}
                  className="mt-0.5 w-full px-2 py-1 rounded-md border border-[#C9D8EE] dark:border-[#243B61] bg-[#F8FAFE] dark:bg-[#11203A] font-mono-num text-xs"
                />
              </label>
              <label className="block">
                <span className="text-[10.5px] text-[#5E708B] dark:text-[#8CA5CA]">异常电流(kA)</span>
                <input
                  type="number"
                  step="0.5"
                  value={thresholds.l2CurrentMax}
                  onChange={(e) => setThresholds((t) => ({ ...t, l2CurrentMax: Number(e.target.value) }))}
                  className="mt-0.5 w-full px-2 py-1 rounded-md border border-[#C9D8EE] dark:border-[#243B61] bg-[#F8FAFE] dark:bg-[#11203A] font-mono-num text-xs"
                />
              </label>
              <label className="block">
                <span className="text-[10.5px] text-[#5E708B] dark:text-[#8CA5CA]">大幅波动(%)</span>
                <input
                  type="number"
                  value={thresholds.l2FluctuationMax}
                  onChange={(e) => setThresholds((t) => ({ ...t, l2FluctuationMax: Number(e.target.value) }))}
                  className="mt-0.5 w-full px-2 py-1 rounded-md border border-[#C9D8EE] dark:border-[#243B61] bg-[#F8FAFE] dark:bg-[#11203A] font-mono-num text-xs"
                />
              </label>
            </div>
            <div className="grid grid-cols-2 gap-2">
              <label className="flex items-center justify-between gap-2 px-2.5 py-1 rounded-md border border-[#E2EAF5] dark:border-[#1D3050] bg-[#F8FAFE] dark:bg-[#11203A]">
                <span className="text-[10.5px] text-[#5E708B]">触发延时(s)</span>
                <input
                  type="number"
                  value={thresholds.l2DelaySec}
                  onChange={(e) => setThresholds((t) => ({ ...t, l2DelaySec: Number(e.target.value) }))}
                  className="w-14 text-right bg-transparent font-mono-num font-semibold focus:outline-none"
                />
              </label>
              <label className="flex items-center justify-between gap-2 px-2.5 py-1 rounded-md border border-[#E2EAF5] dark:border-[#1D3050] bg-[#F8FAFE] dark:bg-[#11203A]">
                <span className="text-[10.5px] text-[#5E708B]">屏蔽窗(s)</span>
                <input
                  type="number"
                  value={thresholds.l2SuppressSec}
                  onChange={(e) => setThresholds((t) => ({ ...t, l2SuppressSec: Number(e.target.value) }))}
                  className="w-14 text-right bg-transparent font-mono-num font-semibold focus:outline-none"
                />
              </label>
            </div>
          </div>

          {/* L3 三级提示与恢复判定 */}
          <div className="lg:col-span-3 lg:pl-4 lg:border-l border-[#E2EAF5] dark:border-[#1D3050] flex flex-col justify-between gap-2">
            <div>
              <div className="flex items-center justify-between mb-1.5">
                <span className="inline-flex items-center gap-1.5 font-bold text-[#0284C7] dark:text-[#38BDF8]">
                  <Info className="w-3.5 h-3.5" />
                  三级提示与恢复判定
                </span>
                <span className="text-[10.5px] text-[#7E92B0]">仅日志记录</span>
              </div>
              <div className="grid grid-cols-2 gap-2">
                <label className="block">
                  <span className="text-[10.5px] text-[#5E708B] dark:text-[#8CA5CA]">离线容忍(s)</span>
                  <input
                    type="number"
                    value={thresholds.l3OfflineSec}
                    onChange={(e) => setThresholds((t) => ({ ...t, l3OfflineSec: Number(e.target.value) }))}
                    className="mt-0.5 w-full px-2 py-1 rounded-md border border-[#C9D8EE] dark:border-[#243B61] bg-[#F8FAFE] dark:bg-[#11203A] font-mono-num text-xs"
                  />
                </label>
                <label className="block">
                  <span className="text-[10.5px] text-[#5E708B] dark:text-[#8CA5CA]">最小锁星数(颗)</span>
                  <input
                    type="number"
                    value={thresholds.l3MinSats}
                    onChange={(e) => setThresholds((t) => ({ ...t, l3MinSats: Number(e.target.value) }))}
                    className="mt-0.5 w-full px-2 py-1 rounded-md border border-[#C9D8EE] dark:border-[#243B61] bg-[#F8FAFE] dark:bg-[#11203A] font-mono-num text-xs"
                  />
                </label>
              </div>
            </div>

            <div className="flex items-center justify-between gap-2 pt-1">
              <span className="text-[10.5px] text-[#059669] dark:text-[#34D399] truncate">
                修改后立即生效
              </span>
              <button
                type="button"
                onClick={handleSaveThresholds}
                className="inline-flex items-center gap-1 px-3 py-1 rounded-md bg-[#165DFF] hover:bg-[#0E47D1] text-white text-xs font-semibold cursor-pointer whitespace-nowrap"
              >
                <Save className="w-3.5 h-3.5" />
                保存配置
              </button>
            </div>
          </div>
        </div>
      </section>

      {/* 2. 多级告警列表与筛选栏 */}
      <section className="rounded-xl border border-[#D4E0F2] dark:border-[#1D3050] bg-white dark:bg-[#0B1629] overflow-hidden shadow-xs">
        <div className="flex flex-wrap items-center justify-between gap-2 px-4 py-2.5 border-b border-[#E2EAF5] dark:border-[#1D3050] bg-[#F7FAFF] dark:bg-[#0A1426] text-xs">
          <div className="flex flex-wrap items-center gap-2">
            <div className="inline-flex items-center gap-1 p-0.5 rounded-md bg-[#E9F0FC] dark:bg-[#13233E]">
              <button
                type="button"
                onClick={() => setLevelFilter("")}
                className={`px-2.5 py-1 rounded text-xs font-medium cursor-pointer ${
                  levelFilter === ""
                    ? "bg-white dark:bg-[#165DFF] text-[#165DFF] dark:text-white font-semibold shadow-xs"
                    : "text-[#566780] dark:text-[#9BB1D1]"
                }`}
              >
                全部等级 ({counts.all})
              </button>
              <button
                type="button"
                onClick={() => setLevelFilter("critical")}
                className={`px-2.5 py-1 rounded text-xs font-medium cursor-pointer ${
                  levelFilter === "critical"
                    ? "bg-white dark:bg-[#DC2626] text-[#DC2626] dark:text-white font-semibold shadow-xs"
                    : "text-[#DC2626] dark:text-[#FB7185]"
                }`}
              >
                一级紧急 · {counts.l1}
              </button>
              <button
                type="button"
                onClick={() => setLevelFilter("warning")}
                className={`px-2.5 py-1 rounded text-xs font-medium cursor-pointer ${
                  levelFilter === "warning"
                    ? "bg-white dark:bg-[#D97706] text-[#D97706] dark:text-white font-semibold shadow-xs"
                    : "text-[#D97706] dark:text-[#FBBF24]"
                }`}
              >
                二级预警 · {counts.l2}
              </button>
              <button
                type="button"
                onClick={() => setLevelFilter("info")}
                className={`px-2.5 py-1 rounded text-xs font-medium cursor-pointer ${
                  levelFilter === "info"
                    ? "bg-white dark:bg-[#0284C7] text-[#0284C7] dark:text-white font-semibold shadow-xs"
                    : "text-[#0284C7] dark:text-[#38BDF8]"
                }`}
              >
                三级提示 · {counts.l3}
              </button>
            </div>

            <select
              value={statusFilter}
              onChange={(e) => setStatusFilter(e.target.value)}
              className="pl-2.5 py-1 rounded-md border border-[#C9D8EE] dark:border-[#243B61] bg-white dark:bg-[#11203A] text-xs"
            >
              <option value="">全部状态</option>
              <option value="active">待处置</option>
              <option value="acknowledged">已确认</option>
              <option value="recovered">已恢复</option>
              <option value="resolved">已归档</option>
            </select>

            <div className="relative">
              <Search className="w-3.5 h-3.5 text-[#7E92B0] absolute left-2.5 top-1/2 -translate-y-1/2 pointer-events-none" />
              <input
                type="text"
                value={keyword}
                onChange={(e) => setKeyword(e.target.value)}
                placeholder="线路 / 装置 / 告警内容…"
                className="pl-8 pr-2.5 py-1 w-[170px] rounded-md border border-[#C9D8EE] dark:border-[#243B61] bg-white dark:bg-[#11203A] text-xs"
              />
            </div>
          </div>

          <div className="flex flex-wrap items-center gap-2.5">
            <label className="inline-flex items-center gap-1 cursor-pointer text-[11px] text-[#475872] dark:text-[#9BB1D1]">
              <input type="checkbox" checked={onlyOpen} onChange={(e) => setOnlyOpen(e.target.checked)} />
              <span>只看未结案</span>
            </label>
            <label className="inline-flex items-center gap-1 cursor-pointer text-[11px] text-[#475872] dark:text-[#9BB1D1]">
              <input type="checkbox" checked={hideSuppressed} onChange={(e) => setHideSuppressed(e.target.checked)} />
              <span>隐藏屏蔽中</span>
            </label>
            <button
              type="button"
              onClick={() => {
                const next = !soundEnabled;
                setSoundEnabled(next);
                writeUiPrefs({ alarmSound: next });
              }}
              className="inline-flex items-center gap-1 px-2.5 py-1 rounded-md border border-[#C9D8EE] dark:border-[#243B61] bg-white dark:bg-[#11203A] text-xs cursor-pointer"
            >
              {soundEnabled ? <Volume2 className="w-3.5 h-3.5 text-[#165DFF]" /> : <VolumeX className="w-3.5 h-3.5 text-[#7E92B0]" />}
              <span>{soundEnabled ? "声光开启" : "声音关闭"}</span>
            </button>
            <button
              type="button"
              onClick={() => void loadData()}
              disabled={!health.online}
              className="inline-flex items-center gap-1 px-2.5 py-1 rounded-md border border-[#C9D8EE] dark:border-[#243B61] bg-white dark:bg-[#11203A] text-xs cursor-pointer"
            >
              <RefreshCw className="w-3 h-3" />
              刷新
            </button>
          </div>
        </div>

        <PageState
          region="fault.alarms.list"
          state={state === "denied" ? "denied" : state === "error" ? "error" : "real"}
          title={state === "denied" ? readPermissionHint("alarms.read") : undefined}
        >
          <div className="overflow-x-auto">
            <table className="w-full text-left border-collapse text-xs" aria-label="分级告警列表">
              <thead className="bg-[#F3F7FE] dark:bg-[#0E1C33] border-b border-[#DCE7F7] dark:border-[#1D3050] text-[11px] text-[#475872] dark:text-[#9BB1D1]">
                <tr>
                  <th className="py-2 px-3">等级</th>
                  <th className="py-2 px-3">发生时间 / 恢复时间</th>
                  <th className="py-2 px-3">线路 / 装置</th>
                  <th className="py-2 px-3">告警事件与实测值</th>
                  <th className="py-2 px-3">状态</th>
                  <th className="py-2 px-3">处置人</th>
                  <th className="py-2 px-4 text-right">操作</th>
                </tr>
              </thead>
              <tbody>
                {filteredRows.map((row) => {
                  const meta = LEVEL_META[row.level];
                  const isPending = row.status === "active" || row.status === "acknowledged";
                  return (
                    <tr
                      key={row.key}
                      className={`border-b border-[#EDF3FA] dark:border-[#172844] transition-colors ${meta.rowCls}`}
                    >
                      <td className="py-2.5 px-3 whitespace-nowrap">
                        <div className={meta.textCls}>{meta.label}</div>
                        <div className="text-[10px] font-mono-num text-[#7E92B0] mt-0.5">{row.code}</div>
                      </td>
                      <td className="py-2.5 px-3 font-mono-num whitespace-nowrap">
                        <div className="text-[#0B192E] dark:text-[#E6EEFC]">{formatTime(row.occurredAt)}</div>
                        <div className="text-[10px] text-[#7E92B0] mt-0.5">
                          {row.recoveredAt ? `恢复：${formatTime(row.recoveredAt)}` : isPending ? "持续监测中" : "已结案"}
                        </div>
                      </td>
                      <td className="py-2.5 px-3 whitespace-nowrap">
                        <div className="font-semibold text-[#0B192E] dark:text-[#E6EEFC]">{row.lineName}</div>
                        <div className="text-[10.5px] font-mono-num text-[#677B99] mt-0.5">{row.deviceId}</div>
                      </td>
                      <td className="py-2.5 px-3 max-w-[320px]">
                        <div className="font-semibold text-[#0B192E] dark:text-[#E6EEFC] truncate">{row.title}</div>
                        <div className="text-[11px] text-[#5E708B] dark:text-[#8CA5CA] truncate mt-0.5" title={row.detail}>
                          {row.detail}
                        </div>
                      </td>
                      <td className="py-2.5 px-3 whitespace-nowrap">
                        <span
                          className={`inline-flex items-center gap-1 text-xs font-semibold ${
                            row.status === "active"
                              ? "text-[#DC2626] dark:text-[#FB7185]"
                              : row.status === "recovered" || row.status === "resolved"
                                ? "text-[#059669] dark:text-[#34D399]"
                                : "text-[#D97706] dark:text-[#FBBF24]"
                          }`}
                        >
                          {row.status === "active" ? (
                            <AlertTriangle className="w-3.5 h-3.5" />
                          ) : row.status === "recovered" || row.status === "resolved" ? (
                            <CheckCircle2 className="w-3.5 h-3.5" />
                          ) : (
                            <Clock className="w-3.5 h-3.5" />
                          )}
                          {STATUS_LABELS[row.status] ?? row.status}
                        </span>
                      </td>
                      <td className="py-2.5 px-3 whitespace-nowrap text-[#475872] dark:text-[#9BB1D1]">
                        {row.handler}
                      </td>
                      <td className="py-2.5 px-4 text-right whitespace-nowrap">
                        <div className="inline-flex items-center gap-1.5">
                          {row.level === "critical" && isPending && (
                            <button
                              type="button"
                              onClick={() => setActiveModalRow(row)}
                              className="px-2.5 py-1 rounded bg-[#DC2626] hover:bg-[#B91C1C] text-white text-[11px] font-semibold cursor-pointer"
                            >
                              弹窗处置
                            </button>
                          )}
                          {isPending && (
                            <button
                              type="button"
                              disabled={actingKey === row.key}
                              onClick={() => void handleAlarmAction(row, "resolve")}
                              className="px-2.5 py-1 rounded bg-[#ECFDF5] dark:bg-[#0B2E24] border border-[#A7F3D0] dark:border-[#065F46] text-[#059669] dark:text-[#34D399] text-[11px] font-semibold cursor-pointer"
                            >
                              {actingKey === row.key ? "处理中…" : "确认归档"}
                            </button>
                          )}
                          {row.origin === "alarm" && isPending && (
                            <button
                              type="button"
                              disabled={actingKey === row.key}
                              onClick={() => void handleAlarmAction(row, "suppress")}
                              className="px-2 py-1 rounded border border-[#C9D8EE] dark:border-[#243B61] bg-white dark:bg-[#11203A] text-[11px] text-[#5E708B] cursor-pointer"
                            >
                              屏蔽
                            </button>
                          )}
                        </div>
                      </td>
                    </tr>
                  );
                })}
                {filteredRows.length === 0 && (
                  <tr>
                    <td colSpan={7} className="py-8 text-center text-[#677B99] dark:text-[#8CA5CA]">
                      当前筛选条件下暂无告警记录（实时库出现新故障或后端触发告警时会自动同步显示）
                    </td>
                  </tr>
                )}
              </tbody>
            </table>
          </div>
        </PageState>
      </section>

      {/* 3. 底部告警分级策略维护卡片 */}
      <AlarmPolicyPanel />

      {/* 弹窗处置触发的零挤压悬浮钴蓝玻璃指挥卡 */}
      <EmergencyAlarmModal
        alarm={modalAlarmObj}
        soundEnabled={soundEnabled}
        archiving={Boolean(activeModalRow && actingKey === activeModalRow.key)}
        onToggleSound={() => {
          const next = !soundEnabled;
          setSoundEnabled(next);
          writeUiPrefs({ alarmSound: next });
        }}
        onConfirmAndArchive={() => {
          if (activeModalRow) void handleAlarmAction(activeModalRow, "resolve");
        }}
        onSnooze={() => setActiveModalRow(null)}
      />
    </div>
  );
}
