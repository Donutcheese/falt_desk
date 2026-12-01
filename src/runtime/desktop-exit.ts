/**
 * S14-DESK：Tauri 桌面壳退出钩子（无 @tauri-apps/api 依赖；需 `app.withGlobalTauri: true`）。
 */

import { logoutOnExit } from "./session.ts";

/** 桌面壳关闭前事件（版本管理员 S14-DESK）。 */
export const DESK_BEFORE_EXIT_EVENT = "desk://before-exit" as const;

/** 前端 logout 完成后通知壳继续退出（Tauri command）。 */
export const DESK_LOGOUT_DONE_COMMAND = "desk_logout_done" as const;

/** 前端 logout 超时 1000ms（壳层 before-exit 等待 2500ms，S14-DESK / CTO 终值）。 */
export const DESKTOP_EXIT_LOGOUT_TIMEOUT_MS = 1000 as const;

type TauriGlobal = {
  event: {
    listen(event: string, handler: () => void | Promise<void>): Promise<() => void>;
  };
  core: {
    invoke(cmd: string, args?: Record<string, unknown>): Promise<unknown>;
  };
};

let desktopExitHookInstalled = false;
/** 单次 before-exit 周期内合并重复事件。 */
let exitCyclePromise: Promise<void> | null = null;

function readTauriGlobal(): TauriGlobal | null {
  if (typeof globalThis.window === "undefined") return null;
  const t = (globalThis.window as Window & { __TAURI__?: TauriGlobal }).__TAURI__;
  if (!t?.event?.listen || !t?.core?.invoke) return null;
  return t;
}

async function runDeskBeforeExitCycle(t: TauriGlobal): Promise<void> {
  let deskLogoutDoneInvoked = false;

  const invokeDeskLogoutDoneOnce = async () => {
    if (deskLogoutDoneInvoked) return;
    deskLogoutDoneInvoked = true;
    try {
      await t.core.invoke(DESK_LOGOUT_DONE_COMMAND);
    } catch {
      // invoke 失败不阻断壳层；S14-DESK
    }
  };

  try {
    await logoutOnExit({ timeoutMs: DESKTOP_EXIT_LOGOUT_TIMEOUT_MS });
  } finally {
    await invokeDeskLogoutDoneOnce();
  }
}

/**
 * 监听 `desk://before-exit`：logout 后 invoke `desk_logout_done`（每周期至多一次）。
 * 无 `window.__TAURI__` 时静默跳过；多次调用仅注册一次。
 */
export function installDesktopExitHook(): void {
  if (desktopExitHookInstalled) return;
  const t = readTauriGlobal();
  if (!t) return;

  desktopExitHookInstalled = true;
  void t.event
    .listen(DESK_BEFORE_EXIT_EVENT, () => {
      if (exitCyclePromise) return;
      exitCyclePromise = runDeskBeforeExitCycle(t).finally(() => {
        exitCyclePromise = null;
      });
    })
    .catch(() => {
      desktopExitHookInstalled = false;
    });
}
