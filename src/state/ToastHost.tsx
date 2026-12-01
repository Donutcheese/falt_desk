import { useEffect, useState } from "react";
import type { ToastQueue, ToastItem } from "./toast.ts";
import { CircleAlert, CircleCheck, Info, TriangleAlert, X } from "lucide-react";

type Props = {
  queue: ToastQueue;
};

/** 只负责渲染；计时逻辑在 toast.ts。 */
export function ToastHost({ queue }: Props) {
  const [items, setItems] = useState<ToastItem[]>([]);

  useEffect(() => {
    return queue.subscribe(setItems);
  }, [queue]);

  return (
    <div className="toast-stack" data-region="shell.toast" aria-live="polite">
      {items.map((toast) => {
        const Icon = toast.kind === "danger" ? CircleAlert : toast.kind === "success" ? CircleCheck : toast.kind === "warning" ? TriangleAlert : Info;
        return (
        <div
          key={toast.id}
          className={`toast ${toast.kind}`}
          data-toast-kind={toast.kind}
          role={toast.kind === "danger" ? "alert" : "status"}
          onMouseEnter={() => queue.pause(toast.id, "hover")}
          onMouseLeave={() => queue.resume(toast.id, "hover")}
          onFocusCapture={() => queue.pause(toast.id, "focus")}
          onBlurCapture={() => queue.resume(toast.id, "focus")}
        >
          <Icon className="toast-icon" size={19} aria-hidden="true" /><span className="toast-message">{toast.text}</span>
          <button
            type="button"
            data-toast-close
            aria-label="关闭通知"
            onClick={() => queue.dismiss(toast.id)}
          >
            <X size={16} aria-hidden="true" />
          </button>
        </div>
      ); })}
    </div>
  );
}
