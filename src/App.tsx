import { lazy, Suspense, useCallback, useEffect, useRef, useState, useSyncExternalStore } from "react";
import { Radio, UserRound, WifiOff } from "lucide-react";
import { AccountMenu } from "./app/AccountMenu";
import { ServiceStatus } from "./app/ServiceStatus";
import { useOverview } from "./features/home/useOverview";
import { HomePage, StatusDot } from "./features/home/HomePage";
import { runtimeChecks } from "./features/home/runtimeChecks";
import { TONE_LABELS } from "./state/operational";
import { VIEW_DESCRIPTIONS } from "./app/icons";
import { AppShell } from "./app/AppShell";
import { ErrorBoundary } from "./app/ErrorBoundary";
import { isViewId, setView as applyView, type ViewId } from "./app/nav";
import { isToolWindowRoute, shareDesktopSession, takeDesktopToolSession } from "./api/desktopTools";
import { LinkerSessionProvider, useAppSession } from "./state/index.ts";
import { PAGE_TITLES } from "./features/shared/pageTitles";

// 首屏只打运行总览：其余视图各自成一个按需 chunk，切到哪页才下载哪页的代码。
// 每页的图表、表格与导出逻辑都很重，静态导入会把它们全部塞进首包（轮 29 之前是 1.09 MB 单 chunk）。
const FaultPage = lazy(() => import("./features/fault/FaultPage").then((mod) => ({ default: mod.FaultPage })));
const FaultInspector = lazy(() => import("./features/fault/FaultPage").then((mod) => ({ default: mod.FaultInspector })));
const WavePage = lazy(() => import("./features/wave/WavePage").then((mod) => ({ default: mod.WavePage })));
const ManualLocationPage = lazy(() => import("./features/manual/ManualLocationPage").then((mod) => ({ default: mod.ManualLocationPage })));
const DevicePage = lazy(() => import("./features/device/DevicePage").then((mod) => ({ default: mod.DevicePage })));
const TopologyPage = lazy(() => import("./features/topology/TopologyPage").then((mod) => ({ default: mod.TopologyPage })));
const SchemaPage = lazy(() => import("./features/schema/SchemaPage").then((mod) => ({ default: mod.SchemaPage })));
const DatabaseCenter = lazy(() => import("./features/databases/DatabaseCenter").then((mod) => ({ default: mod.DatabaseCenter })));
const UserPage = lazy(() => import("./features/user/UserPage").then((mod) => ({ default: mod.UserPage })));
const ReviewPage = lazy(() => import("./features/review/ReviewPage").then((mod) => ({ default: mod.ReviewPage })));
const ProtocolPage = lazy(() => import("./features/protocol/ProtocolPage").then((mod) => ({ default: mod.ProtocolPage })));
const ReportPage = lazy(() => import("./features/report/ReportPage").then((mod) => ({ default: mod.ReportPage })));
const ProcessManagerPanel = lazy(() => import("./features/ops/ProcessManagerPanel").then((mod) => ({ default: mod.ProcessManagerPanel })));
import type { FaultRecord } from "./features/shared/types";
import type { WaveformCompareContext } from "./features/studio/dsp75k";
import { FirstRunDialog } from "./features/desktop/FirstRunDialog";
import { readUiPrefs } from "./features/desktop/uiPrefs";
import { CriticalAlertBanner } from "./features/alerts/CriticalAlertBanner";
import { EmergencyAlarmModal } from "./features/alerts/EmergencyAlarmModal";
import { FaultPopup } from "./features/alerts/FaultPopup";
import { useCriticalAlerts } from "./features/alerts/useCriticalAlerts";
import { usePageSessionSlice } from "./features/shell/usePageSessionSlice";
import { apiBase } from "./api.ts";
import "./features/user/user-menu.css";
import { LoginModal } from "./features/user/LoginModal";
import { ActiveDatabaseBadge } from "./features/databases/ActiveDatabaseBadge";
import { subscribeDatabase, viewDatabaseId } from "./runtime/databaseContext.ts";

function AppInner() {
  const viewedDatabase = useSyncExternalStore(subscribeDatabase, viewDatabaseId, viewDatabaseId);
  const { apiBaseUrl, health, principal, pageSessions, token, setToken, fetchJson, pushToast } = useAppSession();
  const [loginModalOpen, setLoginModalOpen] = useState(false);
  const [activeDatabaseLabel, setActiveDatabaseLabel] = useState("未确认");
  const [shell, patchShell] = usePageSessionSlice("shell");
  const [faultSlice, patchFault] = usePageSessionSlice("fault");
  const overview = useOverview();
  const [now, setNow] = useState(Date.now);
  const [databaseNavigationVersion, setDatabaseNavigationVersion] = useState(0);
  useEffect(() => { const timer = window.setInterval(() => setNow(Date.now()), 5000); return () => window.clearInterval(timer); }, []);
  const checks = runtimeChecks(health, overview.data, now);

  const rawView = shell.filters?.view;
  const view: ViewId = typeof rawView === "string" && isViewId(rawView) ? rawView : "home";

  const setView = (next: ViewId) => {
    const resolved = applyView(view, next);
    patchShell({ filters: { ...shell.filters, view: resolved } });
    pageSessions.notifyPageEntered(resolved);
    // #/processes 是「进程管理」独立窗口的直链：只在这一页同步 hash，其它页清掉。
    if (resolved === "ops") {
      if (window.location.hash !== "#/processes") window.history.replaceState(null, "", "#/processes");
    } else if (window.location.hash === "#/processes") {
      window.history.replaceState(null, "", `${window.location.pathname}${window.location.search}`);
    }
  };

  useEffect(() => {
    // 挂载时按 hash 落一次，之后以用户点击为准，避免来回抢状态。
    if (window.location.hash === "#/processes") {
      patchShell({ filters: { ...shell.filters, view: "ops" } });
      pageSessions.notifyPageEntered("ops");
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // 需求⑥：独立工具窗口与主窗口共用登录态。token 只经壳层进程内存转交，
  // 不写 localStorage / sessionStorage / cookie（§14）；工具窗口取到后同样只在内存里。
  useEffect(() => {
    if (!isToolWindowRoute(window.location.hash) || token) return;
    let cancelled = false;
    void takeDesktopToolSession().then((shared) => {
      if (!cancelled && shared) setToken(shared);
    });
    return () => {
      cancelled = true;
    };
  }, [token, setToken]);

  // 刷新（WebView 重载）后从壳层进程内存取回会话，只在启动阶段尝试一次；
  // 程序关闭即销毁、注销即清空，故 token 不落盘，符合 §14。
  useEffect(() => {
    if (restoredSessionRef.current || token) return;
    restoredSessionRef.current = true;
    let cancelled = false;
    void takeDesktopToolSession().then((shared) => {
      if (!cancelled && shared) setToken(shared);
    });
    return () => {
      cancelled = true;
    };
  }, [token, setToken]);

  useEffect(() => {
    // 主窗口登录后把 token 交给壳层暂存；注销时清掉，避免 token 留在壳层内存。
    void shareDesktopSession(token ?? null);
  }, [token]);

  const faultTab = faultSlice.activeTab === "alarms" || faultSlice.activeTab === "comtrade" ? faultSlice.activeTab : "list";
  const setFaultTab = useCallback((tab: "list" | "alarms" | "comtrade") => patchFault({ activeTab: tab }), [patchFault]);
  const faultSelected = faultSlice.selectedId ?? "";
  const setFaultSelected = useCallback((id: string) => patchFault({ selectedId: id }), [patchFault]);

  const [faultRows, setFaultRows] = useState<{ database: string | null; records: FaultRecord[] }>({ database: viewedDatabase, records: [] });
  const faultRecords = faultRows.database === viewedDatabase ? faultRows.records : [];
  const setFaultRecords = useCallback((records: FaultRecord[]) => setFaultRows({ database: viewedDatabase, records }), [viewedDatabase]);
  const [waveIntent, setWaveIntent] = useState<{ database: string | null; id: string | null }>({ database: viewedDatabase, id: null });
  const waveTarget = waveIntent.database === viewedDatabase ? waveIntent.id : null;
  const setWaveTarget = useCallback((id: string | null) => setWaveIntent({ database: viewedDatabase, id }), [viewedDatabase]);
  const [compareIntent, setCompareIntent] = useState<{ database: string | null; ctx: WaveformCompareContext | null }>({
    database: viewedDatabase,
    ctx: null,
  });
  const compareContext = compareIntent.database === viewedDatabase ? compareIntent.ctx : null;
  const setCompareContext = useCallback(
    (ctx: WaveformCompareContext | null) => setCompareIntent({ database: viewedDatabase, ctx }),
    [viewedDatabase],
  );
  const handleSwapCompare = useCallback(() => {
    setCompareIntent((prev) => {
      if (!prev.ctx) return prev;
      return {
        database: prev.database,
        ctx: {
          faultA: prev.ctx.faultB,
          faultB: prev.ctx.faultA,
          waveformA: prev.ctx.waveformB,
          waveformB: prev.ctx.waveformA,
        },
      };
    });
  }, []);
  const restoredSessionRef = useRef(false);
  const [firstRunOpen, setFirstRunOpen] = useState(() => !readUiPrefs().firstRunDone);
  const [focusPasswordForm, setFocusPasswordForm] = useState(false);

  const alertState = useCriticalAlerts();
  const bannerAlarm = alertState.banner;
  const [archivingModalAlarm, setArchivingModalAlarm] = useState(false);

  const handleConfirmAndArchiveEmergencyAlarm = useCallback(
    async (alarm: NonNullable<typeof alertState.modalAlarm>) => {
      if (!token) {
        alertState.dismiss(alarm.id);
        alertState.closeModal();
        return;
      }
      setArchivingModalAlarm(true);
      const res = await fetchJson(`/api/v2/alarms/${alarm.id}/actions`, token, {
        method: "POST",
        body: JSON.stringify({
          action: "resolve",
          note: "一级紧急告警已通过弹窗确认并归档关闭",
        }),
      });
      setArchivingModalAlarm(false);
      if (res.ok) {
        pushToast("success", `一级紧急告警 #${alarm.id} 已确认归档关闭。`);
        alertState.dismiss(alarm.id);
        alertState.closeModal();
        alertState.reload();
        void overview.refresh();
      } else {
        pushToast("warning", `告警归档未完成：${res.failure.message}`);
        alertState.closeModal();
      }
    },
    [token, fetchJson, pushToast, alertState, overview],
  );

  const workspaceHead = (
    <>
      {bannerAlarm ? (
        <CriticalAlertBanner
          alarm={bannerAlarm}
          digest={alertState.digest}
          soundEnabled={alertState.soundEnabled}
          flashing={alertState.flashing}
          onOpen={() => {
            setFaultTab("alarms");
            setView("fault");
          }}
          onToggleSound={alertState.toggleSound}
          onDismiss={() => alertState.dismiss(bannerAlarm.id)}
        />
      ) : null}
      <FaultPopup
        onOpen={(recordId) => {
          setFaultSelected(recordId);
          setFaultTab("list");
          setView("fault");
        }}
        onLocate={() => setView("home")}
      />
      {!health.online && health.shell.state !== "loading" ? (
        <div className="health-banner long-zh" role="status" data-region="shell.health" data-state="offline" data-stale={health.lastOkAt ? "true" : undefined}>
          <WifiOff size={18} aria-hidden="true" />
          服务不可用或离线 · {health.lastOkAt ? "保留最后一次数据 · " : ""}写操作已禁用 · 可刷新页面重连，或到「用户管理 → 桌面使用」查看原因
        </div>
      ) : null}
    </>
  );

  return (
    <>
      <FirstRunDialog
        open={firstRunOpen}
        onClose={() => setFirstRunOpen(false)}
        onGoUser={() => {
          setFirstRunOpen(false);
          setView("user");
        }}
        apiBaseUrl={apiBaseUrl}
      />
      <EmergencyAlarmModal
        alarm={alertState.modalAlarm}
        soundEnabled={alertState.soundEnabled}
        archiving={archivingModalAlarm}
        onToggleSound={alertState.toggleSound}
        onConfirmAndArchive={(alarm) => void handleConfirmAndArchiveEmergencyAlarm(alarm)}
        onViewFaultRecords={() => {
          alertState.closeModal();
          setFaultTab("list");
          setView("fault");
        }}
        onLocateOnMap={() => {
          alertState.closeModal();
          setView("home");
        }}
        onSnooze={(alarm) => {
          alertState.dismiss(alarm.id);
          alertState.closeModal();
        }}
      />
      <LoginModal
        open={loginModalOpen}
        onClose={() => setLoginModalOpen(false)}
        onOpenUserPage={() => setView("user")}
        databaseLabel={activeDatabaseLabel}
      />
      <AppShell
        view={view}
        setView={setView}
        brand="行波故障测距数据管理"
        version={`Rust / ${apiBaseUrl}`}
        headerTrailing={
          <>
            <ServiceStatus health={health} address={apiBaseUrl} checks={checks} />
            <ActiveDatabaseBadge
              onOpen={() => { setDatabaseNavigationVersion(value => value + 1); setView("databases"); }}
              onNameChange={setActiveDatabaseLabel}
            />
            {principal ? (
              <AccountMenu
                subject={principal.subject}
                roles={principal.roles}
                onPassword={() => { setFocusPasswordForm(true); setView("user"); }}
                onAccount={() => setView("user")}
                onSwitchAccount={() => setLoginModalOpen(true)}
                onLogout={() => {
                  void fetchJson("/api/v2/auth/logout", token ?? "", { method: "POST" }).finally(() => {
                    setToken(null);
                    pushToast("info", "已退出登录。");
                  });
                }}
              />
            ) : (
              <button type="button" className="login-entry login-entry-sapphire" onClick={() => setLoginModalOpen(true)}>
                <UserRound size={16} aria-hidden="true" />登录账户
              </button>
            )}
          </>
        }
        searchLabel="导航"
        navNote={<div className="nav-note edge-status"><strong>运行检查</strong>{checks.slice(0, 3).map(check => <div className={`signal-${check.tone}`} key={check.id}><span><StatusDot tone={check.tone} />{check.label}</span><small className="status-chip">{TONE_LABELS[check.tone]}</small></div>)}</div>}
        toolbar={
          <>
            <div className="page-heading"><h1>{PAGE_TITLES[view]}</h1><details className="operator-help"><summary>说明</summary><p>{VIEW_DESCRIPTIONS[view]}</p></details></div>
            <span className="toolbar-space" />
            <span className="workspace-mark"><Radio size={16} aria-hidden="true" />行波分析工作站</span>
          </>
        }
        workspaceHead={workspaceHead}
        suspendBackground={view === "home"}
        showDrawer={view === "fault"}
        inspector={
          view === "fault" ? (
            <Suspense fallback={null}>
              <FaultInspector key={viewedDatabase ?? "default"} selectedId={faultSelected} records={faultRecords} onOpenWave={waveId => { setWaveTarget(waveId); setView("wave"); }} />
            </Suspense>
          ) : null
        }
        footerLeading={<><Radio size={14} aria-hidden="true" />采集通道独立运行</>}
        footerTrailing={`运行检查 ${checks.filter(check => check.tone === "normal").length}/${checks.length} 正常`}
      >
        {/* 页面级兜底：chunk 拉不下来或渲染抛错时给可读提示，不留白屏。 */}
        <ErrorBoundary key={`${view}:${viewedDatabase ?? "default"}`} resetKey={view}>
        <Suspense fallback={<p className="small-label">正在加载页面…</p>}>
        {view === "home" && <HomePage data={overview.data} checks={checks} busy={overview.busy} refresh={() => void overview.refresh()} navigate={setView} selectFault={id => { setFaultSelected(id); setView("fault"); }} />}
        {view === "fault" && (
          <FaultPage
            selectedId={faultSelected}
            onSelect={setFaultSelected}
            tab={faultTab}
            onTab={setFaultTab}
            onRecordsChange={setFaultRecords}
            onOpenWave={(waveId) => {
              setCompareContext(null);
              setWaveTarget(waveId);
              setView("wave");
            }}
            onCompareFaults={(ctx) => {
              setCompareContext(ctx);
              setWaveTarget(ctx.waveformA.id);
              setView("wave");
            }}
            onJumpToOverview={(recordId) => {
              setFaultSelected(recordId);
              setView("home");
            }}
          />
        )}
        {view === "wave" && (
          <WavePage
            preselectId={waveTarget}
            onPreselectConsumed={() => setWaveTarget(null)}
            compareContext={compareContext}
            onExitCompare={() => setCompareContext(null)}
            onSwapCompare={handleSwapCompare}
            onJumpToOverview={(recordId) => {
              setFaultSelected(recordId);
              setView("home");
            }}
          />
        )}
        {view === "result" && (
          <ManualLocationPage
            onJumpToFault={(faultId) => {
              setFaultSelected(faultId);
              setView("fault");
            }}
          />
        )}
        {view === "device" && <DevicePage />}
        {view === "topo" && <TopologyPage />}
        {view === "schema" && <SchemaPage />}
        {view === "databases" && <DatabaseCenter key={databaseNavigationVersion} />}
        {view === "user" && (
          <UserPage
            onOpenFirstRun={() => setFirstRunOpen(true)}
            focusPasswordForm={focusPasswordForm}
            onPasswordFormFocused={() => setFocusPasswordForm(false)}
          />
        )}
        {view === "admin" && <ReviewPage />}
        {view === "proto" && <ProtocolPage />}
        {view === "report" && <ReportPage />}
        {view === "ops" && <ProcessManagerPanel />}
        </Suspense>
        </ErrorBoundary>
      </AppShell>
    </>
  );
}

export function App() {
  return (
    <LinkerSessionProvider apiBaseUrl={apiBase()}>
      <AppInner />
    </LinkerSessionProvider>
  );
}
