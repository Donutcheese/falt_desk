import { Component, type ErrorInfo, type ReactNode } from "react";

import {
  chunkRecoveryHint,
  clearReloadAttempt,
  isChunkLoadError,
  markReloadAttempt,
  shouldAutoReload,
} from "./chunkReload";

interface ErrorBoundaryProps {
  children: ReactNode;
  /** 视角切换（例如从「波形数据」切到「报告生成」）时清掉错误，避免整块页面被上一次失败钉死。 */
  resetKey?: string;
}

interface ErrorBoundaryState {
  detail: string | null;
  isChunkError: boolean;
  autoReloading: boolean;
}

function summarize(error: unknown): string {
  if (error instanceof Error) return error.message || error.name;
  return String(error);
}

/**
 * 页面级兜底：轮 29 把每个视图拆成按需 chunk 之后，「chunk 拉不下来」会让 React.lazy 直接 reject、整页白屏。
 * 这里把两类失败分开处置——资源没下全就自动刷一次（30 秒内只刷一次，见 chunkReload.ts），
 * 真渲染异常则给用户可读的中文说明、错误摘要与「重新加载」按钮，绝不留白屏。
 */
export class ErrorBoundary extends Component<ErrorBoundaryProps, ErrorBoundaryState> {
  state: ErrorBoundaryState = { detail: null, isChunkError: false, autoReloading: false };

  static getDerivedStateFromError(error: unknown): ErrorBoundaryState {
    const isChunkError = isChunkLoadError(error);
    if (!isChunkError) return { detail: summarize(error), isChunkError, autoReloading: false };
    if (typeof window === "undefined" || !shouldAutoReload(window.sessionStorage)) {
      return { detail: summarize(error), isChunkError, autoReloading: false };
    }
    markReloadAttempt(window.sessionStorage);
    window.setTimeout(() => window.location.reload(), 0);
    return { detail: summarize(error), isChunkError, autoReloading: true };
  }

  componentDidCatch(error: unknown, info: ErrorInfo): void {
    console.error("页面渲染失败：", error, info.componentStack ?? "");
  }

  componentDidUpdate(prev: ErrorBoundaryProps): void {
    if (this.state.detail !== null && prev.resetKey !== this.props.resetKey) {
      this.setState({ detail: null, isChunkError: false, autoReloading: false });
    }
  }

  private reload = (): void => {
    if (typeof window === "undefined") return;
    // 用户主动点了「重新加载」：清掉节流标记，让下一次失败还能自动救一次。
    clearReloadAttempt(window.sessionStorage);
    window.location.reload();
  };

  render(): ReactNode {
    if (this.state.detail === null) return this.props.children;
    if (this.state.autoReloading) {
      return (
        <div className="error-boundary" data-region="shell.error-boundary" data-mode="reloading" role="alert">
          <h2>页面资源没下全，正在重新加载</h2>
          <p className="small-label">前端产物刚换过时会出现这种情况。只自动重试一次，不会反复刷新。</p>
        </div>
      );
    }
    return (
      <div className="error-boundary" data-region="shell.error-boundary" data-mode="failed" role="alert">
        <h2>{this.state.isChunkError ? "页面资源没下全" : "页面没能渲染出来"}</h2>
        <p>{chunkRecoveryHint(this.state.isChunkError)}</p>
        <div className="error-boundary-actions">
          <button className="primary" type="button" data-region="shell.error-boundary.reload" onClick={this.reload}>
            重新加载
          </button>
        </div>
        <details className="error-boundary-detail">
          <summary>错误摘要（可复制给运维）</summary>
          <p className="mono">{this.state.detail}</p>
        </details>
      </div>
    );
  }
}
