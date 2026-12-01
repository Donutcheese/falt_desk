import { detectDesktopRuntime, isTauriRuntime } from "./tauriEnv";
import { CapabilityNotice } from "../shared/CapabilityNotice";

type Props = {
  feature: string;
  docPath?: string;
};

/** 浏览器 / Tauri 运行时提示，不调用 invoke。 */
export function TauriCapabilityHint({ feature, docPath = "docs/design/tauri-invoke-requirements-front.md" }: Props) {
  const runtime = detectDesktopRuntime();
  if (isTauriRuntime()) {
    return (
      <details className="operator-help"><summary>操作说明</summary><p className="small-label badge info">
        桌面环境已连接：已注册服务快照、数据目录、待读文件、退出协调与打印命令（desktop_print_window，等价 WebView2 的 window.print()）；打印会弹系统打印对话，不会自动保存文件。
      </p></details>
    );
  }
  return (
    <CapabilityNotice region="capability.desktop.runtime" title="当前使用浏览器环境" description="浏览器里没有桌面壳命令：文件入口（打开方式 / 拖放）、数据目录、服务快照都要在桌面壳里用。页面已有的下载与打印入口照旧可用；页面上的文件选择框只是演示取消无副作用。" technical={<>{feature} · {runtime} · {docPath}</>} />
  );
}
