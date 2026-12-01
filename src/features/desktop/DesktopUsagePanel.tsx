import { CapabilityNotice } from "../shared/CapabilityNotice";
import { useCallback, useEffect, useState } from "react";
import { PageState } from "../shared/PageState";
import { useAppSession } from "../../state/index.ts";
import { detectDesktopRuntime } from "./tauriEnv";
import { TauriCapabilityHint } from "./TauriCapabilityHint";
import { AdminBootstrapHint } from "./AdminBootstrapHint.tsx";
import {
  DESKTOP_MAX_BYTES,
  desktopBridgeAvailable,
  desktopDataDir,
  desktopServiceSnapshot,
  printDesktopWindow,
  reachText,
  type DesktopServiceSnapshot,
} from "../../api/desktop";

type Props = {
  onOpenFirstRun: () => void;
};

/** UI-26/28/30 前端能力 + UI-27/29 阻塞说明。 */
export function DesktopUsagePanel({ onOpenFirstRun }: Props) {
  const { health, apiBaseUrl } = useAppSession();
  const [pickStatus, setPickStatus] = useState("尚未选择文件。");
  const runtime = detectDesktopRuntime();
  const bridge = desktopBridgeAvailable();
  const [snapshot, setSnapshot] = useState<DesktopServiceSnapshot | null>(null);
  const [snapshotState, setSnapshotState] = useState<"loading" | "real" | "unavailable">(bridge ? "loading" : "unavailable");
  const [dataDir, setDataDir] = useState<string | null>(null);
  const [dataDirState, setDataDirState] = useState<"loading" | "real" | "unavailable">(bridge ? "loading" : "unavailable");
  const [copyStatus, setCopyStatus] = useState("");
  const [printStatus, setPrintStatus] = useState(
    "还没打印过。壳层命令会弹系统打印对话，不自动保存文件。",
  );
  const [printing, setPrinting] = useState(false);

  const adminNeedsBootstrap = health.shell.adminInitialized === false;

  // 壳层命令只在桌面运行时存在：浏览器不调用、也不假装有值。
  useEffect(() => {
    if (!bridge) return;
    let cancelled = false;
    void (async () => {
      const [nextSnapshot, nextDir] = await Promise.all([desktopServiceSnapshot(), desktopDataDir()]);
      if (cancelled) return;
      setSnapshot(nextSnapshot);
      setSnapshotState(nextSnapshot === null ? "unavailable" : "real");
      setDataDir(nextDir);
      setDataDirState(nextDir === null ? "unavailable" : "real");
    })();
    return () => {
      cancelled = true;
    };
  }, [bridge]);

  const copyDataDir = useCallback(async () => {
    if (dataDir === null) return;
    try {
      await navigator.clipboard.writeText(dataDir);
      setCopyStatus("数据目录已复制到剪贴板。");
    } catch {
      setCopyStatus("壳层或浏览器拒绝写剪贴板，请手动选中路径复制。");
    }
  }, [dataDir]);

  // 桌面壳里走壳层命令（desktop_print_window → WebView 打印）；浏览器里没有这条命令，
  // 明文降级成 window.print()，两条路径都说清「弹对话、不自动落盘」。
  const triggerPrint = useCallback(async () => {
    if (printing) return;
    if (!bridge) {
      window.print();
      setPrintStatus("已调用浏览器打印（window.print()）：弹出系统打印对话，不会自动保存文件。");
      return;
    }
    setPrinting(true);
    try {
      const result = await printDesktopWindow();
      setPrintStatus(result.ok ? `${result.detail}（通道 ${result.channel}）` : result.message);
    } finally {
      setPrinting(false);
    }
  }, [bridge, printing]);

  return (
    <div>
      <AdminBootstrapHint active={adminNeedsBootstrap} />
      <p className="mono small-label">
        运行环境：{runtime === "tauri" ? "Tauri 桌面壳" : "浏览器"} · 需求文档 `docs/design/tauri-invoke-requirements-front.md`
      </p>
      <PageState region="shell.health" state="real">
        <h2>本地服务与重连（UI-26 / UI-28）</h2>
        <p>
          当前状态：<span className={health.online ? "badge success" : "badge danger"}>{health.message}</span>
        </p>
        <p className="mono small-label">API 基址：{apiBaseUrl}</p>
        <div className="filters">
          <button type="button" className="primary" onClick={() => window.location.reload()}>
            重新加载页面以重连
          </button>
          <button type="button" onClick={onOpenFirstRun}>
            打开首启说明
          </button>
        </div>
        <details className="operator-help"><summary>操作说明</summary><p className="long-zh small-label">
          服务不可用时，工作区保留最后一次成功数据，写操作应禁用；采集进程仍独立运行。重启或升级本地服务后，请使用「重新加载」刷新 health 状态。
        </p></details>
      </PageState>

      {bridge ? (
        <>
          <PageState
            region="desktop.service-snapshot"
            state={snapshotState === "real" ? "real" : snapshotState === "loading" ? "loading" : "failed"}
            reason={snapshotState === "unavailable" ? "desktop_snapshot_unavailable" : undefined}
            title={snapshotState === "unavailable" ? "桌面壳没有返回服务快照" : undefined}
            detail={snapshotState === "unavailable" ? "壳层命令 desktop_service_snapshot 调用失败；页面不猜测服务状态。" : undefined}
          >
            <h2>本机服务快照（壳层只读探测）</h2>
            <ul className="long-zh">
              <li data-region="desktop.service-snapshot.api" data-reachable={snapshot?.api_reachable ? "true" : "false"}>
                本机 API 端口 {snapshot?.api_port}：<strong>{reachText(snapshot?.api_reachable ?? null)}</strong>
                {snapshot?.api_message ? `（${snapshot.api_message}）` : ""}
              </li>
              <li data-region="desktop.service-snapshot.ingest" data-reachable={snapshot?.ingest_control_reachable ? "true" : "false"}>
                采集控制口 {snapshot?.ingest_control_port}：<strong>{reachText(snapshot?.ingest_control_reachable ?? null)}</strong>
                {snapshot?.ingest_control_message ? `（${snapshot.ingest_control_message}）` : ""}
              </li>
              <li data-region="desktop.service-snapshot.control-key" data-present={snapshot?.control_key_present ? "true" : "false"}>
                控制密钥：{snapshot?.control_key_present ? "已就位" : "缺失"} ·{" "}
                <span className="mono">{snapshot?.control_key_path ?? "—"}</span>
              </li>
            </ul>
            <details className="operator-help"><summary>操作说明</summary><p className="long-zh small-label">壳层只探测端口与密钥文件，不启动、不重启任何服务；端口不通也可能是后端还没装，不能读成「服务坏了」。</p></details>
            {snapshot && snapshot.blocked_dependency.length > 0 ? (
              <p className="long-zh small-label">阻塞依赖：{snapshot.blocked_dependency.join("；")}</p>
            ) : null}
          </PageState>

          <PageState
            region="desktop.data-dir"
            state={dataDirState === "real" ? "real" : dataDirState === "loading" ? "loading" : "failed"}
            reason={dataDirState === "unavailable" ? "desktop_data_dir_unavailable" : undefined}
            title={dataDirState === "unavailable" ? "没有拿到数据目录" : undefined}
            detail={dataDirState === "unavailable" ? "壳层命令 desktop_data_dir 调用失败；页面不拼接路径。" : undefined}
          >
            <h2>数据目录（壳层认定）</h2>
            <p className="mono" data-region="desktop.data-dir.path">
              {dataDir ?? "—"}
            </p>
            <div className="filters">
              <button type="button" disabled={dataDir === null} onClick={() => void copyDataDir()}>
                复制路径
              </button>
            </div>
            <p className="mono small-label">{copyStatus ||
            (dataDir === null
              ? "复制按钮只在拿到真实路径后可用。"
              : "点「复制路径」把路径放到剪贴板。")}</p>
            <details className="operator-help"><summary>操作说明</summary><p className="long-zh small-label">Windows 上由壳层取 `%ProgramData%\FaultLocation`，与生产安装在 `Program Files` 的二进制分开存放。</p></details>
          </PageState>
        </>
      ) : (
        <TauriCapabilityHint feature="本机服务快照、数据目录与文件入口（桌面壳命令）" />
      )}

      <PageState region="desktop.files.entry" state="real">
        <h2>文件入口（打开方式 / 命令行 / 拖放）</h2>
        <ul className="long-zh">
          <li>壳层只读操作系统交给它的文件：资源管理器「打开方式」、命令行参数、拖到窗口。</li>
          <li>
            扩展名白名单 `.all` / `.npy` / `.csv` / `.txt`；单文件上限 {Math.round(DESKTOP_MAX_BYTES / 1024)} KiB；`.vall` 明确拒绝（格式未接通）。
          </li>
          <li>路径必须来自壳层队列：前端拿不到任意路径读取能力，不在队列里的路径会被 `desktop_file_not_pending` 拒绝。</li>
          <li>波形数据页的导入面板消费这条入口；浏览器里没有这些命令，只能用页面上的文件选择框。</li>
        </ul>
      </PageState>

      <PageState region="shell.health" state="real">
        <h2>窗口关闭与采集（UI-28）</h2>
        <ul className="long-zh">
          <li>关闭浏览器或桌面窗口<strong>不会</strong>停止独立采集进程（见页脚「采集进程独立于本页面」）。</li>
          <li>本前端不执行杀端口、不重启 OS 服务；`local_service_restart` 须 Tauri + 后端生命周期契约（vm-p6 / backend）。</li>
          <li>升级/卸载保留数据与回滚步骤见运维文档 `docs/runbooks/install.md`（启动与数据目录）与 `docs/runbooks/rollback.md`（回滚）；本页不伪造已升级状态。</li>
        </ul>
      </PageState>

      <PageState region="wave.import" state="real">
        <h2>文件选择与取消（UI-26）</h2>
        <label className="filters">
          选择本地文件（{bridge ? "桌面壳内可用，推荐打开方式 / 拖放" : "浏览器"}）
          <input
            type="file"
            onChange={(event) => {
              const files = event.target.files;
              if (!files || files.length === 0) {
                setPickStatus("已取消选择，未产生副作用。");
                return;
              }
              setPickStatus(`已选择 ${files.length} 个文件：${files[0].name}（未调用导入 API）。`);
              event.target.value = "";
            }}
          />
        </label>
        <p className="mono">{pickStatus}</p>
        <details className="operator-help"><summary>操作说明</summary><p className="small-label">浏览器仅演示取消无副作用；桌面壳的文件入口（打开方式 / 拖放）已接通，落盘「另存为」仍待专项。</p></details>
      </PageState>

      <PageState region="desktop.print" state="real">
        <h2>打印当前页面（UI-21）</h2>
        <div className="filters">
          <button
            type="button"
            className="primary"
            data-region="desktop.print.trigger"
            disabled={printing}
            onClick={() => void triggerPrint()}
          >
            打印当前页面（{bridge ? "桌面壳命令" : "浏览器 window.print"}）
          </button>
        </div>
        <p className="mono small-label" data-region="desktop.print.status">
          {printStatus}
        </p>
        <ul className="long-zh">
          <li>
            桌面壳里按钮调用壳层命令 <span className="mono">desktop_print_window</span>，实现对{" "}
            <span className="mono">WebviewWindow::print()</span>：等价于 WebView2 的{" "}
            <span className="mono">window.print()</span>，弹出系统打印对话。
          </li>
          <li>
            <strong>不承诺</strong>静默打印、指定打印机或落盘 PDF；要 PDF 文件请到「报告生成 → 下载 PDF
            报告」，由服务端渲染（本轮之前已上线）。
          </li>
          <li>浏览器里没有这条命令，按钮直接调 <span className="mono">window.print()</span>，效果相同。</li>
        </ul>
      </PageState>

      <PageState region="shell.health" state="real">
        <h2>主题、动效与窄窗（UI-30）</h2>
        <ul className="long-zh">
          <li>顶栏可切换浅色/深色与动效；偏好写入 localStorage（`grok-ui.ui-prefs`）。</li>
          <li>系统「减少动效」开启时，壳层动效按钮自动禁用。</li>
          <li>宽度 ≤1250px 时，故障页「详情」使用抽屉；Esc 关闭。</li>
          <li>Ctrl+K 聚焦导航搜索；焦点环沿用 shell 样式。</li>
          <li>
            九页视图、故障 tab/选中保存在 linker <span className="mono">pageSessions</span> 进程内存（G-07）；刷新浏览器不恢复。主题/动效/首启为
            localStorage 白名单键 <span className="mono">grok-ui.ui-prefs</span>（不含 token/业务 ID）。
          </li>
        </ul>
        <details className="operator-help"><summary>操作说明</summary><p className="long-zh small-label">
          长中文排版示例：宁夏省固原市原州区行波故障测距数据管理平台在窄窗口下应自动换行，不应出现壳级横向滚动条。
        </p></details>
      </PageState>

      <CapabilityNotice region="capability.desktop.platform" title="安装与目标平台验证" description="Windows 客户端已提供。目标 Linux 系统的安装、升级与长时间运行仍需专项验证。" technical="Windows NSIS 构建已验证；不能将源码中的构建脚本当作 Linux 现场验收。" />

      <TauriCapabilityHint feature="本地服务 restart（invoke local_service_restart）" />
    </div>
  );
}
