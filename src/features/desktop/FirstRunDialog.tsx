import { readUiPrefs, writeUiPrefs } from "./uiPrefs";
import { BOOTSTRAP_ADMIN_CLI } from "../shared/platformUiCopy.ts";
import { useEffect, useRef } from "react";
import { ArrowRight, Layers, Printer, RotateCw, X } from "lucide-react";

type Props = {
  open: boolean;
  onClose: () => void;
  onGoUser: () => void;
  apiBaseUrl: string;
};

/** UI-26：服务与登录说明。 */
export function FirstRunDialog({ open, onClose, onGoUser, apiBaseUrl }: Props) {
  const dialog = useRef<HTMLDialogElement>(null);
  useEffect(() => {
    if (!open) return;
    const element = dialog.current;
    if (!element) return;
    const previous = document.activeElement as HTMLElement | null;
    element.showModal();
    return () => { element.close(); previous?.focus(); };
  }, [open]);
  if (!open) return null;

  function dismiss() {
    writeUiPrefs({ firstRunDone: true });
    onClose();
  }

  const done = readUiPrefs().firstRunDone;

  return (
    <dialog ref={dialog} className="first-run-dialog" aria-labelledby="first-run-title" aria-describedby="first-run-description" onCancel={(event) => { event.preventDefault(); dismiss(); }} onKeyDown={(event) => {
      if (event.key !== "Tab") return;
      const buttons = event.currentTarget.querySelectorAll<HTMLButtonElement>("button:not(:disabled)");
      const first = buttons[0];
      const last = buttons[buttons.length - 1];
      if (event.shiftKey && document.activeElement === first) { event.preventDefault(); last?.focus(); }
      if (!event.shiftKey && document.activeElement === last) { event.preventDefault(); first?.focus(); }
    }}>
      <div className="first-run-panel glass">
        <div className="dialog-heading"><span className="state-icon"><Layers size={22} aria-hidden="true" /></span><div><h2 id="first-run-title">首次使用说明</h2><p id="first-run-description">连接本机服务，开始管理行波数据</p></div><button type="button" className="dialog-close" aria-label="关闭使用说明" onClick={dismiss}><X size={19} aria-hidden="true" /></button></div>
        <ol className="long-zh">
          <li>
            已安装的后台服务随系统启动，当前连接地址为 <span className="mono">{apiBaseUrl}</span>。
          </li>
          <li>采集进程独立于本界面；关闭浏览器不会停止采集。</li>
          <li>
            首次启动自动建立管理员，登录信息见本机交付说明。打开「用户管理」登录并修改密码；需要恢复管理员时，在本机执行 <span className="mono">{BOOTSTRAP_ADMIN_CLI}</span>。
          </li>
          <li>文件导入、打印和设备控制等能力以对应页面显示的实际可用状态为准。</li>
        </ol>
        <div className="filters">
          <button type="button" className="primary" onClick={onGoUser}>
            前往登录<ArrowRight size={16} aria-hidden="true" />
          </button>
          <button type="button" onClick={() => window.location.reload()}>
            <RotateCw size={16} aria-hidden="true" />刷新并重连服务
          </button>
          <button type="button" onClick={() => window.print()}>
            <Printer size={16} aria-hidden="true" />打印本说明
          </button>
          <button type="button" onClick={dismiss}>
            {done ? "关闭" : "已了解，不再自动弹出"}
          </button>
        </div>
      </div>
    </dialog>
  );
}
